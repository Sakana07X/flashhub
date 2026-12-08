//! 微信 4.2.x 本地只读环境探测：注册表、进程枚举、数据目录与 db_storage 库文件发现。

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// 单个被发现的数据库文件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbFileEntry {
    /// 相对于 `db_storage` 的路径（统一使用 `/` 分隔），例如 `message/message_0.db`。
    pub rel_path: String,
    /// 磁盘绝对路径。
    pub abs_path: PathBuf,
    /// 对应的 `-wal` 路径。
    pub wal_path: PathBuf,
}

/// 微信环境探测结果（只读）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiscoveryResult {
    pub wechat_running: bool,
    pub wechat_pids: Vec<u32>,
    pub wechat_version: Option<String>,
    pub install_path: Option<PathBuf>,
    pub data_dir: Option<PathBuf>,
    pub account: Option<String>,
    pub db_storage_dir: Option<PathBuf>,
    pub db_files: Vec<DbFileEntry>,
}

/// 打开只读文件；Windows 下显式设置共享读写删除标志，绝不阻塞或锁死微信自身写入。
pub fn open_read_shared(path: &Path) -> std::io::Result<File> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        };
        OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .open(path)
    }
    #[cfg(not(windows))]
    {
        OpenOptions::new().read(true).open(path)
    }
}

/// 探测本机微信安装、运行状态、数据根、账号与 `db_storage/*.db` 文件列表。
pub fn discover_environment(
    data_dir_override: Option<&str>,
    account_override: Option<&str>,
) -> DiscoveryResult {
    let mut res = probe_os_wechat();

    let root = resolve_data_root(data_dir_override);
    res.data_dir = root.clone();

    if let Some(ref data_root) = root
        && let Some((account, db_storage_dir)) = select_account_dir(data_root, account_override)
    {
        res.db_files = scan_db_storage(&db_storage_dir);
        res.account = Some(account);
        res.db_storage_dir = Some(db_storage_dir);
    }

    res
}

fn resolve_data_root(override_dir: Option<&str>) -> Option<PathBuf> {
    if let Some(raw) = override_dir.map(str::trim).filter(|s| !s.is_empty()) {
        let p = PathBuf::from(raw);
        if p.exists() {
            return Some(p);
        }
        return Some(p);
    }

    #[cfg(windows)]
    {
        if let Some(custom) = read_registry_data_dir()
            && custom.exists()
        {
            return Some(custom);
        }
        if let Some(profile) = std::env::var_os("USERPROFILE").filter(|s| !s.is_empty()) {
            let candidate = PathBuf::from(profile)
                .join("Documents")
                .join("xwechat_files");
            if candidate.exists() {
                return Some(candidate);
            }
        }
    }

    #[cfg(not(windows))]
    {
        if let Some(home) = std::env::var_os("HOME").filter(|s| !s.is_empty()) {
            let candidate = PathBuf::from(home).join("Documents").join("xwechat_files");
            if candidate.exists() {
                return Some(candidate);
            }
        }
    }

    None
}

fn select_account_dir(
    data_root: &Path,
    account_override: Option<&str>,
) -> Option<(String, PathBuf)> {
    // 若用户直接把 data_dir 指到了 `<account>` 或 `<account>/db_storage`，兼容识别
    if data_root.file_name().and_then(|n| n.to_str()) == Some("db_storage") && data_root.is_dir() {
        let acc = data_root
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or("default")
            .to_string();
        return Some((acc, data_root.to_path_buf()));
    }
    let direct_storage = data_root.join("db_storage");
    if direct_storage.is_dir() {
        let acc = data_root
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("default")
            .to_string();
        return Some((acc, direct_storage));
    }

    let entries = std::fs::read_dir(data_root).ok()?;
    let target = account_override.map(str::trim).filter(|s| !s.is_empty());

    let mut candidates: Vec<(String, PathBuf, u128)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let storage = path.join("db_storage");
        if !storage.is_dir() {
            continue;
        }
        if let Some(want) = target {
            let exact = name.eq_ignore_ascii_case(want);
            let prefix = name
                .to_ascii_lowercase()
                .starts_with(&format!("{}_", want.to_ascii_lowercase()));
            if !exact && !prefix {
                continue;
            }
        }
        let mtime = dir_activity_ns(&storage);
        candidates.push((name.to_string(), storage, mtime));
    }

    candidates.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
    candidates.into_iter().next().map(|(n, p, _)| (n, p))
}

fn dir_activity_ns(db_storage: &Path) -> u128 {
    let mut best = file_mtime_ns(db_storage);
    for sub in [
        "message/message_0.db-wal",
        "message/message_0.db",
        "contact/contact.db-wal",
        "contact/contact.db",
    ] {
        best = best.max(file_mtime_ns(&db_storage.join(sub)));
    }
    best
}

pub(crate) fn file_mtime_ns(path: &Path) -> u128 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

pub(crate) fn file_mtime_ms(path: &Path) -> i64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 递归扫描 `db_storage` 下全部 `.db` 文件，优先把 `contact.db` 和 `message_*.db` 排在前面。
pub fn scan_db_storage(db_storage: &Path) -> Vec<DbFileEntry> {
    let mut out = Vec::new();
    collect_dbs_recursive(db_storage, db_storage, &mut out);
    out.sort_by(|a, b| {
        db_priority(&a.rel_path)
            .cmp(&db_priority(&b.rel_path))
            .then_with(|| a.rel_path.cmp(&b.rel_path))
    });
    out
}

fn db_priority(rel_path: &str) -> u8 {
    if rel_path == "contact/contact.db" {
        0
    } else if rel_path.starts_with("message/message_") {
        1
    } else if rel_path.starts_with("session/") {
        2
    } else {
        3
    }
}

fn collect_dbs_recursive(root: &Path, dir: &Path, out: &mut Vec<DbFileEntry>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_dbs_recursive(root, &path, out);
            continue;
        }
        let is_db = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("db"));
        if !is_db {
            continue;
        }
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        let rel_path = rel
            .components()
            .filter_map(|c| c.as_os_str().to_str())
            .collect::<Vec<_>>()
            .join("/");
        let mut wal_os = path.as_os_str().to_os_string();
        wal_os.push("-wal");
        out.push(DbFileEntry {
            rel_path,
            abs_path: path,
            wal_path: PathBuf::from(wal_os),
        });
    }
}

#[cfg(windows)]
fn probe_os_wechat() -> DiscoveryResult {
    let (install_path, wechat_version) = read_registry_install_and_version();
    let wechat_pids = find_weixin_pids();
    DiscoveryResult {
        wechat_running: !wechat_pids.is_empty(),
        wechat_pids,
        wechat_version,
        install_path,
        ..Default::default()
    }
}

#[cfg(not(windows))]
fn probe_os_wechat() -> DiscoveryResult {
    DiscoveryResult::default()
}

#[cfg(windows)]
fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
fn read_reg_string(hkey: windows_sys::Win32::System::Registry::HKEY, name: &str) -> Option<String> {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{REG_EXPAND_SZ, REG_SZ, RegQueryValueExW};

    let wname = to_wide_null(name);
    let mut ty: u32 = 0;
    let mut size: u32 = 0;
    let status = unsafe {
        RegQueryValueExW(
            hkey,
            wname.as_ptr(),
            std::ptr::null(),
            &mut ty,
            std::ptr::null_mut(),
            &mut size,
        )
    };
    if status != ERROR_SUCCESS || size == 0 || (ty != REG_SZ && ty != REG_EXPAND_SZ) {
        return None;
    }
    let mut buf = vec![0u16; (size as usize).div_ceil(2)];
    let status = unsafe {
        RegQueryValueExW(
            hkey,
            wname.as_ptr(),
            std::ptr::null(),
            &mut ty,
            buf.as_mut_ptr().cast::<u8>(),
            &mut size,
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let val = String::from_utf16_lossy(&buf[..len]).trim().to_string();
    (!val.is_empty()).then_some(val)
}

#[cfg(windows)]
fn read_reg_version(
    hkey: windows_sys::Win32::System::Registry::HKEY,
    name: &str,
) -> Option<String> {
    if let Some(s) = read_reg_string(hkey, name) {
        return Some(s);
    }
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{REG_DWORD, RegQueryValueExW};

    let wname = to_wide_null(name);
    let mut ty: u32 = 0;
    let mut val: u32 = 0;
    let mut size: u32 = std::mem::size_of::<u32>() as u32;
    let status = unsafe {
        RegQueryValueExW(
            hkey,
            wname.as_ptr(),
            std::ptr::null(),
            &mut ty,
            (&mut val as *mut u32).cast::<u8>(),
            &mut size,
        )
    };
    if status != ERROR_SUCCESS || ty != REG_DWORD {
        return None;
    }
    Some(decode_packed_wx_version(val))
}

#[cfg(any(windows, test))]
fn decode_packed_wx_version(val: u32) -> String {
    let raw_major = (val >> 24) & 0xff;
    let major = if (raw_major & 0xf0) == 0x60 {
        raw_major & 0x0f
    } else {
        raw_major
    };
    let minor = (val >> 16) & 0xff;
    let patch = (val >> 8) & 0xff;
    let build = val & 0xff;
    format!("{major}.{minor}.{patch}.{build}")
}

#[cfg(windows)]
fn read_registry_install_and_version() -> (Option<PathBuf>, Option<String>) {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, RegCloseKey, RegOpenKeyExW,
    };

    let subkey = to_wide_null("Software\\Tencent\\Weixin");
    let mut hkey: HKEY = std::ptr::null_mut();
    let status =
        unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut hkey) };
    if status != ERROR_SUCCESS {
        return (None, None);
    }
    let install = read_reg_string(hkey, "InstallPath").map(PathBuf::from);
    let version = read_reg_version(hkey, "Version");
    unsafe {
        RegCloseKey(hkey);
    }
    (install, version)
}

#[cfg(windows)]
fn read_registry_data_dir() -> Option<PathBuf> {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, RegCloseKey, RegOpenKeyExW,
    };

    let subkey = to_wide_null("Software\\Tencent\\Weixin");
    let mut hkey: HKEY = std::ptr::null_mut();
    let status =
        unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut hkey) };
    if status != ERROR_SUCCESS {
        return None;
    }
    let path = read_reg_string(hkey, "FileSavePath")
        .filter(|s| !s.eq_ignore_ascii_case("MyDocument:"))
        .map(|s| PathBuf::from(s).join("xwechat_files"));
    unsafe {
        RegCloseKey(hkey);
    }
    path
}

#[cfg(windows)]
fn find_weixin_pids() -> Vec<u32> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };

    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap == INVALID_HANDLE_VALUE {
        return Vec::new();
    }
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
    let mut pids = Vec::new();

    if unsafe { Process32FirstW(snap, &mut entry) } != 0 {
        loop {
            let len = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
            if name.eq_ignore_ascii_case("Weixin.exe") {
                pids.push(entry.th32ProcessID);
            }
            if unsafe { Process32NextW(snap, &mut entry) } == 0 {
                break;
            }
        }
    }
    unsafe {
        CloseHandle(snap);
    }
    pids
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_packed_version_handles_tencent_encoding() {
        assert_eq!(decode_packed_wx_version(0x6402_010b), "4.2.1.11");
        assert_eq!(decode_packed_wx_version(0x0402_000d), "4.2.0.13");
    }

    #[test]
    fn discover_finds_account_and_prioritizes_contact_and_message_dbs() {
        let base = std::env::temp_dir().join(format!("flashhub-wx-disc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let db_storage = base.join("wxid_demo_1234").join("db_storage");
        std::fs::create_dir_all(db_storage.join("contact")).unwrap();
        std::fs::create_dir_all(db_storage.join("message")).unwrap();
        std::fs::create_dir_all(db_storage.join("sns")).unwrap();
        std::fs::write(db_storage.join("sns").join("sns.db"), b"x").unwrap();
        std::fs::write(db_storage.join("message").join("message_0.db"), b"x").unwrap();
        std::fs::write(db_storage.join("contact").join("contact.db"), b"x").unwrap();

        let res = discover_environment(Some(base.to_str().unwrap()), Some("wxid_demo"));
        assert_eq!(res.account.as_deref(), Some("wxid_demo_1234"));
        let rels: Vec<&str> = res.db_files.iter().map(|d| d.rel_path.as_str()).collect();
        assert_eq!(
            rels,
            vec!["contact/contact.db", "message/message_0.db", "sns/sns.db",]
        );
        let _ = std::fs::remove_dir_all(&base);
    }
}
