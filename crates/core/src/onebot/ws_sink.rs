//! OneBot v11 反向 WebSocket 上的 action 通道。
//!
//! 反向 WS 是唯一一条「协议端主动连过来、双方都能发」的通道：事件从这条连接进来，
//! 发送也从这条连接出去（`{"action":..,"params":..,"echo":..}`，响应带同一个 echo）。
//! 协议端因此在公网不需要暴露任何端口，穿过 NAT 也不用额外配置。

use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, Mutex, RwLock};

/// 一条待发往协议端的 action 报文。
pub struct ActionReq {
    pub payload: Value,
}

/// 反向 WS 的发送端。连接挂上/断开由服务端 socket 任务维护，调用方随时可用。
#[derive(Clone, Default)]
pub struct WsSink {
    tx: Arc<RwLock<Option<mpsc::Sender<ActionReq>>>>,
    pending: Arc<Mutex<HashMap<String, oneshot::Sender<Value>>>>,
    seq: Arc<AtomicU64>,
    /// 连接代号：attach 时自增，detach 只清理自己那一代，重连时旧连接收尾不会误踢新连接。
    conn: Arc<AtomicU64>,
}

impl WsSink {
    pub fn new() -> Self {
        Self::default()
    }

    /// 连接建立后挂上发送端，返回这一代连接的代号（断开时原样传回 detach）。
    pub async fn attach(&self, tx: mpsc::Sender<ActionReq>) -> u64 {
        let mut guard = self.tx.write().await;
        let id = self.conn.fetch_add(1, Ordering::Relaxed) + 1;
        *guard = Some(tx);
        id
    }

    /// 连接断开：丢掉发送端与所有等待中的响应。
    /// 只有仍然是当前这一代连接时才清理——协议端重连时，旧连接的收尾不能踢掉新连接。
    pub async fn detach(&self, id: u64) {
        let mut guard = self.tx.write().await;
        if guard.is_none() || self.conn.load(Ordering::Relaxed) != id {
            return;
        }
        *guard = None;
        drop(guard);
        self.pending.lock().await.clear();
    }

    pub async fn is_connected(&self) -> bool {
        self.tx.read().await.is_some()
    }

    /// 把协议端回来的响应交给等待中的调用方；echo 不匹配返回 false。
    pub async fn resolve(&self, echo: &str, value: Value) -> bool {
        match self.pending.lock().await.remove(echo) {
            Some(tx) => tx.send(value).is_ok(),
            None => false,
        }
    }

    /// 发一条 action 并等响应（15s 超时）。协议端未连接时直接报错。
    pub async fn call(&self, action: &str, params: Value) -> anyhow::Result<Value> {
        let tx = self
            .tx
            .read()
            .await
            .clone()
            .ok_or_else(|| anyhow::anyhow!("OneBot 协议端未连接（反向 WebSocket 未建立）"))?;
        let echo = format!("h{}", self.seq.fetch_add(1, Ordering::Relaxed));
        let (reply_tx, reply_rx) = oneshot::channel();
        self.pending.lock().await.insert(echo.clone(), reply_tx);
        let payload = json!({ "action": action, "params": params, "echo": echo });
        if let Err(e) = tx.send(ActionReq { payload }).await {
            self.pending.lock().await.remove(&echo);
            anyhow::bail!("OneBot 发送队列已关闭: {e}");
        }
        match tokio::time::timeout(Duration::from_secs(15), reply_rx).await {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(_)) => anyhow::bail!("OneBot 连接已断开，等不到 {action} 的响应"),
            Err(_) => {
                self.pending.lock().await.remove(&echo);
                anyhow::bail!("OneBot action 超时: {action}")
            }
        }
    }

    pub async fn send_private_msg_id(
        &self,
        user_id: &str,
        text: &str,
    ) -> anyhow::Result<Option<i64>> {
        let v = self
            .call(
                "send_private_msg",
                json!({ "user_id": user_id, "message": text }),
            )
            .await?;
        Ok(v.get("data")
            .and_then(|d| d.get("message_id"))
            .and_then(Value::as_i64))
    }

    pub async fn send_group_msg_id(
        &self,
        group_id: &str,
        text: &str,
    ) -> anyhow::Result<Option<i64>> {
        let v = self
            .call(
                "send_group_msg",
                json!({ "group_id": group_id, "message": text }),
            )
            .await?;
        Ok(v.get("data")
            .and_then(|d| d.get("message_id"))
            .and_then(Value::as_i64))
    }
}

/// 发送通道。默认走反向 WS（协议端零端口暴露），也可显式退回 HTTP。
#[derive(Clone)]
pub enum Sender {
    Ws(WsSink),
    Http(crate::onebot::api::OneBotHttp),
}

impl Sender {
    pub async fn send_private_msg_id(
        &self,
        user_id: &str,
        text: &str,
    ) -> anyhow::Result<Option<i64>> {
        match self {
            Sender::Ws(s) => s.send_private_msg_id(user_id, text).await,
            Sender::Http(h) => h.send_private_msg_id(user_id, text).await,
        }
    }

    pub async fn send_group_msg_id(
        &self,
        group_id: &str,
        text: &str,
    ) -> anyhow::Result<Option<i64>> {
        match self {
            Sender::Ws(s) => s.send_group_msg_id(group_id, text).await,
            Sender::Http(h) => h.send_group_msg_id(group_id, text).await,
        }
    }

    /// 当前是否可直接发送：WS 看连接，HTTP 恒为真。
    pub async fn ready(&self) -> bool {
        match self {
            Sender::Ws(s) => s.is_connected().await,
            Sender::Http(_) => true,
        }
    }
}
