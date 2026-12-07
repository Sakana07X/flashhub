//! 启动健康探测与本地离线缓存读写。

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// 启动及重连探测 `/api/health` 的默认超时时长。
pub const HEALTH_TIMEOUT: Duration = Duration::from_secs(3);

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

/// 返回本机离线缓存文件路径：
/// - Windows：`%LOCALAPPDATA%\flashhub\offline-cache.json`
/// - Linux/macOS：`$XDG_DATA_HOME/flashhub/offline-cache.json` 或 `$HOME/.local/share/flashhub/offline-cache.json`
pub fn offline_cache_path() -> Option<PathBuf> {
    offline_cache_path_from(
        std::env::var_os("LOCALAPPDATA"),
        std::env::var_os("XDG_DATA_HOME"),
        std::env::var_os("HOME"),
    )
}

fn non_empty_path(val: Option<OsString>) -> Option<PathBuf> {
    val.filter(|s| !s.is_empty()).map(PathBuf::from)
}

fn offline_cache_path_from(
    local_app_data: Option<OsString>,
    xdg_data_home: Option<OsString>,
    home: Option<OsString>,
) -> Option<PathBuf> {
    if let Some(dir) = non_empty_path(local_app_data) {
        return Some(dir.join("flashhub").join("offline-cache.json"));
    }
    if let Some(dir) = non_empty_path(xdg_data_home) {
        return Some(dir.join("flashhub").join("offline-cache.json"));
    }
    non_empty_path(home).map(|h| {
        h.join(".local")
            .join("share")
            .join("flashhub")
            .join("offline-cache.json")
    })
}

fn temp_path_for(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".tmp");
    PathBuf::from(os)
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

    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建离线缓存目录失败: {e}"))?;
    }

    let tmp_path = temp_path_for(path);
    let write_res = (|| -> std::io::Result<()> {
        let mut file = std::fs::File::create(&tmp_path)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!("写入临时离线缓存失败: {e}"));
    }

    if let Err(e) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!("替换离线缓存文件失败: {e}"));
    }

    Ok(())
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
        assert_eq!(
            offline_cache_path_from(
                Some(OsString::from("/local")),
                Some(OsString::from("/xdg")),
                Some(OsString::from("/home")),
            ),
            Some(
                PathBuf::from("/local")
                    .join("flashhub")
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
}
