//! 归一化 + 来源判定 + 幂等去重 + 入库。

use crate::model::{Message, Segment};
use crate::onebot::event::{Event, MessageEvent, flatten_message};
use crate::sources::{self, Scope, SourceStatus, SourceTouch};
use sqlx::SqlitePool;

#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)] // Stored 携带完整 Message（入库后回给调用方），装箱收益不抵改动面
pub enum IngestOutcome {
    Stored {
        id: i64,
        message: Message,
    },
    Duplicated,
    /// 来源处于 pending，仅登记不存正文
    PendingSource,
    Ignored(&'static str),
}

pub struct Ingest {
    pool: SqlitePool,
    owner_qq: String,
}

impl Ingest {
    pub fn new(pool: SqlitePool, owner_qq: impl Into<String>) -> Self {
        Self {
            pool,
            owner_qq: owner_qq.into(),
        }
    }

    pub async fn handle(
        &self,
        role: &str,
        event: Event,
        raw: &str,
    ) -> anyhow::Result<IngestOutcome> {
        match event {
            Event::Message(ev) => self.handle_message(role, ev, raw).await,
            Event::MetaEvent(_) => Ok(IngestOutcome::Ignored("meta_event")),
            Event::Notice(_) => Ok(IngestOutcome::Ignored("notice")),
            Event::Unknown => Ok(IngestOutcome::Ignored("unknown")),
        }
    }

    async fn handle_message(
        &self,
        role: &str,
        ev: MessageEvent,
        raw: &str,
    ) -> anyhow::Result<IngestOutcome> {
        let Some(mode) = crate::onebot::AccountMode::parse(role) else {
            return Ok(IngestOutcome::Ignored("unknown_role"));
        };
        if !mode.can_ingest() {
            return Ok(IngestOutcome::Ignored("send_only"));
        }

        if !ev.is_group() && ev.user_id.to_string() == self.owner_qq {
            return Ok(IngestOutcome::Ignored("owner_chat"));
        }

        let msg = match normalize(&ev) {
            Some(m) => m,
            None => return Ok(IngestOutcome::Ignored("empty")),
        };
        if msg.text.is_empty() && msg.segments.is_empty() {
            return Ok(IngestOutcome::Ignored("empty"));
        }

        let scope = if ev.is_group() {
            Scope::Group
        } else {
            Scope::Private
        };
        let external_id = if ev.is_group() {
            ev.group_id.map(|v| v.to_string()).unwrap_or_default()
        } else {
            ev.user_id.to_string()
        };

        let preview: String = msg.text.chars().take(120).collect();
        let status = sources::touch(
            &self.pool,
            &SourceTouch {
                platform: "qq",
                scope,
                external_id: &external_id,
                name: msg.sender_name.as_deref(),
                preview: Some(&preview),
                ts: msg.ts,
            },
        )
        .await?;

        match status {
            SourceStatus::Ignored => return Ok(IngestOutcome::Ignored("source_ignored")),
            SourceStatus::Pending => return Ok(IngestOutcome::PendingSource),
            SourceStatus::Enabled => {}
        }

        let res = sqlx::query(
            "INSERT OR IGNORE INTO messages
               (platform, self_id, group_id, group_name, sender_id, sender_name,
                message_id, text, ts, raw)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        )
        .bind("qq")
        .bind(&msg.self_id)
        .bind(&msg.group_id)
        .bind(&msg.group_name)
        .bind(&msg.sender_id)
        .bind(&msg.sender_name)
        .bind(&msg.message_id)
        .bind(&msg.text)
        .bind(msg.ts)
        .bind(raw)
        .execute(&self.pool)
        .await?;

        if res.rows_affected() == 0 {
            return Ok(IngestOutcome::Duplicated);
        }

        let id = res.last_insert_rowid();
        let mut message = msg;
        message.db_id = Some(id);
        Ok(IngestOutcome::Stored { id, message })
    }
}

pub fn normalize(ev: &MessageEvent) -> Option<Message> {
    if ev.is_group() && ev.group_id.is_none() {
        return None;
    }
    let group_id = ev
        .group_id
        .map(|v| v.to_string())
        .unwrap_or_else(|| format!("private:{}", ev.user_id));

    let (text, images) = flatten_message(&ev.message);
    let text = if text.is_empty() {
        ev.raw_message.trim().to_string()
    } else {
        text
    };

    let segments = images
        .into_iter()
        .map(|(file, url)| Segment::Image {
            hash: String::new(),
            url: url.or(if file.is_empty() { None } else { Some(file) }),
        })
        .collect();

    Some(Message {
        platform: "qq".into(),
        self_id: ev.self_id.to_string(),
        group_id,
        group_name: None,
        sender_id: ev.user_id.to_string(),
        sender_name: ev.sender.display_name(),
        message_id: ev.id_string(),
        text,
        ts: ev.time.saturating_mul(1000),
        segments,
        db_id: None,
    })
}

/// 采集器批量入站统计。
#[derive(Debug, Default, Clone)]
pub struct BatchStats {
    pub accepted: usize,
    pub duplicated: usize,
    pub pending_source: bool,
    pub ignored: bool,
    /// 本批真正新入库的消息（已回填 `db_id`），供调用方继续走过滤 → 聚合 → LLM 判定。
    ///
    /// 重复消息、`pending` 与 `ignored` 来源不进入这里，避免同一条消息被重复判定与推送。
    pub stored: Vec<Message>,
}

/// 通用采集器入口：先登记来源，enabled 才落库。
pub async fn ingest_batch(
    pool: &SqlitePool,
    platform: &str,
    scope: Scope,
    external_id: &str,
    name: Option<&str>,
    messages: &[Message],
) -> anyhow::Result<BatchStats> {
    let mut stats = BatchStats::default();
    if messages.is_empty() {
        return Ok(stats);
    }
    let preview: String = messages
        .last()
        .map(|m| m.text.chars().take(120).collect())
        .unwrap_or_default();
    let ts = messages.last().map(|m| m.ts).unwrap_or(0);
    let status = sources::touch(
        pool,
        &SourceTouch {
            platform,
            scope,
            external_id,
            name,
            preview: Some(&preview),
            ts,
        },
    )
    .await?;
    match status {
        SourceStatus::Ignored => {
            stats.ignored = true;
            return Ok(stats);
        }
        SourceStatus::Pending => {
            stats.pending_source = true;
            return Ok(stats);
        }
        SourceStatus::Enabled => {}
    }
    for m in messages {
        let raw = serde_json::to_string(m).unwrap_or_default();
        let res = sqlx::query(
            "INSERT OR IGNORE INTO messages
             (platform, self_id, group_id, group_name, sender_id, sender_name,
              message_id, text, ts, raw)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        )
        .bind(platform)
        .bind(&m.self_id)
        .bind(&m.group_id)
        .bind(&m.group_name)
        .bind(&m.sender_id)
        .bind(&m.sender_name)
        .bind(&m.message_id)
        .bind(&m.text)
        .bind(m.ts)
        .bind(raw)
        .execute(pool)
        .await?;
        if res.rows_affected() == 0 {
            stats.duplicated += 1;
        } else {
            stats.accepted += 1;
            let mut stored = m.clone();
            stored.platform = platform.to_string();
            if stored.group_name.is_none() {
                stored.group_name = name.map(str::to_string);
            }
            stored.db_id = Some(res.last_insert_rowid());
            stats.stored.push(stored);
        }
    }
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store;

    async fn test_pool() -> SqlitePool {
        let pool = SqlitePool::connect("sqlite::memory:")
            .await
            .expect("内存库应能连接");
        store::migrate(&pool).await.expect("迁移应成功");
        pool
    }

    #[tokio::test]
    async fn handle_respects_account_mode_ingest_rules() {
        let pool = test_pool().await;
        let ingest = Ingest::new(pool.clone(), "10001");
        let raw = r#"{"post_type":"message","message_type":"group","self_id":200,"user_id":999,"group_id":555,"message_id":"m1","time":1700000000,"message":[{"type":"text","data":{"text":"hello world"}}]}"#;
        let ev: Event = serde_json::from_str(raw).unwrap();

        assert!(matches!(
            ingest.handle("send_only", ev.clone(), raw).await.unwrap(),
            IngestOutcome::Ignored("send_only")
        ));
        assert!(matches!(
            ingest.handle("weird", ev.clone(), raw).await.unwrap(),
            IngestOutcome::Ignored("unknown_role")
        ));
        assert!(matches!(
            ingest
                .handle("receive_only", ev.clone(), raw)
                .await
                .unwrap(),
            IngestOutcome::PendingSource
        ));

        let ev2: Event = serde_json::from_str(&raw.replace("m1", "m2")).unwrap();
        assert!(matches!(
            ingest.handle("bidirectional", ev2, raw).await.unwrap(),
            IngestOutcome::PendingSource
        ));
    }

    fn sample(platform: &str, group: &str, message_id: &str, text: &str, ts: i64) -> Message {
        Message {
            platform: platform.into(),
            self_id: "bot-1".into(),
            group_id: group.into(),
            group_name: None,
            sender_id: "u1".into(),
            sender_name: Some("张三".into()),
            message_id: message_id.into(),
            text: text.into(),
            ts,
            segments: vec![],
            db_id: None,
        }
    }

    #[tokio::test]
    async fn ingest_batch_collects_only_newly_stored_messages() {
        let pool = test_pool().await;
        let external_id = "lab-room-1".to_string();
        sources::preload_enabled(&pool, "wechat", std::slice::from_ref(&external_id))
            .await
            .expect("来源预置应成功");

        let batch = vec![
            sample("wechat", &external_id, "wx-1", "明天十点实验室集合", 1_000),
            sample("wechat", &external_id, "wx-2", "记得带报名表", 2_000),
        ];
        let stats = ingest_batch(
            &pool,
            "wechat",
            Scope::Group,
            &external_id,
            Some("实验室群"),
            &batch,
        )
        .await
        .expect("批量入库应成功");

        assert_eq!(stats.accepted, 2);
        assert_eq!(stats.duplicated, 0);
        assert!(!stats.pending_source && !stats.ignored);
        assert_eq!(stats.stored.len(), 2);
        for (stored, origin) in stats.stored.iter().zip(batch.iter()) {
            assert_eq!(stored.message_id, origin.message_id);
            assert_eq!(stored.platform, "wechat");
            assert_eq!(stored.group_name.as_deref(), Some("实验室群"));
            let db_id = stored.db_id.expect("新入库消息必须回填 db_id");
            let row: (String,) = sqlx::query_as("SELECT message_id FROM messages WHERE id = ?1")
                .bind(db_id)
                .fetch_one(&pool)
                .await
                .expect("新入库消息应能在库中查到");
            assert_eq!(row.0, origin.message_id);
        }

        // 重投同一批：全部判重，stored 必须为空，绝不重复触发过滤与聚合
        let again = ingest_batch(
            &pool,
            "wechat",
            Scope::Group,
            &external_id,
            Some("实验室群"),
            &batch,
        )
        .await
        .expect("重投应成功");
        assert_eq!(again.accepted, 0);
        assert_eq!(again.duplicated, 2);
        assert!(again.stored.is_empty());
    }

    #[tokio::test]
    async fn ingest_batch_pending_source_never_collects_messages() {
        let pool = test_pool().await;
        let batch = vec![sample(
            "wechat",
            "fresh-room",
            "wx-9",
            "待确认来源的消息",
            1_000,
        )];
        let stats = ingest_batch(
            &pool,
            "wechat",
            Scope::Group,
            "fresh-room",
            Some("新群"),
            &batch,
        )
        .await
        .expect("批量入库应成功");

        assert!(stats.pending_source);
        assert_eq!(stats.accepted, 0);
        assert_eq!(stats.duplicated, 0);
        assert!(stats.stored.is_empty());
    }
}
