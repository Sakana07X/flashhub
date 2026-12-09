//! FlashHub 桌面端：Tauri 2 壳。
//! 支持首次服务器引导、精确源动态授权、离线回落、内嵌 QQ Relay 托管、自动更新与常驻托盘。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod collectors;
mod config;
mod offline;
mod updater;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use collectors::CollectorManager;
use config::{DesktopPublicConfig, NotificationUserConfig};
use offline::{OfflineSnapshot, ServerProbeResult};
use tauri::ipc::CapabilityBuilder;
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Manager, RunEvent, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt};
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_window_state::StateFlags;

const STARTUP_PROBE_TIMEOUT: Duration = Duration::from_millis(1500);
const GITHUB_RELEASES_PREFIX: &str = "https://github.com/Sakana07X/flashhub/";
const MAX_NOTIFICATION_TITLE_CHARS: usize = 120;
const MAX_NOTIFICATION_BODY_CHARS: usize = 400;

/// 仅授权经 Rust 封装的桌面能力与事件监听，绝不向远程页裸露原始 updater/process/fs/shell 插件权限。
const REMOTE_DESKTOP_PERMISSIONS: &[&str] = &[
    "core:event:allow-listen",
    "core:event:allow-unlisten",
    "allow-save-offline-cache",
    "allow-load-offline-cache",
    "allow-reconnect-server",
    "allow-get-server-url",
    "allow-get-desktop-config",
    "allow-test-server-url",
    "allow-save-server-url",
    "allow-open-server-setup",
    "allow-open-external-url",
    "allow-get-app-version",
    "allow-get-update-status",
    "allow-save-update-config",
    "allow-check-update",
    "allow-install-update",
    "allow-get-collectors-status",
    "allow-save-collector-config",
    "allow-start-qq-relay",
    "allow-stop-qq-relay",
    "allow-probe-wx-bridge",
    "allow-get-collector-logs",
    "allow-save-onebot-instance",
    "allow-delete-onebot-instance",
    "allow-start-onebot-instance",
    "allow-stop-onebot-instance",
    "allow-get-onebot-logs",
    "allow-save-wechat-config",
    "allow-start-wechat-collector",
    "allow-stop-wechat-collector",
    "allow-rescan-wechat-keys",
    "allow-get-wechat-logs",
    "allow-sync-session-token",
    "allow-capture-wechat-media-key",
    "allow-save-notification-config",
    "allow-send-desktop-notification",
    "allow-window-start-dragging",
    "allow-window-minimize",
    "allow-window-toggle-maximize",
    "allow-window-is-maximized",
    "allow-window-close",
    "allow-set-window-theme",
];

#[derive(Default)]
struct RegisteredOrigins(Mutex<HashSet<String>>);

fn remote_origin_pattern(url: &tauri::Url) -> Option<String> {
    if !matches!(url.scheme(), "http" | "https") || !url.has_host() {
        return None;
    }
    let origin = url.origin().ascii_serialization();
    if origin == "null" { None } else { Some(origin) }
}

/// 仅对已配置的精确 `server` origin 动态授权受控桌面命令，不使用 `https://*` 等通配权限。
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
    let cap_id = format!("remote-desktop-cap-{}", guard.len());
    drop(guard);

    let mut builder = CapabilityBuilder::new(cap_id)
        .local(false)
        .remote(origin)
        .window("main");
    for perm in REMOTE_DESKTOP_PERMISSIONS {
        builder = builder.permission(*perm);
    }
    app.add_capability(builder)
}

fn local_app_url(app: &tauri::AppHandle, relative: &str) -> Option<tauri::Url> {
    if tauri::is_dev()
        && let Some(dev_url) = app.config().build.dev_url.as_ref()
    {
        return dev_url.join(relative).ok();
    }
    if let Some(tauri::utils::config::FrontendDist::Url(dist_url)) =
        app.config().build.frontend_dist.as_ref()
    {
        return dist_url.join(relative).ok();
    }
    let base = if cfg!(target_os = "windows") {
        format!("http://tauri.localhost/{relative}")
    } else {
        format!("tauri://localhost/{relative}")
    };
    tauri::Url::parse(&base).ok()
}

fn offline_app_url(app: &tauri::AppHandle) -> Option<tauri::Url> {
    local_app_url(app, "index.html?offline=1")
}

fn setup_app_url(app: &tauri::AppHandle) -> Option<tauri::Url> {
    local_app_url(app, "index.html?setup=1")
}

/// 严格白名单校验外部链接：仅允许 `https://github.com/Sakana07X/flashhub/` 前缀或已配置的精确 `server` origin。
pub(crate) fn is_allowed_external_url(raw: &str, configured_server: Option<&str>) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let Ok(target) = tauri::Url::parse(trimmed) else {
        return false;
    };
    if !target.username().is_empty() || target.password().is_some() {
        return false;
    }

    if target.scheme() == "https"
        && target.host_str() == Some("github.com")
        && target.as_str().starts_with(GITHUB_RELEASES_PREFIX)
    {
        return true;
    }

    let Some(server) = configured_server else {
        return false;
    };
    let Ok(server_url) = tauri::Url::parse(server) else {
        return false;
    };
    match (
        remote_origin_pattern(&target),
        remote_origin_pattern(&server_url),
    ) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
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
fn get_desktop_config() -> DesktopPublicConfig {
    config::load_current_config().to_public()
}

#[tauri::command]
async fn test_server_url(url: String) -> ServerProbeResult {
    offline::probe_server_detail(&url, offline::PROBE_DETAIL_TIMEOUT).await
}

#[tauri::command]
async fn save_server_url(app: tauri::AppHandle, url: String) -> Result<String, String> {
    let normalized = config::normalize_server_url(&url)?;
    config::update_current_config(|cfg| {
        cfg.server = Some(normalized.clone());
        if !cfg.is_server_configured() {
            return Err("不能使用示例占位地址，请填写实际 FlashHub 服务器地址".to_string());
        }
        Ok(())
    })?;

    let login_target = format!("{normalized}/login");
    let parsed = tauri::Url::parse(&login_target).map_err(|e| format!("无效的服务器地址: {e}"))?;
    ensure_remote_capability(&app, &parsed).map_err(|e| format!("注册远程权限失败: {e}"))?;

    if let Some(win) = app.get_webview_window("main") {
        win.navigate(parsed)
            .map_err(|e| format!("导航到登录页失败: {e}"))?;
    }
    Ok(normalized)
}

#[tauri::command]
fn open_server_setup(app: tauri::AppHandle) -> Result<(), String> {
    let target = setup_app_url(&app).ok_or_else(|| "无法构造引导页地址".to_string())?;
    if let Some(win) = app.get_webview_window("main") {
        win.navigate(target)
            .map_err(|e| format!("打开引导页失败: {e}"))?;
    }
    show_window(&app);
    Ok(())
}

#[tauri::command]
async fn reconnect_server(app: tauri::AppHandle) -> Result<bool, String> {
    let cfg = config::load_current_config();
    let Some(url) = cfg.effective_server() else {
        return Ok(false);
    };
    if !offline::probe_health(&url, offline::HEALTH_TIMEOUT).await {
        return Ok(false);
    }

    let target = format!("{url}/app/feed");
    let parsed = tauri::Url::parse(&target).map_err(|e| format!("无效的服务器地址: {e}"))?;
    ensure_remote_capability(&app, &parsed).map_err(|e| format!("注册远程权限失败: {e}"))?;

    if let Some(win) = app.get_webview_window("main") {
        win.navigate(parsed)
            .map_err(|e| format!("导航到服务器失败: {e}"))?;
    }
    Ok(true)
}

#[tauri::command]
fn get_server_url() -> String {
    config::load_current_config()
        .effective_server()
        .unwrap_or_default()
}

fn sanitize_notification_text(raw: &str, max_chars: usize) -> String {
    raw.chars()
        .map(|c| {
            if c == '\n' || c == '\r' || c == '\t' {
                ' '
            } else {
                c
            }
        })
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .chars()
        .take(max_chars)
        .collect()
}

#[tauri::command]
fn save_notification_config(config: NotificationUserConfig) -> Result<DesktopPublicConfig, String> {
    config::update_current_config(|cfg| {
        cfg.notifications = config;
        Ok(cfg.to_public())
    })
}

#[tauri::command]
fn send_desktop_notification(
    app: tauri::AppHandle,
    title: String,
    body: String,
) -> Result<bool, String> {
    let cfg = config::load_current_config();
    if !cfg.notifications.enabled {
        return Ok(false);
    }

    let clean_title = sanitize_notification_text(&title, MAX_NOTIFICATION_TITLE_CHARS);
    if clean_title.is_empty() {
        return Err("通知标题不能为空".to_string());
    }
    let clean_body = sanitize_notification_text(&body, MAX_NOTIFICATION_BODY_CHARS);

    let mut builder = app.notification().builder().title(&clean_title);
    if !clean_body.is_empty() {
        builder = builder.body(&clean_body);
    }
    builder
        .show()
        .map_err(|e| format!("发送系统通知失败: {e}"))?;
    Ok(true)
}

#[tauri::command]
fn open_external_url(url: String) -> Result<(), String> {
    let cfg = config::load_current_config();
    let server = cfg.effective_server();
    if !is_allowed_external_url(&url, server.as_deref()) {
        return Err("该链接不在桌面端允许打开的外部地址白名单内".to_string());
    }
    let parsed = tauri::Url::parse(url.trim()).map_err(|e| format!("外部链接格式无效: {e}"))?;
    open_in_browser(parsed.as_str())
}

/// 统一取 `main` 窗口句柄：无边框自绘顶栏的全部窗口操作都只允许作用于主窗口。
fn main_window(app: &tauri::AppHandle) -> Result<tauri::WebviewWindow, String> {
    app.get_webview_window("main")
        .ok_or_else(|| "未找到主窗口".to_string())
}

#[tauri::command]
fn window_start_dragging(app: tauri::AppHandle) -> Result<(), String> {
    let win = main_window(&app)?;
    win.start_dragging()
        .map_err(|e| format!("拖动窗口失败: {e}"))
}

#[tauri::command]
fn window_minimize(app: tauri::AppHandle) -> Result<(), String> {
    let win = main_window(&app)?;
    win.minimize().map_err(|e| format!("最小化窗口失败: {e}"))
}

#[tauri::command]
fn window_toggle_maximize(app: tauri::AppHandle) -> Result<bool, String> {
    let win = main_window(&app)?;
    if win
        .is_maximized()
        .map_err(|e| format!("读取窗口最大化状态失败: {e}"))?
    {
        win.unmaximize().map_err(|e| format!("还原窗口失败: {e}"))?;
        Ok(false)
    } else {
        win.maximize().map_err(|e| format!("最大化窗口失败: {e}"))?;
        Ok(true)
    }
}

#[tauri::command]
fn window_is_maximized(app: tauri::AppHandle) -> Result<bool, String> {
    let win = main_window(&app)?;
    win.is_maximized()
        .map_err(|e| format!("读取窗口最大化状态失败: {e}"))
}

#[tauri::command]
fn window_close(app: tauri::AppHandle) -> Result<(), String> {
    let win = main_window(&app)?;
    // 与 `CloseRequested` 行为一致：收进托盘常驻，而不是结束进程。
    win.hide().map_err(|e| format!("收起窗口到托盘失败: {e}"))
}

/// 解析前端传来的窗口主题值：`light` / `dark` 映射到具体主题，`system` 表示跟随系统。
fn parse_window_theme(raw: &str) -> Result<Option<tauri::Theme>, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "light" => Ok(Some(tauri::Theme::Light)),
        "dark" => Ok(Some(tauri::Theme::Dark)),
        "system" => Ok(None),
        _ => Err("窗口主题仅允许 light / dark / system".to_string()),
    }
}

#[tauri::command]
fn set_window_theme(app: tauri::AppHandle, theme: String) -> Result<(), String> {
    let parsed = parse_window_theme(&theme)?;
    let win = main_window(&app)?;
    win.set_theme(parsed)
        .map_err(|e| format!("设置窗口主题失败: {e}"))
}

async fn reload_panel(app: tauri::AppHandle) {
    let cfg = config::load_current_config();
    let Some(win) = app.get_webview_window("main") else {
        return;
    };

    let Some(url) = cfg.effective_server() else {
        if let Some(target) = setup_app_url(&app) {
            let _ = win.navigate(target);
        }
        return;
    };

    let online = offline::probe_health(&url, offline::HEALTH_TIMEOUT).await;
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

fn open_in_browser(url: &str) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    let res = std::process::Command::new("rundll32.exe")
        .args(["url.dll,FileProtocolHandler", url])
        .spawn();
    #[cfg(target_os = "macos")]
    let res = std::process::Command::new("open").arg(url).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let res = std::process::Command::new("xdg-open").arg(url).spawn();
    res.map(|_| ()).map_err(|e| format!("拉起浏览器失败: {e}"))
}

fn main() {
    let minimized = std::env::args().any(|a| a == "--minimized");

    let mut builder = tauri::Builder::default();

    // 单实例：重复双击只把已有窗口提到前台，不会开出第二个进程抢 localStorage / 会话
    builder = builder.plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
        show_window(app);
    }));

    builder = builder
        .plugin(
            // 同时剥离 VISIBLE 与 DECORATIONS：前者保证 `--minimized` 静默进托盘，
            // 后者防止从旧版升级时把 `decorations: true` 恢复回来，重新拉出原生黑色边框。
            tauri_plugin_window_state::Builder::default()
                .with_state_flags(
                    StateFlags::all()
                        .difference(StateFlags::VISIBLE)
                        .difference(StateFlags::DECORATIONS),
                )
                .build(),
        )
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            Some(vec!["--minimized"]),
        ))
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_notification::init())
        .manage(RegisteredOrigins::default())
        .manage(CollectorManager::default())
        .manage(updater::DesktopUpdateManager::default())
        .invoke_handler(tauri::generate_handler![
            save_offline_cache,
            load_offline_cache,
            reconnect_server,
            get_server_url,
            get_desktop_config,
            test_server_url,
            save_server_url,
            open_server_setup,
            open_external_url,
            updater::get_app_version,
            updater::get_update_status,
            updater::save_update_config,
            updater::check_update,
            updater::install_update,
            collectors::get_collectors_status,
            collectors::save_collector_config,
            collectors::start_qq_relay,
            collectors::stop_qq_relay,
            collectors::probe_wx_bridge,
            collectors::get_collector_logs,
            collectors::save_onebot_instance,
            collectors::delete_onebot_instance,
            collectors::start_onebot_instance,
            collectors::stop_onebot_instance,
            collectors::get_onebot_logs,
            collectors::save_wechat_config,
            collectors::start_wechat_collector,
            collectors::stop_wechat_collector,
            collectors::rescan_wechat_keys,
            collectors::get_wechat_logs,
            collectors::sync_session_token,
            collectors::capture_wechat_media_key,
            save_notification_config,
            send_desktop_notification,
            window_start_dragging,
            window_minimize,
            window_toggle_maximize,
            window_is_maximized,
            window_close,
            set_window_theme,
        ]);

    builder = builder.setup(move |app| {
        // 最早的启动动作：旧版把运行时数据写在 NSIS 安装目录里，先把它们无损搬到独立的
        // `%LOCALAPPDATA%\flashhub-data`，再让采集器与离线缓存读写新目录。
        offline::migrate_legacy_local_data_dir();

        let cfg = config::load_current_config();
        let configured_server = cfg.effective_server();

        if let Some(ref server) = configured_server
            && let Ok(parsed) = tauri::Url::parse(server)
        {
            ensure_remote_capability(app.handle(), &parsed)?;
        }

        // 未配置时 0ms 直开引导页；已配置时先建隐藏窗口异步探活再导航展示，避免启动卡顿或白屏
        let (initial_url, initial_visible) = if configured_server.is_some() {
            (
                WebviewUrl::App(PathBuf::from("index.html?offline=1")),
                false,
            )
        } else {
            (
                WebviewUrl::App(PathBuf::from("index.html?setup=1")),
                !minimized,
            )
        };

        let win = WebviewWindowBuilder::new(app, "main", initial_url)
            .title("FlashHub 消息中枢")
            .inner_size(1120.0, 760.0)
            .min_inner_size(900.0, 600.0)
            .center()
            .visible(initial_visible)
            // 无边框自绘顶栏：让 WebGL2 极光与 Liquid Glass 一直铺到窗口顶边。
            // 不再锁定 `.theme(Dark)`，浅/深/系统主题由前端通过 `set_window_theme` 同步。
            .decorations(false)
            .shadow(true)
            .resizable(true)
            .build()?;

        // 点关闭按钮收进托盘：消息中枢要常驻，关窗不等于退出
        let close_handle = win.clone();
        win.on_window_event(move |event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = close_handle.hide();
            }
        });

        let autostart_on = app.autolaunch().is_enabled().unwrap_or(false);
        let show_item = MenuItem::with_id(app, "show", "显示主窗口", true, None::<&str>)?;
        let switch_item = MenuItem::with_id(app, "setup", "切换服务器…", true, None::<&str>)?;
        let reload_item = MenuItem::with_id(app, "reload", "重新加载面板", true, None::<&str>)?;
        let browser_item = MenuItem::with_id(app, "browser", "在浏览器中打开", true, None::<&str>)?;
        let update_item = MenuItem::with_id(app, "update", "检查更新…", true, None::<&str>)?;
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
                &switch_item,
                &reload_item,
                &browser_item,
                &update_item,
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
                "setup" => {
                    let _ = open_server_setup(app.clone());
                }
                "reload" => {
                    show_window(app);
                    let handle = app.clone();
                    tauri::async_runtime::spawn(reload_panel(handle));
                }
                "browser" => {
                    let cfg = config::load_current_config();
                    if let Some(server) = cfg.effective_server() {
                        let _ = open_in_browser(&server);
                    } else {
                        let _ = open_server_setup(app.clone());
                    }
                }
                "update" => {
                    show_window(app);
                    let handle = app.clone();
                    tauri::async_runtime::spawn(async move {
                        let cfg = config::load_current_config();
                        if let Some(server) = cfg.effective_server()
                            && let Ok(parsed) = tauri::Url::parse(&format!("{server}/app/me"))
                        {
                            let _ = ensure_remote_capability(&handle, &parsed);
                            if let Some(win) = handle.get_webview_window("main") {
                                let _ = win.navigate(parsed);
                            }
                        } else {
                            let _ = open_server_setup(handle.clone());
                        }
                        let mgr = handle.state::<updater::DesktopUpdateManager>();
                        let _ = updater::run_manual_check(&handle, &mgr).await;
                    });
                }
                "autostart" => {
                    let manager = app.autolaunch();
                    let enabled = manager.is_enabled().unwrap_or(false);
                    let _ = if enabled {
                        manager.disable()
                    } else {
                        manager.enable()
                    };
                }
                "quit" => {
                    let handle = app.clone();
                    tauri::async_runtime::spawn(async move {
                        handle.state::<CollectorManager>().stop_all().await;
                        handle.exit(0);
                    });
                }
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

        if let Some(server) = configured_server {
            let app_handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let online = offline::probe_health(&server, STARTUP_PROBE_TIMEOUT).await;
                if online
                    && let Ok(parsed) = tauri::Url::parse(&server)
                    && ensure_remote_capability(&app_handle, &parsed).is_ok()
                    && let Some(w) = app_handle.get_webview_window("main")
                {
                    let _ = w.navigate(parsed);
                }
                if !minimized {
                    show_window(&app_handle);
                }
            });
        }

        if cfg.is_server_configured() {
            let app_handle = app.handle().clone();
            let cfg_clone = cfg.clone();
            tauri::async_runtime::spawn(async move {
                app_handle
                    .state::<CollectorManager>()
                    .start_auto_instances(&cfg_clone)
                    .await;
            });
        }

        updater::spawn_update_loop(app.handle().clone());

        Ok(())
    });

    let app = match builder.build(tauri::generate_context!()) {
        Ok(app) => app,
        Err(err) => {
            eprintln!("FlashHub desktop 构建失败: {err}");
            std::process::exit(1);
        }
    };

    app.run(|app_handle, event| {
        if let RunEvent::Exit = event {
            tauri::async_runtime::block_on(async {
                app_handle.state::<CollectorManager>().stop_all().await;
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::{
        MAX_NOTIFICATION_BODY_CHARS, MAX_NOTIFICATION_TITLE_CHARS, is_allowed_external_url,
        parse_window_theme, remote_origin_pattern, sanitize_notification_text,
    };

    #[test]
    fn parse_window_theme_accepts_light_dark_system_case_insensitively_and_rejects_others() {
        assert_eq!(
            parse_window_theme("light").expect("light 应合法"),
            Some(tauri::Theme::Light)
        );
        assert_eq!(
            parse_window_theme("dark").expect("dark 应合法"),
            Some(tauri::Theme::Dark)
        );
        assert_eq!(parse_window_theme("system").expect("system 应合法"), None);

        // 大小写不敏感 + 首尾空白容错
        assert_eq!(
            parse_window_theme("  LIGHT  ").expect("大写 light 应合法"),
            Some(tauri::Theme::Light)
        );
        assert_eq!(
            parse_window_theme("DaRk").expect("混合大小写 dark 应合法"),
            Some(tauri::Theme::Dark)
        );
        assert_eq!(
            parse_window_theme("\tSystem\r\n").expect("大写 system 应合法"),
            None
        );

        // 非法值与空串一律拒绝，绝不静默回退到某个主题
        for bad in ["", "   ", "auto", "default", "light-dark"] {
            assert!(parse_window_theme(bad).is_err(), "{bad:?} 应被拒绝");
        }
    }

    #[test]
    fn sanitize_notification_text_strips_control_chars_and_bounds_length() {
        let dirty = "\x00重要提醒\t\n\x1b[31m来自群聊\r\n";
        let clean = sanitize_notification_text(dirty, MAX_NOTIFICATION_TITLE_CHARS);
        assert!(!clean.chars().any(char::is_control));
        assert!(clean.contains("重要提醒"));
        assert!(clean.contains("来自群聊"));

        let long_body = "字".repeat(500);
        let bounded = sanitize_notification_text(&long_body, MAX_NOTIFICATION_BODY_CHARS);
        assert_eq!(bounded.chars().count(), MAX_NOTIFICATION_BODY_CHARS);
    }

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

    #[test]
    fn external_url_whitelist_allows_only_repo_prefix_or_configured_server_origin() {
        let server = Some("https://hub.example.org:8443");

        assert!(is_allowed_external_url(
            "https://github.com/Sakana07X/flashhub/releases/latest",
            server
        ));
        assert!(is_allowed_external_url(
            "https://hub.example.org:8443/app/feed",
            server
        ));

        assert!(!is_allowed_external_url(
            "https://github.com/other/repo",
            server
        ));
        assert!(!is_allowed_external_url(
            "https://github.com/Sakana07X/flashhub.evil.com/",
            server
        ));
        assert!(!is_allowed_external_url(
            "https://hub.example.org:9443/app/feed",
            server
        ));
        assert!(!is_allowed_external_url(
            "http://hub.example.org:8443/app/feed",
            server
        ));
        assert!(!is_allowed_external_url("javascript:alert(1)", server));
        assert!(!is_allowed_external_url(
            "https://user:pass@hub.example.org:8443/",
            server
        ));
        assert!(!is_allowed_external_url(
            "https://hub.example.org:8443/",
            None
        ));
    }
}
