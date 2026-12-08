//! 微信 4.2.x C3 图片容器解密（明文 / 经典 V2 AES-128-ECB + raw + XOR 尾 / 单字节 XOR）与按需只读内存抓 Key。
//!
//! - 严格只读：使用 `open_read_shared` 与 `PROCESS_VM_READ | PROCESS_QUERY_INFORMATION`，绝不修改进程或微信目录；
//! - 16 字节图片密钥仅驻留内存，绝不落盘或写入日志。

use std::io::Read;
use std::path::{Path, PathBuf};

use aes::Aes128;
use aes::cipher::{BlockCipherDecrypt, KeyInit};

use crate::discover::open_read_shared;
use crate::schema::contact::md5_hex;

/// 微信 V2 图片容器 6 字节签名：`07 08 56 32 08 07`。
pub const V2_SIGNATURE: [u8; 6] = [0x07, 0x08, 0x56, 0x32, 0x08, 0x07];

const MAX_SINGLE_SAMPLE_AES_BYTES: usize = 1024 * 1024;
const XOR_TAIL_CANDIDATES: [u8; 3] = [0x4A, 0x88, 0x0E];
const PNG_MAGIC: [u8; 8] = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
const PNG_IEND: [u8; 8] = [0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82];

/// 识别到的媒体类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Jpeg,
    Png,
    Gif,
    Webp,
    Bmp,
    Pdf,
}

impl MediaKind {
    pub fn mime(self) -> &'static str {
        match self {
            Self::Jpeg => "image/jpeg",
            Self::Png => "image/png",
            Self::Gif => "image/gif",
            Self::Webp => "image/webp",
            Self::Bmp => "image/bmp",
            Self::Pdf => "application/pdf",
        }
    }

    pub fn ext(self) -> &'static str {
        match self {
            Self::Jpeg => "jpg",
            Self::Png => "png",
            Self::Gif => "gif",
            Self::Webp => "webp",
            Self::Bmp => "bmp",
            Self::Pdf => "pdf",
        }
    }
}

/// 解密后的媒体字节与类型信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedMedia {
    pub bytes: Vec<u8>,
    pub kind: MediaKind,
    pub mime: &'static str,
    pub ext: &'static str,
}

impl DecodedMedia {
    fn from_kind(bytes: Vec<u8>, kind: MediaKind) -> Self {
        Self {
            bytes,
            kind,
            mime: kind.mime(),
            ext: kind.ext(),
        }
    }
}

fn detect_image_magic(bytes: &[u8]) -> Option<MediaKind> {
    if bytes.len() >= 3 && bytes[0..3] == [0xFF, 0xD8, 0xFF] {
        return Some(MediaKind::Jpeg);
    }
    if bytes.len() >= 8 && bytes[0..8] == PNG_MAGIC {
        return Some(MediaKind::Png);
    }
    if bytes.len() >= 4 && &bytes[0..4] == b"GIF8" {
        return Some(MediaKind::Gif);
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some(MediaKind::Webp);
    }
    if bytes.len() >= 6 && &bytes[0..2] == b"BM" {
        return Some(MediaKind::Bmp);
    }
    None
}

fn detect_plaintext_magic(bytes: &[u8]) -> Option<MediaKind> {
    if let Some(img) = detect_image_magic(bytes) {
        return Some(img);
    }
    if bytes.len() >= 4 && &bytes[0..4] == b"%PDF" {
        return Some(MediaKind::Pdf);
    }
    None
}

fn is_strict_image_header(bytes: &[u8]) -> bool {
    if bytes.len() >= 3 && bytes[0..3] == [0xFF, 0xD8, 0xFF] {
        return true;
    }
    if bytes.len() >= 8 && bytes[0..8] == PNG_MAGIC {
        return true;
    }
    if bytes.len() >= 6 && (&bytes[0..6] == b"GIF87a" || &bytes[0..6] == b"GIF89a") {
        return true;
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return true;
    }
    if bytes.len() >= 10 && &bytes[0..2] == b"BM" && bytes[6..10] == [0, 0, 0, 0] {
        return true;
    }
    if bytes.len() >= 8 && &bytes[4..8] == b"ftyp" {
        return true;
    }
    false
}

fn compute_v2_aligned_len(aes_size: usize) -> anyhow::Result<usize> {
    (aes_size / 16)
        .checked_add(1)
        .and_then(|n| n.checked_mul(16))
        .ok_or_else(|| anyhow::anyhow!("V2 容器 aes_size 长度溢出"))
}

fn aes128_ecb_decrypt_blocks(ciphertext: &[u8], key16: &[u8; 16]) -> anyhow::Result<Vec<u8>> {
    if !ciphertext.len().is_multiple_of(16) || ciphertext.is_empty() {
        anyhow::bail!("AES-128-ECB 密文长度必须为 16 的正整数倍");
    }
    let cipher = Aes128::new_from_slice(key16)
        .map_err(|e| anyhow::anyhow!("初始化 AES-128 解密器失败: {e}"))?;
    let mut out = ciphertext.to_vec();
    for chunk in out.as_chunks_mut::<16>().0 {
        let block: &mut aes::Block = chunk
            .as_mut_slice()
            .try_into()
            .map_err(|_| anyhow::anyhow!("AES 块长度异常"))?;
        cipher.decrypt_block(block);
    }
    Ok(out)
}

fn pkcs7_unpad(buf: &mut Vec<u8>) -> anyhow::Result<()> {
    let Some(&last) = buf.last() else {
        anyhow::bail!("PKCS7 缓冲区为空");
    };
    let pad = last as usize;
    if !(1..=16).contains(&pad) || pad > buf.len() {
        anyhow::bail!("无效的 PKCS7 填充长度: {pad}");
    }
    let start = buf.len() - pad;
    if !buf[start..].iter().all(|&b| b as usize == pad) {
        anyhow::bail!("PKCS7 填充字节校验失败");
    }
    buf.truncate(start);
    Ok(())
}

fn pick_tail_xor_key(kind: MediaKind, tail_enc: &[u8]) -> u8 {
    if tail_enc.is_empty() {
        return XOR_TAIL_CANDIDATES[0];
    }
    match kind {
        MediaKind::Jpeg if tail_enc.len() >= 2 => {
            let k = tail_enc[tail_enc.len() - 1] ^ 0xD9;
            if (tail_enc[tail_enc.len() - 2] ^ k) == 0xFF {
                return k;
            }
        }
        MediaKind::Png if tail_enc.len() >= 8 => {
            let k = tail_enc[tail_enc.len() - 1] ^ 0x82;
            if tail_enc[tail_enc.len() - 8..]
                .iter()
                .enumerate()
                .all(|(idx, &b)| (b ^ k) == PNG_IEND[idx])
            {
                return k;
            }
        }
        MediaKind::Gif => {
            let k = tail_enc[tail_enc.len() - 1] ^ 0x3B;
            if XOR_TAIL_CANDIDATES.contains(&k) {
                return k;
            }
        }
        _ => {}
    }
    XOR_TAIL_CANDIDATES[0]
}

/// 按文档 §8.1 判定顺序解密 `.dat` 图片容器：
/// 1. 头部命中已知图片/文档 magic → 明文直通；
/// 2. 命中 V2 签名 `07 08 56 32 08 07` → AES-128-ECB（偏移 15）+ PKCS7 + raw 段 + XOR 尾段；
/// 3. 尝试单字节 XOR 解密（优先兼容 `{0x4A, 0x88, 0x0E}`，并校验完整 magic）。
pub fn decode_dat_bytes(raw: &[u8], aes_key_16: Option<&[u8; 16]>) -> anyhow::Result<DecodedMedia> {
    if raw.is_empty() {
        anyhow::bail!("输入 .dat 数据为空");
    }

    // 1. 明文直通
    if let Some(kind) = detect_plaintext_magic(raw) {
        return Ok(DecodedMedia::from_kind(raw.to_vec(), kind));
    }

    // 2. 经典 V2 容器
    if raw.len() >= 15 && raw[0..6] == V2_SIGNATURE {
        let aes_size = u32::from_le_bytes(raw[6..10].try_into().unwrap_or([0; 4])) as usize;
        let xor_size = u32::from_le_bytes(raw[10..14].try_into().unwrap_or([0; 4])) as usize;
        let aligned = compute_v2_aligned_len(aes_size)?;

        let min_needed = 15usize
            .checked_add(aligned)
            .and_then(|v| v.checked_add(xor_size))
            .ok_or_else(|| anyhow::anyhow!("V2 容器长度字段溢出"))?;
        if min_needed > raw.len() {
            anyhow::bail!(
                "V2 容器长度字段越界: need={min_needed} actual={}",
                raw.len()
            );
        }

        let key16 = aes_key_16
            .ok_or_else(|| anyhow::anyhow!("V2 图片容器需要 16 字节 AES 图片解密密钥"))?;

        let mut aes_plain = aes128_ecb_decrypt_blocks(&raw[15..15 + aligned], key16)?;
        pkcs7_unpad(&mut aes_plain)?;

        let kind = detect_image_magic(&aes_plain).ok_or_else(|| {
            anyhow::anyhow!("V2 AES 解密头部未命中已知图片 magic（密钥可能不匹配）")
        })?;

        let mid_start = 15 + aligned;
        let tail_start = raw.len() - xor_size;
        let raw_mid = &raw[mid_start..tail_start];
        let tail_enc = &raw[tail_start..];

        let mut out = Vec::with_capacity(aes_plain.len() + raw_mid.len() + tail_enc.len());
        out.extend_from_slice(&aes_plain);
        out.extend_from_slice(raw_mid);
        if !tail_enc.is_empty() {
            let xor_key = pick_tail_xor_key(kind, tail_enc);
            out.extend(tail_enc.iter().map(|&b| b ^ xor_key));
        }

        return Ok(DecodedMedia::from_kind(out, kind));
    }

    // 3. 经典单字节 XOR 解密：先试 {0x4A, 0x88, 0x0E}，再按首字节 XOR 差值反推
    let mut candidates = Vec::with_capacity(9);
    candidates.extend_from_slice(&XOR_TAIL_CANDIDATES);
    for first_plain in [0xFFu8, 0x89, b'G', b'R', b'B', b'%'] {
        let derived = raw[0] ^ first_plain;
        if !candidates.contains(&derived) {
            candidates.push(derived);
        }
    }

    let head_len = raw.len().min(16);
    for k in candidates {
        let mut head = [0u8; 16];
        for i in 0..head_len {
            head[i] = raw[i] ^ k;
        }
        if let Some(kind) = detect_plaintext_magic(&head[..head_len]) {
            let decoded: Vec<u8> = raw.iter().map(|&b| b ^ k).collect();
            return Ok(DecodedMedia::from_kind(decoded, kind));
        }
    }

    anyhow::bail!("无法识别的 .dat 图片容器格式或密钥不匹配")
}

/// 跨平台纯函数：用 16 字节候选密钥对 V2 样本偏移 15 做 AES-128-ECB 解密并验真图片 magic。
///
/// - 至少 2 个样本时：要求至少 2 个样本偏移 15 首块解密均命中严格图片 magic；
/// - 单样本时：校验 V2 头部签名、`15 + aligned` 长度充足、AES-128-ECB 解密 `sample[15..15 + aligned]`、
///   PKCS7 去填充以及严格图片 magic 命中（不依赖后续 raw 中段与 XOR 尾段字节）。
pub fn verify_media_key_against_samples(key16: &[u8; 16], sample_headers: &[&[u8]]) -> bool {
    if sample_headers.is_empty() {
        return false;
    }
    if sample_headers.len() == 1 {
        let sample = sample_headers[0];
        if sample.len() < 15 || sample[0..6] != V2_SIGNATURE {
            return false;
        }
        let Ok(aes_size_bytes): Result<[u8; 4], _> = sample[6..10].try_into() else {
            return false;
        };
        let aes_size = u32::from_le_bytes(aes_size_bytes) as usize;
        let Ok(aligned) = compute_v2_aligned_len(aes_size) else {
            return false;
        };
        if aligned > MAX_SINGLE_SAMPLE_AES_BYTES {
            return false;
        }
        let Some(end) = 15usize.checked_add(aligned) else {
            return false;
        };
        if sample.len() < end {
            return false;
        }
        let Ok(mut aes_plain) = aes128_ecb_decrypt_blocks(&sample[15..end], key16) else {
            return false;
        };
        if pkcs7_unpad(&mut aes_plain).is_err() {
            return false;
        }
        return is_strict_image_header(&aes_plain);
    }

    let Ok(cipher) = Aes128::new_from_slice(key16) else {
        return false;
    };
    let mut passed = 0usize;
    for sample in sample_headers {
        if sample.len() < 31 || sample[0..6] != V2_SIGNATURE {
            continue;
        }
        let mut block = [0u8; 16];
        block.copy_from_slice(&sample[15..31]);
        let Ok(aes_block) = <&mut aes::Block>::try_from(block.as_mut_slice()) else {
            continue;
        };
        cipher.decrypt_block(aes_block);
        if is_strict_image_header(&block) {
            passed += 1;
            if passed >= 2 {
                return true;
            }
        }
    }
    false
}

fn find_account_attach_dir(data_root: &Path, account: &str) -> Option<PathBuf> {
    let attach_base = data_root.join(account).join("msg").join("attach");
    if !attach_base.is_dir() {
        return None;
    }
    let exact = attach_base.join(md5_hex(account));
    if exact.is_dir() {
        return Some(exact);
    }
    if let Some((prefix, _)) = account.rsplit_once('_') {
        let stripped = attach_base.join(md5_hex(prefix));
        if stripped.is_dir() {
            return Some(stripped);
        }
    }
    None
}

fn sorted_month_dirs_desc(attach_dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(attach_dir) else {
        return Vec::new();
    };
    let mut dirs: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if p.is_dir() {
                let name = e.file_name().to_string_lossy().into_owned();
                Some((name, p))
            } else {
                None
            }
        })
        .collect();
    dirs.sort_by(|a, b| b.0.cmp(&a.0));
    dirs.into_iter().map(|(_, p)| p).collect()
}

/// 定位 `<data_root>/<account>/msg/attach/<md5(account)>/<YYYY-MM>/Img/<file_md5>[_t|_h].dat`。
pub fn resolve_dat_path(data_root: &Path, account: &str, file_md5: &str) -> Option<PathBuf> {
    let md5_clean = file_md5.trim();
    if md5_clean.is_empty() {
        return None;
    }
    let attach_dir = find_account_attach_dir(data_root, account)?;
    let md5_lower = md5_clean.to_ascii_lowercase();
    let candidates = [
        format!("{md5_clean}.dat"),
        format!("{md5_clean}_t.dat"),
        format!("{md5_clean}_h.dat"),
        format!("{md5_lower}.dat"),
        format!("{md5_lower}_t.dat"),
        format!("{md5_lower}_h.dat"),
    ];

    for month_dir in sorted_month_dirs_desc(&attach_dir) {
        let img_dir = month_dir.join("Img");
        if !img_dir.is_dir() {
            continue;
        }
        for name in &candidates {
            let p = img_dir.join(name);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

/// 从最新月份目录采样少量 V2 `.dat` 文件（严格只读 `open_read_shared`），用于图片密钥验真。
pub fn find_sample_v2_dats(data_root: &Path, account: &str, limit: usize) -> Vec<PathBuf> {
    if limit == 0 {
        return Vec::new();
    }
    let Some(attach_dir) = find_account_attach_dir(data_root, account) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for month_dir in sorted_month_dirs_desc(&attach_dir) {
        let img_dir = month_dir.join("Img");
        let Ok(entries) = std::fs::read_dir(&img_dir) else {
            continue;
        };
        let mut files: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.extension()
                        .and_then(|ext| ext.to_str())
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("dat"))
            })
            .collect();
        files.sort();
        for path in files {
            if is_v2_dat_file(&path) {
                found.push(path);
                if found.len() >= limit {
                    return found;
                }
            }
        }
    }
    found
}

fn is_v2_dat_file(path: &Path) -> bool {
    let Ok(mut file) = open_read_shared(path) else {
        return false;
    };
    let Ok(meta) = file.metadata() else {
        return false;
    };
    if meta.len() < 32 {
        return false;
    }
    let mut sig = [0u8; 6];
    file.read_exact(&mut sig).is_ok() && sig == V2_SIGNATURE
}

fn load_sample_buffers(sample_paths: &[PathBuf]) -> Vec<Vec<u8>> {
    let single_mode = sample_paths.len() == 1;
    let mut out = Vec::new();
    for path in sample_paths.iter().take(6) {
        let Ok(mut file) = open_read_shared(path) else {
            continue;
        };
        if single_mode {
            let mut hdr = [0u8; 15];
            if file.read_exact(&mut hdr).is_err() || hdr[0..6] != V2_SIGNATURE {
                continue;
            }
            let aes_size = u32::from_le_bytes([hdr[6], hdr[7], hdr[8], hdr[9]]) as usize;
            let Ok(aligned) = compute_v2_aligned_len(aes_size) else {
                continue;
            };
            if aligned > MAX_SINGLE_SAMPLE_AES_BYTES {
                continue;
            }
            let mut aes_ct = vec![0u8; aligned];
            if file.read_exact(&mut aes_ct).is_err() {
                continue;
            }
            let mut buf = Vec::with_capacity(15 + aligned);
            buf.extend_from_slice(&hdr);
            buf.extend_from_slice(&aes_ct);
            out.push(buf);
        } else {
            let mut buf = Vec::new();
            if file.take(64).read_to_end(&mut buf).is_ok()
                && buf.len() >= 31
                && buf[0..6] == V2_SIGNATURE
            {
                out.push(buf);
            }
        }
    }
    out
}

/// 按需从运行中微信进程只读内存捕获 16 字节图片 AES 密钥（非 Windows 平台返回 `None`）。
///
/// 仅以 `PROCESS_VM_READ | PROCESS_QUERY_INFORMATION` 遍历 `MEM_COMMIT | MEM_PRIVATE`（单区 ≤64MB），
/// 提取 `[0-9A-Za-z]{16,}` 连续片段中的 16 字节候选并用真实 V2 样本首块 magic 验真。
pub fn capture_media_key(pids: &[u32], sample_paths: &[PathBuf]) -> Option<[u8; 16]> {
    let sample_bufs = load_sample_buffers(sample_paths);
    if sample_bufs.is_empty() {
        return None;
    }
    let sample_refs: Vec<&[u8]> = sample_bufs.iter().map(Vec::as_slice).collect();

    #[cfg(windows)]
    {
        windows_impl::capture_media_key_win(pids, &sample_refs)
    }
    #[cfg(not(windows))]
    {
        let _ = (pids, sample_refs);
        None
    }
}

#[cfg(windows)]
mod windows_impl {
    use std::collections::HashSet;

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

    use super::verify_media_key_against_samples;

    const MAX_REGION_BYTES: usize = 64 * 1024 * 1024;
    const CHUNK_SIZE: usize = 4 * 1024 * 1024;

    struct ProcessHandle(HANDLE);
    impl Drop for ProcessHandle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    fn is_readable_private_region(mbi: &MEMORY_BASIC_INFORMATION) -> bool {
        if mbi.State != MEM_COMMIT || mbi.Type != MEM_PRIVATE {
            return false;
        }
        if mbi.RegionSize == 0 || mbi.RegionSize > MAX_REGION_BYTES {
            return false;
        }
        if (mbi.Protect & (PAGE_GUARD | PAGE_NOACCESS)) != 0 {
            return false;
        }
        let base_prot = mbi.Protect & 0xff;
        matches!(
            base_prot,
            PAGE_READONLY
                | PAGE_READWRITE
                | PAGE_WRITECOPY
                | PAGE_EXECUTE_READ
                | PAGE_EXECUTE_READWRITE
                | PAGE_EXECUTE_WRITECOPY
        )
    }

    fn read_mem(handle: HANDLE, addr: usize, buf: &mut [u8]) -> usize {
        let mut bytes_read: usize = 0;
        let ok = unsafe {
            ReadProcessMemory(
                handle,
                addr as *const core::ffi::c_void,
                buf.as_mut_ptr().cast::<core::ffi::c_void>(),
                buf.len(),
                &mut bytes_read,
            )
        };
        if ok == 0 { 0 } else { bytes_read }
    }

    pub(super) fn capture_media_key_win(pids: &[u32], sample_refs: &[&[u8]]) -> Option<[u8; 16]> {
        let mut tested: HashSet<[u8; 16]> = HashSet::new();
        let mut region_buf: Vec<u8> = Vec::new();

        for &pid in pids {
            let raw_handle =
                unsafe { OpenProcess(PROCESS_VM_READ | PROCESS_QUERY_INFORMATION, 0, pid) };
            if raw_handle.is_null() {
                continue;
            }
            let proc_handle = ProcessHandle(raw_handle);

            let mut addr: usize = 0;
            let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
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

                if is_readable_private_region(&mbi) {
                    let mut offset = 0usize;
                    let mut overlap: Vec<u8> = Vec::new();
                    while offset < size {
                        let to_read = (size - offset).min(CHUNK_SIZE);
                        region_buf.resize(to_read, 0);
                        let n = read_mem(proc_handle.0, base + offset, &mut region_buf);
                        if n == 0 {
                            overlap.clear();
                            offset += to_read;
                            continue;
                        }

                        let mut scan_slice = Vec::with_capacity(overlap.len() + n);
                        scan_slice.extend_from_slice(&overlap);
                        scan_slice.extend_from_slice(&region_buf[..n]);

                        if let Some(hit) =
                            scan_slice_for_media_key(&scan_slice, sample_refs, &mut tested)
                        {
                            return Some(hit);
                        }

                        let keep = n.min(31);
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
        None
    }

    fn scan_slice_for_media_key(
        buf: &[u8],
        sample_refs: &[&[u8]],
        tested: &mut HashSet<[u8; 16]>,
    ) -> Option<[u8; 16]> {
        let mut i = 0usize;
        while i < buf.len() {
            if !buf[i].is_ascii_alphanumeric() {
                i += 1;
                continue;
            }
            let start = i;
            while i < buf.len() && buf[i].is_ascii_alphanumeric() {
                i += 1;
            }
            let run = &buf[start..i];
            if run.len() >= 16 {
                for w in run.windows(16) {
                    let Ok(cand) = <[u8; 16]>::try_from(w) else {
                        continue;
                    };
                    if tested.insert(cand) && verify_media_key_against_samples(&cand, sample_refs) {
                        return Some(cand);
                    }
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use aes::cipher::BlockCipherEncrypt;

    use super::*;
    use crate::discover::now_ms;

    fn aes128_ecb_encrypt_pkcs7(plain: &[u8], key16: &[u8; 16]) -> Vec<u8> {
        let cipher = Aes128::new_from_slice(key16).unwrap();
        let pad = 16 - (plain.len() % 16);
        let mut buf = plain.to_vec();
        buf.resize(plain.len() + pad, pad as u8);
        for chunk in buf.as_chunks_mut::<16>().0 {
            let block: &mut aes::Block = chunk.as_mut_slice().try_into().unwrap();
            cipher.encrypt_block(block);
        }
        buf
    }

    fn build_synthetic_v2_jpeg(
        key16: &[u8; 16],
        xor_key: u8,
        aes_size: usize,
        xor_size: usize,
    ) -> (Vec<u8>, Vec<u8>) {
        // 构造合成 JPEG：FF D8 FF E0 ... 尾随 FF D9
        let total_plain_len = aes_size + 128 + xor_size;
        let mut plain = vec![0x42u8; total_plain_len];
        plain[0..4].copy_from_slice(&[0xFF, 0xD8, 0xFF, 0xE0]);
        plain[total_plain_len - 2..].copy_from_slice(&[0xFF, 0xD9]);

        let aes_ct = aes128_ecb_encrypt_pkcs7(&plain[..aes_size], key16);
        let expected_aligned = (aes_size / 16 + 1) * 16;
        assert_eq!(aes_ct.len(), expected_aligned);

        let mut container = Vec::new();
        container.extend_from_slice(&V2_SIGNATURE);
        container.extend_from_slice(&(aes_size as u32).to_le_bytes());
        container.extend_from_slice(&(xor_size as u32).to_le_bytes());
        container.push(0x00); // pad byte @14
        container.extend_from_slice(&aes_ct);
        container.extend_from_slice(&plain[aes_size..total_plain_len - xor_size]);
        for &b in &plain[total_plain_len - xor_size..] {
            container.push(b ^ xor_key);
        }
        (container, plain)
    }

    #[test]
    fn v2_container_roundtrip_and_wrong_key_rejection() {
        let key16 = *b"WxMediaKey123456";
        let (v2_bytes, expected_plain) = build_synthetic_v2_jpeg(&key16, 0x88, 1024, 64);

        let decoded = decode_dat_bytes(&v2_bytes, Some(&key16)).unwrap();
        assert_eq!(decoded.kind, MediaKind::Jpeg);
        assert_eq!(decoded.mime, "image/jpeg");
        assert_eq!(decoded.ext, "jpg");
        assert_eq!(decoded.bytes, expected_plain);

        // 缺少密钥或错误密钥均必须被拒绝
        assert!(decode_dat_bytes(&v2_bytes, None).is_err());
        assert!(decode_dat_bytes(&v2_bytes, Some(b"WrongMediaKey999")).is_err());
    }

    #[test]
    fn plaintext_passthrough_and_single_byte_xor_work() {
        // 1. 明文 PNG / PDF 直通
        let mut png = Vec::from(PNG_MAGIC);
        png.extend_from_slice(b"IHDR_TEST");
        let dec_png = decode_dat_bytes(&png, None).unwrap();
        assert_eq!(dec_png.kind, MediaKind::Png);
        assert_eq!(dec_png.bytes, png);

        let pdf = b"%PDF-1.7\n1 0 obj\n".to_vec();
        let dec_pdf = decode_dat_bytes(&pdf, None).unwrap();
        assert_eq!(dec_pdf.kind, MediaKind::Pdf);
        assert_eq!(dec_pdf.mime, "application/pdf");

        // 2. 经典单字节 XOR (0x4A 与自定义 0x5C)
        let mut gif = b"GIF89a\x01\x00\x01\x00".to_vec();
        gif.push(0x3B);
        let xor_4a: Vec<u8> = gif.iter().map(|&b| b ^ 0x4A).collect();
        let dec_gif = decode_dat_bytes(&xor_4a, None).unwrap();
        assert_eq!(dec_gif.kind, MediaKind::Gif);
        assert_eq!(dec_gif.bytes, gif);

        let mut webp = b"RIFF\x20\x00\x00\x00WEBP".to_vec();
        webp.extend_from_slice(b"VP8 ");
        let xor_5c: Vec<u8> = webp.iter().map(|&b| b ^ 0x5C).collect();
        let dec_webp = decode_dat_bytes(&xor_5c, None).unwrap();
        assert_eq!(dec_webp.kind, MediaKind::Webp);
        assert_eq!(dec_webp.bytes, webp);
    }

    #[test]
    fn verify_media_key_against_samples_requires_two_samples_or_single_full_decode() {
        let key16 = *b"AbCdEfGh12345678";
        let wrong_key = *b"0000000000000000";

        let (s1, _) = build_synthetic_v2_jpeg(&key16, 0x4A, 1024, 32);

        // PNG V2 样本
        let mut png_plain = vec![0u8; 1024 + 64];
        let png_len = png_plain.len();
        png_plain[..8].copy_from_slice(&PNG_MAGIC);
        png_plain[png_len - 8..].copy_from_slice(&PNG_IEND);
        let aes_ct = aes128_ecb_encrypt_pkcs7(&png_plain[..1024], &key16);
        let mut s2 = Vec::new();
        s2.extend_from_slice(&V2_SIGNATURE);
        s2.extend_from_slice(&1024u32.to_le_bytes());
        s2.extend_from_slice(&32u32.to_le_bytes());
        s2.push(0);
        s2.extend_from_slice(&aes_ct);
        s2.extend_from_slice(&png_plain[1024..png_plain.len() - 32]);
        for &b in &png_plain[png_plain.len() - 32..] {
            s2.push(b ^ 0x0E);
        }

        // 双样本验真
        assert!(verify_media_key_against_samples(&key16, &[&s1, &s2]));
        assert!(!verify_media_key_against_samples(&wrong_key, &[&s1, &s2]));

        // 仅 1 个有效 + 1 个坏样本 -> 不满足 >=2，必须拒绝
        let bogus = vec![0u8; 64];
        assert!(!verify_media_key_against_samples(&key16, &[&s1, &bogus]));

        // 单样本走完整解码验真
        assert!(verify_media_key_against_samples(&key16, &[&s1]));
        assert!(!verify_media_key_against_samples(&wrong_key, &[&s1]));
    }

    #[test]
    fn resolve_dat_path_and_find_sample_v2_dats_work() {
        let base = std::env::temp_dir().join(format!(
            "flashhub-media-resolve-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let account = "wxid_media_demo";
        let acc_md5 = md5_hex(account);
        let old_img = base
            .join(account)
            .join("msg")
            .join("attach")
            .join(&acc_md5)
            .join("2025-11")
            .join("Img");
        let new_img = base
            .join(account)
            .join("msg")
            .join("attach")
            .join(&acc_md5)
            .join("2026-12")
            .join("Img");
        std::fs::create_dir_all(&old_img).unwrap();
        std::fs::create_dir_all(&new_img).unwrap();

        let key16 = *b"SampleKey1234567";
        let (v2, _) = build_synthetic_v2_jpeg(&key16, 0x4A, 1024, 16);
        let target_t = new_img.join("abcd1234_t.dat");
        let non_v2 = new_img.join("plain_ignore.dat");
        std::fs::write(&target_t, &v2).unwrap();
        std::fs::write(&non_v2, b"not-a-v2-container-just-plain").unwrap();

        let resolved = resolve_dat_path(&base, account, "abcd1234").unwrap();
        assert_eq!(resolved, target_t);
        assert!(resolve_dat_path(&base, account, "missing_md5").is_none());

        let samples = find_sample_v2_dats(&base, account, 4);
        assert_eq!(samples, vec![target_t]);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn single_large_v2_sample_over_256kib_verifies_via_aes_header_and_pkcs7() {
        let base = std::env::temp_dir().join(format!(
            "flashhub-media-large-single-{}-{}",
            std::process::id(),
            now_ms()
        ));
        std::fs::create_dir_all(&base).unwrap();

        let key16 = *b"LargeV2Key123456";
        let wrong_key = *b"WrongV2Key654321";
        let aes_size = 1024usize;
        let xor_size = 64usize;
        let mid_size = 320 * 1024usize;
        let total_plain_len = aes_size + mid_size + xor_size;
        let mut plain = vec![0x42u8; total_plain_len];
        plain[0..4].copy_from_slice(&[0xFF, 0xD8, 0xFF, 0xE0]);
        plain[total_plain_len - 2..].copy_from_slice(&[0xFF, 0xD9]);

        let aes_ct = aes128_ecb_encrypt_pkcs7(&plain[..aes_size], &key16);
        let mut container = Vec::with_capacity(15 + aes_ct.len() + mid_size + xor_size);
        container.extend_from_slice(&V2_SIGNATURE);
        container.extend_from_slice(&(aes_size as u32).to_le_bytes());
        container.extend_from_slice(&(xor_size as u32).to_le_bytes());
        container.push(0x00);
        container.extend_from_slice(&aes_ct);
        container.extend_from_slice(&plain[aes_size..total_plain_len - xor_size]);
        for &b in &plain[total_plain_len - xor_size..] {
            container.push(b ^ 0x4A);
        }
        assert!(container.len() > 300 * 1024);

        let sample_path = base.join("large_single.dat");
        std::fs::write(&sample_path, &container).unwrap();

        let bufs = load_sample_buffers(std::slice::from_ref(&sample_path));
        assert_eq!(bufs.len(), 1);
        assert_eq!(bufs[0].len(), 15 + aes_ct.len());

        assert!(verify_media_key_against_samples(&key16, &[&bufs[0]]));
        assert!(!verify_media_key_against_samples(&wrong_key, &[&bufs[0]]));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn v2_aligned_len_checked_rejects_overflow() {
        assert!(compute_v2_aligned_len(usize::MAX).is_err());
        assert_eq!(compute_v2_aligned_len(1024).unwrap(), 1040);
    }
}
