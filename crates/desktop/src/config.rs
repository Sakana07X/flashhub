//! 桌面端配置持久化与地址校验。
//!
//! 配置文件位于 `%APPDATA%\flashhub\desktop.json`（Linux/macOS 回落 `$XDG_CONFIG_HOME` / `$HOME/.config`）。

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const PLACEHOLDER_HOST: &str = "flashhub.example.com";

pub const DEFAULT_UPDATE_MODE: &str = "manual";
pub const DEFAULT_UPDATE_INTERVAL_HOURS: u32 = 24;
pub const MIN_UPDATE_INTERVAL_HOURS: u32 = 1;
pub const MAX_UPDATE_INTERVAL_HOURS: u32 = 720;

fn default_relay_listen() -> String {
    "127.0.0.1:6198".to_string()
}

fn default_relay_account() -> String {
    "small".to_string()
}

fn default_wx_bridge() -> String {
    "http://127.0.0.1:9000".to_string()
}

fn default_update_mode() -> String {
    DEFAULT_UPDATE_MODE.to_string()
}

fn default_update_interval_hours() -> u32 {
    DEFAULT_UPDATE_INTERVAL_HOURS
}

/// 桌面端总配置，全字段带 `#[serde(default)]`，完全兼容旧版 `{"server": "..."}`。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopConfig {
    #[serde(default)]
    pub server: Option<String>,
    #[serde(default)]
    pub relay: RelayUserConfig,
    #[serde(default)]
    pub wechat: WechatUserConfig,
    #[serde(default)]
    pub update: UpdateUserConfig,
}

/// 内嵌 QQ Relay 用户配置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayUserConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub auto_start: bool,
    #[serde(default = "default_relay_listen")]
    pub listen: String,
    #[serde(default = "default_relay_account")]
    pub account: String,
    #[serde(default)]
    pub collector_token: String,
    #[serde(default)]
    pub upstream: String,
}

impl Default for RelayUserConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            auto_start: false,
            listen: default_relay_listen(),
            account: default_relay_account(),
            collector_token: String::new(),
            upstream: String::new(),
        }
    }
}

/// 微信采集器配置（`wx-bridge` / Q4 预留）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WechatUserConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_wx_bridge")]
    pub bridge_url: String,
}

impl Default for WechatUserConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            bridge_url: default_wx_bridge(),
        }
    }
}

/// 桌面端更新策略配置（手动提示 / 周期自动更新）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateUserConfig {
    #[serde(default = "default_update_mode")]
    pub mode: String, // "manual" | "auto"
    #[serde(default = "default_update_interval_hours")]
    pub interval_hours: u32, // 1..=720, default 24
}

impl Default for UpdateUserConfig {
    fn default() -> Self {
        Self {
            mode: default_update_mode(),
            interval_hours: default_update_interval_hours(),
        }
    }
}

/// 校验并规范化桌面端更新策略配置。
pub fn validate_update_config(cfg: &UpdateUserConfig) -> Result<UpdateUserConfig, String> {
    let mode = cfg.mode.trim().to_ascii_lowercase();
    if !matches!(mode.as_str(), "manual" | "auto") {
        return Err("更新模式仅允许 manual（手动提示）或 auto（周期自动更新）".to_string());
    }
    if !(MIN_UPDATE_INTERVAL_HOURS..=MAX_UPDATE_INTERVAL_HOURS).contains(&cfg.interval_hours) {
        return Err(format!(
            "检查周期必须在 {MIN_UPDATE_INTERVAL_HOURS} 到 {MAX_UPDATE_INTERVAL_HOURS} 小时之间"
        ));
    }
    Ok(UpdateUserConfig {
        mode,
        interval_hours: cfg.interval_hours,
    })
}

/// 暴露给前端的脱敏 Relay 配置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayPublicConfig {
    pub enabled: bool,
    pub auto_start: bool,
    pub listen: String,
    pub account: String,
    pub has_collector_token: bool,
    pub collector_token_masked: String,
    pub upstream: String,
}

/// 暴露给前端的桌面端公开配置（不含明文 `collector_token`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopPublicConfig {
    pub server: Option<String>,
    pub configured: bool,
    pub relay: RelayPublicConfig,
    pub wechat: WechatUserConfig,
    pub update: UpdateUserConfig,
}

impl DesktopConfig {
    /// 返回规范化后的更新策略配置，文件内存在非法字段时安全回落默认区间。
    pub fn effective_update_config(&self) -> UpdateUserConfig {
        validate_update_config(&self.update).unwrap_or_else(|_| {
            let mode = match self.update.mode.trim().to_ascii_lowercase().as_str() {
                "manual" => "manual".to_string(),
                "auto" => "auto".to_string(),
                _ => DEFAULT_UPDATE_MODE.to_string(),
            };
            let interval_hours = if (MIN_UPDATE_INTERVAL_HOURS..=MAX_UPDATE_INTERVAL_HOURS)
                .contains(&self.update.interval_hours)
            {
                self.update.interval_hours
            } else {
                DEFAULT_UPDATE_INTERVAL_HOURS
            };
            UpdateUserConfig {
                mode,
                interval_hours,
            }
        })
    }

    /// 判断是否已完成有效服务器配置（非空、合法 URL、且非示例占位域名）。
    pub fn is_server_configured(&self) -> bool {
        let Some(raw) = self.server.as_deref() else {
            return false;
        };
        let Ok(normalized) = normalize_server_url(raw) else {
            return false;
        };
        let Ok(parsed) = tauri::Url::parse(&normalized) else {
            return false;
        };
        parsed
            .host_str()
            .is_some_and(|h| !h.eq_ignore_ascii_case(PLACEHOLDER_HOST))
    }

    /// 返回规范化后的服务器地址（未配置或非法时返回 `None`）。
    pub fn effective_server(&self) -> Option<String> {
        if !self.is_server_configured() {
            return None;
        }
        self.server
            .as_deref()
            .and_then(|raw| normalize_server_url(raw).ok())
    }

    /// 转换为不含明文密钥的前端公开视图。
    pub fn to_public(&self) -> DesktopPublicConfig {
        let token = self.relay.collector_token.trim();
        DesktopPublicConfig {
            server: self.effective_server(),
            configured: self.is_server_configured(),
            relay: RelayPublicConfig {
                enabled: self.relay.enabled,
                auto_start: self.relay.auto_start,
                listen: self.relay.listen.clone(),
                account: self.relay.account.clone(),
                has_collector_token: !token.is_empty(),
                collector_token_masked: mask_secret(token),
                upstream: self.relay.upstream.clone(),
            },
            wechat: self.wechat.clone(),
            update: self.effective_update_config(),
        }
    }
}

fn mask_secret(s: &str) -> String {
    let n = s.chars().count();
    if n == 0 {
        return String::new();
    }
    if n <= 6 {
        return "*".repeat(n);
    }
    let head: String = s.chars().take(2).collect();
    let tail: String = s.chars().skip(n - 2).collect();
    format!("{head}{}{tail}", "*".repeat(n - 4))
}

/// 规范化服务器根地址：trim、缺协议自动补 `https://`、仅允许 `http`/`https`、
/// 校验有效 host、禁止内嵌用户名/密码、去除末尾斜杠。
pub fn normalize_server_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("服务器地址不能为空".to_string());
    }

    let candidate = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    };

    let parsed = tauri::Url::parse(&candidate).map_err(|e| format!("服务器地址格式无效: {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("仅支持 http 或 https 协议".to_string());
    }
    if !parsed.has_host() || parsed.host_str().is_none_or(str::is_empty) {
        return Err("服务器地址缺少有效主机名".to_string());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("服务器地址不允许内嵌用户名或密码".to_string());
    }

    Ok(parsed.as_str().trim_end_matches('/').to_string())
}

fn non_empty_path(val: Option<OsString>) -> Option<PathBuf> {
    val.filter(|s| !s.is_empty()).map(PathBuf::from)
}

/// 返回配置文件路径：`%APPDATA%\flashhub\desktop.json`（回落 `$XDG_CONFIG_HOME` / `$HOME/.config`）。
pub fn config_path() -> Option<PathBuf> {
    config_path_from(
        std::env::var_os("APPDATA"),
        std::env::var_os("XDG_CONFIG_HOME"),
        std::env::var_os("HOME"),
    )
}

fn config_path_from(
    app_data: Option<OsString>,
    xdg_config_home: Option<OsString>,
    home: Option<OsString>,
) -> Option<PathBuf> {
    if let Some(dir) = non_empty_path(app_data) {
        return Some(dir.join("flashhub").join("desktop.json"));
    }
    if let Some(dir) = non_empty_path(xdg_config_home) {
        return Some(dir.join("flashhub").join("desktop.json"));
    }
    non_empty_path(home).map(|h| h.join(".config").join("flashhub").join("desktop.json"))
}

pub(crate) fn temp_path_for(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".tmp");
    PathBuf::from(os)
}

/// 原子写入文件：创建父目录、写入 `.tmp` 并 `sync_all`、再原子 `rename` 替换。
pub(crate) fn write_bytes_atomic(path: &Path, bytes: &[u8], label: &str) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建{label}目录失败: {e}"))?;
    }

    let tmp_path = temp_path_for(path);
    let write_res = (|| -> std::io::Result<()> {
        let mut file = std::fs::File::create(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!("写入临时{label}失败: {e}"));
    }

    if let Err(e) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!("替换{label}文件失败: {e}"));
    }

    Ok(())
}

/// 读取指定路径的配置；文件不存在或解析失败时返回默认值。
pub fn load_config(path: &Path) -> DesktopConfig {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return DesktopConfig::default();
    };
    serde_json::from_str::<DesktopConfig>(&raw).unwrap_or_default()
}

/// 读取当前用户桌面端配置。
pub fn load_current_config() -> DesktopConfig {
    config_path().map(|p| load_config(&p)).unwrap_or_default()
}

/// 原子保存配置到指定路径（`.tmp` + `sync_all` + `rename`）。
pub fn save_config(path: &Path, cfg: &DesktopConfig) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(cfg).map_err(|e| format!("序列化配置失败: {e}"))?;
    write_bytes_atomic(path, &bytes, "配置")
}

/// 原子保存当前用户桌面端配置。
pub fn save_current_config(cfg: &DesktopConfig) -> Result<(), String> {
    let path = config_path().ok_or_else(|| "无法定位桌面端配置目录".to_string())?;
    save_config(&path, cfg)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_test_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "flashhub-config-test-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn normalize_server_url_adds_scheme_strips_slash_and_validates() {
        assert_eq!(
            normalize_server_url("  hub.example.org:8443/  ").unwrap(),
            "https://hub.example.org:8443"
        );
        assert_eq!(
            normalize_server_url("http://127.0.0.1:8080///").unwrap(),
            "http://127.0.0.1:8080"
        );
        assert_eq!(
            normalize_server_url("https://hub.example.org/sub/").unwrap(),
            "https://hub.example.org/sub"
        );

        assert!(normalize_server_url("").is_err());
        assert!(normalize_server_url("   ").is_err());
        assert!(normalize_server_url("ftp://hub.example.org").is_err());
        assert!(normalize_server_url("file:///etc/passwd").is_err());
        assert!(normalize_server_url("https://user:pass@hub.example.org").is_err());
        assert!(normalize_server_url("https://user@hub.example.org").is_err());
    }

    #[test]
    fn is_server_configured_rejects_empty_and_placeholder() {
        assert!(!DesktopConfig::default().is_server_configured());

        let empty = DesktopConfig {
            server: Some("   ".into()),
            ..Default::default()
        };
        assert!(!empty.is_server_configured());

        let placeholder = DesktopConfig {
            server: Some("https://flashhub.example.com:8443".into()),
            ..Default::default()
        };
        assert!(!placeholder.is_server_configured());

        let real = DesktopConfig {
            server: Some("https://hub.example.org:8443".into()),
            ..Default::default()
        };
        assert!(real.is_server_configured());
        assert_eq!(
            real.effective_server().as_deref(),
            Some("https://hub.example.org:8443")
        );
    }

    #[test]
    fn config_round_trip_and_legacy_server_only_json_compatibility() {
        let dir = unique_test_dir("roundtrip");
        let path = dir.join("desktop.json");

        // 兼容旧版仅包含 server 的 JSON
        std::fs::write(&path, r#"{"server":"https://hub.example.org:8443"}"#).unwrap();
        let legacy = load_config(&path);
        assert!(legacy.is_server_configured());
        assert_eq!(legacy.relay.listen, "127.0.0.1:6198");
        assert_eq!(legacy.relay.account, "small");
        assert_eq!(legacy.wechat.bridge_url, "http://127.0.0.1:9000");
        assert_eq!(legacy.update.mode, DEFAULT_UPDATE_MODE);
        assert_eq!(legacy.update.interval_hours, DEFAULT_UPDATE_INTERVAL_HOURS);

        let mut updated = legacy;
        updated.relay.enabled = true;
        updated.relay.auto_start = true;
        updated.relay.collector_token = "tok-123456".into();
        updated.wechat.enabled = true;
        updated.update = UpdateUserConfig {
            mode: "auto".into(),
            interval_hours: 12,
        };

        save_config(&path, &updated).unwrap();
        assert!(!temp_path_for(&path).exists());
        let reloaded = load_config(&path);
        assert_eq!(reloaded, updated);

        let public = reloaded.to_public();
        assert!(public.relay.has_collector_token);
        assert!(!public.relay.collector_token_masked.contains("123456"));
        assert_eq!(public.update, updated.update);
        assert_eq!(mask_secret(""), "");
        assert_eq!(mask_secret("abcde"), "*****");
        assert_eq!(mask_secret("abcdef"), "******");
        assert_eq!(mask_secret("abcdefg"), "ab***fg");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn config_path_prefers_appdata_then_xdg_then_home() {
        assert_eq!(
            config_path_from(
                Some(OsString::from("/app")),
                Some(OsString::from("/xdg")),
                Some(OsString::from("/home")),
            ),
            Some(PathBuf::from("/app").join("flashhub").join("desktop.json"))
        );
        assert_eq!(
            config_path_from(
                None,
                Some(OsString::from("/xdg")),
                Some(OsString::from("/home")),
            ),
            Some(PathBuf::from("/xdg").join("flashhub").join("desktop.json"))
        );
    }

    #[test]
    fn validate_update_config_checks_mode_and_interval_bounds() {
        assert_eq!(
            validate_update_config(&UpdateUserConfig {
                mode: "manual".into(),
                interval_hours: 1,
            })
            .unwrap(),
            UpdateUserConfig {
                mode: "manual".into(),
                interval_hours: 1,
            }
        );
        assert_eq!(
            validate_update_config(&UpdateUserConfig {
                mode: " AUTO ".into(),
                interval_hours: 720,
            })
            .unwrap(),
            UpdateUserConfig {
                mode: "auto".into(),
                interval_hours: 720,
            }
        );

        assert!(
            validate_update_config(&UpdateUserConfig {
                mode: "disabled".into(),
                interval_hours: 24,
            })
            .is_err()
        );
        assert!(
            validate_update_config(&UpdateUserConfig {
                mode: "".into(),
                interval_hours: 24,
            })
            .is_err()
        );
        assert!(
            validate_update_config(&UpdateUserConfig {
                mode: "manual".into(),
                interval_hours: 0,
            })
            .is_err()
        );
        assert!(
            validate_update_config(&UpdateUserConfig {
                mode: "auto".into(),
                interval_hours: 721,
            })
            .is_err()
        );
    }

    #[test]
    fn to_public_normalizes_invalid_update_config_from_disk() {
        let cfg = DesktopConfig {
            update: UpdateUserConfig {
                mode: "bogus".into(),
                interval_hours: 0,
            },
            ..Default::default()
        };
        assert_eq!(
            cfg.to_public().update,
            UpdateUserConfig {
                mode: "manual".into(),
                interval_hours: 24,
            }
        );
    }
}
