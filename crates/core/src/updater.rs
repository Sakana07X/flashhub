//! 服务端自动/手动更新原语：SemVer 比较、GitHub Release 查询、SHA-256 流式下载验签与结果读取。

use anyhow::{Context, bail};
use reqwest::header::{ACCEPT, USER_AGENT};
use reqwest::redirect;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::AsyncWriteExt;

/// 允许的最大安装包大小：100 MiB。
pub const MAX_TARBALL_BYTES: u64 = 100 * 1024 * 1024;
const MAX_SHA256_BYTES: u64 = 4096;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub version: String,
    pub tag_name: String,
    pub notes: String,
    pub pub_date: Option<String>,
    pub release_url: Option<String>,
    pub linux_tarball_url: Option<String>,
    pub linux_sha256_url: Option<String>,
    pub linux_tarball_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VerifiedPackage {
    pub version: String,
    pub tarball: PathBuf,
    pub sha256: String,
    pub requested_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateApplyResult {
    pub ok: bool,
    pub version: String,
    pub finished_at: i64,
    pub error: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct PendingManifest {
    version: String,
    tarball: String,
    sha256: String,
    requested_at: i64,
}

#[derive(Debug, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    assets: Vec<GitHubAsset>,
}

#[derive(Debug, Deserialize)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
}

/// 解析 SemVer 字符串（允许前导 `v`/`V` 与可选 `+build` 元数据），返回 `(major, minor, patch, prerelease)`。
pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64, String)> {
    let trimmed = raw.trim();
    let stripped = trimmed.strip_prefix(['v', 'V']).unwrap_or(trimmed);
    if stripped.is_empty() {
        return None;
    }
    let without_build = stripped.split('+').next()?;
    let (core, pre) = match without_build.split_once('-') {
        Some((c, p)) => {
            if p.is_empty() {
                return None;
            }
            (c, p.to_string())
        }
        None => (without_build, String::new()),
    };
    let mut parts = core.split('.');
    let major_s = parts.next()?;
    let minor_s = parts.next()?;
    let patch_s = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    if major_s.is_empty() || minor_s.is_empty() || patch_s.is_empty() {
        return None;
    }
    let major = major_s.parse::<u64>().ok()?;
    let minor = minor_s.parse::<u64>().ok()?;
    let patch = patch_s.parse::<u64>().ok()?;
    Some((major, minor, patch, pre))
}

/// 判断 `latest` 是否严格高于 `current`（同三段版本号时正式版 > 预发布版）。
pub fn is_newer_version(current: &str, latest: &str) -> bool {
    let (Some(cur), Some(lat)) = (parse_semver(current), parse_semver(latest)) else {
        return false;
    };
    match (lat.0, lat.1, lat.2).cmp(&(cur.0, cur.1, cur.2)) {
        Ordering::Greater => true,
        Ordering::Less => false,
        Ordering::Equal => match (cur.3.is_empty(), lat.3.is_empty()) {
            (false, true) => true,
            (true, false) | (true, true) => false,
            (false, false) => compare_prerelease(&lat.3, &cur.3) == Ordering::Greater,
        },
    }
}

fn compare_prerelease(a: &str, b: &str) -> Ordering {
    let pa: Vec<&str> = a.split('.').collect();
    let pb: Vec<&str> = b.split('.').collect();
    for (ia, ib) in pa.iter().zip(pb.iter()) {
        let na = ia.parse::<u64>().ok();
        let nb = ib.parse::<u64>().ok();
        let ord = match (na, nb) {
            (Some(x), Some(y)) => x.cmp(&y),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => ia.cmp(ib),
        };
        if ord != Ordering::Equal {
            return ord;
        }
    }
    pa.len().cmp(&pb.len())
}

/// 查询 GitHub Releases 最新版本信息与 Linux musl 资产地址。
pub async fn fetch_latest_release(api_url: &str, timeout: Duration) -> anyhow::Result<ReleaseInfo> {
    let client = reqwest::Client::builder()
        .timeout(timeout)
        .build()
        .context("构造 HTTP 客户端失败")?;

    let resp = client
        .get(api_url)
        .header(USER_AGENT, format!("flashhub-updater/{}", crate::VERSION))
        .header(ACCEPT, "application/vnd.github+json")
        .send()
        .await
        .context("请求 Release 元数据失败")?;

    let status = resp.status();
    if !status.is_success() {
        bail!("Release 接口返回异常状态码: {status}");
    }

    let gh: GitHubRelease = resp.json().await.context("解析 Release JSON 失败")?;
    let tag_name = gh.tag_name.trim().to_string();
    let version = tag_name
        .strip_prefix(['v', 'V'])
        .unwrap_or(&tag_name)
        .trim()
        .to_string();
    if parse_semver(&version).is_none() {
        bail!("Release tag 版本号格式非法: {tag_name}");
    }

    let tarball_asset = gh.assets.iter().find(|a| {
        a.name.starts_with("flash-hub-") && a.name.ends_with("-linux-musl-x86_64.tar.gz")
    });

    let sha256_asset = tarball_asset
        .and_then(|tb| {
            let expected_name = format!("{}.sha256", tb.name);
            gh.assets.iter().find(|a| a.name == expected_name)
        })
        .or_else(|| {
            gh.assets.iter().find(|a| {
                a.name.starts_with("flash-hub-")
                    && a.name.ends_with("-linux-musl-x86_64.tar.gz.sha256")
            })
        });

    Ok(ReleaseInfo {
        version,
        tag_name,
        notes: gh.body.unwrap_or_default(),
        pub_date: gh.published_at,
        release_url: gh.html_url,
        linux_tarball_url: tarball_asset.map(|a| a.browser_download_url.clone()),
        linux_sha256_url: sha256_asset.map(|a| a.browser_download_url.clone()),
        linux_tarball_name: tarball_asset.map(|a| a.name.clone()),
    })
}

/// 校验下载 URL 的协议与域名白名单，防止 SSRF 与非官方源投毒。
pub fn validate_download_url(raw: &str, allow_localhost: bool) -> anyhow::Result<reqwest::Url> {
    let url = reqwest::Url::parse(raw).with_context(|| format!("下载 URL 非法: {raw}"))?;
    if !url.username().is_empty() || url.password().is_some() {
        bail!("下载 URL 不允许包含认证信息");
    }
    let Some(host) = url.host_str() else {
        bail!("下载 URL 缺少主机名");
    };
    let host_lower = host.to_ascii_lowercase();

    if allow_localhost && matches!(host_lower.as_str(), "127.0.0.1" | "localhost") {
        if !matches!(url.scheme(), "http" | "https") {
            bail!("本地测试下载 URL 仅支持 http/https");
        }
        return Ok(url);
    }

    if url.scheme() != "https" {
        bail!("下载 URL 必须使用 https 协议");
    }

    let allowed_host = host_lower == "github.com"
        || host_lower == "objects.githubusercontent.com"
        || host_lower == "release-assets.githubusercontent.com"
        || host_lower.ends_with(".githubusercontent.com");
    if !allowed_host {
        bail!("下载 URL 主机不在允许白名单内: {host_lower}");
    }

    Ok(url)
}

fn parse_sha256_text(text: &str) -> anyhow::Result<String> {
    let token = text
        .split_whitespace()
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .context("SHA-256 校验文件内容为空")?;
    let lower = token.to_ascii_lowercase();
    if lower.len() != 64
        || !lower
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        bail!("SHA-256 校验文件格式非法");
    }
    Ok(lower)
}

fn validate_safe_version(version: &str) -> anyhow::Result<()> {
    if parse_semver(version).is_none() {
        bail!("版本号格式非法: {version}");
    }
    if version.contains(['/', '\\']) || version.contains("..") {
        bail!("版本号包含非法路径字符: {version}");
    }
    Ok(())
}

/// 下载并校验 Linux release tarball 与 `.sha256`，通过后原子落盘并生成 `pending.json`。
pub async fn download_and_verify_linux_release(
    info: &ReleaseInfo,
    update_dir: &Path,
    allow_localhost: bool,
) -> anyhow::Result<VerifiedPackage> {
    validate_safe_version(&info.version)?;

    let tarball_url = info
        .linux_tarball_url
        .as_deref()
        .context("Release 缺少 Linux musl x86_64 安装包资产")?;
    let sha256_url = info
        .linux_sha256_url
        .as_deref()
        .context("Release 缺少 SHA-256 校验资产")?;

    let validated_tarball = validate_download_url(tarball_url, allow_localhost)?;
    let validated_sha256 = validate_download_url(sha256_url, allow_localhost)?;

    let policy = redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() >= 5 {
            attempt.error("重定向次数过多")
        } else if let Err(e) = validate_download_url(attempt.url().as_str(), allow_localhost) {
            attempt.error(e)
        } else {
            attempt.follow()
        }
    });

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(300))
        .redirect(policy)
        .build()
        .context("构造下载 HTTP 客户端失败")?;

    // 1. 下载并解析期望 SHA-256
    let sha_resp = client
        .get(validated_sha256)
        .header(USER_AGENT, format!("flashhub-updater/{}", crate::VERSION))
        .send()
        .await
        .context("下载 SHA-256 校验文件失败")?;
    if !sha_resp.status().is_success() {
        bail!("SHA-256 校验文件返回状态码: {}", sha_resp.status());
    }
    if let Some(len) = sha_resp.content_length()
        && len > MAX_SHA256_BYTES
    {
        bail!("SHA-256 校验文件过大");
    }
    let sha_bytes = sha_resp
        .bytes()
        .await
        .context("读取 SHA-256 校验内容失败")?;
    if sha_bytes.len() as u64 > MAX_SHA256_BYTES {
        bail!("SHA-256 校验文件超过大小限制");
    }
    let sha_text =
        String::from_utf8(sha_bytes.to_vec()).context("SHA-256 校验文件非 UTF-8 文本")?;
    let expected_sha = parse_sha256_text(&sha_text)?;

    // 2. 准备更新目录与临时文件
    tokio::fs::create_dir_all(update_dir)
        .await
        .with_context(|| format!("创建更新目录失败: {}", update_dir.display()))?;

    let tmp_tarball = update_dir.join(format!(
        ".download-{}-{}.tar.gz.part",
        info.version,
        now_ms()
    ));

    let download_result = async {
        let mut resp = client
            .get(validated_tarball)
            .header(USER_AGENT, format!("flashhub-updater/{}", crate::VERSION))
            .send()
            .await
            .context("请求安装包下载失败")?;
        if !resp.status().is_success() {
            bail!("安装包下载返回异常状态码: {}", resp.status());
        }
        if let Some(len) = resp.content_length()
            && len > MAX_TARBALL_BYTES
        {
            bail!("安装包大小超过 100 MiB 上限");
        }

        let mut file = tokio::fs::File::create(&tmp_tarball)
            .await
            .context("创建临时安装包文件失败")?;
        let mut hasher = Sha256::new();
        let mut total: u64 = 0;

        while let Some(chunk) = resp.chunk().await.context("读取安装包数据流失败")? {
            total = total.saturating_add(chunk.len() as u64);
            if total > MAX_TARBALL_BYTES {
                bail!("安装包大小超过 100 MiB 上限");
            }
            file.write_all(&chunk)
                .await
                .context("写入临时安装包文件失败")?;
            hasher.update(&chunk);
        }
        file.flush().await.context("刷新临时安装包缓冲失败")?;
        file.sync_all().await.context("落盘临时安装包失败")?;
        drop(file);

        let actual_sha = hex::encode(hasher.finalize());
        if actual_sha != expected_sha {
            bail!("SHA-256 校验失败：期望 {expected_sha}，实际 {actual_sha}");
        }
        Ok::<String, anyhow::Error>(actual_sha)
    }
    .await;

    let actual_sha = match download_result {
        Ok(sha) => sha,
        Err(e) => {
            let _ = tokio::fs::remove_file(&tmp_tarball).await;
            return Err(e);
        }
    };

    // 3. 原子重命名 tarball 与写入 pending.json
    let final_tarball = update_dir.join(format!(
        "flash-hub-{}-linux-musl-x86_64.tar.gz",
        info.version
    ));
    if let Err(e) = tokio::fs::rename(&tmp_tarball, &final_tarball).await {
        let _ = tokio::fs::remove_file(&tmp_tarball).await;
        return Err(e).context("原子重命名安装包失败");
    }

    let requested_at = now_ms();
    let manifest = PendingManifest {
        version: info.version.clone(),
        tarball: final_tarball.to_string_lossy().to_string(),
        sha256: actual_sha.clone(),
        requested_at,
    };
    let manifest_bytes =
        serde_json::to_vec_pretty(&manifest).context("序列化 pending.json 失败")?;
    let tmp_pending = update_dir.join(format!(".pending-{}.json.tmp", requested_at));
    if let Err(e) = tokio::fs::write(&tmp_pending, &manifest_bytes).await {
        let _ = tokio::fs::remove_file(&tmp_pending).await;
        return Err(e).context("写入临时 pending.json 失败");
    }
    let pending_path = update_dir.join("pending.json");
    if let Err(e) = tokio::fs::rename(&tmp_pending, &pending_path).await {
        let _ = tokio::fs::remove_file(&tmp_pending).await;
        return Err(e).context("原子写入 pending.json 失败");
    }

    Ok(VerifiedPackage {
        version: info.version.clone(),
        tarball: final_tarball,
        sha256: actual_sha,
        requested_at,
    })
}

/// 读取服务端辅助脚本写回的执行结果 `result.json`。
pub fn read_last_result(update_dir: &Path) -> Option<UpdateApplyResult> {
    let raw = std::fs::read_to_string(update_dir.join("result.json")).ok()?;
    serde_json::from_str(&raw).ok()
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn parse_semver_and_compare_versions() {
        assert_eq!(parse_semver("0.2.0"), Some((0, 2, 0, String::new())));
        assert_eq!(parse_semver("v0.2.1"), Some((0, 2, 1, String::new())));
        assert_eq!(parse_semver("V1.2.3-rc.1"), Some((1, 2, 3, "rc.1".into())));
        assert_eq!(parse_semver("1.2"), None);
        assert_eq!(parse_semver("1.2.3-"), None);

        // 主/次/补丁升级
        assert!(is_newer_version("0.2.0", "1.0.0"));
        assert!(is_newer_version("0.2.0", "0.3.0"));
        assert!(is_newer_version("0.2.0", "0.2.1"));
        assert!(is_newer_version("0.2.0", "v0.2.1"));

        // 同版本不升级
        assert!(!is_newer_version("0.2.0", "0.2.0"));
        assert!(!is_newer_version("0.2.0", "v0.2.0"));
        assert!(!is_newer_version("0.2.1", "0.2.0"));

        // 预发布与正式版
        assert!(is_newer_version("0.2.1-rc.1", "0.2.1"));
        assert!(!is_newer_version("0.2.1", "0.2.1-rc.1"));
        assert!(is_newer_version("0.2.1-alpha.1", "0.2.1-beta.1"));
        assert!(is_newer_version("0.2.1-rc.2", "0.2.1-rc.10"));
    }

    #[test]
    fn validate_download_url_enforces_whitelist() {
        assert!(validate_download_url(
            "https://github.com/Sakana07X/flashhub/releases/download/v0.2.1/flash-hub-0.2.1-linux-musl-x86_64.tar.gz",
            false
        )
        .is_ok());
        assert!(
            validate_download_url(
                "https://objects.githubusercontent.com/github-production-release-asset/123",
                false
            )
            .is_ok()
        );
        assert!(
            validate_download_url("https://release-assets.githubusercontent.com/abc", false)
                .is_ok()
        );

        // 非白名单域名与非 https 拒绝
        assert!(validate_download_url("http://github.com/a/b", false).is_err());
        assert!(validate_download_url("https://evil.example.com/a.tar.gz", false).is_err());
        assert!(validate_download_url("http://127.0.0.1:8080/a.tar.gz", false).is_err());
        assert!(validate_download_url("http://127.0.0.1:8080/a.tar.gz", true).is_ok());
        assert!(validate_download_url("http://localhost:8080/a.tar.gz", true).is_ok());
    }

    async fn spawn_mock_release_server(
        tarball: Vec<u8>,
        sha_line: String,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let base = format!("http://{addr}");
        let tarball = Arc::new(tarball);
        let sha_line = Arc::new(sha_line);
        let base_clone = base.clone();

        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let tarball = tarball.clone();
                let sha_line = sha_line.clone();
                let base_url = base_clone.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let Ok(n) = sock.read(&mut buf).await else {
                        return;
                    };
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");

                    let (content_type, body): (&str, Vec<u8>) = match path {
                        "/repos/test/releases/latest" => {
                            let json = serde_json::json!({
                                "tag_name": "v9.9.9",
                                "body": "测试新版发布",
                                "published_at": "2026-12-08T01:00:00Z",
                                "html_url": "https://github.com/Sakana07X/flashhub/releases/tag/v9.9.9",
                                "assets": [
                                    {
                                        "name": "flash-hub-9.9.9-linux-musl-x86_64.tar.gz",
                                        "browser_download_url": format!("{base_url}/download/flash-hub-9.9.9-linux-musl-x86_64.tar.gz")
                                    },
                                    {
                                        "name": "flash-hub-9.9.9-linux-musl-x86_64.tar.gz.sha256",
                                        "browser_download_url": format!("{base_url}/download/flash-hub-9.9.9-linux-musl-x86_64.tar.gz.sha256")
                                    }
                                ]
                            });
                            ("application/json", json.to_string().into_bytes())
                        }
                        "/download/flash-hub-9.9.9-linux-musl-x86_64.tar.gz" => {
                            ("application/octet-stream", (*tarball).clone())
                        }
                        "/download/flash-hub-9.9.9-linux-musl-x86_64.tar.gz.sha256" => {
                            ("text/plain", sha_line.as_bytes().to_vec())
                        }
                        _ => ("text/plain", b"not found".to_vec()),
                    };

                    let status = if content_type == "text/plain" && body == b"not found" {
                        "404 Not Found"
                    } else {
                        "200 OK"
                    };
                    let header = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = sock.write_all(header.as_bytes()).await;
                    let _ = sock.write_all(&body).await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        (base, handle)
    }

    #[tokio::test]
    async fn download_and_verify_writes_pending_json_on_valid_sha256() {
        let payload = b"fake-tarball-binary-payload-for-test".to_vec();
        let sha = hex::encode(Sha256::digest(&payload));
        let sha_line = format!("{sha}  flash-hub-9.9.9-linux-musl-x86_64.tar.gz\n");
        let (base, server) = spawn_mock_release_server(payload.clone(), sha_line).await;

        let info = fetch_latest_release(
            &format!("{base}/repos/test/releases/latest"),
            Duration::from_secs(5),
        )
        .await
        .expect("fetch release");
        assert_eq!(info.version, "9.9.9");
        assert!(is_newer_version(crate::VERSION, &info.version));

        let dir = std::env::temp_dir().join(format!(
            "flashhub-updater-ok-{}",
            crate::devices::generate_device_id()
        ));
        let pkg = download_and_verify_linux_release(&info, &dir, true)
            .await
            .expect("download and verify");

        assert_eq!(pkg.version, "9.9.9");
        assert_eq!(pkg.sha256, sha);
        assert!(pkg.tarball.is_file());
        let pending_raw = std::fs::read_to_string(dir.join("pending.json")).expect("read pending");
        let pending: serde_json::Value = serde_json::from_str(&pending_raw).expect("pending json");
        assert_eq!(pending["version"], "9.9.9");
        assert_eq!(pending["sha256"], sha);
        assert!(pending["requested_at"].as_i64().is_some());

        server.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn download_and_verify_rejects_tampered_sha256_without_writing_pending() {
        let payload = b"tampered-tarball-payload".to_vec();
        let wrong_sha = "0".repeat(64);
        let sha_line = format!("{wrong_sha}  flash-hub-9.9.9-linux-musl-x86_64.tar.gz\n");
        let (base, server) = spawn_mock_release_server(payload, sha_line).await;

        let info = fetch_latest_release(
            &format!("{base}/repos/test/releases/latest"),
            Duration::from_secs(5),
        )
        .await
        .expect("fetch release");

        let dir = std::env::temp_dir().join(format!(
            "flashhub-updater-bad-{}",
            crate::devices::generate_device_id()
        ));
        let err = download_and_verify_linux_release(&info, &dir, true)
            .await
            .expect_err("must reject mismatch");
        assert!(
            err.to_string().contains("SHA-256"),
            "unexpected error: {err}"
        );
        assert!(!dir.join("pending.json").exists());
        assert!(
            !dir.join("flash-hub-9.9.9-linux-musl-x86_64.tar.gz")
                .exists()
        );
        // 临时下载文件也应已被清理
        let entries: Vec<_> = std::fs::read_dir(&dir)
            .expect("readdir")
            .filter_map(Result::ok)
            .collect();
        assert!(entries.is_empty(), "leftover files: {entries:?}");

        server.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
