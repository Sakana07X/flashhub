//! im-hub 桌面端：Tauri 2 壳，窗口加载面板地址（可从 %APPDATA%\\im-hub\\desktop.json 覆盖）。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;

const DEFAULT_SERVER: &str = "https://flashhub.example.com:18447/";

fn config_path() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from))?;
    Some(base.join("im-hub").join("desktop.json"))
}

/// 优先读配置文件里的 server，读不到就用打包时的默认地址。
fn server_url() -> String {
    let fallback = DEFAULT_SERVER.trim_end_matches('/').to_string();
    let Some(path) = config_path() else {
        return fallback;
    };
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return fallback;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return fallback;
    };
    value
        .get("server")
        .and_then(|s| s.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.trim_end_matches('/').to_string())
        .unwrap_or(fallback)
}

fn main() {
    tauri::Builder::default()
        .setup(|app| {
            let url = server_url();
            let parsed = tauri::Url::parse(&url)?;
            tauri::WebviewWindowBuilder::new(app, "main", tauri::WebviewUrl::External(parsed))
                .title("im-hub 消息中枢")
                .inner_size(1120.0, 760.0)
                .min_inner_size(900.0, 600.0)
                .center()
                .theme(Some(tauri::Theme::Dark))
                .build()?;
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("im-hub desktop 启动失败");
}
