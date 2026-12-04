use flash_hub_core::rules;
use flash_hub_core::sources::{self, SourceStatus};
use flash_hub_core::{store, Config};
use std::path::PathBuf;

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
        "help" | _ => {
            println!(
                "flash-hub-cli <status|search|sources|enable|ignore|rules|help> [--config <path>]"
            );
            println!("  rules [list|add <kind> <pattern> [action]|rm <id>|on <id>|off <id>]");
            println!("  kind: keyword | regex | mention | min_length");
        }
    }
    Ok(())
}
