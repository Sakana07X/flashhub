//! 归一化 + 来源判定 + 幂等去重 + 入库。

use crate::model::{Message, Segment};
use crate::onebot::event::{flatten_message, Event, MessageEvent};
use crate::sources::{self, Scope, SourceStatus, SourceTouch};
use sqlx::SqlitePool;

#[derive(Debug, Clone)]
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
        if role != "interactive" && role != "readonly" {
            return Ok(IngestOutcome::Ignored("unknown_role"));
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
