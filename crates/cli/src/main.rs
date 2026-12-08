use flash_hub_core::rules;
use flash_hub_core::sources::{self, SourceStatus};
use flash_hub_core::{Config, store};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

fn print_help() {
    println!(
        "flash-hub-cli <status|search|sources|enable|ignore|important|rules|backup|help> [--config <path>]"
    );
    println!("  backup [--out <dir>]  在线一致性热备份主库至指定目录（默认 <data_dir>/backups）");
    println!("  rules [list|add <kind> <pattern> [action]|rm <id>|on <id>|off <id>]");
    println!("  kind: keyword | regex | mention | min_length");
}

fn format_utc_stamp(now: SystemTime) -> String {
    let secs = now
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    format_utc_stamp_secs(secs)
}

fn format_utc_stamp_secs(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let hour = sod / 3600;
    let min = (sod % 3600) / 60;
    let sec = sod % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + if m <= 2 { 1 } else { 0 };

    format!("{y:04}{m:02}{d:02}-{hour:02}{min:02}{sec:02}")
}

fn next_backup_path(out_dir: &Path, stamp: &str) -> anyhow::Result<PathBuf> {
    let primary = out_dir.join(format!("hub-{stamp}.sqlite"));
    if !primary.exists() {
        return Ok(primary);
    }
    for seq in 1..=9999 {
        let candidate = out_dir.join(format!("hub-{stamp}-{seq}.sqlite"));
        if !candidate.exists() {
            return Ok(candidate);
        }
    }
    anyhow::bail!("同秒备份文件数量过多，无法分配不冲突的文件名")
}

fn parse_backup_out_dir(rest: &[String], default_dir: PathBuf) -> anyhow::Result<PathBuf> {
    let mut out_dir: Option<PathBuf> = None;
    let mut i = 0;
    while i < rest.len() {
        let arg = &rest[i];
        if arg == "--out" {
            let val = rest
                .get(i + 1)
                .ok_or_else(|| anyhow::anyhow!("用法: flash-hub-cli backup [--out <dir>]"))?;
            if val.trim().is_empty() {
                anyhow::bail!("--out 目录不能为空");
            }
            out_dir = Some(PathBuf::from(val));
            i += 2;
        } else if let Some(val) = arg.strip_prefix("--out=") {
            if val.trim().is_empty() {
                anyhow::bail!("--out 目录不能为空");
            }
            out_dir = Some(PathBuf::from(val));
            i += 1;
        } else {
            anyhow::bail!("用法: flash-hub-cli backup [--out <dir>]");
        }
    }
    Ok(out_dir.unwrap_or(default_dir))
}

/// 使用 SQLite `VACUUM INTO` 对主库执行在线一致性热备份，返回生成文件路径。
pub(crate) async fn run_backup(db_path: &Path, out_dir: &Path) -> anyhow::Result<PathBuf> {
    if !db_path.is_file() {
        anyhow::bail!("源数据库文件不存在: {}", db_path.display());
    }
    std::fs::create_dir_all(out_dir)?;

    let stamp = format_utc_stamp(SystemTime::now());
    let dest_path = next_backup_path(out_dir, &stamp)?;
    let dest_str = dest_path
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("备份输出路径包含非 UTF-8 字符"))?;

    let pool = store::open(db_path).await?;
    let res = sqlx::query("VACUUM INTO ?1")
        .bind(dest_str)
        .execute(&pool)
        .await;
    pool.close().await;
    res?;

    Ok(dest_path)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new("warn"))
        .init();

    let mut args = std::env::args().skip(1);
    let cmd = args.next().unwrap_or_else(|| "help".into());
    let mut cfg_path = PathBuf::from("/etc/flashhub/config.toml");
    let mut rest: Vec<String> = Vec::new();
    while let Some(a) = args.next() {
        if a == "--config" {
            if let Some(v) = args.next() {
                cfg_path = PathBuf::from(v);
            }
        } else {
            rest.push(a);
        }
    }

    if matches!(cmd.as_str(), "help" | "--help" | "-h") {
        print_help();
        return Ok(());
    }

    let cfg = Config::load(&cfg_path)?;
    let db_path = cfg.server.data_dir.join("hub.sqlite");

    match cmd.as_str() {
        "status" => {
            let pool = store::open(&db_path).await?;
            let n: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM messages")
                .fetch_one(&pool)
                .await?;
            let s: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM sources WHERE status='pending'")
                .fetch_one(&pool)
                .await?;
            let r: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM rules WHERE enabled=1")
                .fetch_one(&pool)
                .await?;
            println!(
                "messages = {}  pending_sources = {}  rules = {}",
                n.0, s.0, r.0
            );
        }
        "search" => {
            let q = rest.first().cloned().unwrap_or_default();
            if q.is_empty() {
                anyhow::bail!("用法: flash-hub-cli search <关键词>");
            }
            let pool = store::open(&db_path).await?;
            let rows: Vec<(i64, String, i64)> = if q.chars().count() >= 3 {
                sqlx::query_as(
                    "SELECT m.id, m.text, m.ts FROM messages m
                     JOIN messages_fts f ON f.rowid = m.id
                     WHERE messages_fts MATCH ?1 ORDER BY m.ts DESC LIMIT 20",
                )
                .bind(&q)
                .fetch_all(&pool)
                .await?
            } else {
                sqlx::query_as(
                    "SELECT id, text, ts FROM messages
                     WHERE text LIKE ?1 ORDER BY ts DESC LIMIT 20",
                )
                .bind(format!("%{q}%"))
                .fetch_all(&pool)
                .await?
            };
            for (id, text, ts) in rows {
                println!("{id}\t{ts}\t{}", text.chars().take(80).collect::<String>());
            }
        }
        "sources" => {
            let pool = store::open(&db_path).await?;
            let filter = rest.first().and_then(|s| SourceStatus::parse(s));
            let items = sources::list(&pool, filter).await?;
            for s in items {
                println!(
                    "{:>3}  {:<8} {:<7} {:<20} {:<8} msgs={}  {}",
                    s.id,
                    s.scope,
                    s.status,
                    s.name.unwrap_or_else(|| "-".into()),
                    s.external_id,
                    s.message_count,
                    s.preview
                        .unwrap_or_default()
                        .chars()
                        .take(30)
                        .collect::<String>()
                );
            }
        }
        "enable" | "ignore" => {
            let id: i64 = rest
                .first()
                .ok_or_else(|| anyhow::anyhow!("用法: flash-hub-cli enable|ignore <id>"))?
                .parse()?;
            let st = if cmd == "enable" {
                SourceStatus::Enabled
            } else {
                SourceStatus::Ignored
            };
            let pool = store::open(&db_path).await?;
            let ok = sources::set_status(&pool, id, st).await?;
            println!("{} {}", if ok { "ok" } else { "not found" }, id);
        }
        "important" => {
            let pool = store::open(&db_path).await?;
            let rows: Vec<(i64, f64, String, String, Option<String>, i64)> = sqlx::query_as(
                "SELECT id, score, category, summary, deadline, notified
                 FROM important ORDER BY created_at DESC LIMIT 20",
            )
            .fetch_all(&pool)
            .await?;
            if rows.is_empty() {
                println!("暂无重要消息");
            }
            for (id, score, cat, summary, deadline, notified) in rows {
                println!(
                    "{:>3}  {:.2}  {:<6} notified={}  {}{}",
                    id,
                    score,
                    cat,
                    notified,
                    summary,
                    deadline.map(|d| format!("  截止 {d}")).unwrap_or_default()
                );
            }
        }
        "rules" => {
            let pool = store::open(&db_path).await?;
            match rest.first().map(|s| s.as_str()) {
                None | Some("list") => {
                    for r in rules::list_all(&pool).await? {
                        println!(
                            "{:>3}  {:<10} {:<8} prio={:<4} enabled={}  {}",
                            r.id, r.kind, r.action, r.priority, r.enabled, r.pattern
                        );
                    }
                }
                Some("add") => {
                    let kind = rest.get(1).cloned().unwrap_or_default();
                    let pattern = rest.get(2).cloned().unwrap_or_default();
                    let action = rest.get(3).cloned().unwrap_or_else(|| "include".into());
                    let id = rules::add(&pool, &kind, &pattern, &action, 100).await?;
                    println!("added {}", id);
                }
                Some("rm") => {
                    let id: i64 = rest
                        .get(1)
                        .ok_or_else(|| anyhow::anyhow!("用法: rules rm <id>"))?
                        .parse()?;
                    println!(
                        "{}",
                        if rules::remove(&pool, id).await? {
                            "removed"
                        } else {
                            "not found"
                        }
                    );
                }
                Some("off") | Some("on") => {
                    let id: i64 = rest
                        .get(1)
                        .ok_or_else(|| anyhow::anyhow!("用法: rules on|off <id>"))?
                        .parse()?;
                    let en = rest.first().map(|s| s == "on").unwrap_or(true);
                    println!(
                        "{}",
                        if rules::set_enabled(&pool, id, en).await? {
                            "ok"
                        } else {
                            "not found"
                        }
                    );
                }
                Some(other) => anyhow::bail!("未知子命令: {other}"),
            }
        }
        "backup" => {
            let out_dir = parse_backup_out_dir(&rest, cfg.server.data_dir.join("backups"))?;
            let out_path = run_backup(&db_path, &out_dir).await?;
            let size = std::fs::metadata(&out_path)?.len();
            println!("备份已生成: {} ({} 字节)", out_path.display(), size);
            println!(
                "提示: 媒体文件单独存放在 {}，请按需一并备份",
                cfg.server.media_dir.display()
            );
        }
        _ => {
            print_help();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_test_dir(tag: &str) -> PathBuf {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("flashhub-cli-{tag}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        dir
    }

    #[test]
    fn utc_stamp_formats_consistently() {
        assert_eq!(format_utc_stamp_secs(0), "19700101-000000");
        assert_eq!(format_utc_stamp_secs(1_709_210_096), "20240229-123456");
        assert_eq!(format_utc_stamp_secs(1_796_315_400), "20261203-163000");
    }

    #[test]
    fn backup_out_dir_parsing() {
        let def = PathBuf::from("/var/lib/flashhub/data/backups");
        assert_eq!(parse_backup_out_dir(&[], def.clone()).unwrap(), def);
        assert_eq!(
            parse_backup_out_dir(&["--out".into(), "/tmp/bak".into()], def.clone()).unwrap(),
            PathBuf::from("/tmp/bak")
        );
        assert_eq!(
            parse_backup_out_dir(&["--out=/tmp/bak2".into()], def.clone()).unwrap(),
            PathBuf::from("/tmp/bak2")
        );
        assert!(parse_backup_out_dir(&["--out".into()], def.clone()).is_err());
        assert!(parse_backup_out_dir(&["--out=".into()], def.clone()).is_err());
        assert!(parse_backup_out_dir(&["--unknown".into()], def).is_err());
    }

    #[tokio::test]
    async fn run_backup_rejects_missing_source_without_creating_it() {
        let dir = temp_test_dir("missing");
        let missing_db = dir.join("hub.sqlite");
        let out_dir = dir.join("backups");

        let err = run_backup(&missing_db, &out_dir).await.unwrap_err();
        assert!(err.to_string().contains("源数据库文件不存在"));
        assert!(!missing_db.exists(), "缺失源库时绝不应自动创建空库");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn run_backup_creates_consistent_non_overwriting_backups() {
        let dir = temp_test_dir("ok");
        let db_path = dir.join("hub.sqlite");
        let out_dir = dir.join("backups");

        let pool = store::open(&db_path).await.expect("open");
        store::migrate(&pool).await.expect("migrate");
        sqlx::query(
            "INSERT INTO sources (platform, scope, external_id, name, status, last_seen_at)
             VALUES ('qq', 'group', '555001', '测试群', 'enabled', 1764899999000)",
        )
        .execute(&pool)
        .await
        .expect("insert source");
        sqlx::query(
            "INSERT INTO messages (platform, self_id, group_id, group_name, sender_id, sender_name, message_id, text, ts)
             VALUES ('qq', '20001', '555001', '测试群', '10001', '张三', 'm-1', '热备份一致性验证消息', 1764899999000)",
        )
        .execute(&pool)
        .await
        .expect("insert message");
        pool.close().await;

        let bak1 = run_backup(&db_path, &out_dir).await.expect("backup 1");
        assert!(bak1.is_file());
        let name1 = bak1.file_name().unwrap().to_str().unwrap();
        assert!(name1.starts_with("hub-") && name1.ends_with(".sqlite"));

        let bak1_pool = store::open(&bak1).await.expect("open backup 1");
        let row: (String, String) =
            sqlx::query_as("SELECT group_id, text FROM messages WHERE message_id = 'm-1'")
                .fetch_one(&bak1_pool)
                .await
                .expect("read message from backup 1");
        assert_eq!(row.0, "555001");
        assert_eq!(row.1, "热备份一致性验证消息");
        let src: (String, String) =
            sqlx::query_as("SELECT external_id, status FROM sources WHERE external_id = '555001'")
                .fetch_one(&bak1_pool)
                .await
                .expect("read source from backup 1");
        assert_eq!(src.0, "555001");
        assert_eq!(src.1, "enabled");
        bak1_pool.close().await;

        // 连续调用两次绝不互相覆盖
        let bak2 = run_backup(&db_path, &out_dir).await.expect("backup 2");
        assert!(bak2.is_file());
        assert!(bak1.is_file());
        assert_ne!(bak1, bak2);

        let bak2_pool = store::open(&bak2).await.expect("open backup 2");
        let count: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM messages")
            .fetch_one(&bak2_pool)
            .await
            .expect("count backup 2");
        assert_eq!(count.0, 1);
        bak2_pool.close().await;

        let _ = std::fs::remove_dir_all(&dir);
    }
}
