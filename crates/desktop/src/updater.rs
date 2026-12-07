//! 原生自动更新封装（基于 `tauri-plugin-updater` + Minisign 公钥验签）。
//!
//! 不向前端裸露原始 updater/process 插件权限，仅通过受控 IPC 命令触发检查与安装。

use serde::{Deserialize, Serialize};
use tauri::Emitter;
use tauri_plugin_updater::UpdaterExt;

/// GitHub Release 最新版本页面（用于手动下载回落）。
pub const RELEASE_URL: &str = "https://github.com/Sakana07X/flashhub/releases/latest";

/// 检查更新结果，与前端锁定字段一一对应。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateCheckResult {
    pub current_version: String,
    pub available: bool,
    pub version: Option<String>,
    pub notes: Option<String>,
    pub pub_date: Option<String>,
    pub release_url: String,
    pub error: Option<String>,
}

fn current_version_string() -> String {
    flash_hub_core::VERSION.to_string()
}

/// 返回当前桌面端应用版本号。
#[tauri::command]
pub fn get_app_version() -> String {
    current_version_string()
}

/// 内部检查更新方法；任何异常均转为可读 `error` 字符串，不 panic。
pub async fn check_update_inner(app: &tauri::AppHandle) -> UpdateCheckResult {
    let current_version = current_version_string();
    let updater = match app.updater() {
        Ok(u) => u,
        Err(e) => {
            return UpdateCheckResult {
                current_version,
                available: false,
                version: None,
                notes: None,
                pub_date: None,
                release_url: RELEASE_URL.to_string(),
                error: Some(format!("初始化更新器失败: {e}")),
            };
        }
    };

    match updater.check().await {
        Ok(Some(update)) => {
            let pub_date = update
                .raw_json
                .get("pub_date")
                .and_then(|v| v.as_str())
                .map(ToString::to_string)
                .or_else(|| update.date.map(|d| d.to_string()));
            UpdateCheckResult {
                current_version: update.current_version,
                available: true,
                version: Some(update.version),
                notes: update.body,
                pub_date,
                release_url: RELEASE_URL.to_string(),
                error: None,
            }
        }
        Ok(None) => UpdateCheckResult {
            current_version,
            available: false,
            version: None,
            notes: None,
            pub_date: None,
            release_url: RELEASE_URL.to_string(),
            error: None,
        },
        Err(e) => UpdateCheckResult {
            current_version,
            available: false,
            version: None,
            notes: None,
            pub_date: None,
            release_url: RELEASE_URL.to_string(),
            error: Some(format!("检查更新失败: {e}")),
        },
    }
}

/// 前端调用的检查更新命令。
#[tauri::command]
pub async fn check_update(app: tauri::AppHandle) -> UpdateCheckResult {
    check_update_inner(&app).await
}

/// 下载并安装更新，同时向前端推送 `updater-progress` 进度事件，完成后重启应用。
#[tauri::command]
pub async fn install_update(app: tauri::AppHandle) -> Result<(), String> {
    let updater = app
        .updater()
        .map_err(|e| format!("初始化更新器失败: {e}"))?;
    let update = updater
        .check()
        .await
        .map_err(|e| format!("获取更新信息失败: {e}"))?
        .ok_or_else(|| "当前已是最新版本".to_string())?;

    let mut downloaded: u64 = 0;
    let emitter = app.clone();
    update
        .download_and_install(
            |chunk_length, content_length| {
                downloaded = downloaded.saturating_add(chunk_length as u64);
                let _ = emitter.emit(
                    "updater-progress",
                    serde_json::json!({
                        "downloaded": downloaded,
                        "total": content_length,
                    }),
                );
            },
            || {},
        )
        .await
        .map_err(|e| format!("下载并安装更新失败: {e}"))?;

    app.restart();
}
