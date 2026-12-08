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

    let root = resolve_data_root(data_dir_override, &res.wechat_pids);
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

fn resolve_data_root(override_dir: Option<&str>, wechat_pids: &[u32]) -> Option<PathBuf> {
    // 1. 显式 data_dir_override（最高优先）
    if let Some(raw) = override_dir.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(raw));
    }

    let mut base_candidates = Vec::new();

    #[cfg(windows)]
    {
        // 2. %APPDATA%\Tencent\xwechat\config\*.ini 及 all_users\config\*
        if let Some(appdata) = std::env::var_os("APPDATA").filter(|s| !s.is_empty()) {
            base_candidates.extend(read_xwechat_config_candidates(Path::new(&appdata)));
        }
        // 3. 注册表 HKCU\Software\Tencent\{Weixin,WeChat}\FileSavePath
        for reg_path in read_registry_data_dir_candidates() {
            base_candidates.extend(expand_xwechat_candidate_dirs(&reg_path));
        }
        // 4. Windows「文档」已知目录（User Shell Folders + Shell Folders + %USERPROFILE%\Documents）
        for personal in read_registry_personal_dirs() {
            base_candidates.push(personal.join("xwechat_files"));
        }
        if let Some(profile) = std::env::var_os("USERPROFILE").filter(|s| !s.is_empty()) {
            base_candidates.push(
                PathBuf::from(profile)
                    .join("Documents")
                    .join("xwechat_files"),
            );
        }
    }

    #[cfg(not(windows))]
    {
        let _ = wechat_pids;
        if let Some(home) = std::env::var_os("HOME").filter(|s| !s.is_empty()) {
            base_candidates.push(PathBuf::from(home).join("Documents").join("xwechat_files"));
        }
    }

    if let Some(active) = pick_active_xwechat_root(&base_candidates) {
        return Some(active);
    }

    // 5. 运行中 Weixin.exe 进程 MEM_PRIVATE 只读路径探测（兜底任意深度自定义目录）
    #[cfg(windows)]
    let proc_candidates = if !wechat_pids.is_empty() {
        probe_process_xwechat_roots(wechat_pids)
    } else {
        Vec::new()
    };
    #[cfg(windows)]
    if let Some(active) = pick_active_xwechat_root(&proc_candidates) {
        return Some(active);
    }

    // 6. 常见盘符根 C..=Z 快检（离线兜底，绝不递归全盘扫描）
    #[cfg(windows)]
    let drive_candidates = probe_common_drive_roots();
    #[cfg(windows)]
    if let Some(active) = pick_active_xwechat_root(&drive_candidates) {
        return Some(active);
    }

    // 若均未包含有效账号 db_storage，则按优先级回落首个存在的目录
    if let Some(existing) = pick_existing_dir(&base_candidates) {
        return Some(existing);
    }
    #[cfg(windows)]
    if let Some(existing) = pick_existing_dir(&proc_candidates) {
        return Some(existing);
    }
    #[cfg(windows)]
    if let Some(existing) = pick_existing_dir(&drive_candidates) {
        return Some(existing);
    }

    None
}

/// 解析 `%APPDATA%\Tencent\xwechat\config\*.ini` 单文件内容（限制 <= 64KB，去除 BOM/NUL/首尾空白）。
pub fn parse_xwechat_ini_candidate(raw: &[u8]) -> Option<PathBuf> {
    const MAX_INI_BYTES: usize = 64 * 1024;
    if raw.is_empty() || raw.len() > MAX_INI_BYTES {
        return None;
    }

    let decoded = if let Some(rest) = raw.strip_prefix(&[0xff, 0xfe]) {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&[lo, hi]| u16::from_le_bytes([lo, hi]))
            .collect();
        String::from_utf16_lossy(&units)
    } else if let Some(rest) = raw.strip_prefix(&[0xfe, 0xff]) {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&[hi, lo]| u16::from_be_bytes([hi, lo]))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        let body = raw.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(raw);
        String::from_utf8_lossy(body).into_owned()
    };

    let cleaned: String = decoded
        .chars()
        .filter(|&c| c != '\0' && c != '\u{feff}')
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("MyDocument:")
        || trimmed.contains(['\r', '\n'])
        || trimmed.starts_with('[')
    {
        return None;
    }

    Some(PathBuf::from(trimmed))
}

fn push_unique_path(out: &mut Vec<PathBuf>, p: PathBuf) {
    if !out.contains(&p) {
        out.push(p);
    }
}

fn is_invalid_win_path_char(c: char) -> bool {
    c.is_control() || matches!(c, '"' | '<' | '>' | '|' | '?' | '*')
}

fn join_win_parts(parts: &[&str]) -> String {
    if parts.len() == 1 && parts[0].ends_with(':') {
        format!("{}\\", parts[0])
    } else {
        parts.join("\\")
    }
}

/// 从任意文本中提取微信数据根目录候选（支持完整 `db_storage` / `xwechat_files` 路径及纯存储根目录）。
pub fn extract_xwechat_roots_from_text(text: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0usize;

    while i + 3 <= bytes.len() {
        let is_drive = bytes[i].is_ascii_alphabetic()
            && bytes[i + 1] == b':'
            && (bytes[i + 2] == b'\\' || bytes[i + 2] == b'/')
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric());
        if !is_drive {
            i += 1;
            continue;
        }

        let rest = &text[i..];
        let end_rel = rest
            .char_indices()
            .find(|&(idx, c)| {
                if is_invalid_win_path_char(c) {
                    return true;
                }
                // 同一行内出现下一个盘符 ` X:\` 时截断
                idx >= 3
                    && c.is_ascii_whitespace()
                    && rest[idx..]
                        .trim_start()
                        .as_bytes()
                        .get(1..3)
                        .is_some_and(|s| s == b":\\" || s == b":/")
            })
            .map(|(idx, _)| idx)
            .unwrap_or(rest.len());
        let raw_slice = rest[..end_rel].trim_end_matches(['\\', '/', ' ', '\t']);
        if raw_slice.len() >= 3 && !raw_slice.eq_ignore_ascii_case("MyDocument:") {
            let parts: Vec<&str> = raw_slice
                .split(['\\', '/'])
                .filter(|s| !s.is_empty())
                .collect();
            if let Some(xw_idx) = parts
                .iter()
                .position(|p| p.eq_ignore_ascii_case("xwechat_files"))
            {
                let root = join_win_parts(&parts[..=xw_idx]);
                push_unique_path(&mut out, PathBuf::from(root));
            } else if let Some(db_idx) = parts
                .iter()
                .position(|p| p.eq_ignore_ascii_case("db_storage"))
            {
                if db_idx >= 2 {
                    let root = join_win_parts(&parts[..db_idx - 1]);
                    push_unique_path(&mut out, PathBuf::from(root));
                }
                if db_idx >= 1 {
                    let acc_dir = join_win_parts(&parts[..db_idx]);
                    push_unique_path(&mut out, PathBuf::from(acc_dir));
                }
            } else {
                for expanded in expand_xwechat_candidate_dirs(Path::new(raw_slice)) {
                    push_unique_path(&mut out, expanded);
                }
            }
        }
        i += end_rel.max(3);
    }

    out
}

fn is_utf8_path_byte(b: u8) -> bool {
    b >= 0x20 && b != 0x7f && !matches!(b, b'"' | b'<' | b'>' | b'|' | b'?' | b'*')
}

fn is_u16_path_unit(u: u16) -> bool {
    u >= 0x20 && u != 0x7f && !matches!(u, 0x22 | 0x3c | 0x3e | 0x7c | 0x3f | 0x2a)
}

/// 从任意二进制切片（如进程 `MEM_PRIVATE` 或配置文件字节）中提取 UTF-8 / UTF-16LE 的 `db_storage` 与 `xwechat_files` 根路径。
pub fn extract_db_storage_roots_from_bytes(buf: &[u8]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    const MAX_BACK: usize = 512;
    const MAX_FWD: usize = 512;

    // 1. UTF-8（含中文等多字节路径）扫描 `db_storage` 与 `xwechat_files`
    for needle in [b"db_storage".as_slice(), b"xwechat_files".as_slice()] {
        let finder = memchr::memmem::Finder::new(needle);
        for hit in finder.find_iter(buf) {
            let back_lim = hit.saturating_sub(MAX_BACK);
            let mut start = hit;
            let mut drive_start = None;
            while start > back_lim {
                if !is_utf8_path_byte(buf[start - 1]) {
                    break;
                }
                start -= 1;
                if start + 3 <= hit
                    && buf[start].is_ascii_alphabetic()
                    && buf[start + 1] == b':'
                    && (buf[start + 2] == b'\\' || buf[start + 2] == b'/')
                    && buf.get(start + 3).is_none_or(|&c| c != b'/' && c != b'\\')
                {
                    drive_start = Some(start);
                    break;
                }
            }
            if let Some(ds) = drive_start {
                let fwd_lim = (hit + needle.len() + MAX_FWD).min(buf.len());
                let mut end = hit + needle.len();
                while end < fwd_lim && is_utf8_path_byte(buf[end]) {
                    end += 1;
                }
                let valid_slice = match std::str::from_utf8(&buf[ds..end]) {
                    Ok(s) => Some(s),
                    Err(e) if ds + e.valid_up_to() >= hit + needle.len() => {
                        std::str::from_utf8(&buf[ds..ds + e.valid_up_to()]).ok()
                    }
                    Err(_) => None,
                };
                if let Some(s) = valid_slice {
                    for p in extract_xwechat_roots_from_text(s) {
                        push_unique_path(&mut out, p);
                    }
                }
            }
        }
    }

    // 2. UTF-16LE 扫描 `db_storage` 与 `xwechat_files`
    let utf16_needles: &[&[u8]] = &[
        b"d\0b\0_\0s\0t\0o\0r\0a\0g\0e\0",
        b"x\0w\0e\0c\0h\0a\0t\0_\0f\0i\0l\0e\0s\0",
    ];
    for needle in utf16_needles {
        let finder = memchr::memmem::Finder::new(needle);
        for hit in finder.find_iter(buf) {
            let back_lim = hit.saturating_sub(MAX_BACK * 2);
            let mut start = hit;
            let mut drive_start = None;
            while start >= back_lim + 2 {
                let u = u16::from_le_bytes([buf[start - 2], buf[start - 1]]);
                if !is_u16_path_unit(u) {
                    break;
                }
                start -= 2;
                if start + 6 <= hit
                    && buf[start + 1] == 0
                    && buf[start].is_ascii_alphabetic()
                    && buf[start + 2] == b':'
                    && buf[start + 3] == 0
                    && (buf[start + 4] == b'\\' || buf[start + 4] == b'/')
                    && buf[start + 5] == 0
                {
                    drive_start = Some(start);
                    break;
                }
            }
            if let Some(ds) = drive_start {
                let fwd_lim = (hit + needle.len() + MAX_FWD * 2).min(buf.len());
                let mut end = hit + needle.len();
                while end + 2 <= fwd_lim {
                    let u = u16::from_le_bytes([buf[end], buf[end + 1]]);
                    if !is_u16_path_unit(u) {
                        break;
                    }
                    end += 2;
                }
                let units: Vec<u16> = buf[ds..end]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|&[lo, hi]| u16::from_le_bytes([lo, hi]))
                    .collect();
                if let Ok(s) = String::from_utf16(&units) {
                    for p in extract_xwechat_roots_from_text(&s) {
                        push_unique_path(&mut out, p);
                    }
                }
            }
        }
    }

    out
}

fn has_account_db_storage(root: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(root) else {
        return false;
    };
    entries
        .flatten()
        .any(|entry| entry.path().is_dir() && entry.path().join("db_storage").is_dir())
}

fn has_direct_or_account_db_storage(path: &Path) -> bool {
    (path.file_name().and_then(|n| n.to_str()) == Some("db_storage") && path.is_dir())
        || path.join("db_storage").is_dir()
        || has_account_db_storage(path)
}

/// 将原始配置路径展开为候选 `xwechat_files` 根目录列表：
/// 优先 `<path>\xwechat_files`，其次 `<path>` 本身（若以 `xwechat_files` 结尾或含 `db_storage`）。
pub fn expand_xwechat_candidate_dirs(raw_path: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let nested = raw_path.join("xwechat_files");
    out.push(nested);

    let ends_with_xwechat = raw_path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("xwechat_files"));
    if ends_with_xwechat || has_direct_or_account_db_storage(raw_path) {
        out.push(raw_path.to_path_buf());
    }
    out
}

fn pick_active_xwechat_root(candidates: &[PathBuf]) -> Option<PathBuf> {
    candidates
        .iter()
        .find(|cand| cand.is_dir() && select_account_dir(cand, None).is_some())
        .cloned()
}

fn pick_existing_dir(candidates: &[PathBuf]) -> Option<PathBuf> {
    candidates.iter().find(|cand| cand.is_dir()).cloned()
}

/// 从候选目录中选出最优的微信数据根目录：
/// 第一优先级为实际存在且包含有效账号 `db_storage` 的目录；否则回落为第一个存在的候选目录。
pub fn pick_xwechat_root_from_candidates(candidates: &[PathBuf]) -> Option<PathBuf> {
    pick_active_xwechat_root(candidates).or_else(|| pick_existing_dir(candidates))
}

#[cfg(any(windows, test))]
fn collect_sorted_files(dir: &Path, only_ini: bool) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            if !p.is_file() {
                return false;
            }
            if !only_ini {
                return true;
            }
            p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("ini"))
        })
        .collect();
    paths.sort();
    paths
}

#[cfg(any(windows, test))]
fn read_xwechat_config_candidates(appdata: &Path) -> Vec<PathBuf> {
    const MAX_CONFIG_FILE_BYTES: u64 = 64 * 1024;
    let xwechat = appdata.join("Tencent").join("xwechat");
    let config_files = collect_sorted_files(&xwechat.join("config"), true);
    let all_users_files = collect_sorted_files(&xwechat.join("all_users").join("config"), false);

    let mut out = Vec::new();
    for file in config_files.into_iter().chain(all_users_files) {
        let Ok(meta) = std::fs::metadata(&file) else {
            continue;
        };
        if meta.len() > MAX_CONFIG_FILE_BYTES {
            continue;
        }
        let Ok(bytes) = std::fs::read(&file) else {
            continue;
        };
        if let Some(raw_path) = parse_xwechat_ini_candidate(&bytes) {
            for cand in expand_xwechat_candidate_dirs(&raw_path) {
                push_unique_path(&mut out, cand);
            }
        }
        for extracted in extract_db_storage_roots_from_bytes(&bytes) {
            push_unique_path(&mut out, extracted);
        }
        // 也扫描纯文本（非 db_storage/xwechat_files 后缀）中的自定义父目录路径
        if let Ok(text) = std::str::from_utf8(&bytes) {
            for extracted in extract_xwechat_roots_from_text(text) {
                push_unique_path(&mut out, extracted);
            }
        }
    }
    out
}

/// 生成常见盘符根下的微信 4.x 顶层数据目录候选列表（不递归全盘）。
pub fn common_drive_xwechat_candidates(drive_roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for root in drive_roots {
        out.push(root.join("xwechat_files"));
        out.push(root.join("WeChat").join("xwechat_files"));
        out.push(root.join("Weixin").join("xwechat_files"));
        out.push(root.join("Tencent").join("xwechat_files"));
        out.push(root.join("Documents").join("xwechat_files"));
    }
    out
}

#[cfg(windows)]
fn probe_common_drive_roots() -> Vec<PathBuf> {
    let existing_drives: Vec<PathBuf> = ('C'..='Z')
        .map(|letter| PathBuf::from(format!("{letter}:\\")))
        .filter(|p| p.is_dir())
        .collect();
    common_drive_xwechat_candidates(&existing_drives)
}

#[cfg(any(windows, test))]
fn expand_windows_env_vars(raw: &str, lookup: impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after_start = &rest[start + 1..];
        if let Some(end) = after_start.find('%') {
            let var_name = &after_start[..end];
            if !var_name.is_empty()
                && let Some(val) = lookup(var_name)
                && !val.is_empty()
            {
                out.push_str(&val);
                rest = &after_start[end + 1..];
                continue;
            }
            out.push('%');
            out.push_str(var_name);
            out.push('%');
            rest = &after_start[end + 1..];
        } else {
            out.push_str(&rest[start..]);
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    out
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
    decode_packed_wx_version(val)
}

#[cfg(any(windows, test))]
fn parse_dotted_quad_version(name: &str) -> Option<(u32, u32, u32, u32)> {
    let mut parts = name.split('.');
    let a = parts.next()?;
    let b = parts.next()?;
    let c = parts.next()?;
    let d = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let is_digits = |s: &str| !s.is_empty() && s.bytes().all(|ch| ch.is_ascii_digit());
    if !is_digits(a) || !is_digits(b) || !is_digits(c) || !is_digits(d) {
        return None;
    }
    Some((
        a.parse().ok()?,
        b.parse().ok()?,
        c.parse().ok()?,
        d.parse().ok()?,
    ))
}

/// 扫描安装目录自身及直接子目录（形如 `a.b.c.d` 且包含 `Weixin.dll`），按数字四元组取最高版本号。
#[cfg(any(windows, test))]
pub fn detect_version_from_install_dir(install_path: &Path) -> Option<String> {
    let mut best: Option<((u32, u32, u32, u32), String)> = None;

    if let Some(self_name) = install_path.file_name().and_then(|n| n.to_str())
        && let Some(ver_tuple) = parse_dotted_quad_version(self_name)
        && install_path.join("Weixin.dll").is_file()
    {
        best = Some((ver_tuple, self_name.to_string()));
    }

    if let Ok(entries) = std::fs::read_dir(install_path) {
        for entry in entries.flatten() {
            let dir = entry.path();
            if !dir.is_dir() {
                continue;
            }
            let Some(name) = dir.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let Some(ver_tuple) = parse_dotted_quad_version(name) else {
                continue;
            };
            if !dir.join("Weixin.dll").is_file() {
                continue;
            }
            if best.as_ref().is_none_or(|(cur, _)| ver_tuple > *cur) {
                best = Some((ver_tuple, name.to_string()));
            }
        }
    }
    best.map(|(_, s)| s)
}

#[cfg(any(windows, test))]
fn decode_packed_wx_version(val: u32) -> Option<String> {
    let raw_major = (val >> 24) & 0xff;
    let major = if (raw_major & 0xf0) == 0x60 {
        raw_major & 0x0f
    } else {
        raw_major
    };
    if !(1..=20).contains(&major) {
        return None;
    }
    let minor = (val >> 16) & 0xff;
    let patch = (val >> 8) & 0xff;
    let build = val & 0xff;
    Some(format!("{major}.{minor}.{patch}.{build}"))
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
    let version = install
        .as_deref()
        .and_then(detect_version_from_install_dir)
        .or_else(|| read_reg_version(hkey, "Version"));
    unsafe {
        RegCloseKey(hkey);
    }
    (install, version)
}

#[cfg(windows)]
fn read_hkcu_string(subkey_str: &str, value_name: &str) -> Option<String> {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, RegCloseKey, RegOpenKeyExW,
    };

    let subkey = to_wide_null(subkey_str);
    let mut hkey: HKEY = std::ptr::null_mut();
    let status =
        unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut hkey) };
    if status != ERROR_SUCCESS {
        return None;
    }
    let val = read_reg_string(hkey, value_name);
    unsafe {
        RegCloseKey(hkey);
    }
    val
}

#[cfg(windows)]
fn read_registry_data_dir_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    for key in ["Software\\Tencent\\Weixin", "Software\\Tencent\\WeChat"] {
        if let Some(raw) = read_hkcu_string(key, "FileSavePath")
            && !raw.eq_ignore_ascii_case("MyDocument:")
        {
            let expanded = expand_windows_env_vars(&raw, |name| std::env::var(name).ok());
            let trimmed = expanded.trim();
            if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("MyDocument:") {
                push_unique_path(&mut out, PathBuf::from(trimmed));
            }
        }
    }
    out
}

#[cfg(windows)]
fn read_registry_personal_dirs() -> Vec<PathBuf> {
    let mut out = Vec::new();
    for subkey in [
        "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\User Shell Folders",
        "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Shell Folders",
    ] {
        if let Some(raw) = read_hkcu_string(subkey, "Personal") {
            let expanded = expand_windows_env_vars(&raw, |name| std::env::var(name).ok());
            let trimmed = expanded.trim();
            if !trimmed.is_empty() {
                push_unique_path(&mut out, PathBuf::from(trimmed));
            }
        }
    }
    out
}

#[cfg(windows)]
fn probe_process_xwechat_roots(pids: &[u32]) -> Vec<PathBuf> {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_PRIVATE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ,
        PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_NOACCESS, PAGE_READONLY,
        PAGE_READWRITE, PAGE_WRITECOPY, VirtualQueryEx,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ,
    };

    const MAX_REGION_BYTES: usize = 64 * 1024 * 1024;
    const CHUNK_SIZE: usize = 4 * 1024 * 1024;
    const OVERLAP_BYTES: usize = 512;

    struct ProcHandle(HANDLE);
    impl Drop for ProcHandle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    let mut found = Vec::new();
    for &pid in pids {
        let raw_handle =
            unsafe { OpenProcess(PROCESS_VM_READ | PROCESS_QUERY_INFORMATION, 0, pid) };
        if raw_handle.is_null() {
            continue;
        }
        let proc_handle = ProcHandle(raw_handle);

        let mut addr: usize = 0;
        let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let mut region_buf: Vec<u8> = Vec::new();

        while unsafe {
            VirtualQueryEx(
                proc_handle.0,
                addr as *const core::ffi::c_void,
                &mut mbi,
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        } == std::mem::size_of::<MEMORY_BASIC_INFORMATION>()
        {
            let base = mbi.BaseAddress as usize;
            let size = mbi.RegionSize;
            let next_addr = base.saturating_add(size);

            let readable = mbi.State == MEM_COMMIT
                && mbi.Type == MEM_PRIVATE
                && size > 0
                && size <= MAX_REGION_BYTES
                && (mbi.Protect & (PAGE_GUARD | PAGE_NOACCESS)) == 0
                && matches!(
                    mbi.Protect & 0xff,
                    PAGE_READONLY
                        | PAGE_READWRITE
                        | PAGE_WRITECOPY
                        | PAGE_EXECUTE_READ
                        | PAGE_EXECUTE_READWRITE
                        | PAGE_EXECUTE_WRITECOPY
                );

            if readable {
                let mut offset = 0usize;
                let mut overlap: Vec<u8> = Vec::new();
                while offset < size {
                    let to_read = (size - offset).min(CHUNK_SIZE);
                    region_buf.resize(to_read, 0);
                    let mut n: usize = 0;
                    let ok = unsafe {
                        ReadProcessMemory(
                            proc_handle.0,
                            (base + offset) as *const core::ffi::c_void,
                            region_buf.as_mut_ptr().cast::<core::ffi::c_void>(),
                            to_read,
                            &mut n,
                        )
                    };
                    if ok == 0 || n == 0 {
                        overlap.clear();
                        offset += to_read;
                        continue;
                    }

                    let mut slice = Vec::with_capacity(overlap.len() + n);
                    slice.extend_from_slice(&overlap);
                    slice.extend_from_slice(&region_buf[..n]);

                    for cand in extract_db_storage_roots_from_bytes(&slice) {
                        push_unique_path(&mut found, cand);
                    }
                    if pick_active_xwechat_root(&found).is_some() {
                        return found;
                    }

                    let keep = n.min(OVERLAP_BYTES);
                    overlap.clear();
                    overlap.extend_from_slice(&region_buf[n - keep..n]);
                    offset += n;
                }
            }

            if next_addr <= addr {
                break;
            }
            addr = next_addr;
        }
    }

    found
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
    fn decode_packed_version_handles_tencent_encoding_and_rejects_bogus_major() {
        assert_eq!(
            decode_packed_wx_version(0x6402_010b),
            Some("4.2.1.11".to_string())
        );
        assert_eq!(
            decode_packed_wx_version(0x0402_000d),
            Some("4.2.0.13".to_string())
        );
        // 微信 4.2.1.11 实机注册表 DWORD 0xf254210b（major=242）必须被拦截返回 None
        assert_eq!(decode_packed_wx_version(0xf254_210b), None);
        assert_eq!(decode_packed_wx_version(0x0001_0000), None);
    }

    #[test]
    fn detect_version_from_install_dir_picks_highest_quad_with_weixin_dll() {
        let base = std::env::temp_dir().join(format!("flashhub-wx-ver-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("4.1.0.2")).unwrap();
        std::fs::write(base.join("4.1.0.2").join("Weixin.dll"), b"dll").unwrap();
        std::fs::create_dir_all(base.join("4.2.1.11")).unwrap();
        std::fs::write(base.join("4.2.1.11").join("Weixin.dll"), b"dll").unwrap();
        // 更高版本但缺少 Weixin.dll 的目录（如卸载残留）应忽略
        std::fs::create_dir_all(base.join("9.9.9.9")).unwrap();
        // 非四元组目录应忽略
        std::fs::create_dir_all(base.join("locales")).unwrap();

        assert_eq!(
            detect_version_from_install_dir(&base),
            Some("4.2.1.11".to_string())
        );
        // InstallPath 直接指向版本目录时也能正确识别
        assert_eq!(
            detect_version_from_install_dir(&base.join("4.2.1.11")),
            Some("4.2.1.11".to_string())
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn parse_xwechat_ini_and_pick_priority_work_across_platforms() {
        assert_eq!(parse_xwechat_ini_candidate(b""), None);
        assert_eq!(parse_xwechat_ini_candidate(b"MyDocument:\r\n"), None);
        assert_eq!(parse_xwechat_ini_candidate(&[b'x'; 64 * 1024 + 1]), None);
        assert_eq!(
            parse_xwechat_ini_candidate(b"\xef\xbb\xbf  E:\\WeChatRoot\\  \0\r\n"),
            Some(PathBuf::from("E:\\WeChatRoot\\"))
        );

        let base = std::env::temp_dir().join(format!("flashhub-wx-ini-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let appdata = base.join("appdata");
        let cfg_dir = appdata.join("Tencent").join("xwechat").join("config");
        std::fs::create_dir_all(&cfg_dir).unwrap();

        // 01.ini 指向空目录（仅存在 xwechat_files 无账号），02.ini 指向有有效账号 db_storage 的目录
        let root_empty = base.join("empty_drive");
        std::fs::create_dir_all(root_empty.join("xwechat_files")).unwrap();
        let root_active = base.join("active_drive");
        std::fs::create_dir_all(
            root_active
                .join("xwechat_files")
                .join("wxid_real")
                .join("db_storage"),
        )
        .unwrap();

        std::fs::write(
            cfg_dir.join("01_empty.ini"),
            root_empty.to_string_lossy().as_bytes(),
        )
        .unwrap();
        std::fs::write(
            cfg_dir.join("02_active.ini"),
            root_active.to_string_lossy().as_bytes(),
        )
        .unwrap();
        std::fs::write(cfg_dir.join("03_mydoc.ini"), b"MyDocument:").unwrap();

        let cands = read_xwechat_config_candidates(&appdata);
        let picked = pick_xwechat_root_from_candidates(&cands);
        assert_eq!(picked, Some(root_active.join("xwechat_files")));

        // 校验 all_users\config\* 二进制/UTF-16LE 配置提取与多候选优先级
        let all_users_cfg = appdata
            .join("Tencent")
            .join("xwechat")
            .join("all_users")
            .join("config");
        std::fs::create_dir_all(&all_users_cfg).unwrap();
        let mut bin_payload = Vec::new();
        bin_payload.extend_from_slice(b"\x01\x02\x00");
        let utf16_path = root_active
            .join("xwechat_files")
            .join("wxid_real")
            .join("db_storage")
            .join("contact")
            .join("contact.db")
            .to_string_lossy()
            .into_owned();
        for u in utf16_path.encode_utf16() {
            bin_payload.extend_from_slice(&u.to_le_bytes());
        }
        bin_payload.extend_from_slice(b"\x00\x00");
        std::fs::write(all_users_cfg.join("user_paths.dat"), &bin_payload).unwrap();
        let all_cands = read_xwechat_config_candidates(&appdata);
        assert!(all_cands.contains(&root_active.join("xwechat_files")));

        // 若没有任何候选含有效账号 db_storage，则回落第一个存在的候选目录
        let only_empty = expand_xwechat_candidate_dirs(&root_empty);
        assert_eq!(
            pick_xwechat_root_from_candidates(&only_empty),
            Some(root_empty.join("xwechat_files"))
        );

        assert_eq!(
            expand_windows_env_vars("%USERPROFILE%\\Documents", |k| {
                (k == "USERPROFILE").then(|| "C:\\Profiles\\Demo".to_string())
            }),
            "C:\\Profiles\\Demo\\Documents"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn extract_db_storage_roots_supports_utf8_utf16le_and_common_drive_candidates() {
        let mut blob = Vec::new();
        blob.extend_from_slice(b"\x00\xffjunk");
        blob.extend_from_slice(
            b"F:\\MyData\\Apps\\WeChat4\\xwechat_files\\wxid_alpha\\db_storage\\message\\message_0.db",
        );
        blob.extend_from_slice(b"\x00\x00noise");
        for u in "G:\\CustomDir\\wxid_beta\\db_storage\\contact\\contact.db".encode_utf16() {
            blob.extend_from_slice(&u.to_le_bytes());
        }
        blob.extend_from_slice(b"\x00\x00");

        let extracted = extract_db_storage_roots_from_bytes(&blob);
        assert!(extracted.contains(&PathBuf::from("F:\\MyData\\Apps\\WeChat4\\xwechat_files")));
        assert!(extracted.contains(&PathBuf::from("G:\\CustomDir")));

        // 含中文父目录的 UTF-8 字节与 0x7f/非 UTF-8 尾部边界
        let mut cn_blob = Vec::new();
        cn_blob.extend_from_slice(b"\x00\x7f");
        cn_blob.extend_from_slice(
            "E:\\微信聊天记录\\xwechat_files\\wxid_cn\\db_storage\\message\\message_0.db"
                .as_bytes(),
        );
        cn_blob.extend_from_slice(b"\x7f\xff");
        let cn_extracted = extract_db_storage_roots_from_bytes(&cn_blob);
        assert!(cn_extracted.contains(&PathBuf::from("E:\\微信聊天记录\\xwechat_files")));

        let drive = PathBuf::from("E:\\");
        let drive_cands = common_drive_xwechat_candidates(std::slice::from_ref(&drive));
        assert_eq!(
            drive_cands,
            vec![
                drive.join("xwechat_files"),
                drive.join("WeChat").join("xwechat_files"),
                drive.join("Weixin").join("xwechat_files"),
                drive.join("Tencent").join("xwechat_files"),
                drive.join("Documents").join("xwechat_files"),
            ]
        );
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
