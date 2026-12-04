use im_hub_core::sources::{self, SourceStatus};
use im_hub_core::{store, Config};
use std::path::PathBuf;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new("warn"))
        .init();

    let mut args = std::env::args().skip(1);
    let cmd = args.next().unwrap_or_else(|| "help".into());
    let mut cfg_path = PathBuf::from("/etc/im-hub/config.toml");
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
            println!("messages = {}  pending_sources = {}", n.0, s.0);
        }
        "search" => {
            let q = rest.first().cloned().unwrap_or_default();
            if q.is_empty() {
                anyhow::bail!("用法: im-hub-cli search <关键词>");
            }
            let pool = store::open(&db_path).await?;
            // trigram 分词要求查询词至少 3 个字符，短词退回 LIKE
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
                .ok_or_else(|| anyhow::anyhow!("用法: im-hub-cli enable|ignore <id>"))?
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
        "help" | _ => {
            println!("im-hub-cli <status|search|sources|enable|ignore|help> [--config <path>]");
        }
    }
    Ok(())
}
