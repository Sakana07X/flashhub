//! FlashHub 桌面端：Tauri 2 壳。窗口加载远程面板，常驻托盘，关窗不退出。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;

use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Manager, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt};

const DEFAULT_SERVER: &str = "https://flashhub.example.com:18447/";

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
        ));

    builder = builder.setup(|app| {
        let url = server_url();
        let parsed = tauri::Url::parse(&url)?;
        let win = WebviewWindowBuilder::new(app, "main", WebviewUrl::External(parsed))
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
                    if let Some(win) = app.get_webview_window("main") {
                        let _ = win.eval("location.reload()");
                    }
                    show_window(app);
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

    builder
        .run(tauri::generate_context!())
        .expect("FlashHub desktop 启动失败");
}
