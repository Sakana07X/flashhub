//! FlashHub 桌面端：Tauri 2 壳。启动探测健康状态，在线直连远程面板、离线回落内置离线页，常驻托盘，关窗不退出。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod offline;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Mutex;

use offline::OfflineSnapshot;
use tauri::ipc::CapabilityBuilder;
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Manager, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt};

const DEFAULT_SERVER: &str = "https://flashhub.example.com:8443/";

#[derive(Default)]
struct RegisteredOrigins(Mutex<HashSet<String>>);

fn config_path() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from))?;
    Some(base.join("flashhub").join("desktop.json"))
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

fn remote_origin_pattern(url: &tauri::Url) -> Option<String> {
    if !matches!(url.scheme(), "http" | "https") || !url.has_host() {
        return None;
    }
    let origin = url.origin().ascii_serialization();
    if origin == "null" { None } else { Some(origin) }
}

/// 仅对配置的精确 `server_url` 源开放 `save_offline_cache`，避免静态通配远程权限。
fn ensure_remote_capability(app: &tauri::AppHandle, url: &tauri::Url) -> tauri::Result<()> {
    let Some(origin) = remote_origin_pattern(url) else {
        return Ok(());
    };
    let state = app.state::<RegisteredOrigins>();
    let mut guard = state
        .0
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !guard.insert(origin.clone()) {
        return Ok(());
    }
    let cap_id = format!("remote-offline-cache-{}", guard.len());
    drop(guard);
    app.add_capability(
        CapabilityBuilder::new(cap_id)
            .local(false)
            .remote(origin)
            .window("main")
            .permission("allow-save-offline-cache"),
    )
}

fn offline_app_url(app: &tauri::AppHandle) -> Option<tauri::Url> {
    if tauri::is_dev()
        && let Some(dev_url) = app.config().build.dev_url.as_ref()
    {
        return dev_url.join("index.html?offline=1").ok();
    }
    if let Some(tauri::utils::config::FrontendDist::Url(dist_url)) =
        app.config().build.frontend_dist.as_ref()
    {
        return dist_url.join("index.html?offline=1").ok();
    }
    let base = if cfg!(target_os = "windows") {
        "http://tauri.localhost/index.html?offline=1"
    } else {
        "tauri://localhost/index.html?offline=1"
    };
    tauri::Url::parse(base).ok()
}

#[tauri::command]
fn save_offline_cache(snapshot: OfflineSnapshot) -> Result<(), String> {
    let path =
        offline::offline_cache_path().ok_or_else(|| "无法定位本地应用数据目录".to_string())?;
    offline::write_snapshot(&path, snapshot)
}

#[tauri::command]
fn load_offline_cache() -> Result<Option<OfflineSnapshot>, String> {
    let path =
        offline::offline_cache_path().ok_or_else(|| "无法定位本地应用数据目录".to_string())?;
    offline::read_snapshot(&path)
}

#[tauri::command]
async fn reconnect_server(app: tauri::AppHandle) -> Result<bool, String> {
    let url = server_url();
    if !offline::probe_health(&url, offline::HEALTH_TIMEOUT).await {
        return Ok(false);
    }

    let parsed = tauri::Url::parse(&url).map_err(|e| format!("无效的服务器地址: {e}"))?;
    ensure_remote_capability(&app, &parsed).map_err(|e| format!("注册远程权限失败: {e}"))?;

    if let Some(win) = app.get_webview_window("main") {
        win.navigate(parsed)
            .map_err(|e| format!("导航到服务器失败: {e}"))?;
    }
    Ok(true)
}

#[tauri::command]
fn get_server_url() -> String {
    server_url()
}

async fn reload_panel(app: tauri::AppHandle) {
    let url = server_url();
    let online = offline::probe_health(&url, offline::HEALTH_TIMEOUT).await;
    let Some(win) = app.get_webview_window("main") else {
        return;
    };

    if online && let Ok(parsed) = tauri::Url::parse(&url) {
        let _ = ensure_remote_capability(&app, &parsed);
        let same_origin = win
            .url()
            .ok()
            .is_some_and(|cur| cur.origin() == parsed.origin());
        if same_origin {
            let _ = win.reload();
        } else {
            let _ = win.navigate(parsed);
        }
        return;
    }

    if let Some(target) = offline_app_url(&app) {
        let already_offline = win.url().ok().is_some_and(|cur| {
            cur.origin() == target.origin() && cur.query().is_some_and(|q| q.contains("offline=1"))
        });
        if already_offline {
            let _ = win.reload();
        } else {
            let _ = win.navigate(target);
        }
    } else {
        let _ = win.reload();
    }
}

fn show_window(app: &tauri::AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.show();
        let _ = win.unminimize();
        let _ = win.set_focus();
    }
}

fn open_in_browser(url: &str) {
    #[cfg(target_os = "windows")]
    let spawned = std::process::Command::new("cmd")
        .args(["/C", "start", "", url])
        .spawn();
    #[cfg(target_os = "macos")]
    let spawned = std::process::Command::new("open").arg(url).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let spawned = std::process::Command::new("xdg-open").arg(url).spawn();
    let _ = spawned;
}

fn main() {
    let mut builder = tauri::Builder::default();

    // 单实例：重复双击只把已有窗口提到前台，不会开出第二个进程抢 localStorage / 会话
    builder = builder.plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
        show_window(app);
    }));

    builder = builder
        .plugin(tauri_plugin_window_state::Builder::default().build())
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            Some(vec!["--minimized"]),
        ))
        .manage(RegisteredOrigins::default())
        .invoke_handler(tauri::generate_handler![
            save_offline_cache,
            load_offline_cache,
            reconnect_server,
            get_server_url,
        ]);

    builder = builder.setup(|app| {
        let url = server_url();
        let parsed = tauri::Url::parse(&url).ok();
        if let Some(ref server) = parsed {
            ensure_remote_capability(app.handle(), server)?;
        }

        let online = parsed.is_some()
            && tauri::async_runtime::block_on(offline::probe_health(&url, offline::HEALTH_TIMEOUT));

        let initial_url = match (online, parsed) {
            (true, Some(server)) => WebviewUrl::External(server),
            _ => WebviewUrl::App(PathBuf::from("index.html?offline=1")),
        };

        let win = WebviewWindowBuilder::new(app, "main", initial_url)
            .title("FlashHub 消息中枢")
            .inner_size(1120.0, 760.0)
            .min_inner_size(900.0, 600.0)
            .center()
            .theme(Some(tauri::Theme::Dark))
            .build()?;

        // 点关闭按钮收进托盘：消息中枢要常驻，关窗不等于退出
        let handle = win.clone();
        win.on_window_event(move |event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = handle.hide();
            }
        });

        let autostart_on = app.autolaunch().is_enabled().unwrap_or(false);
        let show_item = MenuItem::with_id(app, "show", "显示主窗口", true, None::<&str>)?;
        let reload_item = MenuItem::with_id(app, "reload", "重新加载面板", true, None::<&str>)?;
        let browser_item = MenuItem::with_id(app, "browser", "在浏览器中打开", true, None::<&str>)?;
        let autostart_item = CheckMenuItem::with_id(
            app,
            "autostart",
            "开机启动",
            true,
            autostart_on,
            None::<&str>,
        )?;
        let quit_item = MenuItem::with_id(app, "quit", "退出 FlashHub", true, None::<&str>)?;
        let menu = Menu::with_items(
            app,
            &[
                &show_item,
                &reload_item,
                &browser_item,
                &PredefinedMenuItem::separator(app)?,
                &autostart_item,
                &PredefinedMenuItem::separator(app)?,
                &quit_item,
            ],
        )?;

        TrayIconBuilder::with_id("main")
            .icon(app.default_window_icon().cloned().ok_or("缺少窗口图标")?)
            .tooltip("FlashHub 消息中枢")
            .menu(&menu)
            .show_menu_on_left_click(false)
            .on_menu_event(|app, event| match event.id.as_ref() {
                "show" => show_window(app),
                "reload" => {
                    show_window(app);
                    let handle = app.clone();
                    tauri::async_runtime::spawn(reload_panel(handle));
                }
                "browser" => open_in_browser(&server_url()),
                "autostart" => {
                    let manager = app.autolaunch();
                    let enabled = manager.is_enabled().unwrap_or(false);
                    let _ = if enabled {
                        manager.disable()
                    } else {
                        manager.enable()
                    };
                }
                "quit" => app.exit(0),
                _ => {}
            })
            .on_tray_icon_event(|tray, event| {
                if let TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } = event
                {
                    show_window(tray.app_handle());
                }
            })
            .build(app)?;

        Ok(())
    });

    if let Err(err) = builder.run(tauri::generate_context!()) {
        eprintln!("FlashHub desktop 启动失败: {err}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::remote_origin_pattern;

    #[test]
    fn remote_origin_pattern_keeps_exact_http_origin_and_rejects_other_schemes() {
        let https_url = tauri::Url::parse("https://flashhub.example.com:8443/path?x=1").unwrap();
        assert_eq!(
            remote_origin_pattern(&https_url),
            Some("https://flashhub.example.com:8443".to_string())
        );

        let http_url = tauri::Url::parse("http://127.0.0.1:8080/").unwrap();
        assert_eq!(
            remote_origin_pattern(&http_url),
            Some("http://127.0.0.1:8080".to_string())
        );

        let file_url = tauri::Url::parse("file:///tmp/index.html").unwrap();
        assert_eq!(remote_origin_pattern(&file_url), None);
    }
}
