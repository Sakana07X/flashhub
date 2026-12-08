//! OneBot v11 反向 WebSocket 上的 action 通道。
//!
//! 反向 WS 是唯一一条「协议端主动连过来、双方都能发」的通道：事件从这条连接进来，
//! 发送也从这条连接出去（`{"action":..,"params":..,"echo":..}`，响应带同一个 echo）。
//! 协议端因此在公网不需要暴露任何端口，穿过 NAT 也不用额外配置。

use crate::onebot::AccountMode;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{Mutex, RwLock, mpsc, oneshot};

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

/// 在线 OneBot 实例状态快照（供 `/api/status` 与 `/status` 指令展示）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OneBotInstanceSnapshot {
    pub id: String,
    pub mode: AccountMode,
    pub connected: bool,
    pub self_id: Option<String>,
    pub can_send: bool,
    pub use_for_push: bool,
    pub bot_enabled: bool,
    pub connected_at: i64,
}

#[derive(Clone)]
struct RegisteredInstance {
    id: String,
    mode: AccountMode,
    use_for_push: bool,
    bot_enabled: bool,
    self_id: Option<String>,
    connected_at: i64,
    sink: WsSink,
    conn_id: u64,
    sink_conn_id: u64,
}

/// 通用多实例 OneBot v11 注册表：统一管理所有在线反向 WS 连接，并在推送选路时硬拒绝 `ReceiveOnly`。
#[derive(Clone, Default)]
pub struct OneBotRegistry {
    inner: Arc<RwLock<HashMap<String, RegisteredInstance>>>,
    seq: Arc<AtomicU64>,
}

impl OneBotRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// 注册一个在线 OneBot 实例，返回该实例专用 `WsSink` 与连接代号 `conn_id`。
    /// `ReceiveOnly` 实例绝不挂载发送端，且强制 `use_for_push = false`、`bot_enabled = false`。
    pub async fn register(
        &self,
        id: impl Into<String>,
        mode: AccountMode,
        use_for_push: bool,
        bot_enabled: bool,
        action_tx: Option<mpsc::Sender<ActionReq>>,
    ) -> (WsSink, u64) {
        let id = id.into();
        let can_send = mode.can_send();
        let sink = WsSink::new();
        let sink_conn_id = if can_send {
            if let Some(tx) = action_tx {
                sink.attach(tx).await
            } else {
                0
            }
        } else {
            0
        };
        let conn_id = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        let inst = RegisteredInstance {
            id: id.clone(),
            mode,
            use_for_push: can_send && use_for_push,
            bot_enabled: can_send && bot_enabled,
            self_id: None,
            connected_at: now_utc_ms(),
            sink: sink.clone(),
            conn_id,
            sink_conn_id,
        };
        let prev = {
            let mut guard = self.inner.write().await;
            guard.insert(id, inst)
        };
        if let Some(old) = prev
            && old.sink_conn_id > 0
        {
            old.sink.detach(old.sink_conn_id).await;
        }
        (sink, conn_id)
    }

    /// 注销实例：仅当当前连接代号与传入 `conn_id` 一致时移除，防止重连后旧连接误删新连接。
    pub async fn unregister(&self, id: &str, conn_id: u64) {
        let removed = {
            let mut guard = self.inner.write().await;
            if guard.get(id).map(|inst| inst.conn_id) == Some(conn_id) {
                guard.remove(id)
            } else {
                None
            }
        };
        if let Some(inst) = removed
            && inst.sink_conn_id > 0
        {
            inst.sink.detach(inst.sink_conn_id).await;
        }
    }

    /// 更新指定实例上报的登录 QQ 号（`self_id`）。
    pub async fn update_self_id(&self, id: &str, self_id: impl Into<String>) {
        let sid = self_id.into();
        let trimmed = sid.trim();
        if trimmed.is_empty() || trimmed == "0" {
            return;
        }
        let mut guard = self.inner.write().await;
        if let Some(inst) = guard.get_mut(id) {
            inst.self_id = Some(trimmed.to_string());
        }
    }

    pub async fn is_connected(&self, id: &str) -> bool {
        self.inner.read().await.contains_key(id)
    }

    /// 返回按上线时间与实例 ID 排序的所有在线实例快照。
    pub async fn snapshots(&self) -> Vec<OneBotInstanceSnapshot> {
        let items: Vec<RegisteredInstance> = {
            let guard = self.inner.read().await;
            guard.values().cloned().collect()
        };
        let mut out = Vec::with_capacity(items.len());
        for inst in items {
            let sink_connected = inst.sink.is_connected().await;
            out.push(OneBotInstanceSnapshot {
                id: inst.id,
                mode: inst.mode,
                connected: true,
                self_id: inst.self_id,
                can_send: inst.mode.can_send() && sink_connected,
                use_for_push: inst.mode.can_send() && inst.use_for_push,
                bot_enabled: inst.mode.can_send() && inst.bot_enabled,
                connected_at: inst.connected_at,
            });
        }
        out.sort_by(|a, b| {
            a.connected_at
                .cmp(&b.connected_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        out
    }

    /// 按确定性优先级（最早在线实例优先）选择在线且允许推送的可发送实例。
    async fn pick_push_sink(&self) -> Option<WsSink> {
        let mut candidates: Vec<(i64, u64, String, WsSink)> = {
            let guard = self.inner.read().await;
            guard
                .values()
                .filter(|inst| inst.mode.can_send() && inst.use_for_push)
                .map(|inst| {
                    (
                        inst.connected_at,
                        inst.conn_id,
                        inst.id.clone(),
                        inst.sink.clone(),
                    )
                })
                .collect()
        };
        candidates.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(&b.2))
        });
        for (_, _, _, sink) in candidates {
            if sink.is_connected().await {
                return Some(sink);
            }
        }
        None
    }

    /// 安全推送私聊消息：绝不选中 `ReceiveOnly` 实例。
    pub async fn send_push_private_msg_id(
        &self,
        user_id: &str,
        text: &str,
    ) -> anyhow::Result<Option<i64>> {
        let sink = self
            .pick_push_sink()
            .await
            .ok_or_else(|| anyhow::anyhow!("暂无在线且启用推送的 OneBot 可发送实例"))?;
        sink.send_private_msg_id(user_id, text).await
    }

    /// 安全推送群聊消息：绝不选中 `ReceiveOnly` 实例。
    pub async fn send_push_group_msg_id(
        &self,
        group_id: &str,
        text: &str,
    ) -> anyhow::Result<Option<i64>> {
        let sink = self
            .pick_push_sink()
            .await
            .ok_or_else(|| anyhow::anyhow!("暂无在线且启用推送的 OneBot 可发送实例"))?;
        sink.send_group_msg_id(group_id, text).await
    }
}

fn now_utc_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 发送通道。默认走反向 WS（协议端零端口暴露），也可显式退回 HTTP 或经注册表路由。
#[derive(Clone)]
pub enum Sender {
    Ws(WsSink),
    Http(crate::onebot::api::OneBotHttp),
    Registry {
        registry: OneBotRegistry,
        fallback_http: Option<crate::onebot::api::OneBotHttp>,
    },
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
            Sender::Registry {
                registry,
                fallback_http,
            } => {
                if let Some(sink) = registry.pick_push_sink().await {
                    match sink.send_private_msg_id(user_id, text).await {
                        Ok(mid) => Ok(mid),
                        Err(err) => {
                            if let Some(h) = fallback_http {
                                tracing::warn!(
                                    error = %err,
                                    "OneBot 反向 WS 私聊发送失败，回退 HTTP 发送"
                                );
                                h.send_private_msg_id(user_id, text).await
                            } else {
                                Err(err)
                            }
                        }
                    }
                } else if let Some(h) = fallback_http {
                    h.send_private_msg_id(user_id, text).await
                } else {
                    anyhow::bail!("暂无在线且启用推送的 OneBot 可发送实例")
                }
            }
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
            Sender::Registry {
                registry,
                fallback_http,
            } => {
                if let Some(sink) = registry.pick_push_sink().await {
                    match sink.send_group_msg_id(group_id, text).await {
                        Ok(mid) => Ok(mid),
                        Err(err) => {
                            if let Some(h) = fallback_http {
                                tracing::warn!(
                                    error = %err,
                                    "OneBot 反向 WS 群聊发送失败，回退 HTTP 发送"
                                );
                                h.send_group_msg_id(group_id, text).await
                            } else {
                                Err(err)
                            }
                        }
                    }
                } else if let Some(h) = fallback_http {
                    h.send_group_msg_id(group_id, text).await
                } else {
                    anyhow::bail!("暂无在线且启用推送的 OneBot 可发送实例")
                }
            }
        }
    }

    /// 当前是否可直接发送：WS 看连接，HTTP 恒为真，Registry 看是否有可用推送实例或 HTTP 回退。
    pub async fn ready(&self) -> bool {
        match self {
            Sender::Ws(s) => s.is_connected().await,
            Sender::Http(_) => true,
            Sender::Registry {
                registry,
                fallback_http,
            } => registry.pick_push_sink().await.is_some() || fallback_http.is_some(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spawn_responder(
        sink: WsSink,
        mut rx: mpsc::Receiver<ActionReq>,
        msg_id: i64,
    ) -> tokio::task::JoinHandle<Vec<Value>> {
        tokio::spawn(async move {
            let mut captured = Vec::new();
            while let Some(req) = rx.recv().await {
                let echo = req
                    .payload
                    .get("echo")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                captured.push(req.payload);
                sink.resolve(
                    &echo,
                    json!({"status":"ok","retcode":0,"data":{"message_id":msg_id}}),
                )
                .await;
            }
            captured
        })
    }

    #[tokio::test]
    async fn registry_refuses_receive_only_even_if_flags_and_tx_provided() {
        let reg = OneBotRegistry::new();
        let (tx, mut rx) = mpsc::channel(8);
        let (sink, conn_id) = reg
            .register("big", AccountMode::ReceiveOnly, true, true, Some(tx))
            .await;

        assert!(reg.is_connected("big").await);
        assert!(!sink.is_connected().await);
        let snaps = reg.snapshots().await;
        assert_eq!(snaps.len(), 1);
        assert_eq!(snaps[0].mode, AccountMode::ReceiveOnly);
        assert!(snaps[0].connected);
        assert!(!snaps[0].can_send);
        assert!(!snaps[0].use_for_push);
        assert!(!snaps[0].bot_enabled);

        let err = reg
            .send_push_private_msg_id("10001", "hello")
            .await
            .unwrap_err();
        assert!(err.to_string().contains("暂无在线且启用推送"));
        assert!(rx.try_recv().is_err());

        reg.unregister("big", conn_id).await;
        assert!(!reg.is_connected("big").await);
    }

    #[tokio::test]
    async fn registry_routes_deterministically_and_guards_unregister_by_conn_id() {
        let reg = OneBotRegistry::new();
        let (tx_ro, _rx_ro) = mpsc::channel(8);
        reg.register("big", AccountMode::ReceiveOnly, true, true, Some(tx_ro))
            .await;

        let (tx_nopush, _rx_nopush) = mpsc::channel(8);
        reg.register(
            "bot-nopush",
            AccountMode::Bidirectional,
            false,
            true,
            Some(tx_nopush),
        )
        .await;

        let (tx_1, rx_1) = mpsc::channel(8);
        let (sink_1, conn_1) = reg
            .register("bot-1", AccountMode::SendOnly, true, false, Some(tx_1))
            .await;
        let h1 = spawn_responder(sink_1, rx_1, 101);

        let (tx_2, rx_2) = mpsc::channel(8);
        let (sink_2, _conn_2) = reg
            .register("bot-2", AccountMode::Bidirectional, true, true, Some(tx_2))
            .await;
        let h2 = spawn_responder(sink_2, rx_2, 202);

        // 最早在线且启用推送的 SendOnly 实例 bot-1 被确定性选中
        let mid = reg
            .send_push_private_msg_id("10001", "ping1")
            .await
            .unwrap();
        assert_eq!(mid, Some(101));

        // 模拟 bot-1 重连：新连接替换旧连接后，旧 conn_1 注销不得误踢新连接
        let (tx_1_new, rx_1_new) = mpsc::channel(8);
        let (sink_1_new, conn_1_new) = reg
            .register("bot-1", AccountMode::SendOnly, true, false, Some(tx_1_new))
            .await;
        let h1_new = spawn_responder(sink_1_new, rx_1_new, 303);

        reg.unregister("bot-1", conn_1).await;
        assert!(reg.is_connected("bot-1").await);

        reg.update_self_id("bot-1", "987654321").await;
        let snaps = reg.snapshots().await;
        let b1 = snaps.iter().find(|s| s.id == "bot-1").unwrap();
        assert_eq!(b1.self_id.as_deref(), Some("987654321"));

        // Sender::Registry 优先走 registry；注销全部可推送实例后才报无可用实例
        let sender = Sender::Registry {
            registry: reg.clone(),
            fallback_http: None,
        };
        assert!(sender.ready().await);
        let mid2 = sender.send_group_msg_id("555001", "hello").await.unwrap();
        assert_eq!(mid2, Some(202)); // bot-2 现在比新重连的 bot-1 更早在线

        reg.unregister("bot-1", conn_1_new).await;
        assert!(!reg.is_connected("bot-1").await);

        h1.abort();
        h2.abort();
        h1_new.abort();
    }

    #[tokio::test]
    async fn registry_sender_falls_back_to_http_when_ws_send_fails() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let http_srv = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf).await;
                let payload = r#"{"status":"ok","retcode":0,"data":{"message_id":456}}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    payload.len(),
                    payload
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });

        let reg = OneBotRegistry::new();
        let (tx, rx) = mpsc::channel(8);
        // 丢掉 rx 使 WS 发送必然失败，触发 fallback_http
        drop(rx);
        let (_sink, conn_id) = reg
            .register(
                "bot-broken",
                AccountMode::Bidirectional,
                true,
                true,
                Some(tx),
            )
            .await;

        let http = crate::onebot::api::OneBotHttp::new(format!("http://{addr}"), None).unwrap();
        let sender = Sender::Registry {
            registry: reg.clone(),
            fallback_http: Some(http),
        };
        let mid = sender
            .send_private_msg_id("10001", "fallback hello")
            .await
            .unwrap();
        assert_eq!(mid, Some(456));

        reg.unregister("bot-broken", conn_id).await;
        http_srv.abort();
    }
}
