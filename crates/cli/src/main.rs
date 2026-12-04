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
            println!("messages = {}", n.0);
        }
        "search" => {
            let q = rest.first().cloned().unwrap_or_default();
            if q.is_empty() {
                anyhow::bail!("用法: im-hub-cli search <关键词>");
            }
            let pool = store::open(&db_path).await?;
            let rows: Vec<(i64, String, i64)> = sqlx::query_as(
                "SELECT m.id, m.text, m.ts FROM messages m
                 JOIN messages_fts f ON f.rowid = m.id
                 WHERE messages_fts MATCH ?1 ORDER BY m.ts DESC LIMIT 20",
            )
            .bind(&q)
            .fetch_all(&pool)
            .await?;
            for (id, text, ts) in rows {
                println!("{id}	{ts}	{}", text.chars().take(80).collect::<String>());
            }
        }
        "help" | _ => {
            println!("im-hub-cli <status|search|help> [--config <path>]");
        }
    }
    Ok(())
}
