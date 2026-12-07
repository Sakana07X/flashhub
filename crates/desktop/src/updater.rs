//! 原生自动更新封装（基于 `tauri-plugin-updater` + Minisign 公钥验签）。
//!
//! 不向前端裸露原始 updater/process 插件权限，仅通过受控 IPC 命令触发配置、检查与安装。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use flash_hub_relay::now_ms;
use serde::{Deserialize, Serialize};
use tauri::{Emitter, Manager, State};
use tauri_plugin_updater::UpdaterExt;
use tokio::sync::{Mutex, Notify};

use crate::config::{
    UpdateUserConfig, load_current_config, save_current_config, validate_update_config,
};

/// GitHub Release 最新版本页面（用于手动下载回落）。
pub const RELEASE_URL: &str = "https://github.com/Sakana07X/flashhub/releases/latest";

const INITIAL_CHECK_DELAY: Duration = Duration::from_secs(8);
const EVENT_UPDATE_AVAILABLE: &str = "desktop-update-available";
const EVENT_UPDATER_PROGRESS: &str = "updater-progress";

/// 桌面端更新统一状态（兼容既有 `check_update` 返回字段并补充策略与状态机）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopUpdateStatus {
    pub current_version: String,
    pub mode: String, // "manual" | "auto"
    pub interval_hours: u32,
    pub available: bool,
    pub version: Option<String>,
    pub notes: Option<String>,
    pub pub_date: Option<String>,
    pub release_url: String,
    pub last_checked_at: Option<i64>,
    pub state: String, // "idle" | "checking" | "downloading" | "installing" | "failed"
    pub error: Option<String>,
}

/// 桌面端更新状态与周期调度管理器。
pub struct DesktopUpdateManager {
    status: Mutex<DesktopUpdateStatus>,
    notify: Notify,
    auto_attempted_version: Mutex<Option<String>>,
    install_in_progress: Arc<AtomicBool>,
}

struct InstallGuard {
    flag: Arc<AtomicBool>,
}

impl Drop for InstallGuard {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::Release);
    }
}

impl Default for DesktopUpdateManager {
    fn default() -> Self {
        let cfg = load_current_config().effective_update_config();
        Self::from_update_config(&cfg)
    }
}

impl DesktopUpdateManager {
    /// 使用给定更新策略构造管理器实例。
    pub fn from_update_config(cfg: &UpdateUserConfig) -> Self {
        Self {
            status: Mutex::new(DesktopUpdateStatus {
                current_version: current_version_string(),
                mode: cfg.mode.clone(),
                interval_hours: cfg.interval_hours,
                available: false,
                version: None,
                notes: None,
                pub_date: None,
                release_url: RELEASE_URL.to_string(),
                last_checked_at: None,
                state: "idle".to_string(),
                error: None,
            }),
            notify: Notify::new(),
            auto_attempted_version: Mutex::new(None),
            install_in_progress: Arc::new(AtomicBool::new(false)),
        }
    }

    /// 获取当前更新状态快照。
    pub async fn status_snapshot(&self) -> DesktopUpdateStatus {
        self.status.lock().await.clone()
    }

    /// 同步配置到运行态并立即唤醒后台调度器重算等待周期。
    pub async fn apply_config(&self, cfg: &UpdateUserConfig) -> DesktopUpdateStatus {
        let updated = {
            let mut st = self.status.lock().await;
            st.mode = cfg.mode.clone();
            st.interval_hours = cfg.interval_hours;
            st.clone()
        };
        self.notify.notify_one();
        updated
    }

    async fn interval_duration(&self) -> Duration {
        let hours = self.status.lock().await.interval_hours.max(1);
        Duration::from_secs(u64::from(hours) * 3600)
    }

    fn try_begin_install(&self) -> Option<InstallGuard> {
        self.install_in_progress
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| InstallGuard {
                flag: Arc::clone(&self.install_in_progress),
            })
    }

    fn is_install_in_progress(&self) -> bool {
        self.install_in_progress.load(Ordering::Acquire)
    }

    async fn set_state(&self, state: &str, error: Option<String>) -> DesktopUpdateStatus {
        let mut st = self.status.lock().await;
        st.state = state.to_string();
        st.error = error;
        st.clone()
    }

    async fn should_attempt_auto_install(&self, version: &str) -> bool {
        let guard = self.auto_attempted_version.lock().await;
        guard.as_deref() != Some(version)
    }

    async fn mark_auto_attempted(&self, version: String) {
        *self.auto_attempted_version.lock().await = Some(version);
    }
}

fn current_version_string() -> String {
    flash_hub_core::VERSION.to_string()
}

/// 返回当前桌面端应用版本号。
#[tauri::command]
pub fn get_app_version() -> String {
    current_version_string()
}

fn update_tray_tooltip(app: &tauri::AppHandle, available: bool, version: Option<&str>) {
    let Some(tray) = app.tray_by_id("main") else {
        return;
    };
    if available && let Some(ver) = version {
        let _ = tray.set_tooltip(Some(&format!("FlashHub 消息中枢（发现新版本 v{ver}）")));
    } else {
        let _ = tray.set_tooltip(Some("FlashHub 消息中枢"));
    }
}

async fn perform_check_raw(
    app: &tauri::AppHandle,
    manager: &DesktopUpdateManager,
) -> (DesktopUpdateStatus, Option<tauri_plugin_updater::Update>) {
    let cfg = load_current_config().effective_update_config();
    {
        let mut st = manager.status.lock().await;
        st.current_version = current_version_string();
        st.mode = cfg.mode;
        st.interval_hours = cfg.interval_hours;
        st.state = "checking".to_string();
        st.error = None;
    }

    let updater = match app.updater() {
        Ok(u) => u,
        Err(e) => {
            let mut st = manager.status.lock().await;
            st.available = false;
            st.version = None;
            st.notes = None;
            st.pub_date = None;
            st.last_checked_at = Some(now_ms());
            st.state = "failed".to_string();
            st.error = Some(format!("初始化更新器失败: {e}"));
            return (st.clone(), None);
        }
    };

    match updater.check().await {
        Ok(Some(update)) => {
            if manager.is_install_in_progress() {
                return (manager.status_snapshot().await, None);
            }
            let pub_date = update
                .raw_json
                .get("pub_date")
                .and_then(|v| v.as_str())
                .map(ToString::to_string)
                .or_else(|| update.date.map(|d| d.to_string()));
            let mut st = manager.status.lock().await;
            st.current_version = update.current_version.clone();
            st.available = true;
            st.version = Some(update.version.clone());
            st.notes = update.body.clone();
            st.pub_date = pub_date;
            st.release_url = RELEASE_URL.to_string();
            st.last_checked_at = Some(now_ms());
            st.state = "idle".to_string();
            st.error = None;
            (st.clone(), Some(update))
        }
        Ok(None) => {
            if manager.is_install_in_progress() {
                return (manager.status_snapshot().await, None);
            }
            let mut st = manager.status.lock().await;
            st.current_version = current_version_string();
            st.available = false;
            st.version = None;
            st.notes = None;
            st.pub_date = None;
            st.release_url = RELEASE_URL.to_string();
            st.last_checked_at = Some(now_ms());
            st.state = "idle".to_string();
            st.error = None;
            (st.clone(), None)
        }
        Err(e) => {
            if manager.is_install_in_progress() {
                return (manager.status_snapshot().await, None);
            }
            let mut st = manager.status.lock().await;
            st.available = false;
            st.version = None;
            st.notes = None;
            st.pub_date = None;
            st.last_checked_at = Some(now_ms());
            st.state = "failed".to_string();
            st.error = Some(format!("检查更新失败: {e}"));
            (st.clone(), None)
        }
    }
}

async fn download_and_install_update(
    app: &tauri::AppHandle,
    manager: &DesktopUpdateManager,
    update: tauri_plugin_updater::Update,
) -> Result<(), String> {
    manager.set_state("downloading", None).await;

    let mut downloaded: u64 = 0;
    let emitter = app.clone();
    let finish_handle = app.clone();
    let res = update
        .download_and_install(
            |chunk_length, content_length| {
                downloaded = downloaded.saturating_add(chunk_length as u64);
                let _ = emitter.emit(
                    EVENT_UPDATER_PROGRESS,
                    serde_json::json!({
                        "downloaded": downloaded,
                        "total": content_length,
                    }),
                );
            },
            move || {
                if let Some(mgr) = finish_handle.try_state::<DesktopUpdateManager>()
                    && let Ok(mut st) = mgr.status.try_lock()
                {
                    st.state = "installing".to_string();
                }
            },
        )
        .await;

    match res {
        Ok(()) => {
            manager.set_state("installing", None).await;
            app.restart();
        }
        Err(e) => {
            let msg = format!("下载并安装更新失败: {e}");
            manager.set_state("failed", Some(msg.clone())).await;
            Err(msg)
        }
    }
}

/// 手动触发一次检查并同步托盘 tooltip 与前端提示事件。
pub async fn run_manual_check(
    app: &tauri::AppHandle,
    manager: &DesktopUpdateManager,
) -> DesktopUpdateStatus {
    if manager.is_install_in_progress() {
        return manager.status_snapshot().await;
    }

    let (status, _) = perform_check_raw(app, manager).await;
    if manager.is_install_in_progress() {
        return status;
    }
    if status.available {
        update_tray_tooltip(app, true, status.version.as_deref());
        if status.mode == "manual" {
            let _ = app.emit(EVENT_UPDATE_AVAILABLE, &status);
        }
    } else if status.error.is_none() {
        update_tray_tooltip(app, false, None);
    }
    status
}

async fn run_scheduled_check(app: &tauri::AppHandle, manager: &DesktopUpdateManager) {
    if manager.is_install_in_progress() {
        return;
    }

    let (status, found_update) = perform_check_raw(app, manager).await;
    if manager.is_install_in_progress() {
        return;
    }
    if !status.available {
        if status.error.is_none() {
            update_tray_tooltip(app, false, None);
        }
        return;
    }

    update_tray_tooltip(app, true, status.version.as_deref());

    if status.mode == "manual" {
        let _ = app.emit(EVENT_UPDATE_AVAILABLE, &status);
        return;
    }

    if status.mode == "auto"
        && let Some(update) = found_update
        && let Some(ver) = status.version.as_deref()
        && manager.should_attempt_auto_install(ver).await
    {
        let Some(_guard) = manager.try_begin_install() else {
            return;
        };
        manager.mark_auto_attempted(ver.to_string()).await;
        if download_and_install_update(app, manager, update)
            .await
            .is_err()
        {
            let failed_status = manager.status_snapshot().await;
            let _ = app.emit(EVENT_UPDATE_AVAILABLE, &failed_status);
        }
    }
}

/// 启动后台周期更新检查循环（首次延迟 8 秒，配置变更立即唤醒重算周期）。
pub fn spawn_update_loop(app: tauri::AppHandle) {
    tauri::async_runtime::spawn(async move {
        let manager = app.state::<DesktopUpdateManager>();
        tokio::select! {
            _ = tokio::time::sleep(INITIAL_CHECK_DELAY) => {}
            _ = manager.notify.notified() => {}
        }

        loop {
            run_scheduled_check(&app, &manager).await;

            let last_tick = tokio::time::Instant::now();
            loop {
                let interval = manager.interval_duration().await;
                let elapsed = last_tick.elapsed();
                if elapsed >= interval {
                    break;
                }
                let remaining = interval - elapsed;
                tokio::select! {
                    _ = tokio::time::sleep(remaining) => break,
                    _ = manager.notify.notified() => continue,
                }
            }
        }
    });
}

/// 获取当前桌面端更新状态与策略配置。
#[tauri::command]
pub async fn get_update_status(
    manager: State<'_, DesktopUpdateManager>,
) -> Result<DesktopUpdateStatus, String> {
    Ok(manager.status_snapshot().await)
}

/// 保存更新策略配置，原子写入 `desktop.json` 并立即唤醒调度器重算周期。
#[tauri::command]
pub async fn save_update_config(
    config: UpdateUserConfig,
    manager: State<'_, DesktopUpdateManager>,
    app: tauri::AppHandle,
) -> Result<DesktopUpdateStatus, String> {
    let validated = validate_update_config(&config)?;
    let mut desktop_cfg = load_current_config();
    desktop_cfg.update = validated.clone();
    save_current_config(&desktop_cfg)?;

    let status = manager.apply_config(&validated).await;
    if status.available {
        update_tray_tooltip(&app, true, status.version.as_deref());
    }
    Ok(status)
}

/// 前端调用的手动检查更新命令。
#[tauri::command]
pub async fn check_update(
    app: tauri::AppHandle,
    manager: State<'_, DesktopUpdateManager>,
) -> Result<DesktopUpdateStatus, String> {
    Ok(run_manual_check(&app, &manager).await)
}

/// 下载并安装更新，同时向前端推送 `updater-progress` 进度事件，完成后重启应用。
#[tauri::command]
pub async fn install_update(
    app: tauri::AppHandle,
    manager: State<'_, DesktopUpdateManager>,
) -> Result<(), String> {
    let _install_guard = manager
        .try_begin_install()
        .ok_or_else(|| "正在检查或安装更新，请稍候".to_string())?;

    manager.set_state("checking", None).await;
    let updater = match app.updater() {
        Ok(u) => u,
        Err(e) => {
            let msg = format!("初始化更新器失败: {e}");
            manager.set_state("failed", Some(msg.clone())).await;
            return Err(msg);
        }
    };

    let update = match updater.check().await {
        Ok(Some(u)) => u,
        Ok(None) => {
            let mut st = manager.status.lock().await;
            st.current_version = current_version_string();
            st.available = false;
            st.version = None;
            st.notes = None;
            st.pub_date = None;
            st.last_checked_at = Some(now_ms());
            st.state = "idle".to_string();
            st.error = None;
            drop(st);
            update_tray_tooltip(&app, false, None);
            return Err("当前已是最新版本".to_string());
        }
        Err(e) => {
            let msg = format!("获取更新信息失败: {e}");
            let mut st = manager.status.lock().await;
            st.last_checked_at = Some(now_ms());
            st.state = "failed".to_string();
            st.error = Some(msg.clone());
            return Err(msg);
        }
    };

    let pub_date = update
        .raw_json
        .get("pub_date")
        .and_then(|v| v.as_str())
        .map(ToString::to_string)
        .or_else(|| update.date.map(|d| d.to_string()));
    {
        let mut st = manager.status.lock().await;
        st.current_version = update.current_version.clone();
        st.available = true;
        st.version = Some(update.version.clone());
        st.notes = update.body.clone();
        st.pub_date = pub_date;
        st.last_checked_at = Some(now_ms());
    }

    download_and_install_update(&app, &manager, update).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn manager_initializes_from_config_and_updates_on_apply() {
        let mgr = DesktopUpdateManager::from_update_config(&UpdateUserConfig {
            mode: "manual".into(),
            interval_hours: 24,
        });
        let init = mgr.status_snapshot().await;
        assert_eq!(init.mode, "manual");
        assert_eq!(init.interval_hours, 24);
        assert_eq!(init.state, "idle");
        assert!(!init.available);
        assert_eq!(init.release_url, RELEASE_URL);
        assert_eq!(
            mgr.interval_duration().await,
            Duration::from_secs(24 * 3600)
        );

        let next = mgr
            .apply_config(&UpdateUserConfig {
                mode: "auto".into(),
                interval_hours: 6,
            })
            .await;
        assert_eq!(next.mode, "auto");
        assert_eq!(next.interval_hours, 6);
        assert_eq!(mgr.interval_duration().await, Duration::from_secs(6 * 3600));
    }

    #[tokio::test]
    async fn auto_attempted_version_prevents_repeated_auto_install_on_same_version() {
        let mgr = DesktopUpdateManager::from_update_config(&UpdateUserConfig {
            mode: "auto".into(),
            interval_hours: 1,
        });
        assert!(mgr.should_attempt_auto_install("0.2.2").await);
        mgr.mark_auto_attempted("0.2.2".into()).await;
        assert!(!mgr.should_attempt_auto_install("0.2.2").await);
        assert!(mgr.should_attempt_auto_install("0.2.3").await);
    }

    #[test]
    fn desktop_update_status_serializes_expected_contract_fields() {
        let st = DesktopUpdateStatus {
            current_version: "0.2.1".into(),
            mode: "manual".into(),
            interval_hours: 24,
            available: true,
            version: Some("0.2.2".into()),
            notes: Some("bugfix".into()),
            pub_date: Some("2026-12-08T00:00:00Z".into()),
            release_url: RELEASE_URL.into(),
            last_checked_at: Some(1_760_000_000_000),
            state: "idle".into(),
            error: None,
        };
        let val = serde_json::to_value(&st).unwrap();
        for key in [
            "current_version",
            "mode",
            "interval_hours",
            "available",
            "version",
            "notes",
            "pub_date",
            "release_url",
            "last_checked_at",
            "state",
            "error",
        ] {
            assert!(val.get(key).is_some(), "missing field {key}");
        }
    }

    #[tokio::test]
    async fn install_guard_prevents_concurrent_reentry_and_releases_on_drop() {
        let mgr = DesktopUpdateManager::from_update_config(&UpdateUserConfig::default());
        assert!(!mgr.is_install_in_progress());

        let guard1 = mgr.try_begin_install();
        assert!(guard1.is_some());
        assert!(mgr.is_install_in_progress());

        // 模拟 checking 阶段并发重入：第二路必须立即被原子拒绝
        assert!(mgr.try_begin_install().is_none());

        drop(guard1);
        assert!(!mgr.is_install_in_progress());

        // 模拟早退/失败路径结束后可正常再次发起
        async fn simulated_failing_install(mgr: &DesktopUpdateManager) -> Result<(), &'static str> {
            let _guard = mgr.try_begin_install().ok_or("busy")?;
            mgr.set_state("checking", None).await;
            mgr.set_state("failed", Some("network error".into())).await;
            Err("network error")
        }

        assert_eq!(simulated_failing_install(&mgr).await, Err("network error"));
        assert!(!mgr.is_install_in_progress());
        assert!(mgr.try_begin_install().is_some());
    }
}
