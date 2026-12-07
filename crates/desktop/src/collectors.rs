//! 本机采集中心管理器：内嵌 QQ Relay 运行态生命周期与微信 `wx-bridge` 健康探测。

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use flash_hub_relay::{RelayConfig, RelayHandle, now_ms, start_relay};
use serde::{Deserialize, Serialize};
use tauri::State;
use tokio::sync::Mutex;

use crate::config::{
    DesktopConfig, DesktopPublicConfig, RelayUserConfig, WechatUserConfig, load_current_config,
    save_current_config,
};
use crate::offline::app_local_data_dir;

const WX_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// QQ Relay 运行状态（与前端契约字段一致）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QqRelayStatus {
    pub running: bool,
    pub configured: bool,
    pub listen: String,
    pub account: String,
    pub ws_url: String,
    pub pending: i64,
    pub dead: i64,
    pub forwarded: u64,
    pub failed: u64,
    pub last_heartbeat_at: Option<i64>,
    pub last_error: Option<String>,
}

/// 微信采集状态（`wx-bridge` 或 `native-planned` 预留槽）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WechatCollectorStatus {
    pub enabled: bool,
    pub bridge_url: String,
    pub reachable: bool,
    pub mode: String,
    pub last_checked_at: Option<i64>,
    pub last_error: Option<String>,
}

/// 本机采集中心聚合状态。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopCollectorsStatus {
    pub qq_relay: QqRelayStatus,
    pub wechat: WechatCollectorStatus,
}

#[derive(Debug, Default, Clone)]
struct WechatProbeState {
    reachable: bool,
    last_checked_at: Option<i64>,
    last_error: Option<String>,
}

/// 桌面端托管的采集运行态管理器。
#[derive(Default)]
pub struct CollectorManager {
    relay: Mutex<Option<RelayHandle>>,
    relay_last_error: Mutex<Option<String>>,
    relay_last_logs: Mutex<Vec<String>>,
    wechat: Mutex<WechatProbeState>,
}

fn relay_db_path() -> Result<PathBuf, String> {
    app_local_data_dir()
        .map(|dir| dir.join("relay.sqlite"))
        .ok_or_else(|| "无法定位本地应用数据目录".to_string())
}

fn normalize_bridge_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("微信 bridge 地址不能为空".to_string());
    }
    let parsed = tauri::Url::parse(trimmed).map_err(|e| format!("微信 bridge 地址无效: {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("微信 bridge 地址仅支持 http 或 https 协议".to_string());
    }
    if !parsed.has_host() || parsed.host_str().is_none_or(str::is_empty) {
        return Err("微信 bridge 地址缺少有效主机名".to_string());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("微信 bridge 地址不允许内嵌用户名或密码".to_string());
    }
    Ok(parsed.as_str().trim_end_matches('/').to_string())
}

fn validate_collector_configs(
    relay: &mut RelayUserConfig,
    wechat: &mut WechatUserConfig,
) -> Result<(), String> {
    relay.listen = relay.listen.trim().to_string();
    let addr: SocketAddr = relay
        .listen
        .parse()
        .map_err(|e| format!("Relay 监听地址格式无效（示例 127.0.0.1:6198）: {e}"))?;
    if !addr.ip().is_loopback() {
        return Err("Relay 监听地址仅允许本机回环地址（如 127.0.0.1:6198）".to_string());
    }

    relay.account = relay.account.trim().to_string();
    if !matches!(relay.account.as_str(), "small" | "big") {
        return Err("Relay 账号仅允许 small 或 big".to_string());
    }

    relay.collector_token = relay.collector_token.trim().to_string();
    relay.upstream = relay.upstream.trim().to_string();
    if !relay.upstream.is_empty() {
        let up =
            tauri::Url::parse(&relay.upstream).map_err(|e| format!("上游 WS 地址格式无效: {e}"))?;
        if !matches!(up.scheme(), "ws" | "wss") || !up.has_host() {
            return Err("上游 WS 地址仅支持 ws 或 wss 协议".to_string());
        }
    }

    wechat.bridge_url = normalize_bridge_url(&wechat.bridge_url)?;
    Ok(())
}

impl CollectorManager {
    /// 读取当前 QQ Relay 与微信采集聚合状态。
    pub async fn status(&self) -> DesktopCollectorsStatus {
        let cfg = load_current_config();
        let configured = cfg.is_server_configured() && !cfg.relay.collector_token.trim().is_empty();

        let qq_relay = {
            let guard = self.relay.lock().await;
            if let Some(handle) = guard.as_ref() {
                let h = handle.health().await;
                let listen = handle.local_addr().to_string();
                let ws_url = format!("ws://{listen}/onebot/{}", h.account);
                let last_error = handle.last_error();
                QqRelayStatus {
                    running: true,
                    configured,
                    listen,
                    account: h.account,
                    ws_url,
                    pending: h.pending,
                    dead: h.dead,
                    forwarded: h.forwarded,
                    failed: h.failed,
                    last_heartbeat_at: handle.last_heartbeat_at(),
                    last_error,
                }
            } else {
                let last_error = self.relay_last_error.lock().await.clone();
                let ws_url = format!("ws://{}/onebot/{}", cfg.relay.listen, cfg.relay.account);
                QqRelayStatus {
                    running: false,
                    configured,
                    listen: cfg.relay.listen.clone(),
                    account: cfg.relay.account.clone(),
                    ws_url,
                    pending: 0,
                    dead: 0,
                    forwarded: 0,
                    failed: 0,
                    last_heartbeat_at: None,
                    last_error,
                }
            }
        };

        let wx_state = self.wechat.lock().await.clone();
        let mode = if cfg.wechat.enabled {
            "wx-bridge".to_string()
        } else {
            "native-planned".to_string()
        };
        let wechat = WechatCollectorStatus {
            enabled: cfg.wechat.enabled,
            bridge_url: cfg.wechat.bridge_url,
            reachable: wx_state.reachable,
            mode,
            last_checked_at: wx_state.last_checked_at,
            last_error: wx_state.last_error,
        };

        DesktopCollectorsStatus { qq_relay, wechat }
    }

    /// 按当前配置启动内嵌 QQ Relay（若已在运行则先停再启）。
    pub async fn start_qq_relay(&self, cfg: &DesktopConfig) -> Result<(), String> {
        let Some(server) = cfg.effective_server() else {
            return Err("请先配置有效的 FlashHub 服务器地址".to_string());
        };
        let token = cfg.relay.collector_token.trim().to_string();
        if token.is_empty() {
            return Err("请先填写采集令牌（collector_token）".to_string());
        }

        let mut relay_user = cfg.relay.clone();
        let mut wechat_user = cfg.wechat.clone();
        validate_collector_configs(&mut relay_user, &mut wechat_user)?;

        let db = relay_db_path()?;
        let relay_cfg = RelayConfig {
            listen: relay_user.listen,
            db,
            server,
            token: Some(token),
            account: relay_user.account,
            batch: 20,
            poll_secs: 2,
            upstream: (!relay_user.upstream.is_empty()).then_some(relay_user.upstream),
            heartbeat_name: Some("win-qq-relay".to_string()),
        };

        let mut guard = self.relay.lock().await;
        if let Some(old) = guard.take() {
            *self.relay_last_logs.lock().await = old.recent_logs();
            old.stop().await;
        }

        match start_relay(relay_cfg).await {
            Ok(handle) => {
                *self.relay_last_error.lock().await = None;
                *guard = Some(handle);
                Ok(())
            }
            Err(e) => {
                let msg = format!("启动内嵌 QQ Relay 失败: {e}");
                *self.relay_last_error.lock().await = Some(msg.clone());
                Err(msg)
            }
        }
    }

    /// 优雅停止内嵌 QQ Relay，释放监听端口与 SQLite WAL。
    pub async fn stop_qq_relay(&self) {
        let old = self.relay.lock().await.take();
        if let Some(handle) = old {
            *self.relay_last_logs.lock().await = handle.recent_logs();
            handle.stop().await;
        }
    }

    /// 是否处于运行中。
    pub async fn is_qq_running(&self) -> bool {
        self.relay.lock().await.is_some()
    }

    /// 返回最近 80 条已脱敏的 Relay 日志。
    pub async fn recent_logs(&self) -> Vec<String> {
        let guard = self.relay.lock().await;
        if let Some(handle) = guard.as_ref() {
            handle.recent_logs()
        } else {
            self.relay_last_logs.lock().await.clone()
        }
    }

    /// 探测配置的微信 `wx-bridge` 健康状态（3s 超时）。
    pub async fn probe_wx_bridge(&self) -> Result<DesktopCollectorsStatus, String> {
        let cfg = load_current_config();
        let bridge_url = normalize_bridge_url(&cfg.wechat.bridge_url)?;

        let client = reqwest::Client::builder()
            .timeout(WX_PROBE_TIMEOUT)
            .build()
            .map_err(|e| format!("初始化 HTTP 客户端失败: {e}"))?;

        let health_url = format!("{bridge_url}/health");
        let probe_res = match client.get(&health_url).send().await {
            Ok(resp) if resp.status() == reqwest::StatusCode::NOT_FOUND => {
                client.get(&bridge_url).send().await
            }
            other => other,
        };

        let (reachable, last_error) = match probe_res {
            Ok(resp) if resp.status().is_success() => (true, None),
            Ok(resp) => (
                false,
                Some(format!("微信 bridge 返回 HTTP {}", resp.status().as_u16())),
            ),
            Err(e) if e.is_timeout() => (false, Some("连接微信 bridge 超时".to_string())),
            Err(e) => (false, Some(format!("无法连接微信 bridge: {e}"))),
        };

        {
            let mut st = self.wechat.lock().await;
            st.reachable = reachable;
            st.last_checked_at = Some(now_ms());
            st.last_error = last_error;
        }

        Ok(self.status().await)
    }
}

/// 获取本机采集中心聚合状态。
#[tauri::command]
pub async fn get_collectors_status(
    manager: State<'_, CollectorManager>,
) -> Result<DesktopCollectorsStatus, String> {
    Ok(manager.status().await)
}

/// 保存采集配置；若前端未传新 `collector_token` 则保留既有令牌；若 Relay 运行中则自动重启生效。
#[tauri::command]
pub async fn save_collector_config(
    mut relay: RelayUserConfig,
    mut wechat: WechatUserConfig,
    manager: State<'_, CollectorManager>,
) -> Result<DesktopPublicConfig, String> {
    let mut cfg = load_current_config();
    if relay.collector_token.trim().is_empty() && !cfg.relay.collector_token.trim().is_empty() {
        relay.collector_token = cfg.relay.collector_token.clone();
    }

    validate_collector_configs(&mut relay, &mut wechat)?;
    cfg.relay = relay;
    cfg.wechat = wechat;
    save_current_config(&cfg)?;

    if manager.is_qq_running().await {
        if cfg.relay.enabled
            && cfg.is_server_configured()
            && !cfg.relay.collector_token.trim().is_empty()
        {
            manager.start_qq_relay(&cfg).await?;
        } else {
            manager.stop_qq_relay().await;
        }
    }

    Ok(cfg.to_public())
}

/// 启动内嵌 QQ Relay。
#[tauri::command]
pub async fn start_qq_relay(
    manager: State<'_, CollectorManager>,
) -> Result<DesktopCollectorsStatus, String> {
    let cfg = load_current_config();
    manager.start_qq_relay(&cfg).await?;
    Ok(manager.status().await)
}

/// 停止内嵌 QQ Relay。
#[tauri::command]
pub async fn stop_qq_relay(
    manager: State<'_, CollectorManager>,
) -> Result<DesktopCollectorsStatus, String> {
    manager.stop_qq_relay().await;
    Ok(manager.status().await)
}

/// 探测微信 `wx-bridge` 健康状态。
#[tauri::command]
pub async fn probe_wx_bridge(
    manager: State<'_, CollectorManager>,
) -> Result<DesktopCollectorsStatus, String> {
    manager.probe_wx_bridge().await
}

/// 返回最近 80 条已脱敏的采集运行日志。
#[tauri::command]
pub async fn get_collector_logs(
    manager: State<'_, CollectorManager>,
) -> Result<Vec<String>, String> {
    Ok(manager.recent_logs().await)
}
