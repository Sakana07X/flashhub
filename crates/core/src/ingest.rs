//! 归一化 + 幂等去重 + 入库。

use crate::model::{Message, Segment};
use crate::onebot::event::{flatten_message, Event, MessageEvent};
use sqlx::SqlitePool;

#[derive(Debug, Clone, PartialEq)]
pub enum IngestOutcome {
    Stored(i64),
    Duplicated,
    Ignored(&'static str),
}

pub struct Ingest {
    pool: SqlitePool,
}

impl Ingest {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// raw 为平台原始报文（原样落库，便于事后排查）。
    pub async fn handle(
        &self,
        role: &str,
        event: Event,
        raw: &str,
    ) -> anyhow::Result<IngestOutcome> {
        match event {
            Event::Message(ev) => self.handle_message(role, ev, raw).await,
            Event::MetaEvent(meta) => {
                tracing::debug!(self_id = meta.self_id, kind = %meta.meta_event_type, "meta_event");
                Ok(IngestOutcome::Ignored("meta_event"))
            }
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
        if !ev.is_group() {
            return Ok(IngestOutcome::Ignored("private"));
        }
        if role != "interactive" && role != "readonly" {
            return Ok(IngestOutcome::Ignored("unknown_role"));
        }

        let msg = match normalize(&ev) {
            Some(m) => m,
            None => return Ok(IngestOutcome::Ignored("empty")),
        };
        if msg.text.is_empty() && msg.segments.is_empty() {
            return Ok(IngestOutcome::Ignored("empty"));
        }

        let res = sqlx::query(
            "INSERT OR IGNORE INTO messages
               (platform, self_id, group_id, group_name, sender_id, sender_name,
                message_id, text, ts, raw)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        )
        .bind("qq")
        .bind(msg.self_id)
        .bind(msg.group_id)
        .bind(msg.group_name)
        .bind(msg.sender_id)
        .bind(msg.sender_name)
        .bind(msg.message_id)
        .bind(msg.text)
        .bind(msg.ts)
        .bind(raw)
        .execute(&self.pool)
        .await?;

        if res.rows_affected() == 0 {
            return Ok(IngestOutcome::Duplicated);
        }

        Ok(IngestOutcome::Stored(res.last_insert_rowid()))
    }
}

pub fn normalize(ev: &MessageEvent) -> Option<Message> {
    let group_id = ev.group_id?;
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
        group_id: group_id.to_string(),
        group_name: None,
        sender_id: ev.user_id.to_string(),
        sender_name: ev.sender.display_name(),
        message_id: ev.id_string(),
        text,
        ts: ev.time.saturating_mul(1000),
        segments,
    })
}
