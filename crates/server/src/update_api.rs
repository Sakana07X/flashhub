//! 服务端版本更新状态管理与 REST API。

use crate::hotcfg;
use crate::state::AppState;
use axum::Json;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use flash_hub_core::config::Config;
use flash_hub_core::runtime as rt;
use flash_hub_core::updater::{
    ReleaseInfo, UpdateApplyResult, download_and_verify_linux_release, fetch_latest_release,
    is_newer_version, read_last_result,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{Mutex, Notify};

pub const DEFAULT_UPDATE_API_URL: &str =
    "https://api.github.com/repos/Sakana07X/flashhub/releases/latest";
#[cfg(unix)]
const DEFAULT_UPDATE_HELPER: &str = "/usr/local/sbin/flashhub-apply-update";
const CHECK_TIMEOUT: Duration = Duration::from_secs(15);
const INITIAL_CHECK_DELAY: Duration = Duration::from_secs(15);
const APPLY_TIMEOUT_MS: i64 = 600_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerUpdateStatus {
    pub ok: bool,
    pub current_version: String,
    pub latest_version: Option<String>,
    pub available: bool,
    pub mode: String,
    pub interval_hours: u32,
    pub last_checked_at: Option<i64>,
    pub notes: Option<String>,
    pub pub_date: Option<String>,
    pub release_url: Option<String>,
    pub state: String,
    pub can_apply: bool,
    pub last_error: Option<String>,
    pub last_result: Option<UpdateApplyResult>,
}

#[derive(Clone)]
pub struct ServerUpdateManager {
    inner: Arc<Mutex<UpdateRuntimeState>>,
    notify: Arc<Notify>,
}

struct UpdateRuntimeState {
    update_dir: PathBuf,
    api_url: String,
    allow_localhost: bool,
    can_apply: bool,
    mode: String,
    interval_hours: u32,
    latest_release: Option<ReleaseInfo>,
    latest_version: Option<String>,
    available: bool,
    last_checked_at: Option<i64>,
    notes: Option<String>,
    pub_date: Option<String>,
    release_url: Option<String>,
    state: String,
    applying_requested_at: Option<i64>,
    last_error: Option<String>,
    failed_auto_versions: HashSet<String>,
}

impl ServerUpdateManager {
    pub fn from_config(cfg: &Config, hot: &hotcfg::HotCfg) -> Self {
        let update_dir = std::env::var_os("FLASHHUB_UPDATE_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                cfg.server
                    .data_dir
                    .parent()
                    .unwrap_or(&cfg.server.data_dir)
                    .join("update")
            });

        let custom_api = std::env::var("FLASHHUB_UPDATE_API_URL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let allow_localhost = custom_api.is_some();
        let api_url = custom_api.unwrap_or_else(|| DEFAULT_UPDATE_API_URL.to_string());

        Self {
            inner: Arc::new(Mutex::new(UpdateRuntimeState {
                update_dir,
                api_url,
                allow_localhost,
                can_apply: detect_can_apply(),
                mode: hot.update_mode.clone(),
                interval_hours: hot.update_interval_hours,
                latest_release: None,
                latest_version: None,
                available: false,
                last_checked_at: None,
                notes: None,
                pub_date: None,
                release_url: None,
                state: "idle".to_string(),
                applying_requested_at: None,
                last_error: None,
                failed_auto_versions: HashSet::new(),
            })),
            notify: Arc::new(Notify::new()),
        }
    }

    #[cfg(test)]
    pub(crate) async fn configure_for_test(
        &self,
        update_dir: PathBuf,
        api_url: String,
        can_apply: bool,
    ) {
        let mut st = self.inner.lock().await;
        st.update_dir = update_dir;
        st.api_url = api_url;
        st.allow_localhost = true;
        st.can_apply = can_apply;
    }

    #[cfg(test)]
    pub(crate) async fn simulate_applying_for_test(&self, requested_at: i64) {
        let mut st = self.inner.lock().await;
        st.state = "applying".to_string();
        st.applying_requested_at = Some(requested_at);
        st.last_error = None;
    }

    #[cfg(test)]
    pub(crate) async fn is_auto_version_blocked_for_test(&self, version: &str) -> bool {
        let st = self.inner.lock().await;
        st.failed_auto_versions.contains(version)
    }

    pub async fn sync_config(&self, mode: String, interval_hours: u32) {
        {
            let mut st = self.inner.lock().await;
            st.mode = mode;
            st.interval_hours = interval_hours;
        }
        self.notify.notify_one();
    }

    pub async fn status(&self) -> ServerUpdateStatus {
        let mut st = self.inner.lock().await;
        let last_result = read_last_result(&st.update_dir);
        reconcile_applying_state(&mut st, last_result.as_ref(), now_ms());

        ServerUpdateStatus {
            ok: true,
            current_version: flash_hub_core::VERSION.to_string(),
            latest_version: st.latest_version.clone(),
            available: st.available,
            mode: st.mode.clone(),
            interval_hours: st.interval_hours,
            last_checked_at: st.last_checked_at,
            notes: st.notes.clone(),
            pub_date: st.pub_date.clone(),
            release_url: st.release_url.clone(),
            state: st.state.clone(),
            can_apply: st.can_apply,
            last_error: st.last_error.clone(),
            last_result,
        }
    }

    pub async fn check_now(&self) -> ServerUpdateStatus {
        let api_url = {
            let st = self.inner.lock().await;
            st.api_url.clone()
        };

        let fetched = fetch_latest_release(&api_url, CHECK_TIMEOUT).await;
        let checked_at = now_ms();

        {
            let mut st = self.inner.lock().await;
            st.last_checked_at = Some(checked_at);
            let busy = st.state == "downloading" || st.state == "applying";
            match fetched {
                Ok(info) => {
                    let available = is_newer_version(flash_hub_core::VERSION, &info.version);
                    st.latest_version = Some(info.version.clone());
                    st.available = available;
                    st.notes = Some(info.notes.clone());
                    st.pub_date = info.pub_date.clone();
                    st.release_url = info.release_url.clone();
                    st.latest_release = Some(info);
                    if !busy {
                        st.state = "idle".to_string();
                        st.last_error = None;
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, "检查服务端更新失败");
                    if !busy {
                        st.state = "failed".to_string();
                        st.last_error = Some(e.to_string());
                    }
                }
            }
        }

        self.status().await
    }

    pub async fn try_start_apply(&self) -> Result<ServerUpdateStatus, (StatusCode, Json<Value>)> {
        let (release, update_dir, allow_localhost) = {
            let mut st = self.inner.lock().await;
            let last_result = read_last_result(&st.update_dir);
            reconcile_applying_state(&mut st, last_result.as_ref(), now_ms());

            if st.state == "downloading" || st.state == "applying" {
                return Err(err_resp(
                    StatusCode::CONFLICT,
                    "CONFLICT",
                    "更新正在进行中，请勿重复操作",
                ));
            }
            if !st.can_apply {
                return Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "UNSUPPORTED",
                    "当前运行环境未安装服务端更新助手，无法在线应用更新",
                ));
            }
            let Some(ref rel) = st.latest_release else {
                return Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "NO_UPDATE",
                    "尚未检查到可用的新版安装包",
                ));
            };
            if !st.available || rel.linux_tarball_url.is_none() || rel.linux_sha256_url.is_none() {
                return Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "NO_UPDATE",
                    "当前没有可应用的 Linux 更新包",
                ));
            }

            let rel = rel.clone();
            let dir = st.update_dir.clone();
            let allow_local = st.allow_localhost;
            st.state = "downloading".to_string();
            st.last_error = None;
            (rel, dir, allow_local)
        };

        let mgr = self.clone();
        tokio::spawn(async move {
            mgr.run_download_and_stage(release, update_dir, allow_localhost, false)
                .await;
        });

        Ok(self.status().await)
    }

    async fn take_auto_apply_target(&self) -> Option<(ReleaseInfo, PathBuf, bool)> {
        let mut st = self.inner.lock().await;
        let last_result = read_last_result(&st.update_dir);
        reconcile_applying_state(&mut st, last_result.as_ref(), now_ms());

        let can_trigger = st.mode == "auto"
            && st.available
            && st.can_apply
            && st.state != "downloading"
            && st.state != "applying";
        if can_trigger
            && let Some(ref ver) = st.latest_version
            && !st.failed_auto_versions.contains(ver)
            && let Some(ref rel) = st.latest_release
            && rel.linux_tarball_url.is_some()
            && rel.linux_sha256_url.is_some()
        {
            let rel = rel.clone();
            let dir = st.update_dir.clone();
            let allow_local = st.allow_localhost;
            st.state = "downloading".to_string();
            st.last_error = None;
            Some((rel, dir, allow_local))
        } else {
            None
        }
    }

    async fn run_download_and_stage(
        &self,
        release: ReleaseInfo,
        update_dir: PathBuf,
        allow_localhost: bool,
        record_auto_failure: bool,
    ) {
        let version = release.version.clone();
        match download_and_verify_linux_release(&release, &update_dir, allow_localhost).await {
            Ok(pkg) => {
                let mut st = self.inner.lock().await;
                st.state = "applying".to_string();
                st.applying_requested_at = Some(pkg.requested_at);
                st.last_error = None;
                tracing::info!(version = %pkg.version, "服务端更新包校验完成，已生成 pending.json");
            }
            Err(e) => {
                let mut st = self.inner.lock().await;
                st.state = "failed".to_string();
                st.last_error = Some(e.to_string());
                if record_auto_failure {
                    st.failed_auto_versions.insert(version);
                }
                tracing::warn!(error = %e, "下载或校验服务端更新包失败");
            }
        }
    }
}

fn reconcile_applying_state(
    st: &mut UpdateRuntimeState,
    last_result: Option<&UpdateApplyResult>,
    now: i64,
) {
    if let Some(res) = last_result
        && !res.ok
        && (st
            .applying_requested_at
            .is_some_and(|req_at| res.finished_at >= req_at)
            || st.latest_version.as_deref() == Some(res.version.as_str()))
    {
        st.failed_auto_versions.insert(res.version.clone());
    }

    if st.state != "applying" {
        return;
    }

    if let Some(res) = last_result
        && st
            .applying_requested_at
            .is_some_and(|req_at| res.finished_at >= req_at)
    {
        if res.ok {
            st.state = "idle".to_string();
            st.last_error = None;
        } else {
            st.state = "failed".to_string();
            st.last_error = res
                .error
                .clone()
                .or_else(|| Some("服务端更新脚本执行失败".to_string()));
        }
        return;
    }

    if st
        .applying_requested_at
        .is_some_and(|req_at| now.saturating_sub(req_at) >= APPLY_TIMEOUT_MS)
    {
        st.state = "failed".to_string();
        st.last_error = Some("更新应用超时，请检查更新助手服务日志后重试".to_string());
        if let Some(ver) = st.latest_version.clone() {
            st.failed_auto_versions.insert(ver);
        }
    }
}

fn detect_can_apply() -> bool {
    #[cfg(unix)]
    {
        let helper = std::env::var("FLASHHUB_UPDATE_HELPER")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_UPDATE_HELPER.to_string());
        std::path::Path::new(&helper).is_file()
    }
    #[cfg(not(unix))]
    {
        false
    }
}

fn err_resp(status: StatusCode, code: &str, msg: impl Into<String>) -> (StatusCode, Json<Value>) {
    (
        status,
        Json(json!({ "ok": false, "error": { "code": code, "message": msg.into() } })),
    )
}

fn status_to_json(status: ServerUpdateStatus) -> Json<Value> {
    match serde_json::to_value(status) {
        Ok(v) => Json(v),
        Err(e) => Json(json!({
            "ok": false,
            "error": { "code": "INTERNAL", "message": e.to_string() }
        })),
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 启动后台周期更新任务：启动 15 秒后首次检查，之后按 `interval_hours` 定时检查，
/// 当用户修改配置时通过 `Notify` 立即唤醒重算周期。
pub fn spawn_update_loop(state: AppState) {
    tokio::spawn(async move {
        let notify = state.updater.notify.clone();
        tokio::select! {
            _ = tokio::time::sleep(INITIAL_CHECK_DELAY) => {}
            _ = notify.notified() => {}
        }

        loop {
            let (interval_hours, last_checked_at) = {
                let st = state.updater.inner.lock().await;
                (st.interval_hours, st.last_checked_at)
            };
            let interval_ms = i64::from(interval_hours) * 3600 * 1000;
            let should_check = match last_checked_at {
                None => true,
                Some(last) => now_ms().saturating_sub(last) >= interval_ms,
            };

            if should_check {
                state.updater.check_now().await;
            }

            // auto 模式下若发现可用更新且本周期尚未尝试失败，自动下载验签并写入 pending.json。
            if let Some((rel, dir, allow_local)) = state.updater.take_auto_apply_target().await {
                state
                    .updater
                    .run_download_and_stage(rel, dir, allow_local, true)
                    .await;
            }

            let wait_ms = {
                let st = state.updater.inner.lock().await;
                let span_ms = i64::from(st.interval_hours) * 3600 * 1000;
                match st.last_checked_at {
                    Some(last) => (last.saturating_add(span_ms).saturating_sub(now_ms())).max(1000),
                    None => span_ms,
                }
            };

            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(wait_ms as u64)) => {}
                _ = notify.notified() => {}
            }
        }
    });
}

/// `GET /api/update/status`
pub async fn get_status(State(st): State<AppState>) -> Json<Value> {
    status_to_json(st.updater.status().await)
}

#[derive(Deserialize)]
struct UpdateConfigPatch {
    mode: Option<String>,
    interval_hours: Option<u32>,
}

/// `PUT /api/update/config`
pub async fn put_config(State(st): State<AppState>, body: Bytes) -> Response {
    let Ok(patch) = serde_json::from_slice::<UpdateConfigPatch>(&body) else {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "VALIDATION",
            "请求体 JSON 格式非法",
        )
        .into_response();
    };

    if patch.mode.is_none() && patch.interval_hours.is_none() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "VALIDATION",
            "至少需要提供 mode 或 interval_hours",
        )
        .into_response();
    }

    let mut kv = BTreeMap::new();

    if let Some(ref raw_mode) = patch.mode {
        let Some(mode) = rt::normalize_update_mode(raw_mode) else {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "VALIDATION",
                "mode 仅支持 manual 或 auto",
            )
            .into_response();
        };
        kv.insert(rt::UPDATE_MODE.to_string(), mode.to_string());
    }

    if let Some(hours) = patch.interval_hours {
        if !(rt::MIN_UPDATE_INTERVAL_HOURS..=rt::MAX_UPDATE_INTERVAL_HOURS).contains(&hours) {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "VALIDATION",
                format!(
                    "interval_hours 需在 {}-{} 小时之间",
                    rt::MIN_UPDATE_INTERVAL_HOURS,
                    rt::MAX_UPDATE_INTERVAL_HOURS
                ),
            )
            .into_response();
        }
        kv.insert(rt::UPDATE_INTERVAL_HOURS.to_string(), hours.to_string());
    }

    if let Err(e) = rt::put(&st.pool, &kv).await {
        return err_resp(StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL", e.to_string())
            .into_response();
    }

    let overrides = match rt::load(&st.pool).await {
        Ok(v) => v,
        Err(e) => {
            return err_resp(StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL", e.to_string())
                .into_response();
        }
    };
    let report = hotcfg::build(&st.cfg, &overrides);
    let hot = report.cfg;
    let mode = hot.update_mode.clone();
    let interval_hours = hot.update_interval_hours;
    st.set_hot(hot).await;
    st.updater.sync_config(mode, interval_hours).await;

    (StatusCode::OK, status_to_json(st.updater.status().await)).into_response()
}

/// `POST /api/update/check`
pub async fn check_update(State(st): State<AppState>) -> Json<Value> {
    status_to_json(st.updater.check_now().await)
}

/// `POST /api/update/apply`
pub async fn apply_update(State(st): State<AppState>) -> Response {
    match st.updater.try_start_apply().await {
        Ok(status) => (StatusCode::OK, status_to_json(status)).into_response(),
        Err(err) => err.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hotcfg;
    use crate::state::{AppState, PairRateLimiter, Stats};
    use axum::Router;
    use axum::body::Body;
    use axum::http::{Method, Request, header};
    use axum::routing::get as axum_get;
    use flash_hub_core::aggregate::Aggregator;
    use flash_hub_core::config::{
        Config, FilterConfig, IngestConfig, LlmConfig, OneBotAccount, OneBotConfig, OwnerConfig,
        PushConfig, QaConfig, ServerConfig, VisionConfig,
    };
    use flash_hub_core::devices;
    use flash_hub_core::onebot::api::OneBotHttp;
    use flash_hub_core::onebot::ws_sink::{OneBotRegistry, Sender};
    use flash_hub_core::push::PushService;
    use flash_hub_core::store;
    use sha2::{Digest, Sha256};
    use tokio::net::TcpListener;
    use tokio::sync::RwLock;
    use tower::ServiceExt;

    const MASTER_TOKEN: &str = "update-test-master-token";

    async fn test_app() -> (Router, AppState, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "flashhub-update-api-{}",
            devices::generate_device_id()
        ));
        let data_dir = dir.join("data");
        std::fs::create_dir_all(&data_dir).expect("mkdir");
        let pool = store::open(&data_dir.join("t.sqlite")).await.expect("open");
        store::migrate(&pool).await.expect("migrate");

        let cfg = Config {
            server: ServerConfig {
                bind: "127.0.0.1:0".into(),
                token: MASTER_TOKEN.into(),
                data_dir: data_dir.clone(),
                media_dir: dir.join("media"),
            },
            onebot: OneBotConfig {
                ws_bind: "127.0.0.1:0".into(),
                small: OneBotAccount {
                    ws_path: "/onebot/small".into(),
                    http: "http://127.0.0.1:1".into(),
                    access_token: None,
                    send: None,
                    role: "interactive".into(),
                },
                big: OneBotAccount {
                    ws_path: "/onebot/big".into(),
                    http: "http://127.0.0.1:1".into(),
                    access_token: None,
                    send: None,
                    role: "readonly".into(),
                },
            },
            owner: OwnerConfig { qq: "10001".into() },
            ingest: IngestConfig::default(),
            filter: FilterConfig::default(),
            llm: LlmConfig {
                base_url: String::new(),
                api_key_file: PathBuf::from("nonexistent"),
                text_model: String::new(),
                vision_model: None,
                timeout_ms: 1000,
            },
            vision: VisionConfig::default(),
            push: PushConfig::default(),
            qa: QaConfig::default(),
        };

        let hot = hotcfg::build(&cfg, &BTreeMap::new()).cfg;
        let onebot = OneBotRegistry::new();
        let onebot_http = OneBotHttp::new(&cfg.onebot.small.http, None).expect("onebot");
        let sender = Sender::Registry {
            registry: onebot.clone(),
            fallback_http: Some(onebot_http),
        };
        let pusher = PushService::new(
            pool.clone(),
            hot.push.clone(),
            hot.owner_qq.clone(),
            sender.clone(),
        );
        let updater = ServerUpdateManager::from_config(&cfg, &hot);

        let state = AppState {
            pool,
            started_at: std::time::Instant::now(),
            cfg: Arc::new(cfg),
            rules: Arc::new(RwLock::new(Vec::new())),
            agg: Arc::new(Mutex::new(Aggregator::new(30_000))),
            stats: Arc::new(Mutex::new(Stats::default())),
            hot: Arc::new(RwLock::new(Arc::new(hot))),
            push: Arc::new(Mutex::new(pusher)),
            collector_token: None,
            pair_limiter: PairRateLimiter::default(),
            onebot,
            updater,
            backfill_running: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };

        let router = crate::build_api_router(state.clone());
        (router, state, dir)
    }

    async fn call_json(
        app: &Router,
        method: Method,
        uri: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let builder = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {MASTER_TOKEN}"));
        let req = match body {
            Some(v) => builder
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(v.to_string()))
                .expect("req"),
            None => builder.body(Body::empty()).expect("req"),
        };
        let resp = app.clone().oneshot(req).await.expect("oneshot");
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .expect("body");
        let val: Value = serde_json::from_slice(&bytes).expect("json");
        (status, val)
    }

    async fn spawn_mock_github(
        tag: &str,
        tarball_bytes: Vec<u8>,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let sha: String = Sha256::digest(&tarball_bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let tag_str = tag.to_string();
        let ver_str = tag_str.trim_start_matches(['v', 'V']).to_string();
        let sha_text = format!("{sha}  flash-hub-{ver_str}-linux-musl-x86_64.tar.gz\n");
        let payload = Arc::new(tarball_bytes);

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let base = format!("http://{addr}");
        let base_api = base.clone();

        let app = Router::new()
            .route(
                "/latest",
                axum_get(move || {
                    let base = base_api.clone();
                    let tag = tag_str.clone();
                    let ver = ver_str.clone();
                    async move {
                        Json(json!({
                            "tag_name": tag,
                            "body": "新增服务端自动更新",
                            "published_at": "2026-12-08T01:00:00Z",
                            "html_url": format!("https://github.com/Sakana07X/flashhub/releases/tag/{tag}"),
                            "assets": [
                                {
                                    "name": format!("flash-hub-{ver}-linux-musl-x86_64.tar.gz"),
                                    "browser_download_url": format!("{base}/assets/pkg.tar.gz")
                                },
                                {
                                    "name": format!("flash-hub-{ver}-linux-musl-x86_64.tar.gz.sha256"),
                                    "browser_download_url": format!("{base}/assets/pkg.tar.gz.sha256")
                                }
                            ]
                        }))
                    }
                }),
            )
            .route(
                "/assets/pkg.tar.gz",
                axum_get({
                    let payload = payload.clone();
                    move || {
                        let payload = payload.clone();
                        async move { (StatusCode::OK, (*payload).clone()) }
                    }
                }),
            )
            .route(
                "/assets/pkg.tar.gz.sha256",
                axum_get(move || {
                    let sha_text = sha_text.clone();
                    async move { (StatusCode::OK, sha_text) }
                }),
            );

        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (base, handle)
    }

    #[tokio::test]
    async fn status_defaults_and_config_validation_persist() {
        let (app, st, dir) = test_app().await;

        let (code, body) = call_json(&app, Method::GET, "/api/update/status", None).await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(body["ok"], true);
        assert_eq!(body["current_version"], flash_hub_core::VERSION);
        assert_eq!(body["mode"], "manual");
        assert_eq!(body["interval_hours"], 24);
        assert_eq!(body["available"], false);
        assert_eq!(body["state"], "idle");

        // 非法配置返回 400 VALIDATION
        for bad_payload in [
            json!({}),
            json!({ "mode": "invalid" }),
            json!({ "interval_hours": 0 }),
            json!({ "interval_hours": 721 }),
        ] {
            let (code, err) =
                call_json(&app, Method::PUT, "/api/update/config", Some(bad_payload)).await;
            assert_eq!(code, StatusCode::BAD_REQUEST);
            assert_eq!(err["error"]["code"], "VALIDATION");
        }

        // 合法配置持久化并刷新内存
        let (code, updated) = call_json(
            &app,
            Method::PUT,
            "/api/update/config",
            Some(json!({ "mode": "auto", "interval_hours": 12 })),
        )
        .await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(updated["mode"], "auto");
        assert_eq!(updated["interval_hours"], 12);

        let ov = rt::load(&st.pool).await.expect("load overrides");
        assert_eq!(ov.get(rt::UPDATE_MODE).map(String::as_str), Some("auto"));
        assert_eq!(
            ov.get(rt::UPDATE_INTERVAL_HOURS).map(String::as_str),
            Some("12")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn check_and_apply_with_mock_github_and_helper_simulation() {
        let (app, st, dir) = test_app().await;
        let update_dir = dir.join("update");

        let payload = b"mock-linux-release-tarball-bytes".to_vec();
        let (base, server) = spawn_mock_github("v9.9.9", payload).await;

        // 1. 先在 !can_apply 下检查并尝试 apply -> 返回 400 UNSUPPORTED
        st.updater
            .configure_for_test(update_dir.clone(), format!("{base}/latest"), false)
            .await;

        let (code, checked) = call_json(&app, Method::POST, "/api/update/check", None).await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(checked["available"], true);
        assert_eq!(checked["latest_version"], "9.9.9");
        assert_eq!(checked["state"], "idle");
        assert!(checked["last_checked_at"].as_i64().is_some());

        let (code, unsupported) = call_json(&app, Method::POST, "/api/update/apply", None).await;
        assert_eq!(code, StatusCode::BAD_REQUEST);
        assert_eq!(unsupported["error"]["code"], "UNSUPPORTED");

        // 2. 开启 helper 模拟后触发 apply -> 立即返回 downloading，随后下载验签写入 pending.json
        st.updater
            .configure_for_test(update_dir.clone(), format!("{base}/latest"), true)
            .await;

        let (code, applied) = call_json(&app, Method::POST, "/api/update/apply", None).await;
        assert_eq!(code, StatusCode::OK);
        assert!(matches!(
            applied["state"].as_str(),
            Some("downloading" | "applying")
        ));

        // 等待后台任务落盘 pending.json 并进入 applying
        let mut ready = false;
        for _ in 0..50 {
            if update_dir.join("pending.json").is_file() {
                let (_, status_now) =
                    call_json(&app, Method::GET, "/api/update/status", None).await;
                if status_now["state"] == "applying" {
                    ready = true;
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(ready, "pending.json was not generated in time");
        assert!(
            update_dir
                .join("flash-hub-9.9.9-linux-musl-x86_64.tar.gz")
                .is_file()
        );

        // applying 状态再次调用 apply 返回 409 CONFLICT
        let (code, conflict) = call_json(&app, Method::POST, "/api/update/apply", None).await;
        assert_eq!(code, StatusCode::CONFLICT);
        assert_eq!(conflict["error"]["code"], "CONFLICT");

        server.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn check_network_error_returns_200_with_failed_state() {
        let (app, st, dir) = test_app().await;
        st.updater
            .configure_for_test(
                dir.join("update"),
                "http://127.0.0.1:1/unreachable".into(),
                false,
            )
            .await;

        let (code, body) = call_json(&app, Method::POST, "/api/update/check", None).await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(body["ok"], true);
        assert_eq!(body["state"], "failed");
        assert!(body["last_error"].as_str().is_some());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn applying_timeout_self_heals_on_status_and_allows_retry() {
        let (app, st, dir) = test_app().await;
        let update_dir = dir.join("update");
        let (base, server) = spawn_mock_github("v9.9.9", b"mock-tarball".to_vec()).await;

        st.updater
            .configure_for_test(update_dir.clone(), format!("{base}/latest"), true)
            .await;
        let (code, checked) = call_json(&app, Method::POST, "/api/update/check", None).await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(checked["available"], true);

        // 1. status() 读取到超时 applying 状态时自动收敛为 failed
        st.updater
            .simulate_applying_for_test(now_ms() - APPLY_TIMEOUT_MS - 1_000)
            .await;
        let (code, status_body) = call_json(&app, Method::GET, "/api/update/status", None).await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(status_body["state"], "failed");
        assert!(
            status_body["last_error"]
                .as_str()
                .is_some_and(|s| s.contains("超时"))
        );

        // 2. try_start_apply() 遇到已超时的 applying 状态也应自愈而非返回 409 CONFLICT
        st.updater
            .simulate_applying_for_test(now_ms() - APPLY_TIMEOUT_MS - 1_000)
            .await;
        let (code, retried) = call_json(&app, Method::POST, "/api/update/apply", None).await;
        assert_eq!(code, StatusCode::OK);
        assert!(matches!(
            retried["state"].as_str(),
            Some("downloading" | "applying")
        ));

        for _ in 0..50 {
            if update_dir.join("pending.json").is_file() {
                let (_, s) = call_json(&app, Method::GET, "/api/update/status", None).await;
                if s["state"] == "applying" {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        server.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn auto_mode_blocks_version_after_script_failure_result() {
        let (app, st, dir) = test_app().await;
        let update_dir = dir.join("update");
        std::fs::create_dir_all(&update_dir).expect("mkdir update");
        let (base, server) = spawn_mock_github("v9.9.9", b"mock-tarball".to_vec()).await;

        st.updater
            .configure_for_test(update_dir.clone(), format!("{base}/latest"), true)
            .await;
        let (code, _) = call_json(
            &app,
            Method::PUT,
            "/api/update/config",
            Some(json!({ "mode": "auto", "interval_hours": 24 })),
        )
        .await;
        assert_eq!(code, StatusCode::OK);

        let (code, _) = call_json(&app, Method::POST, "/api/update/check", None).await;
        assert_eq!(code, StatusCode::OK);

        // 模拟应用开始后，特权助手脚本写入失败 result.json（如健康检查超时回滚）
        let req_ts = now_ms() - 5_000;
        st.updater.simulate_applying_for_test(req_ts).await;
        let result_json = json!({
            "ok": false,
            "version": "9.9.9",
            "finished_at": now_ms(),
            "error": "health check timed out after 30s"
        });
        std::fs::write(update_dir.join("result.json"), result_json.to_string())
            .expect("write result.json");

        let (code, status_body) = call_json(&app, Method::GET, "/api/update/status", None).await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(status_body["state"], "failed");
        assert_eq!(status_body["last_result"]["ok"], false);
        assert!(st.updater.is_auto_version_blocked_for_test("9.9.9").await);
        // auto 周期调度不再重复拉取同一个失败版本
        assert!(st.updater.take_auto_apply_target().await.is_none());

        server.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
