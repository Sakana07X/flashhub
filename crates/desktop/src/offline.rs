//! 启动健康探测、服务器详细探活与本地离线缓存读写。

use std::error::Error;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::{normalize_server_url, write_bytes_atomic};

/// 启动及重连探测 `/api/health` 的默认超时时长。
pub const HEALTH_TIMEOUT: Duration = Duration::from_secs(3);

/// 引导页测试服务器连接的默认超时时长。
pub const PROBE_DETAIL_TIMEOUT: Duration = Duration::from_secs(5);

/// 本地快照保留的重要消息与推送记录各自的最大条数。
pub const MAX_SNAPSHOT_ITEMS: usize = 200;

/// 本地离线快照文件大小上限（2 MiB）。
pub const MAX_SNAPSHOT_BYTES: usize = 2 * 1024 * 1024;

/// 桌面端本地离线缓存快照，用于跨源隔离下的离线只读展示。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OfflineSnapshot {
    pub synced_at: i64,
    #[serde(default)]
    pub important: Vec<Value>,
    #[serde(default)]
    pub pushes: Vec<Value>,
}

/// 引导页/设置页测试服务器健康检查的详细结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerProbeResult {
    pub ok: bool,
    pub normalized_url: String,
    pub version: Option<String>,
    pub llm_enabled: Option<bool>,
    pub owner_configured: Option<bool>,
    pub error: Option<String>,
}

fn error_chain_lowercase(err: &dyn Error) -> String {
    let mut parts = vec![err.to_string()];
    let mut source = err.source();
    while let Some(next) = source {
        parts.push(next.to_string());
        source = next.source();
    }
    parts.join(" | ").to_ascii_lowercase()
}

fn classify_probe_error(is_timeout: bool, is_connect: bool, chain: &str, raw_err: &str) -> String {
    if is_timeout {
        return "连接超时，请检查服务器地址或网络连通性".to_string();
    }
    if chain.contains("handshake eof")
        || chain.contains("unexpected eof")
        || chain.contains("unexpected-eof")
        || chain.contains("close_notify")
        || chain.contains("connection reset")
        || chain.contains("10054")
        || chain.contains("broken pipe")
        || chain.contains("强迫关闭")
    {
        return "TLS 握手被远端或中间网络重置，请检查域名/端口策略或代理设置，也可尝试直接连接"
            .to_string();
    }
    if chain.contains("certificate")
        || chain.contains("unknown issuer")
        || chain.contains("expired")
        || chain.contains("not valid")
        || chain.contains("invalid peer")
        || chain.contains("webpki")
        || chain.contains("cert")
    {
        return "TLS 证书校验失败，请确认服务器 HTTPS 证书有效".to_string();
    }
    if chain.contains("dns")
        || chain.contains("failed to lookup")
        || chain.contains("no such host")
        || chain.contains("could not resolve")
    {
        return "域名解析失败，请检查服务器域名拼写".to_string();
    }
    if chain.contains("refused") {
        return "连接被拒绝，请确认 FlashHub 服务端已启动且端口正确".to_string();
    }
    if is_connect {
        return "无法连接到服务器，请检查地址、端口或防火墙设置".to_string();
    }
    format!("请求服务端失败: {raw_err}")
}

fn translate_probe_error(err: &reqwest::Error) -> String {
    let chain = error_chain_lowercase(err);
    classify_probe_error(err.is_timeout(), err.is_connect(), &chain, &err.to_string())
}

/// 对输入地址做规范化并请求 `GET {url}/api/health`，解析服务元数据并翻译常见网络错误。
pub async fn probe_server_detail(raw_url: &str, timeout: Duration) -> ServerProbeResult {
    let normalized_url = match normalize_server_url(raw_url) {
        Ok(url) => url,
        Err(msg) => {
            return ServerProbeResult {
                ok: false,
                normalized_url: String::new(),
                version: None,
                llm_enabled: None,
                owner_configured: None,
                error: Some(msg),
            };
        }
    };

    let Ok(client) = reqwest::Client::builder().timeout(timeout).build() else {
        return ServerProbeResult {
            ok: false,
            normalized_url,
            version: None,
            llm_enabled: None,
            owner_configured: None,
            error: Some("初始化 HTTP 客户端失败".to_string()),
        };
    };

    let health_url = format!("{normalized_url}/api/health");
    let resp = match client.get(&health_url).send().await {
        Ok(r) => r,
        Err(e) => {
            return ServerProbeResult {
                ok: false,
                normalized_url,
                version: None,
                llm_enabled: None,
                owner_configured: None,
                error: Some(translate_probe_error(&e)),
            };
        }
    };

    let status = resp.status();
    if !status.is_success() {
        return ServerProbeResult {
            ok: false,
            normalized_url,
            version: None,
            llm_enabled: None,
            owner_configured: None,
            error: Some(format!("服务端返回异常状态码 HTTP {}", status.as_u16())),
        };
    }

    let Ok(body) = resp.json::<Value>().await else {
        return ServerProbeResult {
            ok: false,
            normalized_url,
            version: None,
            llm_enabled: None,
            owner_configured: None,
            error: Some("目标地址返回的不是有效的 FlashHub 健康检查 JSON".to_string()),
        };
    };

    if body.get("ok").and_then(Value::as_bool) != Some(true) {
        return ServerProbeResult {
            ok: false,
            normalized_url,
            version: None,
            llm_enabled: None,
            owner_configured: None,
            error: Some("目标地址未通过 FlashHub 健康检查（ok 不为 true）".to_string()),
        };
    }

    ServerProbeResult {
        ok: true,
        normalized_url,
        version: body
            .get("version")
            .and_then(Value::as_str)
            .map(ToString::to_string),
        llm_enabled: body.get("llm_enabled").and_then(Value::as_bool),
        owner_configured: body.get("owner_configured").and_then(Value::as_bool),
        error: None,
    }
}

/// 探测 `{server_url}/api/health` 是否可达。
///
/// 优先使用 `HEAD`；若服务端返回 `405 Method Not Allowed`，在剩余超时窗口内回落一次 `GET`。
pub async fn probe_health(server_url: &str, timeout: Duration) -> bool {
    let base = server_url.trim().trim_end_matches('/');
    if base.is_empty() || timeout.is_zero() {
        return false;
    }

    let Ok(client) = reqwest::Client::builder().timeout(timeout).build() else {
        return false;
    };

    let url = format!("{base}/api/health");
    let started = Instant::now();

    let Ok(resp) = client.head(&url).send().await else {
        return false;
    };

    if resp.status().is_success() {
        return true;
    }

    if resp.status() == reqwest::StatusCode::METHOD_NOT_ALLOWED {
        let remaining = timeout.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return false;
        }
        return matches!(
            client.get(&url).timeout(remaining).send().await,
            Ok(res) if res.status().is_success()
        );
    }

    false
}

/// 返回本机应用数据目录：
/// - Windows：`%LOCALAPPDATA%\flashhub-data`（与安装目录 `%LOCALAPPDATA%\flashhub` 彻底分离）
/// - Linux/macOS：`$XDG_DATA_HOME/flashhub` 或 `$HOME/.local/share/flashhub`
pub fn app_local_data_dir() -> Option<PathBuf> {
    app_local_data_dir_from(
        std::env::var_os("LOCALAPPDATA"),
        std::env::var_os("XDG_DATA_HOME"),
        std::env::var_os("HOME"),
    )
}

/// 返回本机离线缓存文件路径：`<app_local_data_dir>/offline-cache.json`。
pub fn offline_cache_path() -> Option<PathBuf> {
    app_local_data_dir().map(|d| d.join("offline-cache.json"))
}

/// SQLite 主库必须连同这两个伴随文件一起判断与迁移，避免主库与 WAL 分离。
const SQLITE_SIDECAR_SUFFIXES: [&str; 2] = ["-wal", "-shm"];

/// 把旧版 Windows 运行时数据从安装目录无损迁移到独立数据目录。
///
/// 旧版把 `wx-state.sqlite`、`wx-outbox.sqlite`、`relay*.sqlite`、`wx-work\` 与
/// `offline-cache.json` 直接写进 NSIS 安装目录 `%LOCALAPPDATA%\flashhub`，与
/// `flash-hub-desktop.exe`、`uninstall.exe` 混放。这里只搬运行时数据，安装文件原封不动。
///
/// 幂等：重复调用没有任何副作用，也绝不覆盖新目录里已有的数据；任何单项失败只打印
/// 警告，不阻断桌面端启动。
pub fn migrate_legacy_local_data_dir() {
    let Some(legacy_dir) = legacy_local_data_dir_from(std::env::var_os("LOCALAPPDATA")) else {
        return;
    };
    let Some(new_dir) = app_local_data_dir() else {
        return;
    };
    migrate_legacy_data_between(&legacy_dir, &new_dir);
}

/// 按严格白名单把 `legacy_dir` 中的 FlashHub 运行时数据迁移到 `new_dir`。
fn migrate_legacy_data_between(legacy_dir: &Path, new_dir: &Path) {
    if legacy_dir == new_dir || !legacy_dir.is_dir() {
        return;
    }

    // 单文件与工作目录：仅当目标不存在时迁移，绝不覆盖新目录里更新后的数据。
    move_entry_if_absent(
        &legacy_dir.join("offline-cache.json"),
        &new_dir.join("offline-cache.json"),
    );
    move_entry_if_absent(&legacy_dir.join("wx-work"), &new_dir.join("wx-work"));

    for db_name in legacy_sqlite_names(legacy_dir) {
        migrate_sqlite_group(legacy_dir, new_dir, &db_name);
    }
}

/// 收集待迁移的 SQLite 主库文件名：两个固定的微信库，加旧目录顶层的 `relay*.sqlite`。
fn legacy_sqlite_names(legacy_dir: &Path) -> Vec<String> {
    let mut names = vec![
        "wx-state.sqlite".to_string(),
        "wx-outbox.sqlite".to_string(),
    ];
    if let Ok(entries) = std::fs::read_dir(legacy_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if name.starts_with("relay") && name.ends_with(".sqlite") {
                names.push(name.to_string());
            }
        }
    }
    names.sort();
    names.dedup();
    names
}

/// 整组迁移一个 SQLite 主库与它存在的 `-wal` / `-shm` 伴随文件。
///
/// 新目录里已有同名主库时整组跳过：主库与 WAL 必须一起搬，绝不能只搬一半。
fn migrate_sqlite_group(legacy_dir: &Path, new_dir: &Path, db_name: &str) {
    if new_dir.join(db_name).exists() {
        return;
    }
    move_entry_if_absent(&legacy_dir.join(db_name), &new_dir.join(db_name));
    for suffix in SQLITE_SIDECAR_SUFFIXES {
        let file_name = format!("{db_name}{suffix}");
        move_entry_if_absent(&legacy_dir.join(&file_name), &new_dir.join(&file_name));
    }
}

/// 仅当源存在且目标不存在时搬运单个文件或目录，单项失败只打印警告。
fn move_entry_if_absent(from: &Path, to: &Path) {
    if !from.exists() || to.exists() {
        return;
    }
    let Some(parent) = to.parent() else {
        return;
    };
    if let Err(err) = std::fs::create_dir_all(parent) {
        eprintln!("FlashHub 创建本地数据目录失败: {err}");
        return;
    }
    if let Err(err) = move_entry(from, to) {
        eprintln!("FlashHub 迁移旧版数据 {} 失败: {err}", from.display());
    }
}

/// 优先 `std::fs::rename`（同卷瞬时完成），跨卷失败时退化为复制后删除原文件。
fn move_entry(from: &Path, to: &Path) -> std::io::Result<()> {
    if std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    if from.is_dir() {
        copy_dir_all(from, to)?;
        std::fs::remove_dir_all(from)?;
    } else {
        std::fs::copy(from, to)?;
        std::fs::remove_file(from)?;
    }
    Ok(())
}

fn copy_dir_all(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir_all(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

fn non_empty_path(val: Option<OsString>) -> Option<PathBuf> {
    val.filter(|s| !s.is_empty()).map(PathBuf::from)
}

fn app_local_data_dir_from(
    local_app_data: Option<OsString>,
    xdg_data_home: Option<OsString>,
    home: Option<OsString>,
) -> Option<PathBuf> {
    if let Some(dir) = non_empty_path(local_app_data) {
        // Windows：NSIS 默认安装目录是 `%LOCALAPPDATA%\flashhub`，运行时数据必须换个目录。
        return Some(dir.join("flashhub-data"));
    }
    if let Some(dir) = non_empty_path(xdg_data_home) {
        return Some(dir.join("flashhub"));
    }
    non_empty_path(home).map(|h| h.join(".local").join("share").join("flashhub"))
}

/// 旧版 Windows 运行时数据目录：`<LOCALAPPDATA>\flashhub`，与 NSIS 安装目录重合。
fn legacy_local_data_dir_from(local_app_data: Option<OsString>) -> Option<PathBuf> {
    non_empty_path(local_app_data).map(|dir| dir.join("flashhub"))
}

#[cfg(test)]
fn offline_cache_path_from(
    local_app_data: Option<OsString>,
    xdg_data_home: Option<OsString>,
    home: Option<OsString>,
) -> Option<PathBuf> {
    app_local_data_dir_from(local_app_data, xdg_data_home, home)
        .map(|dir| dir.join("offline-cache.json"))
}

/// 原子写入离线缓存快照：先截断至 200 条并校验 ≤ 2 MiB，再经 `.tmp` 落盘重命名。
pub fn write_snapshot(path: &Path, mut snapshot: OfflineSnapshot) -> Result<(), String> {
    snapshot.important.truncate(MAX_SNAPSHOT_ITEMS);
    snapshot.pushes.truncate(MAX_SNAPSHOT_ITEMS);

    let bytes = serde_json::to_vec(&snapshot).map_err(|e| format!("序列化离线缓存失败: {e}"))?;
    if bytes.len() > MAX_SNAPSHOT_BYTES {
        return Err(format!(
            "离线缓存超过大小上限（{} > {} 字节）",
            bytes.len(),
            MAX_SNAPSHOT_BYTES
        ));
    }

    write_bytes_atomic(path, &bytes, "离线缓存")
}

/// 读取离线缓存快照；文件不存在或 JSON 损坏时安全返回 `Ok(None)`。
pub fn read_snapshot(path: &Path) -> Result<Option<OfflineSnapshot>, String> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("读取离线缓存失败: {e}")),
    };

    if bytes.len() > MAX_SNAPSHOT_BYTES {
        return Ok(None);
    }

    let Ok(mut snapshot) = serde_json::from_slice::<OfflineSnapshot>(&bytes) else {
        return Ok(None);
    };

    snapshot.important.truncate(MAX_SNAPSHOT_ITEMS);
    snapshot.pushes.truncate(MAX_SNAPSHOT_ITEMS);
    Ok(Some(snapshot))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::temp_path_for;
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn spawn_http_stub(
        status_line: &'static str,
        delay: Duration,
        fallback_get_200: bool,
    ) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    if !delay.is_zero() {
                        tokio::time::sleep(delay).await;
                    }
                    let resp = if fallback_get_200 && req.starts_with("GET ") {
                        "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}"
                    } else {
                        status_line
                    };
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        format!("http://{addr}")
    }

    async fn spawn_json_stub(body: String) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let body = body.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    let _ = stream.read(&mut buf).await;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        format!("http://{addr}")
    }

    fn unique_test_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "flashhub-desktop-test-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn probe_server_detail_parses_valid_flashhub_health() {
        let expected_version = env!("CARGO_PKG_VERSION");
        let url = spawn_json_stub(
            json!({
                "ok": true,
                "version": expected_version,
                "llm_enabled": true,
                "owner_configured": false
            })
            .to_string(),
        )
        .await;

        let res = probe_server_detail(&format!("{url}/"), Duration::from_secs(2)).await;
        assert!(res.ok);
        assert_eq!(res.normalized_url, url);
        assert_eq!(res.version.as_deref(), Some(expected_version));
        assert_eq!(res.llm_enabled, Some(true));
        assert_eq!(res.owner_configured, Some(false));
        assert!(res.error.is_none());
    }

    #[tokio::test]
    async fn probe_server_detail_rejects_non_flashhub_payload_and_timeout() {
        let html_url = spawn_http_stub(
            "HTTP/1.1 200 OK\r\nContent-Length: 13\r\nConnection: close\r\n\r\n<html></html>",
            Duration::ZERO,
            false,
        )
        .await;
        let bad_json = probe_server_detail(&html_url, Duration::from_secs(2)).await;
        assert!(!bad_json.ok);
        assert!(bad_json.error.is_some());

        let false_ok_url = spawn_json_stub(json!({"ok": false}).to_string()).await;
        let false_ok = probe_server_detail(&false_ok_url, Duration::from_secs(2)).await;
        assert!(!false_ok.ok);
        assert!(false_ok.error.unwrap().contains("ok"));

        let slow_url = spawn_http_stub(
            "HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}",
            Duration::from_millis(300),
            false,
        )
        .await;
        let timed_out = probe_server_detail(&slow_url, Duration::from_millis(80)).await;
        assert!(!timed_out.ok);
        assert!(timed_out.error.unwrap().contains("超时"));
    }

    #[tokio::test]
    async fn probe_health_returns_true_on_200_ok() {
        let url = spawn_http_stub(
            "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            Duration::ZERO,
            false,
        )
        .await;
        assert!(probe_health(&url, Duration::from_secs(1)).await);
    }

    #[tokio::test]
    async fn probe_health_falls_back_to_get_on_405() {
        let url = spawn_http_stub(
            "HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            Duration::ZERO,
            true,
        )
        .await;
        assert!(probe_health(&url, Duration::from_secs(1)).await);
    }

    #[tokio::test]
    async fn probe_health_returns_false_on_503() {
        let url = spawn_http_stub(
            "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            Duration::ZERO,
            false,
        )
        .await;
        assert!(!probe_health(&url, Duration::from_secs(1)).await);
    }

    #[tokio::test]
    async fn probe_health_returns_false_on_connection_refused() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let url = format!("http://{addr}");
        assert!(!probe_health(&url, Duration::from_secs(1)).await);
    }

    #[tokio::test]
    async fn probe_health_returns_false_on_timeout() {
        let url = spawn_http_stub(
            "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            Duration::from_millis(300),
            false,
        )
        .await;
        assert!(!probe_health(&url, Duration::from_millis(100)).await);
    }

    #[test]
    fn snapshot_round_trip_and_missing_file() {
        let dir = unique_test_dir("roundtrip");
        let path = dir.join("offline-cache.json");

        assert_eq!(read_snapshot(&path).unwrap(), None);

        let snap = OfflineSnapshot {
            synced_at: 1_760_000_000,
            important: vec![json!({"id": 1, "text": "重要消息"})],
            pushes: vec![json!({"id": 2, "status": "sent"})],
        };
        write_snapshot(&path, snap.clone()).unwrap();
        assert_eq!(read_snapshot(&path).unwrap(), Some(snap));
        assert!(!temp_path_for(&path).exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn snapshot_truncates_over_200_items() {
        let dir = unique_test_dir("truncate");
        let path = dir.join("offline-cache.json");

        let important = (0..250).map(|i| json!({"id": i})).collect();
        let pushes = (0..220).map(|i| json!({"push": i})).collect();
        let snap = OfflineSnapshot {
            synced_at: 1_760_000_123,
            important,
            pushes,
        };

        write_snapshot(&path, snap).unwrap();
        let loaded = read_snapshot(&path).unwrap().unwrap();
        assert_eq!(loaded.important.len(), MAX_SNAPSHOT_ITEMS);
        assert_eq!(loaded.pushes.len(), MAX_SNAPSHOT_ITEMS);
        assert_eq!(loaded.important[0]["id"], 0);
        assert_eq!(loaded.important[199]["id"], 199);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn snapshot_rejects_over_2mb_payload() {
        let dir = unique_test_dir("oversize");
        let path = dir.join("offline-cache.json");

        let huge_text = "x".repeat(MAX_SNAPSHOT_BYTES + 1024);
        let snap = OfflineSnapshot {
            synced_at: 1_760_000_456,
            important: vec![json!({"text": huge_text})],
            pushes: Vec::new(),
        };

        let err = write_snapshot(&path, snap).unwrap_err();
        assert!(err.contains("上限"), "unexpected error: {err}");
        assert!(!path.exists());
        assert!(!temp_path_for(&path).exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn snapshot_returns_none_on_corrupted_json() {
        let dir = unique_test_dir("corrupt");
        let path = dir.join("offline-cache.json");

        std::fs::write(&path, b"{not valid json").unwrap();
        assert_eq!(read_snapshot(&path).unwrap(), None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cache_path_prefers_localappdata_then_xdg_then_home() {
        // Windows 运行时数据目录与安装目录 `%LOCALAPPDATA%\flashhub` 分离，落在 `flashhub-data`。
        assert_eq!(
            offline_cache_path_from(
                Some(OsString::from("/local")),
                Some(OsString::from("/xdg")),
                Some(OsString::from("/home")),
            ),
            Some(
                PathBuf::from("/local")
                    .join("flashhub-data")
                    .join("offline-cache.json")
            )
        );
        assert_eq!(
            offline_cache_path_from(
                None,
                Some(OsString::from("/xdg")),
                Some(OsString::from("/home")),
            ),
            Some(
                PathBuf::from("/xdg")
                    .join("flashhub")
                    .join("offline-cache.json")
            )
        );
        assert_eq!(
            offline_cache_path_from(None, None, Some(OsString::from("/home"))),
            Some(
                PathBuf::from("/home")
                    .join(".local")
                    .join("share")
                    .join("flashhub")
                    .join("offline-cache.json")
            )
        );
    }

    /// 在临时目录里建好旧版数据目录与新版数据目录。
    fn legacy_migration_dirs(tag: &str) -> (PathBuf, PathBuf, PathBuf) {
        let root = unique_test_dir(tag);
        let legacy = root.join("flashhub");
        let new_dir = root.join("flashhub-data");
        std::fs::create_dir_all(&legacy).unwrap();
        (root, legacy, new_dir)
    }

    fn write_file(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, content.as_bytes()).unwrap();
    }

    fn read_file(path: &Path) -> String {
        String::from_utf8(std::fs::read(path).unwrap()).unwrap()
    }

    #[test]
    fn legacy_migration_moves_runtime_data_and_keeps_install_files() {
        let (root, legacy, new_dir) = legacy_migration_dirs("migrate");

        // 安装目录文件：迁移后必须原封不动留在旧目录。
        for install_file in ["flash-hub-desktop.exe", "uninstall.exe", "README.txt"] {
            write_file(&legacy.join(install_file), install_file);
        }

        // 运行时数据：离线缓存、微信工作目录、微信两个库与 relay 库（含 WAL / SHM）。
        write_file(&legacy.join("offline-cache.json"), "{\"synced_at\":1}");
        write_file(
            &legacy.join("wx-work").join("nested.txt"),
            "private working copy",
        );
        for db in [
            "wx-state.sqlite",
            "wx-state.sqlite-wal",
            "wx-state.sqlite-shm",
            "wx-outbox.sqlite",
            "relay-bot1.sqlite",
            "relay-bot1.sqlite-wal",
        ] {
            write_file(&legacy.join(db), db);
        }

        migrate_legacy_data_between(&legacy, &new_dir);

        assert_eq!(
            read_file(&new_dir.join("offline-cache.json")),
            "{\"synced_at\":1}"
        );
        assert_eq!(
            read_file(&new_dir.join("wx-work").join("nested.txt")),
            "private working copy"
        );
        for db in [
            "wx-state.sqlite",
            "wx-state.sqlite-wal",
            "wx-state.sqlite-shm",
            "wx-outbox.sqlite",
            "relay-bot1.sqlite",
            "relay-bot1.sqlite-wal",
        ] {
            assert_eq!(read_file(&new_dir.join(db)), db, "{db} 未迁移到新目录");
            assert!(!legacy.join(db).exists(), "{db} 迁移后仍留在安装目录");
        }

        for install_file in ["flash-hub-desktop.exe", "uninstall.exe", "README.txt"] {
            assert_eq!(
                read_file(&legacy.join(install_file)),
                install_file,
                "{install_file} 不应被迁移或改动"
            );
            assert!(!new_dir.join(install_file).exists());
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn legacy_migration_never_overwrites_existing_targets_and_is_idempotent() {
        let (root, legacy, new_dir) = legacy_migration_dirs("migrate-existing");

        // 新目录里已有更新的数据：整组 SQLite 都不能被旧数据覆盖。
        write_file(&new_dir.join("wx-state.sqlite"), "new-state");
        write_file(&new_dir.join("relay.sqlite"), "new-relay");
        write_file(&new_dir.join("offline-cache.json"), "new-cache");

        write_file(&legacy.join("wx-state.sqlite"), "old-state");
        write_file(&legacy.join("wx-state.sqlite-wal"), "old-state-wal");
        write_file(&legacy.join("relay.sqlite"), "old-relay");
        write_file(&legacy.join("relay.sqlite-wal"), "old-relay-wal");
        write_file(&legacy.join("relay-small.sqlite"), "old-relay-small");
        write_file(&legacy.join("offline-cache.json"), "old-cache");
        write_file(&legacy.join("wx-work").join("nested.txt"), "old-work");

        migrate_legacy_data_between(&legacy, &new_dir);
        migrate_legacy_data_between(&legacy, &new_dir);

        // 目标文件保持原样，WAL 绝不脱离主库单独迁入。
        assert_eq!(read_file(&new_dir.join("wx-state.sqlite")), "new-state");
        assert_eq!(read_file(&new_dir.join("relay.sqlite")), "new-relay");
        assert_eq!(read_file(&new_dir.join("offline-cache.json")), "new-cache");
        assert!(!new_dir.join("wx-state.sqlite-wal").exists());
        assert!(!new_dir.join("relay.sqlite-wal").exists());

        // 目标没有的库照常迁移，且二次调用无副作用。
        assert_eq!(
            read_file(&new_dir.join("relay-small.sqlite")),
            "old-relay-small"
        );
        assert_eq!(
            read_file(&new_dir.join("wx-work").join("nested.txt")),
            "old-work"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn legacy_migration_skips_missing_or_same_directory() {
        let (root, legacy, new_dir) = legacy_migration_dirs("migrate-skip");
        write_file(&legacy.join("wx-state.sqlite"), "state");

        // 同一个目录时不做任何事，避免自己搬自己。
        migrate_legacy_data_between(&legacy, &legacy);
        assert_eq!(read_file(&legacy.join("wx-state.sqlite")), "state");
        assert!(!new_dir.exists());

        // 旧目录不存在时静默返回，不创建新目录。
        migrate_legacy_data_between(&root.join("missing"), &new_dir);
        assert!(!new_dir.exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn legacy_data_dir_points_at_install_directory_name() {
        assert_eq!(
            legacy_local_data_dir_from(Some(OsString::from("/local"))),
            Some(PathBuf::from("/local").join("flashhub"))
        );
        assert_eq!(legacy_local_data_dir_from(None), None);
        assert_eq!(legacy_local_data_dir_from(Some(OsString::new())), None);
    }

    #[test]
    fn classify_probe_error_distinguishes_handshake_reset_from_cert_failure() {
        let reset_msg =
            "TLS 握手被远端或中间网络重置，请检查域名/端口策略或代理设置，也可尝试直接连接";
        let cert_msg = "TLS 证书校验失败，请确认服务器 HTTPS 证书有效";

        for reset_chain in [
            "error sending request | rustls tls handshake eof",
            "unexpected eof while reading tls alert",
            "connection reset by peer (os error 10054)",
            "broken pipe during tls handshake",
            "远程主机强迫关闭了一个现有的连接。 (os error 10054)",
        ] {
            let msg = classify_probe_error(false, true, reset_chain, reset_chain);
            assert_eq!(msg, reset_msg, "chain={reset_chain}");
            assert_ne!(msg, cert_msg, "handshake reset misclassified as cert error");
        }

        // rustls 的原话是「peer closed connection without sending TLS close_notify: ...#unexpected-eof」，
        // 连字符版本与空格版本都必须翻译成本地化提示，而不是落回原始报错。
        let close_notify_missing = "peer closed connection without sending TLS close_notify: https://docs.rs/rustls/0.23.35/rustls/enum.Error.html#unexpected-eof";
        let eof_msg =
            classify_probe_error(false, false, close_notify_missing, close_notify_missing);
        assert_eq!(eof_msg, reset_msg);
        assert!(!eof_msg.contains("docs.rs"));

        // 仅含宽泛 tls/ssl 字样但无真实证书错误关键字时，不应误判为证书校验失败
        let generic_tls =
            classify_probe_error(false, true, "tls connect error", "tls connect error");
        assert_ne!(generic_tls, cert_msg);
        assert_eq!(
            generic_tls,
            "无法连接到服务器，请检查地址、端口或防火墙设置"
        );

        for cert_chain in [
            "invalid peer certificate: unknownissuer",
            "certificate has expired",
            "certificate not valid for name",
            "webpki error: bad cert",
            "unknown issuer",
        ] {
            let msg = classify_probe_error(false, true, cert_chain, cert_chain);
            assert_eq!(msg, cert_msg, "chain={cert_chain}");
        }

        assert_eq!(
            classify_probe_error(true, false, "timed out", "timed out"),
            "连接超时，请检查服务器地址或网络连通性"
        );
        assert_eq!(
            classify_probe_error(false, true, "failed to lookup address", "dns error"),
            "域名解析失败，请检查服务器域名拼写"
        );
        assert_eq!(
            classify_probe_error(false, true, "connection refused", "refused"),
            "连接被拒绝，请确认 FlashHub 服务端已启动且端口正确"
        );
    }

    #[tokio::test]
    async fn probe_server_detail_classifies_immediate_tls_eof_as_reset() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((stream, _)) = listener.accept().await {
                drop(stream);
            }
        });

        let res = probe_server_detail(&format!("https://{addr}"), Duration::from_secs(2)).await;
        assert!(!res.ok);
        let err = res.error.unwrap();
        assert_eq!(
            err,
            "TLS 握手被远端或中间网络重置，请检查域名/端口策略或代理设置，也可尝试直接连接"
        );
    }
}
