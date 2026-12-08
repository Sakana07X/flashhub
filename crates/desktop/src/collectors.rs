//! 本机采集中心管理器：多实例通用 OneBot v11 中继生命周期托管与微信 `wx-bridge` 健康探测。

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use flash_hub_collector_wx::{
    DiscoveryResult, WxCollectorConfig, WxCollectorHandle,
    crypto::DerivedDbKeyCache,
    discover_environment,
    key::{
        KeySource,
        manual::parse_manual_key_input,
        mem_scan::scan_weixin_process,
        verify::{collect_db_salts, verify_candidates_against_dbs},
    },
    media::{capture_media_key, find_sample_v2_dats},
    sanitize_wx_log, start_wx_collector,
};
use flash_hub_relay::{RelayConfig, RelayHandle, RelayMode, RelayTransport, now_ms, start_relay};
use serde::{Deserialize, Serialize};
use tauri::State;
use tokio::sync::Mutex;

use crate::config::{
    DesktopConfig, DesktopPublicConfig, OneBotInstanceConfig, OneBotInstanceInput, RelayUserConfig,
    WechatConfigInput, WechatUserConfig, load_current_config, sync_legacy_relay_from_instances,
    update_current_config, validate_onebot_instance, validate_wechat_input,
};
use crate::offline::app_local_data_dir;

const WX_PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const WX_DISCOVERY_CACHE_TTL: Duration = Duration::from_secs(15);
const WX_MEDIA_CAPTURE_COOLDOWN: Duration = Duration::from_secs(3);

/// 旧版单实例 QQ Relay 状态（保留兼容旧视图，值取自首条 OneBot 实例或默认占位）。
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

/// 单条通用 OneBot v11 实例运行状态（与锁定前端/IPC 契约一致）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OneBotInstanceStatus {
    pub id: String,
    pub name: String,
    pub running: bool,
    pub configured: bool,
    pub auth_mode: String, // "custom_token" | "session" | "none"
    pub mode: String,
    pub transport: String,
    pub listen: String,
    pub forward_url: String,
    pub ws_url: String,
    pub use_for_push: bool,
    pub bot_enabled: bool,
    pub client_connected: bool,
    pub upstream_connected: bool,
    pub self_id: Option<String>,
    pub pending: i64,
    pub dead: i64,
    pub forwarded: u64,
    pub failed: u64,
    pub blocked_sends: u64,
    pub last_heartbeat_at: Option<i64>,
    pub last_error: Option<String>,
}

/// 微信原生采集能力位（对齐锁定 IPC 契约）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WechatCapabilitiesStatus {
    pub key_found: bool,
    pub schema_ok: bool,
    pub realtime: bool,
    pub history: bool,
    pub media: bool,
}

/// 微信采集状态（原生只读采集 `native` 或兼容 `wx-bridge`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WechatCollectorStatus {
    pub enabled: bool,
    pub auto_start: bool,
    pub running: bool,
    pub configured: bool,
    pub auth_mode: String, // "custom_token" | "session" | "none"
    pub mode: String,      // "native" | "wx-bridge"
    pub bridge_url: String,
    pub reachable: bool,
    pub wechat_running: bool,
    pub wechat_version: Option<String>,
    pub data_dir: Option<String>,
    pub account: Option<String>,
    pub key_source: String, // "none" | "memory" | "pe_static" | "manual"
    pub capabilities: WechatCapabilitiesStatus,
    pub decrypted_dbs: u32,
    pub pending: i64,
    pub dead: i64,
    pub forwarded: u64,
    pub failed: u64,
    pub last_heartbeat_at: Option<i64>,
    pub last_checked_at: Option<i64>,
    pub last_error: Option<String>,
}

/// 微信密钥重扫单参数结构体（避免 Tauri v2 驼峰参数陷阱）。
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RescanWechatInput {
    #[serde(default)]
    pub manual_key: Option<String>,
}

/// 本机采集中心聚合状态。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopCollectorsStatus {
    pub has_session_token: bool,
    pub qq_relay: QqRelayStatus,
    pub onebot_instances: Vec<OneBotInstanceStatus>,
    pub wechat: WechatCollectorStatus,
}

#[derive(Debug, Default, Clone)]
struct WechatProbeState {
    reachable: bool,
    last_checked_at: Option<i64>,
    last_error: Option<String>,
}

#[derive(Debug, Default, Clone)]
struct WxProbeSnapshot {
    key_found: bool,
    key_source: KeySource,
    decrypted_dbs: u32,
    last_checked_at: Option<i64>,
    last_error: Option<String>,
}

#[derive(Debug, Clone)]
struct WxDiscoveryCacheEntry {
    key: (String, String),
    checked_at: tokio::time::Instant,
    result: DiscoveryResult,
}

/// 桌面端托管的采集运行态管理器。
#[derive(Default)]
pub struct CollectorManager {
    instances: Mutex<HashMap<String, Arc<RelayHandle>>>,
    instance_errors: Mutex<HashMap<String, String>>,
    instance_logs: Mutex<HashMap<String, Vec<String>>>,
    wechat: Mutex<WechatProbeState>,
    wx_probe: Mutex<WxProbeSnapshot>,
    wx_disc_cache: Mutex<Option<WxDiscoveryCacheEntry>>,
    wx_lifecycle_lock: Mutex<()>,
    wx: Mutex<Option<Arc<WxCollectorHandle>>>,
    /// 仅驻留内存的用户会话令牌，绝不写入 `desktop.json` 或日志。
    session_token: Mutex<Option<String>>,
    /// 仅驻留内存的 16 字节图片解密密钥，绝不写入 `desktop.json` 或日志。
    wx_media_key: Mutex<Option<[u8; 16]>>,
    wx_media_capture_in_flight: AtomicBool,
    wx_media_last_capture_at: Mutex<Option<tokio::time::Instant>>,
    /// 仅驻留内存，绝不写入 `desktop.json` 或日志。
    wx_manual_key: Mutex<Option<String>>,
    wx_error: Mutex<Option<String>>,
    wx_logs: Mutex<Vec<String>>,
}

struct MediaCaptureInFlightGuard<'a>(&'a AtomicBool);

impl Drop for MediaCaptureInFlightGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

enum ResolvedCollectorAuth {
    CustomToken(String),
    SessionBearer(String),
    None,
}

impl ResolvedCollectorAuth {
    fn mode_str(&self) -> &'static str {
        match self {
            Self::CustomToken(_) => "custom_token",
            Self::SessionBearer(_) => "session",
            Self::None => "none",
        }
    }

    fn is_configured(&self) -> bool {
        !matches!(self, Self::None)
    }
}

fn resolve_collector_auth(
    custom_token: &str,
    session_token: Option<&str>,
) -> ResolvedCollectorAuth {
    let own = custom_token.trim();
    if !own.is_empty() {
        return ResolvedCollectorAuth::CustomToken(own.to_string());
    }
    if let Some(sess) = session_token.map(str::trim).filter(|s| !s.is_empty()) {
        return ResolvedCollectorAuth::SessionBearer(sess.to_string());
    }
    ResolvedCollectorAuth::None
}

fn relay_db_path_for(id: &str, total_instances: usize) -> Result<PathBuf, String> {
    let dir = app_local_data_dir().ok_or_else(|| "无法定位本地应用数据目录".to_string())?;
    let per_instance = dir.join(format!("relay-{id}.sqlite"));
    if total_instances <= 1 {
        let legacy = dir.join("relay.sqlite");
        if legacy.exists() && !per_instance.exists() {
            return Ok(legacy);
        }
    }
    Ok(per_instance)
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

fn validate_legacy_collector_configs(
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
    if relay.account.is_empty() {
        return Err("Relay 账号路径不能为空".to_string());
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

/// 合并前端提交的实例输入与存量配置，保留空令牌并执行全字段校验与 `receive_only` 归一化。
pub fn merge_onebot_input(
    input: OneBotInstanceInput,
    existing: Option<&OneBotInstanceConfig>,
    others: &[OneBotInstanceConfig],
) -> Result<OneBotInstanceConfig, String> {
    let collector_token = if input.collector_token.trim().is_empty() {
        existing
            .map(|e| e.collector_token.clone())
            .unwrap_or_default()
    } else {
        input.collector_token.trim().to_string()
    };

    let access_token = if input.clear_access_token {
        String::new()
    } else if input.access_token.trim().is_empty() {
        existing.map(|e| e.access_token.clone()).unwrap_or_default()
    } else {
        input.access_token.trim().to_string()
    };

    let candidate = OneBotInstanceConfig {
        id: input.id,
        name: input.name,
        enabled: input.enabled,
        auto_start: input.auto_start,
        mode: input.mode,
        transport: input.transport,
        listen: input.listen,
        forward_url: input.forward_url,
        access_token,
        collector_token,
        upstream: input.upstream,
        use_for_push: input.use_for_push,
        bot_enabled: input.bot_enabled,
    };
    validate_onebot_instance(&candidate, others)
}

fn instance_ws_url(inst: &OneBotInstanceConfig, active_listen: &str) -> String {
    if inst.transport == "forward_ws" {
        inst.forward_url.clone()
    } else {
        format!("ws://{active_listen}/onebot/{}", inst.id)
    }
}

fn to_legacy_qq_status(
    first: Option<&OneBotInstanceStatus>,
    cfg: &DesktopConfig,
    fallback_configured: bool,
) -> QqRelayStatus {
    if let Some(st) = first {
        QqRelayStatus {
            running: st.running,
            configured: st.configured,
            listen: st.listen.clone(),
            account: st.id.clone(),
            ws_url: st.ws_url.clone(),
            pending: st.pending,
            dead: st.dead,
            forwarded: st.forwarded,
            failed: st.failed,
            last_heartbeat_at: st.last_heartbeat_at,
            last_error: st.last_error.clone(),
        }
    } else {
        let ws_url = format!("ws://{}/onebot/{}", cfg.relay.listen, cfg.relay.account);
        QqRelayStatus {
            running: false,
            configured: fallback_configured,
            listen: cfg.relay.listen.clone(),
            account: cfg.relay.account.clone(),
            ws_url,
            pending: 0,
            dead: 0,
            forwarded: 0,
            failed: 0,
            last_heartbeat_at: None,
            last_error: None,
        }
    }
}

impl CollectorManager {
    /// 判断内存中是否已同步用户会话令牌。
    pub async fn has_session_token(&self) -> bool {
        self.session_token
            .lock()
            .await
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
    }

    /// 立即失效未启动态微信环境探测缓存。
    pub async fn invalidate_wx_discovery_cache(&self) {
        *self.wx_disc_cache.lock().await = None;
    }

    async fn discover_wechat_env_cached(&self, data_dir: &str, account: &str) -> DiscoveryResult {
        {
            let guard = self.wx_disc_cache.lock().await;
            if let Some(entry) = guard.as_ref()
                && entry.key.0 == data_dir
                && entry.key.1 == account
                && entry.checked_at.elapsed() < WX_DISCOVERY_CACHE_TTL
            {
                return entry.result.clone();
            }
        }

        let data_override = (!data_dir.is_empty()).then(|| data_dir.to_string());
        let acc_override = (!account.is_empty()).then(|| account.to_string());
        let disc = tokio::task::spawn_blocking(move || {
            discover_environment(data_override.as_deref(), acc_override.as_deref())
        })
        .await
        .unwrap_or_default();

        *self.wx_disc_cache.lock().await = Some(WxDiscoveryCacheEntry {
            key: (data_dir.to_string(), account.to_string()),
            checked_at: tokio::time::Instant::now(),
            result: disc.clone(),
        });
        disc
    }

    /// 读取当前所有 OneBot 实例与微信采集聚合状态。
    pub async fn status(&self) -> DesktopCollectorsStatus {
        let cfg = load_current_config();
        self.status_with_config(&cfg).await
    }

    /// 基于显式传入配置读取所有 OneBot 实例与微信采集聚合状态（便于单测与无盘隔离）。
    pub async fn status_with_config(&self, cfg: &DesktopConfig) -> DesktopCollectorsStatus {
        let server_configured = cfg.is_server_configured();
        let session_token = self
            .session_token
            .lock()
            .await
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let wx_media_key_ready = self.wx_media_key.lock().await.is_some();

        let handles_snapshot = {
            let guard = self.instances.lock().await;
            guard
                .iter()
                .map(|(k, v)| (k.clone(), Arc::clone(v)))
                .collect::<HashMap<_, _>>()
        };
        let errs_snapshot = self.instance_errors.lock().await.clone();

        let mut onebot_instances = Vec::with_capacity(cfg.onebot_instances.len());
        for raw_inst in &cfg.onebot_instances {
            let inst = raw_inst.normalized();
            let auth = resolve_collector_auth(&inst.collector_token, session_token.as_deref());
            let auth_mode = auth.mode_str().to_string();
            let configured = server_configured && auth.is_configured();
            let (use_for_push, bot_enabled) = if inst.mode == "receive_only" {
                (false, false)
            } else {
                (inst.use_for_push, inst.bot_enabled)
            };

            if let Some(handle) = handles_snapshot.get(&inst.id) {
                let h = handle.health().await;
                let listen = if inst.transport == "forward_ws" {
                    handle
                        .bound_addr()
                        .map(|a| a.to_string())
                        .unwrap_or_default()
                } else {
                    handle.local_addr().to_string()
                };
                let ws_url = instance_ws_url(&inst, &listen);
                onebot_instances.push(OneBotInstanceStatus {
                    id: inst.id,
                    name: inst.name,
                    running: true,
                    configured,
                    auth_mode,
                    mode: h.mode,
                    transport: h.transport,
                    listen,
                    forward_url: inst.forward_url,
                    ws_url,
                    use_for_push,
                    bot_enabled,
                    client_connected: h.client_connected,
                    upstream_connected: h.upstream_connected,
                    self_id: h.self_id,
                    pending: h.pending,
                    dead: h.dead,
                    forwarded: h.forwarded,
                    failed: h.failed,
                    blocked_sends: h.blocked_sends,
                    last_heartbeat_at: handle.last_heartbeat_at(),
                    last_error: handle.last_error(),
                });
            } else {
                let listen = if inst.transport == "forward_ws" {
                    String::new()
                } else {
                    inst.listen.clone()
                };
                let ws_url = instance_ws_url(&inst, &listen);
                onebot_instances.push(OneBotInstanceStatus {
                    id: inst.id.clone(),
                    name: inst.name,
                    running: false,
                    configured,
                    auth_mode,
                    mode: inst.mode,
                    transport: inst.transport,
                    listen,
                    forward_url: inst.forward_url,
                    ws_url,
                    use_for_push,
                    bot_enabled,
                    client_connected: false,
                    upstream_connected: false,
                    self_id: None,
                    pending: 0,
                    dead: 0,
                    forwarded: 0,
                    failed: 0,
                    blocked_sends: 0,
                    last_heartbeat_at: None,
                    last_error: errs_snapshot.get(&inst.id).cloned(),
                });
            }
        }

        let fallback_auth =
            resolve_collector_auth(&cfg.relay.collector_token, session_token.as_deref());
        let fallback_configured = server_configured && fallback_auth.is_configured();
        let qq_relay = to_legacy_qq_status(onebot_instances.first(), cfg, fallback_configured);

        let wx_norm = cfg.wechat.normalized();
        let wx_auth = resolve_collector_auth(&wx_norm.collector_token, session_token.as_deref());
        let wx_auth_mode = wx_auth.mode_str().to_string();
        let wx_configured = if wx_norm.mode == "wx-bridge" {
            server_configured && !wx_norm.bridge_url.is_empty()
        } else {
            server_configured && wx_auth.is_configured()
        };

        let wx_handle = self.wx.lock().await.clone();
        let wechat = if let Some(handle) = wx_handle {
            let st = handle.status().await;
            WechatCollectorStatus {
                enabled: wx_norm.enabled,
                auto_start: wx_norm.auto_start,
                running: st.running,
                configured: wx_configured,
                auth_mode: wx_auth_mode,
                mode: wx_norm.mode,
                bridge_url: wx_norm.bridge_url,
                reachable: st.running && (st.capabilities.key_found || st.wechat_running),
                wechat_running: st.wechat_running,
                wechat_version: st.wechat_version,
                data_dir: st.data_dir,
                account: st.account,
                key_source: st.key_source.as_str().to_string(),
                capabilities: WechatCapabilitiesStatus {
                    key_found: st.capabilities.key_found,
                    schema_ok: st.capabilities.schema_ok,
                    realtime: st.capabilities.realtime,
                    history: st.capabilities.history,
                    media: st.capabilities.media,
                },
                decrypted_dbs: st.decrypted_dbs,
                pending: st.pending,
                dead: st.dead,
                forwarded: st.forwarded,
                failed: st.failed,
                last_heartbeat_at: st.last_heartbeat_at,
                last_checked_at: st.last_checked_at,
                last_error: st.last_error,
            }
        } else {
            let wx_state = self.wechat.lock().await.clone();
            let wx_probe = self.wx_probe.lock().await.clone();
            let wx_err = self.wx_error.lock().await.clone();
            let disc = self
                .discover_wechat_env_cached(&wx_norm.data_dir, &wx_norm.account)
                .await;

            let (reachable, key_source, capabilities, decrypted_dbs, last_checked_at, last_error) =
                if wx_norm.mode == "wx-bridge" {
                    (
                        wx_state.reachable,
                        "none".to_string(),
                        WechatCapabilitiesStatus::default(),
                        0,
                        wx_state.last_checked_at,
                        wx_state.last_error,
                    )
                } else {
                    (
                        disc.wechat_running || wx_probe.key_found,
                        wx_probe.key_source.as_str().to_string(),
                        WechatCapabilitiesStatus {
                            key_found: wx_probe.key_found,
                            media: wx_media_key_ready,
                            ..Default::default()
                        },
                        wx_probe.decrypted_dbs,
                        wx_probe.last_checked_at,
                        wx_err.or(wx_probe.last_error),
                    )
                };

            WechatCollectorStatus {
                enabled: wx_norm.enabled,
                auto_start: wx_norm.auto_start,
                running: false,
                configured: wx_configured,
                auth_mode: wx_auth_mode,
                mode: wx_norm.mode,
                bridge_url: wx_norm.bridge_url,
                reachable,
                wechat_running: disc.wechat_running,
                wechat_version: disc.wechat_version,
                data_dir: disc.data_dir.map(|p| p.display().to_string()),
                account: disc.account,
                key_source,
                capabilities,
                decrypted_dbs,
                pending: 0,
                dead: 0,
                forwarded: 0,
                failed: 0,
                last_heartbeat_at: None,
                last_checked_at,
                last_error,
            }
        };

        DesktopCollectorsStatus {
            has_session_token: session_token.is_some(),
            qq_relay,
            onebot_instances,
            wechat,
        }
    }

    /// 启动或安全重启指定 ID 的 OneBot v11 中继实例。
    pub async fn start_onebot_instance(&self, cfg: &DesktopConfig, id: &str) -> Result<(), String> {
        let Some(server) = cfg.effective_server() else {
            return Err("请先配置有效的 FlashHub 服务器地址".to_string());
        };
        let Some(raw_inst) = cfg.onebot_instances.iter().find(|x| x.id == id) else {
            return Err(format!("未找到 OneBot 实例 `{id}`"));
        };
        let inst = validate_onebot_instance(raw_inst, &cfg.onebot_instances)?;
        let session_token = self.session_token.lock().await.clone();
        let (token, bearer_token) =
            match resolve_collector_auth(&inst.collector_token, session_token.as_deref()) {
                ResolvedCollectorAuth::CustomToken(t) => (Some(t), None),
                ResolvedCollectorAuth::SessionBearer(b) => (None, Some(b)),
                ResolvedCollectorAuth::None => {
                    return Err(format!(
                        "请先登录 FlashHub 服务器（或为实例「{}」填写独立采集令牌）",
                        inst.name
                    ));
                }
            };

        let mode =
            RelayMode::parse(&inst.mode).ok_or_else(|| format!("无效的实例模式: {}", inst.mode))?;
        let transport = RelayTransport::parse(&inst.transport)
            .ok_or_else(|| format!("无效的传输方式: {}", inst.transport))?;
        let db = relay_db_path_for(&inst.id, cfg.onebot_instances.len())?;

        // forward_ws 实例无需本地监听端口，跳过绑定以避免多实例端口碰撞。
        let listen = if transport == RelayTransport::ForwardWs {
            String::new()
        } else {
            inst.listen.clone()
        };

        let relay_cfg = RelayConfig {
            listen,
            db,
            server,
            token,
            bearer_token,
            account: inst.id.clone(),
            batch: 20,
            poll_secs: 2,
            upstream: (!inst.upstream.trim().is_empty()).then(|| inst.upstream.clone()),
            heartbeat_name: Some(format!("onebot-{}", inst.id)),
            mode,
            transport,
            forward_url: (!inst.forward_url.trim().is_empty()).then(|| inst.forward_url.clone()),
            access_token: (!inst.access_token.trim().is_empty()).then(|| inst.access_token.clone()),
            use_for_push: inst.use_for_push,
            bot_enabled: inst.bot_enabled,
        };

        let old = {
            let mut guard = self.instances.lock().await;
            guard.remove(&inst.id)
        };
        if let Some(old) = old {
            let logs = old.recent_logs();
            self.instance_logs
                .lock()
                .await
                .insert(inst.id.clone(), logs);
            old.stop_graceful().await;
        }

        match start_relay(relay_cfg).await {
            Ok(handle) => {
                self.instance_errors.lock().await.remove(&inst.id);
                let stale = {
                    let mut guard = self.instances.lock().await;
                    guard.insert(inst.id, Arc::new(handle))
                };
                if let Some(stale) = stale {
                    stale.stop_graceful().await;
                }
                Ok(())
            }
            Err(e) => {
                let msg = format!("启动 OneBot 实例「{}」失败: {e}", inst.name);
                self.instance_errors
                    .lock()
                    .await
                    .insert(inst.id, msg.clone());
                Err(msg)
            }
        }
    }

    /// 优雅停止指定 ID 的 OneBot v11 中继实例，释放端口与 SQLite WAL。
    pub async fn stop_onebot_instance(&self, id: &str) {
        let old = self.instances.lock().await.remove(id);
        if let Some(handle) = old {
            let logs = handle.recent_logs();
            self.instance_logs.lock().await.insert(id.to_string(), logs);
            handle.stop_graceful().await;
        }
    }

    /// 清理已删除 OneBot 实例在内存中的错误与日志残留。
    pub async fn clear_instance_diagnostics(&self, id: &str) {
        self.instance_errors.lock().await.remove(id);
        self.instance_logs.lock().await.remove(id);
    }

    /// 优雅停止全部运行中的 OneBot 实例（供旧版 `stop_qq_relay` 调用）。
    pub async fn stop_all_onebot(&self) {
        let drained: Vec<(String, Arc<RelayHandle>)> = {
            let mut guard = self.instances.lock().await;
            guard.drain().collect()
        };
        for (id, handle) in drained {
            let logs = handle.recent_logs();
            self.instance_logs.lock().await.insert(id, logs);
            handle.stop_graceful().await;
        }
    }

    /// 优雅停止全部运行中的采集器（OneBot 实例 + 微信原生采集器）。
    pub async fn stop_all(&self) {
        self.stop_all_onebot().await;
        self.stop_wechat_collector().await;
    }

    /// 启动微信原生只读增量采集器。
    pub async fn start_wechat_collector(&self, cfg: &DesktopConfig) -> Result<(), String> {
        let data_dir_root =
            app_local_data_dir().ok_or_else(|| "无法定位本地应用数据目录".to_string())?;
        self.start_wechat_collector_in_dir(cfg, &data_dir_root)
            .await
    }

    async fn start_wechat_collector_in_dir(
        &self,
        cfg: &DesktopConfig,
        data_dir_root: &Path,
    ) -> Result<(), String> {
        let _lifecycle_guard = self.wx_lifecycle_lock.lock().await;
        self.start_wechat_collector_locked(cfg, data_dir_root).await
    }

    async fn start_wechat_collector_locked(
        &self,
        cfg: &DesktopConfig,
        data_dir_root: &Path,
    ) -> Result<(), String> {
        self.invalidate_wx_discovery_cache().await;
        let Some(server) = cfg.effective_server() else {
            return Err("请先配置有效的 FlashHub 服务器地址".to_string());
        };
        let wx_norm = cfg.wechat.normalized();
        if wx_norm.mode != "native" {
            return Err("当前微信采集模式为 wx-bridge，无法启动原生采集器".to_string());
        }
        let session_token = self.session_token.lock().await.clone();
        let (collector_token, bearer_token) =
            match resolve_collector_auth(&wx_norm.collector_token, session_token.as_deref()) {
                ResolvedCollectorAuth::CustomToken(t) => (t, None),
                ResolvedCollectorAuth::SessionBearer(b) => (String::new(), Some(b)),
                ResolvedCollectorAuth::None => {
                    return Err(
                        "请先登录 FlashHub 服务器（或在高级配置中填写独立采集令牌）".to_string()
                    );
                }
            };

        // 先停止旧采集器（保持在 self.wx 中直到彻底停机完成并回捞媒体密钥与日志）
        self.stop_wechat_collector_locked().await;

        let manual_key = self.wx_manual_key.lock().await.clone();
        let initial_media_key = *self.wx_media_key.lock().await;
        let wx_cfg = WxCollectorConfig {
            server,
            collector_token,
            bearer_token,
            state_db: data_dir_root.join("wx-state.sqlite"),
            outbox_db: data_dir_root.join("wx-outbox.sqlite"),
            work_dir: data_dir_root.join("wx-work"),
            data_dir: (!wx_norm.data_dir.is_empty()).then_some(wx_norm.data_dir),
            account: (!wx_norm.account.is_empty()).then_some(wx_norm.account),
            backfill_hours: wx_norm.backfill_hours,
            include_groups: wx_norm.include_groups,
            include_private: wx_norm.include_private,
            allowed_chats: wx_norm.allowed_chats,
            manual_key,
            initial_media_key,
        };

        match start_wx_collector(wx_cfg).await {
            Ok(handle) => {
                *self.wx_error.lock().await = None;
                let stale = {
                    let mut guard = self.wx.lock().await;
                    guard.replace(Arc::new(handle))
                };
                if let Some(stale_handle) = stale {
                    stale_handle.stop_graceful().await;
                }
                Ok(())
            }
            Err(e) => {
                let msg = sanitize_wx_log(&format!("启动微信原生采集器失败: {e}"));
                *self.wx_error.lock().await = Some(msg.clone());
                Err(msg)
            }
        }
    }

    async fn stop_wechat_collector_locked(&self) {
        self.invalidate_wx_discovery_cache().await;
        let handle = self.wx.lock().await.clone();
        if let Some(handle) = handle {
            handle.stop_graceful().await;
            if let Some(k) = handle.media_key_copy().await {
                *self.wx_media_key.lock().await = Some(k);
            }
            let logs = handle.recent_logs();
            *self.wx_logs.lock().await = logs;
            let mut guard = self.wx.lock().await;
            if guard.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, &handle)) {
                guard.take();
            }
        }
    }

    /// 优雅停止微信原生采集器。
    pub async fn stop_wechat_collector(&self) {
        let _lifecycle_guard = self.wx_lifecycle_lock.lock().await;
        self.stop_wechat_collector_locked().await;
    }

    /// 保存微信配置后协调运行中的原生采集器（热重启或停机）。
    pub async fn reconcile_wechat_after_save(
        &self,
        cfg: &DesktopConfig,
        explicit_disable: bool,
    ) -> Result<(), String> {
        let data_dir_root =
            app_local_data_dir().ok_or_else(|| "无法定位本地应用数据目录".to_string())?;
        self.reconcile_wechat_after_save_in_dir(cfg, explicit_disable, &data_dir_root)
            .await
    }

    async fn reconcile_wechat_after_save_in_dir(
        &self,
        cfg: &DesktopConfig,
        explicit_disable: bool,
        data_dir_root: &Path,
    ) -> Result<(), String> {
        let _lifecycle_guard = self.wx_lifecycle_lock.lock().await;
        self.invalidate_wx_discovery_cache().await;
        if self.wx.lock().await.is_some() {
            let wx = cfg.wechat.normalized();
            let has_auth = !wx.collector_token.trim().is_empty() || self.has_session_token().await;
            if !explicit_disable && wx.mode == "native" && cfg.is_server_configured() && has_auth {
                self.start_wechat_collector_locked(cfg, data_dir_root)
                    .await?;
            } else {
                self.stop_wechat_collector_locked().await;
            }
        }
        Ok(())
    }

    pub async fn is_wechat_running(&self) -> bool {
        self.wx.lock().await.is_some()
    }

    async fn push_wx_log(&self, line: impl AsRef<str>) {
        let clean = sanitize_wx_log(line.as_ref());
        let mut logs = self.wx_logs.lock().await;
        if logs.len() >= 80 {
            logs.remove(0);
        }
        logs.push(clean);
    }

    /// 重扫微信解密密钥（可选接收仅驻留内存的 `manual_key`）。
    pub async fn rescan_wechat_keys(&self, manual_key: Option<String>) -> Result<(), String> {
        let cfg = load_current_config();
        self.rescan_wechat_keys_with_config(&cfg, manual_key).await
    }

    /// 基于显式配置重扫微信解密密钥（便于单测与无盘隔离）。
    pub async fn rescan_wechat_keys_with_config(
        &self,
        cfg: &DesktopConfig,
        manual_key: Option<String>,
    ) -> Result<(), String> {
        self.invalidate_wx_discovery_cache().await;
        let cleaned = manual_key
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        if let Some(ref mk) = cleaned {
            parse_manual_key_input(mk)
                .map_err(|e| sanitize_wx_log(&format!("手动密钥格式无效: {e}")))?;
            *self.wx_manual_key.lock().await = Some(mk.clone());
        }

        let handle = self.wx.lock().await.clone();
        if let Some(h) = handle {
            h.rescan_keys(cleaned)
                .await
                .map_err(|e| sanitize_wx_log(&format!("重扫微信密钥失败: {e}")))?;
            *self.wx_error.lock().await = None;
        } else {
            if cleaned.is_some() {
                self.push_wx_log("已在内存中更新手动密钥，正在执行只读验真探测...")
                    .await;
            }
            let wx_norm = cfg.wechat.normalized();
            let data_override = (!wx_norm.data_dir.is_empty()).then_some(wx_norm.data_dir);
            let acc_override = (!wx_norm.account.is_empty()).then_some(wx_norm.account);
            let active_manual_key = self.wx_manual_key.lock().await.clone();

            let probe = tokio::task::spawn_blocking(move || {
                probe_wechat_keys_readonly(
                    data_override.as_deref(),
                    acc_override.as_deref(),
                    active_manual_key.as_deref(),
                )
            })
            .await
            .map_err(|e| format!("只读探测微信密钥失败: {e}"))?;

            let log_line = if probe.key_found {
                format!(
                    "未启动态密钥探测通过 (source={} dbs={})",
                    probe.key_source.as_str(),
                    probe.decrypted_dbs
                )
            } else {
                format!(
                    "[ERR] {}",
                    probe
                        .last_error
                        .as_deref()
                        .unwrap_or("未检测到有效微信解密密钥")
                )
            };
            *self.wx_error.lock().await = probe.last_error.clone();
            *self.wx_probe.lock().await = probe;
            self.push_wx_log(log_line).await;
        }
        Ok(())
    }

    /// 读取最近 80 条已脱敏的微信采集器日志。
    pub async fn recent_wechat_logs(&self) -> Vec<String> {
        let handle = self.wx.lock().await.clone();
        if let Some(h) = handle {
            h.recent_logs()
        } else {
            self.wx_logs.lock().await.clone()
        }
    }

    /// 桌面端启动时自动拉起全部已启用且开启 `auto_start` 的 OneBot 与微信原生采集实例（仅限已配置独立令牌的实例）。
    pub async fn start_auto_instances(&self, cfg: &DesktopConfig) {
        if !cfg.is_server_configured() {
            return;
        }
        for inst in &cfg.onebot_instances {
            if inst.enabled
                && inst.auto_start
                && !inst.collector_token.trim().is_empty()
                && let Err(err) = self.start_onebot_instance(cfg, &inst.id).await
            {
                eprintln!("自动启动 OneBot 实例 {} 失败: {err}", inst.id);
            }
        }

        let wx = cfg.wechat.normalized();
        if wx.enabled
            && wx.auto_start
            && wx.mode == "native"
            && !wx.collector_token.trim().is_empty()
            && let Err(err) = self.start_wechat_collector(cfg).await
        {
            eprintln!("自动启动微信原生采集器失败: {err}");
        }
    }

    /// 同步内存态用户会话令牌（绝不落盘或写日志）；首次同步有效令牌时非阻塞拉起依赖会话的 `auto_start` 采集器。
    pub async fn sync_session_token_with_config(
        &self,
        cfg: &DesktopConfig,
        token: Option<String>,
    ) -> DesktopCollectorsStatus {
        let next = token
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let prev = {
            let mut guard = self.session_token.lock().await;
            let prev = guard.clone();
            *guard = next.clone();
            prev
        };

        if let Some(ref _tok) = next {
            if prev.is_none() && cfg.is_server_configured() {
                for inst in &cfg.onebot_instances {
                    if inst.enabled
                        && inst.auto_start
                        && inst.collector_token.trim().is_empty()
                        && !self.is_instance_running(&inst.id).await
                        && let Err(err) = self.start_onebot_instance(cfg, &inst.id).await
                    {
                        eprintln!("登录后自动启动 OneBot 实例 {} 失败: {err}", inst.id);
                    }
                }
                let wx = cfg.wechat.normalized();
                if wx.enabled
                    && wx.auto_start
                    && wx.mode == "native"
                    && wx.collector_token.trim().is_empty()
                    && !self.is_wechat_running().await
                    && let Err(err) = self.start_wechat_collector(cfg).await
                {
                    eprintln!("登录后自动启动微信原生采集器失败: {err}");
                }
            } else if prev.as_ref() != Some(_tok) && cfg.is_server_configured() {
                for inst in &cfg.onebot_instances {
                    if inst.enabled
                        && inst.collector_token.trim().is_empty()
                        && self.is_instance_running(&inst.id).await
                        && let Err(err) = self.start_onebot_instance(cfg, &inst.id).await
                    {
                        eprintln!("刷新会话后重启 OneBot 实例 {} 失败: {err}", inst.id);
                    }
                }
                let wx = cfg.wechat.normalized();
                if wx.enabled
                    && wx.mode == "native"
                    && wx.collector_token.trim().is_empty()
                    && self.is_wechat_running().await
                    && let Err(err) = self.start_wechat_collector(cfg).await
                {
                    eprintln!("刷新会话后重启微信原生采集器失败: {err}");
                }
            }
        } else if prev.is_some() {
            for inst in &cfg.onebot_instances {
                if inst.collector_token.trim().is_empty()
                    && self.is_instance_running(&inst.id).await
                {
                    self.stop_onebot_instance(&inst.id).await;
                }
            }
            if cfg.wechat.collector_token.trim().is_empty() && self.is_wechat_running().await {
                self.stop_wechat_collector().await;
            }
        }

        self.status_with_config(cfg).await
    }

    /// 捕获微信 16 字节图片解密密钥（运行中或未启动态均可调用，仅驻留内存；带并发互斥与 3 秒冷却）。
    pub async fn capture_wechat_media_key_with_config(
        &self,
        cfg: &DesktopConfig,
    ) -> Result<DesktopCollectorsStatus, String> {
        if self.wx_media_key.lock().await.is_some() {
            return Ok(self.status_with_config(cfg).await);
        }

        if self
            .wx_media_capture_in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err("正在捕获微信图片解密密钥，请勿重复触发".to_string());
        }
        let _in_flight_guard = MediaCaptureInFlightGuard(&self.wx_media_capture_in_flight);

        let running_handle = self.wx.lock().await.clone();
        if let Some(ref handle) = running_handle
            && let Some(k) = handle.media_key_copy().await
        {
            *self.wx_media_key.lock().await = Some(k);
            *self.wx_error.lock().await = None;
            return Ok(self.status_with_config(cfg).await);
        }

        {
            let last_guard = self.wx_media_last_capture_at.lock().await;
            if let Some(last) = *last_guard
                && last.elapsed() < WX_MEDIA_CAPTURE_COOLDOWN
            {
                return Err("微信图片密钥捕获过于频繁，请 3 秒后再试".to_string());
            }
        }

        if let Some(handle) = running_handle {
            let res = handle
                .capture_media_key()
                .await
                .map_err(|e| sanitize_wx_log(&e.to_string()));
            *self.wx_media_last_capture_at.lock().await = Some(tokio::time::Instant::now());
            res?;
            if let Some(k) = handle.media_key_copy().await {
                *self.wx_media_key.lock().await = Some(k);
            }
            *self.wx_error.lock().await = None;
            return Ok(self.status_with_config(cfg).await);
        }

        self.invalidate_wx_discovery_cache().await;
        let wx_norm = cfg.wechat.normalized();
        let data_override = (!wx_norm.data_dir.is_empty()).then_some(wx_norm.data_dir);
        let acc_override = (!wx_norm.account.is_empty()).then_some(wx_norm.account);

        let key_res = tokio::task::spawn_blocking(move || {
            let disc = discover_environment(data_override.as_deref(), acc_override.as_deref());
            let Some(data_root) = disc.data_dir.as_deref() else {
                return Err("未找到微信数据目录，请先确认微信已登录或手动配置 data_dir".to_string());
            };
            let Some(account) = disc.account.as_deref() else {
                return Err("未发现有效的微信账号目录".to_string());
            };
            if disc.wechat_pids.is_empty() {
                return Err(
                    "未检测到运行中的微信进程，请先登录微信并点开任意两张图片后再点击捕获"
                        .to_string(),
                );
            }
            let samples = find_sample_v2_dats(data_root, account, 6);
            if samples.is_empty() {
                return Err(
                    "未找到可用于验真的 V2 图片样本，请先在微信中点开任意两张图片后再点击捕获"
                        .to_string(),
                );
            }
            capture_media_key(&disc.wechat_pids, &samples).ok_or_else(|| {
                "暂未捕获到图片密钥，请先在微信中点开任意两张图片后再点击捕获".to_string()
            })
        })
        .await
        .map_err(|e| format!("捕获微信图片密钥失败: {e}"));

        *self.wx_media_last_capture_at.lock().await = Some(tokio::time::Instant::now());

        match key_res? {
            Ok(key16) => {
                *self.wx_media_key.lock().await = Some(key16);
                *self.wx_error.lock().await = None;
                self.push_wx_log("图片解密密钥捕获成功（仅驻留内存）").await;
                Ok(self.status_with_config(cfg).await)
            }
            Err(msg) => {
                *self.wx_error.lock().await = Some(msg.clone());
                self.push_wx_log(format!("[ERR] {msg}")).await;
                Err(msg)
            }
        }
    }

    pub async fn is_instance_running(&self, id: &str) -> bool {
        self.instances.lock().await.contains_key(id)
    }

    /// 读取指定实例最近 80 条已脱敏的运行日志。
    pub async fn recent_onebot_logs(&self, id: &str) -> Vec<String> {
        let handle = self.instances.lock().await.get(id).cloned();
        if let Some(handle) = handle {
            handle.recent_logs()
        } else {
            self.instance_logs
                .lock()
                .await
                .get(id)
                .cloned()
                .unwrap_or_default()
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

fn probe_wechat_keys_readonly(
    data_override: Option<&str>,
    account_override: Option<&str>,
    manual_key: Option<&str>,
) -> WxProbeSnapshot {
    let checked_at = now_ms();
    let disc = discover_environment(data_override, account_override);
    let Some(account) = disc.account.clone() else {
        let err = if disc.data_dir.is_none() {
            "未找到微信 xwechat_files 数据目录，请手动配置 data_dir".to_string()
        } else {
            "未发现有效的微信账号 db_storage 目录".to_string()
        };
        return WxProbeSnapshot {
            key_found: false,
            key_source: KeySource::None,
            decrypted_dbs: 0,
            last_checked_at: Some(checked_at),
            last_error: Some(err),
        };
    };

    let mut cache = DerivedDbKeyCache::new();
    let mut manual_failed = false;

    if let Some(mk) = manual_key.map(str::trim).filter(|s| !s.is_empty()) {
        match parse_manual_key_input(mk) {
            Ok(cands) => {
                let report =
                    verify_candidates_against_dbs(&account, &disc.db_files, &cands, &mut cache);
                if !report.verified_dbs.is_empty() {
                    return WxProbeSnapshot {
                        key_found: true,
                        key_source: KeySource::Manual,
                        decrypted_dbs: report.verified_dbs.len() as u32,
                        last_checked_at: Some(checked_at),
                        last_error: None,
                    };
                }
                manual_failed = true;
            }
            Err(e) => {
                return WxProbeSnapshot {
                    key_found: false,
                    key_source: KeySource::None,
                    decrypted_dbs: 0,
                    last_checked_at: Some(checked_at),
                    last_error: Some(sanitize_wx_log(&format!("手动密钥格式无效: {e}"))),
                };
            }
        }
    }

    if !disc.wechat_pids.is_empty() {
        let db_salts = collect_db_salts(&disc.db_files);
        let outcome = scan_weixin_process(
            &disc.wechat_pids,
            disc.install_path.as_deref(),
            disc.wechat_version.as_deref(),
            &db_salts,
        );
        if !outcome.candidates.is_empty() {
            let report = verify_candidates_against_dbs(
                &account,
                &disc.db_files,
                &outcome.candidates,
                &mut cache,
            );
            if !report.verified_dbs.is_empty() {
                return WxProbeSnapshot {
                    key_found: true,
                    key_source: report.key_source,
                    decrypted_dbs: report.verified_dbs.len() as u32,
                    last_checked_at: Some(checked_at),
                    last_error: None,
                };
            }
        }
        return WxProbeSnapshot {
            key_found: false,
            key_source: KeySource::None,
            decrypted_dbs: 0,
            last_checked_at: Some(checked_at),
            last_error: Some(
                "已检测到 Weixin.exe，但未提取到通过首页 HMAC 验真的密钥（可尝试手动输入密钥）"
                    .to_string(),
            ),
        };
    }

    let err = if manual_failed {
        "手动密钥未通过任何数据库首页 HMAC 验真".to_string()
    } else {
        "未检测到 Weixin.exe 进程且未提供有效手动密钥".to_string()
    };
    WxProbeSnapshot {
        key_found: false,
        key_source: KeySource::None,
        decrypted_dbs: 0,
        last_checked_at: Some(checked_at),
        last_error: Some(err),
    }
}

/// 获取本机采集中心聚合状态。
#[tauri::command]
pub async fn get_collectors_status(
    manager: State<'_, CollectorManager>,
) -> Result<DesktopCollectorsStatus, String> {
    Ok(manager.status().await)
}

/// 新增或更新单条 OneBot v11 实例配置；运行中实例自动重启生效。
#[tauri::command]
pub async fn save_onebot_instance(
    instance: OneBotInstanceInput,
    manager: State<'_, CollectorManager>,
) -> Result<DesktopPublicConfig, String> {
    let (cfg, validated) = update_current_config(|cfg| {
        let target_id = instance.id.trim().to_string();
        let existing = cfg
            .onebot_instances
            .iter()
            .find(|x| x.id == target_id)
            .cloned();
        let validated = merge_onebot_input(instance, existing.as_ref(), &cfg.onebot_instances)?;

        if let Some(slot) = cfg
            .onebot_instances
            .iter_mut()
            .find(|x| x.id == validated.id)
        {
            *slot = validated.clone();
        } else {
            cfg.onebot_instances.push(validated.clone());
        }
        cfg.legacy_relay_migrated = true;
        sync_legacy_relay_from_instances(cfg);
        Ok((cfg.clone(), validated))
    })?;

    if manager.is_instance_running(&validated.id).await {
        let has_auth =
            !validated.collector_token.trim().is_empty() || manager.has_session_token().await;
        if validated.enabled && cfg.is_server_configured() && has_auth {
            manager.start_onebot_instance(&cfg, &validated.id).await?;
        } else {
            manager.stop_onebot_instance(&validated.id).await;
        }
    }

    Ok(cfg.to_public())
}

/// 先停机再删除指定 OneBot v11 实例配置，并清理运行时错误与日志残留。
#[tauri::command]
pub async fn delete_onebot_instance(
    id: String,
    manager: State<'_, CollectorManager>,
) -> Result<DesktopPublicConfig, String> {
    let target_id = id.trim().to_string();
    if target_id.is_empty() {
        return Err("实例 ID 不能为空".to_string());
    }

    manager.stop_onebot_instance(&target_id).await;

    let cfg = update_current_config(|cfg| {
        let before = cfg.onebot_instances.len();
        cfg.onebot_instances.retain(|x| x.id != target_id);
        if cfg.onebot_instances.len() == before {
            return Err(format!("未找到 OneBot 实例 `{target_id}`"));
        }
        cfg.legacy_relay_migrated = true;
        sync_legacy_relay_from_instances(cfg);
        Ok(cfg.clone())
    })?;

    manager.clear_instance_diagnostics(&target_id).await;

    Ok(cfg.to_public())
}

/// 启动指定 ID 的 OneBot v11 实例。
#[tauri::command]
pub async fn start_onebot_instance(
    id: String,
    manager: State<'_, CollectorManager>,
) -> Result<DesktopCollectorsStatus, String> {
    let cfg = load_current_config();
    manager.start_onebot_instance(&cfg, id.trim()).await?;
    Ok(manager.status().await)
}

/// 停止指定 ID 的 OneBot v11 实例。
#[tauri::command]
pub async fn stop_onebot_instance(
    id: String,
    manager: State<'_, CollectorManager>,
) -> Result<DesktopCollectorsStatus, String> {
    manager.stop_onebot_instance(id.trim()).await;
    Ok(manager.status().await)
}

/// 读取指定 OneBot v11 实例最近 80 条已脱敏日志。
#[tauri::command]
pub async fn get_onebot_logs(
    id: String,
    manager: State<'_, CollectorManager>,
) -> Result<Vec<String>, String> {
    Ok(manager.recent_onebot_logs(id.trim()).await)
}

/// 保存旧版单实例采集配置（向后兼容：同步写入首条或匹配账号的 `onebot_instances`）。
#[tauri::command]
pub async fn save_collector_config(
    mut relay: RelayUserConfig,
    mut wechat: WechatUserConfig,
    manager: State<'_, CollectorManager>,
) -> Result<DesktopPublicConfig, String> {
    let (cfg, relay_saved) = update_current_config(|cfg| {
        if relay.collector_token.trim().is_empty() && !cfg.relay.collector_token.trim().is_empty() {
            relay.collector_token = cfg.relay.collector_token.clone();
        }

        validate_legacy_collector_configs(&mut relay, &mut wechat)?;
        cfg.relay = relay.clone();
        cfg.wechat.enabled = wechat.enabled;
        cfg.wechat.bridge_url = wechat.bridge_url;

        let mode = if relay.account.eq_ignore_ascii_case("big") {
            "receive_only".to_string()
        } else {
            "bidirectional".to_string()
        };
        let allow_send = mode != "receive_only";
        let synced = OneBotInstanceConfig {
            id: relay.account.clone(),
            name: if relay.account.eq_ignore_ascii_case("big") {
                "QQ 大号（只收）".to_string()
            } else if relay.account.eq_ignore_ascii_case("small") {
                "QQ 小号".to_string()
            } else {
                format!("OneBot ({})", relay.account)
            },
            enabled: relay.enabled,
            auto_start: relay.auto_start,
            mode,
            transport: "reverse_ws".to_string(),
            listen: relay.listen.clone(),
            forward_url: String::new(),
            access_token: String::new(),
            collector_token: relay.collector_token.clone(),
            upstream: relay.upstream.clone(),
            use_for_push: allow_send,
            bot_enabled: allow_send,
        };
        if let Some(slot) = cfg.onebot_instances.iter_mut().find(|x| x.id == synced.id) {
            let mut updated = synced.clone();
            updated.access_token = slot.access_token.clone();
            *slot = updated;
        } else if cfg.onebot_instances.is_empty() {
            cfg.onebot_instances.push(synced);
        }
        if !cfg.onebot_instances.is_empty() {
            cfg.legacy_relay_migrated = true;
        }
        Ok((cfg.clone(), relay))
    })?;

    let target_id = relay_saved.account;
    if manager.is_instance_running(&target_id).await {
        let has_auth =
            !relay_saved.collector_token.trim().is_empty() || manager.has_session_token().await;
        if relay_saved.enabled && cfg.is_server_configured() && has_auth {
            manager.start_onebot_instance(&cfg, &target_id).await?;
        } else {
            manager.stop_onebot_instance(&target_id).await;
        }
    }

    Ok(cfg.to_public())
}

/// 启动默认 / 首条内嵌 OneBot 实例（向后兼容旧版 IPC）。
#[tauri::command]
pub async fn start_qq_relay(
    manager: State<'_, CollectorManager>,
) -> Result<DesktopCollectorsStatus, String> {
    let cfg = load_current_config();
    let id = cfg
        .onebot_instances
        .first()
        .map(|x| x.id.as_str())
        .unwrap_or(cfg.relay.account.as_str());
    manager.start_onebot_instance(&cfg, id).await?;
    Ok(manager.status().await)
}

/// 停止内嵌 OneBot 实例（向后兼容旧版 IPC）。
#[tauri::command]
pub async fn stop_qq_relay(
    manager: State<'_, CollectorManager>,
) -> Result<DesktopCollectorsStatus, String> {
    manager.stop_all_onebot().await;
    Ok(manager.status().await)
}

/// 探测微信 `wx-bridge` 健康状态。
#[tauri::command]
pub async fn probe_wx_bridge(
    manager: State<'_, CollectorManager>,
) -> Result<DesktopCollectorsStatus, String> {
    manager.probe_wx_bridge().await
}

/// 保存微信采集配置（严禁返回明文 `collector_token`）。
#[tauri::command]
pub async fn save_wechat_config(
    config: WechatConfigInput,
    manager: State<'_, CollectorManager>,
) -> Result<DesktopPublicConfig, String> {
    let explicit_disable = config.enabled == Some(false);
    let (cfg, _validated) = update_current_config(|cfg| {
        let validated = validate_wechat_input(config, &cfg.wechat)?;
        cfg.wechat = validated.clone();
        Ok((cfg.clone(), validated))
    })?;
    manager
        .reconcile_wechat_after_save(&cfg, explicit_disable)
        .await?;

    Ok(cfg.to_public())
}

/// 启动微信原生只读采集器（若配置原为未启用则自动将 `wechat.enabled = true` 落盘）。
#[tauri::command]
pub async fn start_wechat_collector(
    manager: State<'_, CollectorManager>,
) -> Result<DesktopCollectorsStatus, String> {
    let cfg = load_current_config();
    manager.start_wechat_collector(&cfg).await?;
    if !cfg.wechat.enabled {
        update_current_config(|disk_cfg| {
            disk_cfg.wechat.enabled = true;
            Ok(())
        })?;
    }
    Ok(manager.status().await)
}

/// 停止微信原生只读采集器。
#[tauri::command]
pub async fn stop_wechat_collector(
    manager: State<'_, CollectorManager>,
) -> Result<DesktopCollectorsStatus, String> {
    manager.stop_wechat_collector().await;
    Ok(manager.status().await)
}

/// 重扫微信解密密钥（可选接收仅驻留内存的 `manual_key`）。
#[tauri::command]
pub async fn rescan_wechat_keys(
    payload: RescanWechatInput,
    manager: State<'_, CollectorManager>,
) -> Result<DesktopCollectorsStatus, String> {
    manager.rescan_wechat_keys(payload.manual_key).await?;
    Ok(manager.status().await)
}

/// 返回最近 80 条已脱敏的微信采集运行日志。
#[tauri::command]
pub async fn get_wechat_logs(manager: State<'_, CollectorManager>) -> Result<Vec<String>, String> {
    Ok(manager.recent_wechat_logs().await)
}

/// 同步当前登录用户会话令牌到采集管理器内存（绝不写盘或记录日志）。
#[tauri::command]
pub async fn sync_session_token(
    token: Option<String>,
    manager: State<'_, CollectorManager>,
) -> Result<DesktopCollectorsStatus, String> {
    let cfg = load_current_config();
    Ok(manager.sync_session_token_with_config(&cfg, token).await)
}

/// 按需捕获微信 16 字节图片解密密钥（运行中或未启动态均可调用，仅驻留内存）。
#[tauri::command]
pub async fn capture_wechat_media_key(
    manager: State<'_, CollectorManager>,
) -> Result<DesktopCollectorsStatus, String> {
    let cfg = load_current_config();
    manager.capture_wechat_media_key_with_config(&cfg).await
}

/// 返回最近 80 条已脱敏的采集运行日志（向后兼容旧版 IPC，取首条实例日志）。
#[tauri::command]
pub async fn get_collector_logs(
    manager: State<'_, CollectorManager>,
) -> Result<Vec<String>, String> {
    let cfg = load_current_config();
    let id = cfg
        .onebot_instances
        .first()
        .map(|x| x.id.as_str())
        .unwrap_or(cfg.relay.account.as_str());
    Ok(manager.recent_onebot_logs(id).await)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_input(id: &str) -> OneBotInstanceInput {
        OneBotInstanceInput {
            id: id.into(),
            name: "测试实例".into(),
            enabled: true,
            auto_start: false,
            mode: "bidirectional".into(),
            transport: "reverse_ws".into(),
            listen: "127.0.0.1:6210".into(),
            forward_url: String::new(),
            access_token: String::new(),
            clear_access_token: false,
            collector_token: String::new(),
            upstream: String::new(),
            use_for_push: true,
            bot_enabled: true,
        }
    }

    #[test]
    fn merge_onebot_input_preserves_tokens_and_supports_clear_access_token() {
        let existing = OneBotInstanceConfig {
            id: "bot1".into(),
            name: "旧名".into(),
            enabled: true,
            auto_start: true,
            mode: "bidirectional".into(),
            transport: "reverse_ws".into(),
            listen: "127.0.0.1:6210".into(),
            forward_url: String::new(),
            access_token: "old-access-secret".into(),
            collector_token: "old-collector-secret".into(),
            upstream: String::new(),
            use_for_push: true,
            bot_enabled: true,
        };

        // 空令牌默认保留原值
        let merged = merge_onebot_input(base_input("bot1"), Some(&existing), &[]).unwrap();
        assert_eq!(merged.access_token, "old-access-secret");
        assert_eq!(merged.collector_token, "old-collector-secret");

        // clear_access_token=true 时显式清空 access_token，仍保留未传的 collector_token
        let mut clear_input = base_input("bot1");
        clear_input.clear_access_token = true;
        let cleared = merge_onebot_input(clear_input, Some(&existing), &[]).unwrap();
        assert!(cleared.access_token.is_empty());
        assert_eq!(cleared.collector_token, "old-collector-secret");
    }

    #[tokio::test]
    async fn rescan_wechat_keys_stores_manual_key_in_memory_and_sanitizes_logs() {
        let nonexistent_dir = std::env::temp_dir().join(format!(
            "flashhub-desktop-isolated-wx-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&nonexistent_dir);
        let isolated_cfg = DesktopConfig {
            wechat: WechatUserConfig {
                data_dir: nonexistent_dir.to_string_lossy().into_owned(),
                account: "isolated_test_wx".into(),
                ..Default::default()
            },
            ..Default::default()
        };

        let mgr = CollectorManager::default();
        let hex64 = "ab".repeat(32);
        mgr.rescan_wechat_keys_with_config(&isolated_cfg, Some(hex64.clone()))
            .await
            .unwrap();
        assert_eq!(
            mgr.wx_manual_key.lock().await.as_deref(),
            Some(hex64.as_str())
        );
        let logs = mgr.recent_wechat_logs().await;
        assert!(!logs.is_empty());
        assert!(!logs.iter().any(|l| l.contains(&hex64)));

        // 无效 JSON 映射应被拒绝且不覆盖已有有效内存密钥
        assert!(
            mgr.rescan_wechat_keys_with_config(&isolated_cfg, Some("{bad".into()))
                .await
                .is_err()
        );
        assert_eq!(
            mgr.wx_manual_key.lock().await.as_deref(),
            Some(hex64.as_str())
        );
    }

    #[tokio::test]
    async fn status_discovery_cache_reuses_within_ttl_and_invalidates_on_key_change_or_rescan() {
        let dir = std::env::temp_dir().join(format!(
            "flashhub-desktop-cache-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let db_storage = dir.join("wxid_cache_demo").join("db_storage");
        std::fs::create_dir_all(&db_storage).unwrap();

        let cfg = DesktopConfig {
            wechat: WechatUserConfig {
                data_dir: dir.to_string_lossy().into_owned(),
                account: "wxid_cache_demo".into(),
                ..Default::default()
            },
            ..Default::default()
        };

        let mgr = CollectorManager::default();
        let st1 = mgr.status_with_config(&cfg).await;
        assert_eq!(st1.wechat.account.as_deref(), Some("wxid_cache_demo"));
        assert!(mgr.wx_disc_cache.lock().await.is_some());

        // 校验键不变且在 TTL 内命中缓存（即使磁盘目录已被删除，仍返回缓存快照）
        std::fs::remove_dir_all(&dir).unwrap();
        let st2 = mgr.status_with_config(&cfg).await;
        assert_eq!(st2.wechat.account.as_deref(), Some("wxid_cache_demo"));

        // 变更 account 或 data_dir 键必须绕过 15s 缓存重新探测
        let mut changed_acc_cfg = cfg.clone();
        changed_acc_cfg.wechat.account = "wxid_other_demo".into();
        let st_changed_acc = mgr.status_with_config(&changed_acc_cfg).await;
        assert_eq!(st_changed_acc.wechat.account, None);

        let mut changed_dir_cfg = cfg.clone();
        changed_dir_cfg.wechat.data_dir = dir.join("missing_sub").to_string_lossy().into_owned();
        let st_changed_dir = mgr.status_with_config(&changed_dir_cfg).await;
        assert_eq!(st_changed_dir.wechat.account, None);

        // 切回原目录并在新建目录后验证 rescan_wechat_keys_with_config 主动失效缓存
        let _ = std::fs::create_dir_all(&db_storage);
        mgr.rescan_wechat_keys_with_config(&cfg, None)
            .await
            .unwrap();
        assert!(mgr.wx_disc_cache.lock().await.is_none());
        let st3 = mgr.status_with_config(&cfg).await;
        assert_eq!(st3.wechat.account.as_deref(), Some("wxid_cache_demo"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn clear_instance_diagnostics_and_missing_token_error_work() {
        let mgr = CollectorManager::default();
        mgr.instance_errors
            .lock()
            .await
            .insert("small".into(), "boom".into());
        mgr.instance_logs
            .lock()
            .await
            .insert("small".into(), vec!["line1".into()]);
        mgr.clear_instance_diagnostics("small").await;
        assert!(!mgr.instance_errors.lock().await.contains_key("small"));
        assert!(!mgr.instance_logs.lock().await.contains_key("small"));

        let cfg = DesktopConfig {
            server: Some("https://hub.example.org:8443".into()),
            ..Default::default()
        };
        let err = mgr.start_wechat_collector(&cfg).await.unwrap_err();
        assert_eq!(
            err,
            "请先登录 FlashHub 服务器（或在高级配置中填写独立采集令牌）"
        );
    }

    #[tokio::test]
    async fn sync_session_token_decouples_wechat_and_onebot_and_clears_on_logout() {
        let cfg = DesktopConfig {
            server: Some("https://hub.example.org:8443".into()),
            onebot_instances: vec![
                OneBotInstanceConfig {
                    id: "inst-custom".into(),
                    name: "独立令牌实例".into(),
                    enabled: true,
                    auto_start: false,
                    mode: "receive_only".into(),
                    transport: "reverse_ws".into(),
                    listen: "127.0.0.1:6220".into(),
                    forward_url: String::new(),
                    access_token: String::new(),
                    collector_token: "ob-custom-secret".into(),
                    upstream: String::new(),
                    use_for_push: false,
                    bot_enabled: false,
                },
                OneBotInstanceConfig {
                    id: "inst-session".into(),
                    name: "零配置实例".into(),
                    enabled: true,
                    auto_start: false,
                    mode: "receive_only".into(),
                    transport: "reverse_ws".into(),
                    listen: "127.0.0.1:6221".into(),
                    forward_url: String::new(),
                    access_token: String::new(),
                    collector_token: String::new(),
                    upstream: String::new(),
                    use_for_push: false,
                    bot_enabled: false,
                },
            ],
            wechat: WechatUserConfig {
                mode: "native".into(),
                enabled: true,
                auto_start: false,
                ..Default::default()
            },
            ..Default::default()
        };

        let mgr = CollectorManager::default();
        // 1. 无会话令牌时，微信绝不借用 OneBot 令牌
        let st_init = mgr.status_with_config(&cfg).await;
        assert!(!st_init.has_session_token);
        assert_eq!(st_init.wechat.auth_mode, "none");
        assert!(!st_init.wechat.configured);
        assert_eq!(st_init.onebot_instances[0].auth_mode, "custom_token");
        assert!(st_init.onebot_instances[0].configured);
        assert_eq!(st_init.onebot_instances[1].auth_mode, "none");
        assert!(!st_init.onebot_instances[1].configured);

        // 2. 同步会话令牌后：微信与无独立令牌 OneBot 切换为 session；独立令牌保持 custom_token
        let st_logged_in = mgr
            .sync_session_token_with_config(&cfg, Some("jwt-user-session-123".into()))
            .await;
        assert!(st_logged_in.has_session_token);
        assert_eq!(st_logged_in.wechat.auth_mode, "session");
        assert!(st_logged_in.wechat.configured);
        assert_eq!(st_logged_in.onebot_instances[0].auth_mode, "custom_token");
        assert_eq!(st_logged_in.onebot_instances[1].auth_mode, "session");
        assert!(st_logged_in.onebot_instances[1].configured);

        // 3. 退出登录清空 session_token 后立即恢复为 none
        let st_logged_out = mgr.sync_session_token_with_config(&cfg, None).await;
        assert!(!st_logged_out.has_session_token);
        assert_eq!(st_logged_out.wechat.auth_mode, "none");
        assert!(!st_logged_out.wechat.configured);
        assert_eq!(st_logged_out.onebot_instances[0].auth_mode, "custom_token");
        assert_eq!(st_logged_out.onebot_instances[1].auth_mode, "none");
    }

    #[tokio::test]
    async fn capture_wechat_media_key_enforces_in_flight_mutex_cooldown_and_cached_key_bypass() {
        let nonexistent_dir = std::env::temp_dir().join(format!(
            "flashhub-desktop-media-cooldown-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&nonexistent_dir);
        let cfg = DesktopConfig {
            wechat: WechatUserConfig {
                data_dir: nonexistent_dir.to_string_lossy().into_owned(),
                account: "wxid_cooldown_test".into(),
                ..Default::default()
            },
            ..Default::default()
        };

        let mgr = CollectorManager::default();

        // 1. 并发进行中直接拦截，不重复扫描
        mgr.wx_media_capture_in_flight
            .store(true, Ordering::Release);
        let err_busy = mgr
            .capture_wechat_media_key_with_config(&cfg)
            .await
            .unwrap_err();
        assert_eq!(err_busy, "正在捕获微信图片解密密钥，请勿重复触发");
        mgr.wx_media_capture_in_flight
            .store(false, Ordering::Release);

        // 2. 首次执行未命中后写入冷却时间戳，紧接着第二次调用在 3 秒内触发冷却拦截
        let err_first = mgr
            .capture_wechat_media_key_with_config(&cfg)
            .await
            .unwrap_err();
        assert_ne!(err_first, "微信图片密钥捕获过于频繁，请 3 秒后再试");
        let err_cooldown = mgr
            .capture_wechat_media_key_with_config(&cfg)
            .await
            .unwrap_err();
        assert_eq!(err_cooldown, "微信图片密钥捕获过于频繁，请 3 秒后再试");

        // 3. 已持有图片密钥时允许直接返回状态且不重复扫内存
        *mgr.wx_media_key.lock().await = Some([0x22; 16]);
        let st = mgr
            .capture_wechat_media_key_with_config(&cfg)
            .await
            .unwrap();
        assert!(st.wechat.capabilities.media);
    }

    #[tokio::test]
    async fn save_wechat_config_with_omitted_enabled_hot_restarts_without_stopping() {
        let dir = std::env::temp_dir().join(format!(
            "flashhub-desktop-wx-save-reconcile-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let missing_wx_data = dir.join("missing_wx_data");
        let mut cfg = DesktopConfig {
            server: Some("http://127.0.0.1:9".into()),
            wechat: WechatUserConfig {
                mode: "native".into(),
                enabled: false,
                auto_start: false,
                data_dir: missing_wx_data.to_string_lossy().into_owned(),
                account: "wxid_test".into(),
                collector_token: "wx-tok-test".into(),
                ..Default::default()
            },
            ..Default::default()
        };

        let mgr = CollectorManager::default();
        *mgr.wx_media_key.lock().await = Some([0x33; 16]);
        mgr.start_wechat_collector_in_dir(&cfg, &dir).await.unwrap();
        assert!(mgr.is_wechat_running().await);

        // 模拟前端省略 enabled（None）保存回溯窗口：不得误停运行中的原生采集器，且应保留 enabled/media_key
        let input_omit = WechatConfigInput {
            mode: "native".into(),
            enabled: None,
            auto_start: false,
            data_dir: missing_wx_data.to_string_lossy().into_owned(),
            account: "wxid_test".into(),
            backfill_hours: 48,
            include_groups: true,
            include_private: false,
            allowed_chats: vec![],
            collector_token: None,
            clear_collector_token: None,
            bridge_url: String::new(),
        };
        let explicit_disable = input_omit.enabled == Some(false);
        cfg.wechat = validate_wechat_input(input_omit, &cfg.wechat).unwrap();
        mgr.reconcile_wechat_after_save_in_dir(&cfg, explicit_disable, &dir)
            .await
            .unwrap();
        assert!(
            mgr.is_wechat_running().await,
            "enabled: None 保存配置不应误停运行中的原生采集器"
        );
        assert_eq!(*mgr.wx_media_key.lock().await, Some([0x33; 16]));

        // 显式传入 enabled: Some(false) 时才停机并回捞日志
        let input_disable = WechatConfigInput {
            mode: "native".into(),
            enabled: Some(false),
            auto_start: false,
            data_dir: missing_wx_data.to_string_lossy().into_owned(),
            account: "wxid_test".into(),
            backfill_hours: 48,
            include_groups: true,
            include_private: false,
            allowed_chats: vec![],
            collector_token: None,
            clear_collector_token: None,
            bridge_url: String::new(),
        };
        let explicit_disable = input_disable.enabled == Some(false);
        cfg.wechat = validate_wechat_input(input_disable, &cfg.wechat).unwrap();
        mgr.reconcile_wechat_after_save_in_dir(&cfg, explicit_disable, &dir)
            .await
            .unwrap();
        assert!(!mgr.is_wechat_running().await);
        assert!(!mgr.recent_wechat_logs().await.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
