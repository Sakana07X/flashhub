//! 微信进程只读内存扫描与 `Weixin.dll` `.text` 节静态 XOR 常量提取。
//!
//! 非 Windows 平台提供零依赖编译通过的空桩；Windows 下仅使用 `PROCESS_VM_READ | PROCESS_QUERY_INFORMATION`
//! 只读打开进程，绝不注入、绝不写入进程内存或创建远程线程。

use std::path::Path;

use super::KeyCandidate;

#[derive(Debug, Default)]
pub struct MemoryScanOutcome {
    pub candidates: Vec<KeyCandidate>,
    pub scanned_regions: usize,
    pub scanned_bytes: u64,
    pub anchor_hits: usize,
    pub pe_xor_hits: usize,
}

/// 在 `Weixin.dll` 的代码节中提取 `4 × mov rdx, imm64` + `test rax, rax` 构成的 32 字节静态 XOR 常量。
/// 无论在哪个平台均可做纯 Rust PE 解析与单元测试。
pub fn extract_pe_static_xor_constants(pe_bytes: &[u8]) -> Vec<[u8; 32]> {
    let mut results = Vec::new();
    for (sec_offset, sec_size) in find_pe_code_sections(pe_bytes) {
        let end = sec_offset.saturating_add(sec_size).min(pe_bytes.len());
        if sec_offset >= end {
            continue;
        }
        let code = &pe_bytes[sec_offset..end];
        scan_code_for_xor_constants(code, &mut results);
    }
    results
}

fn read_u16_le(buf: &[u8], off: usize) -> Option<u16> {
    let slice: [u8; 2] = buf.get(off..off + 2)?.try_into().ok()?;
    Some(u16::from_le_bytes(slice))
}

fn read_u32_le(buf: &[u8], off: usize) -> Option<u32> {
    let slice: [u8; 4] = buf.get(off..off + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(slice))
}

/// 纯 Rust 解析 PE 头，定位具有 `IMAGE_SCN_CNT_CODE` (`0x20`) 标志的代码节 `(raw_offset, raw_size)`。
fn find_pe_code_sections(pe: &[u8]) -> Vec<(usize, usize)> {
    const IMAGE_SCN_CNT_CODE: u32 = 0x0000_0020;

    if pe.len() < 0x40 || pe.get(0..2) != Some(b"MZ") {
        return Vec::new();
    }
    let Some(pe_off_u32) = read_u32_le(pe, 0x3c) else {
        return Vec::new();
    };
    let pe_off = pe_off_u32 as usize;
    if pe.get(pe_off..pe_off + 4) != Some(b"PE\0\0") {
        return Vec::new();
    }
    let coff_off = pe_off + 4;
    let Some(num_sections) = read_u16_le(pe, coff_off + 2) else {
        return Vec::new();
    };
    let Some(opt_hdr_size) = read_u16_le(pe, coff_off + 16) else {
        return Vec::new();
    };
    let sec_table_off = coff_off + 20 + opt_hdr_size as usize;

    let mut out = Vec::new();
    for i in 0..num_sections as usize {
        let entry = sec_table_off + i * 40;
        if entry + 40 > pe.len() {
            break;
        }
        let raw_size = read_u32_le(pe, entry + 16).unwrap_or(0) as usize;
        let raw_ptr = read_u32_le(pe, entry + 20).unwrap_or(0) as usize;
        let chars = read_u32_le(pe, entry + 36).unwrap_or(0);
        if (chars & IMAGE_SCN_CNT_CODE) != 0 && raw_size > 0 {
            out.push((raw_ptr, raw_size));
        }
    }
    out
}

/// 在机器码中查找 4 条 `48 BA <imm64>`（中间允许少量寄存/存储指令）且紧随 `48 85 C0` 的模式。
fn scan_code_for_xor_constants(code: &[u8], out: &mut Vec<[u8; 32]>) {
    // `48 85 C0` = test rax, rax
    let finder = memchr::memmem::Finder::new(&[0x48, 0x85, 0xc0]);
    for pos in finder.find_iter(code) {
        let win_start = pos.saturating_sub(96);
        let window = &code[win_start..pos];
        // 从后往前搜集 `48 BA <8B>`，避免误把前导字节当成指令头
        let mut imm_positions = Vec::new();
        let mut i = 0usize;
        while i + 10 <= window.len() {
            if window[i] == 0x48 && window[i + 1] == 0xba {
                imm_positions.push(i + 2);
                i += 10;
            } else {
                i += 1;
            }
        }
        if imm_positions.len() >= 4 {
            let tail = &imm_positions[imm_positions.len() - 4..];
            let mut xor_const = [0u8; 32];
            for (idx, &off) in tail.iter().enumerate() {
                xor_const[idx * 8..(idx + 1) * 8].copy_from_slice(&window[off..off + 8]);
            }
            if !out.contains(&xor_const) {
                out.push(xor_const);
            }
        }
    }
}

/// 从内存切片中扫描 `x'<96hex>'` 候选。
pub fn scan_buffer_for_x_cipher_literals(buf: &[u8], out: &mut Vec<([u8; 32], [u8; 16])>) {
    // 最小长度 `x'` (2) + 96 hex + `'` (1) = 99
    if buf.len() < 99 {
        return;
    }
    for prefix in [b"x'".as_slice(), b"X'".as_slice()] {
        let finder = memchr::memmem::Finder::new(prefix);
        for pos in finder.find_iter(buf) {
            if pos + 99 > buf.len() {
                continue;
            }
            if buf[pos + 98] != b'\'' {
                continue;
            }
            let hex_slice = &buf[pos + 2..pos + 98];
            if !hex_slice.iter().all(|b| b.is_ascii_hexdigit()) {
                continue;
            }
            if let Ok(raw) = hex::decode(hex_slice)
                && raw.len() == 48
            {
                let mut enc = [0u8; 32];
                let mut salt = [0u8; 16];
                enc.copy_from_slice(&raw[..32]);
                salt.copy_from_slice(&raw[32..48]);
                if !out.contains(&(enc, salt)) {
                    out.push((enc, salt));
                }
            }
        }
    }
}

/// 校验已解密的 99 字节是否为 `x'<96hex>'` 并提取 `(enc_key, salt)`。
fn parse_99_x_literal(dec: &[u8; 99]) -> Option<([u8; 32], [u8; 16])> {
    if !dec[0].eq_ignore_ascii_case(&b'x') || dec[1] != b'\'' || dec[98] != b'\'' {
        return None;
    }
    let hex_slice = &dec[2..98];
    if !hex_slice.iter().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let raw = hex::decode(hex_slice).ok()?;
    if raw.len() != 48 {
        return None;
    }
    let mut enc = [0u8; 32];
    let mut salt = [0u8; 16];
    enc.copy_from_slice(&raw[..32]);
    salt.copy_from_slice(&raw[32..48]);
    Some((enc, salt))
}

fn try_decode_99_with_pad(raw99: &[u8; 99], pad32: &[u8; 32]) -> Option<([u8; 32], [u8; 16])> {
    if !(raw99[0] ^ pad32[0]).eq_ignore_ascii_case(&b'x')
        || (raw99[1] ^ pad32[1]) != b'\''
        || (raw99[98] ^ pad32[2]) != b'\''
    {
        return None;
    }
    let mut dec = [0u8; 99];
    for i in 0..99 {
        dec[i] = raw99[i] ^ pad32[i % 32];
    }
    parse_99_x_literal(&dec)
}

/// 解码微信 4.0/4.1 明文或 4.2.x 32 字节周期异或混淆的 `x'<64hex><32hex>'`（99 字节）。
///
/// 当 `cached_pad` 已命中同进程 32 字节掩码时直接复用，无需遍历 `db_salts`；
/// 否则利用磁盘 `.db` 明文前 16 字节 `salt` 的小写 32 字节 hex 推导出 `pad32` 并缓存。
pub fn decode_xor_obfuscated_x_literal(
    raw99: &[u8],
    db_salts: &[[u8; 16]],
    cached_pad: &mut Option<[u8; 32]>,
) -> Option<([u8; 32], [u8; 16])> {
    let raw_arr: &[u8; 99] = raw99.try_into().ok()?;

    // 1. 兼容 4.0/4.1 明文 99 字节
    if let Some(pair) = try_decode_99_with_pad(raw_arr, &[0u8; 32]) {
        return Some(pair);
    }

    // 2. 优先复用当次进程扫描已推导出的 32B 掩码
    if let Some(pad) = cached_pad.as_ref()
        && let Some(pair) = try_decode_99_with_pad(raw_arr, pad)
    {
        return Some(pair);
    }

    // 3. 用已知各库前 16 字节 salt 的 32B hex（兼容小写与大写）推导 pad32（明文第 66..98 字节恰好覆盖全部 32 个槽位）
    let mut fallback_match: Option<([u8; 32], [u8; 16], [u8; 32])> = None;
    for salt in db_salts {
        let lower_hex = hex::encode(salt);
        let upper_hex = lower_hex.to_ascii_uppercase();
        for (is_upper, salt_hex) in [(false, lower_hex.as_bytes()), (true, upper_hex.as_bytes())] {
            let mut pad32 = [0u8; 32];
            for j in 0..32 {
                pad32[(66 + j) % 32] = raw_arr[66 + j] ^ salt_hex[j];
            }
            if !(raw_arr[0] ^ pad32[0]).eq_ignore_ascii_case(&b'x')
                || (raw_arr[1] ^ pad32[1]) != b'\''
                || (raw_arr[98] ^ pad32[2]) != b'\''
            {
                continue;
            }
            if let Some((enc_key, dec_salt)) = try_decode_99_with_pad(raw_arr, &pad32)
                && dec_salt == *salt
            {
                let tail_ok = (0..32).all(|j| {
                    (raw_arr[66 + j] ^ pad32[(66 + j) % 32]).eq_ignore_ascii_case(&salt_hex[j])
                });
                if !tail_ok {
                    continue;
                }
                let case_consistent = (2..98).all(|idx| {
                    let ch = raw_arr[idx] ^ pad32[idx % 32];
                    !ch.is_ascii_alphabetic()
                        || if is_upper {
                            ch.is_ascii_uppercase()
                        } else {
                            ch.is_ascii_lowercase()
                        }
                });
                if case_consistent {
                    *cached_pad = Some(pad32);
                    return Some((enc_key, dec_salt));
                }
                if fallback_match.is_none() {
                    fallback_match = Some((enc_key, dec_salt, pad32));
                }
            }
        }
    }

    if let Some((enc_key, dec_salt, pad32)) = fallback_match {
        *cached_pad = Some(pad32);
        return Some((enc_key, dec_salt));
    }

    None
}

/// 执行只读进程内存与 PE 静态特征扫描（Windows 实装，非 Windows 返回空结果）。
pub fn scan_weixin_process(
    pids: &[u32],
    install_path: Option<&Path>,
    wechat_version: Option<&str>,
    db_salts: &[[u8; 16]],
) -> MemoryScanOutcome {
    #[cfg(windows)]
    {
        windows_impl::scan_weixin_process_win(pids, install_path, wechat_version, db_salts)
    }
    #[cfg(not(windows))]
    {
        let _ = (pids, install_path, wechat_version, db_salts);
        MemoryScanOutcome::default()
    }
}

#[cfg(windows)]
mod windows_impl {
    use std::collections::HashSet;
    use std::path::{Path, PathBuf};

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_IMAGE, MEM_PRIVATE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ,
        PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_NOACCESS, PAGE_READONLY,
        PAGE_READWRITE, PAGE_WRITECOPY, VirtualQueryEx,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ,
    };

    use super::{
        MemoryScanOutcome, decode_xor_obfuscated_x_literal, extract_pe_static_xor_constants,
        scan_buffer_for_x_cipher_literals,
    };
    use crate::key::{KeyCandidate, KeySource};

    const MAX_REGION_BYTES: usize = 64 * 1024 * 1024;
    const MAX_IMAGE_REGION_BYTES: usize = 128 * 1024 * 1024;
    const CHUNK_SIZE: usize = 4 * 1024 * 1024;
    const ANCHOR_STR: &[u8] = b"com.Tencent.WCDB.Config.Cipher";
    const ANCHOR_LEN: u64 = ANCHOR_STR.len() as u64;
    const USER_PTR_MIN: u64 = 0x10000;
    const USER_PTR_MAX: u64 = 0x0000_7fff_ffff_ffff;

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

    fn is_readable_region(
        mbi: &MEMORY_BASIC_INFORMATION,
        expected_type: u32,
        max_bytes: usize,
    ) -> bool {
        if mbi.State != MEM_COMMIT || mbi.Type != expected_type {
            return false;
        }
        if mbi.RegionSize == 0 || mbi.RegionSize > max_bytes {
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

    fn find_weixin_dll(install_path: Option<&Path>, version: Option<&str>) -> Option<PathBuf> {
        let root = install_path?;
        if let Some(ver) = version {
            let p = root.join(ver).join("Weixin.dll");
            if p.is_file() {
                return Some(p);
            }
        }
        let direct = root.join("Weixin.dll");
        if direct.is_file() {
            return Some(direct);
        }
        if let Ok(entries) = std::fs::read_dir(root) {
            for entry in entries.flatten() {
                let candidate = entry.path().join("Weixin.dll");
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
        None
    }

    fn push_unique_literal(seen: &mut Vec<([u8; 32], [u8; 16])>, pair: ([u8; 32], [u8; 16])) {
        if !seen.contains(&pair) {
            seen.push(pair);
        }
    }

    pub(super) fn scan_weixin_process_win(
        pids: &[u32],
        install_path: Option<&Path>,
        wechat_version: Option<&str>,
        db_salts: &[[u8; 16]],
    ) -> MemoryScanOutcome {
        let mut outcome = MemoryScanOutcome::default();
        let mut seen_literals: Vec<([u8; 32], [u8; 16])> = Vec::new();
        let mut seen_passphrases: HashSet<[u8; 32]> = HashSet::new();

        // 若存在 Weixin.dll，先提取 4× `mov rdx, imm64` 静态 XOR 常量兜底
        let xor_constants = find_weixin_dll(install_path, wechat_version)
            .and_then(|dll| std::fs::read(dll).ok())
            .map(|bytes| extract_pe_static_xor_constants(&bytes))
            .unwrap_or_default();
        outcome.pe_xor_hits = xor_constants.len();

        let anchor_finder = memchr::memmem::Finder::new(ANCHOR_STR);

        for &pid in pids {
            let raw_handle =
                unsafe { OpenProcess(PROCESS_VM_READ | PROCESS_QUERY_INFORMATION, 0, pid) };
            if raw_handle.is_null() {
                continue;
            }
            let proc_handle = ProcessHandle(raw_handle);

            // 第一遍：仅定位 MEM_IMAGE 中的 `com.Tencent.WCDB.Config.Cipher` 锚点地址
            let mut image_anchor_addrs: Vec<usize> = Vec::new();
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

                if is_readable_region(&mbi, MEM_IMAGE, MAX_IMAGE_REGION_BYTES) {
                    outcome.scanned_regions += 1;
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
                        outcome.scanned_bytes += n as u64;

                        let mut scan_slice = Vec::with_capacity(overlap.len() + n);
                        scan_slice.extend_from_slice(&overlap);
                        scan_slice.extend_from_slice(&region_buf[..n]);

                        for hit in anchor_finder.find_iter(&scan_slice) {
                            let abs_hit = (base + offset + hit).saturating_sub(overlap.len());
                            if !image_anchor_addrs.contains(&abs_hit) {
                                outcome.anchor_hits += 1;
                                image_anchor_addrs.push(abs_hit);
                            }
                        }

                        let keep = n.min(128);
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

            // 为每个 MEM_IMAGE 锚点预构造 16B 查找模式 `(anchor_ptr: u64, 30u64)`
            let needle_pairs: Vec<([u8; 16], memchr::memmem::Finder<'static>)> = image_anchor_addrs
                .iter()
                .map(|&a| {
                    let mut needle = [0u8; 16];
                    needle[..8].copy_from_slice(&(a as u64).to_le_bytes());
                    needle[8..16].copy_from_slice(&ANCHOR_LEN.to_le_bytes());
                    let finder = memchr::memmem::Finder::new(&needle).into_owned();
                    (needle, finder)
                })
                .collect();

            // 第二遍：单次遍历 MEM_PRIVATE（明文扫描 + 4.2.1.11 WCDB::Configs 指针链 + 旧版启发式兜底）
            let mut cached_pad: Option<[u8; 32]> = None;
            let mut private_anchor_addrs: Vec<usize> = Vec::new();
            let mut cfg_buf = [0u8; 256];
            let mut raw99 = [0u8; 99];

            addr = 0;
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

                if is_readable_region(&mbi, MEM_PRIVATE, MAX_REGION_BYTES) {
                    outcome.scanned_regions += 1;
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
                        outcome.scanned_bytes += n as u64;

                        let mut scan_slice = Vec::with_capacity(overlap.len() + n);
                        scan_slice.extend_from_slice(&overlap);
                        scan_slice.extend_from_slice(&region_buf[..n]);

                        // 保留明文 x'<96hex>' 扫描
                        scan_buffer_for_x_cipher_literals(&scan_slice, &mut seen_literals);

                        // 4.2.1.11 实机 WCDB::Configs 路径：+0=anchor_ptr, +8=30, +24=cfg_ptr
                        for (_, finder) in &needle_pairs {
                            for pos in finder.find_iter(&scan_slice) {
                                let abs_pos = (base + offset + pos).saturating_sub(overlap.len());
                                if !abs_pos.is_multiple_of(8) {
                                    continue;
                                }
                                let cfg_ptr = if pos + 32 <= scan_slice.len() {
                                    u64::from_le_bytes(
                                        scan_slice[pos + 24..pos + 32].try_into().unwrap_or([0; 8]),
                                    )
                                } else {
                                    let mut ptr8 = [0u8; 8];
                                    if read_mem(proc_handle.0, abs_pos + 24, &mut ptr8) != 8 {
                                        continue;
                                    }
                                    u64::from_le_bytes(ptr8)
                                };
                                if !(USER_PTR_MIN..=USER_PTR_MAX).contains(&cfg_ptr) {
                                    continue;
                                }
                                let n_cfg = read_mem(proc_handle.0, cfg_ptr as usize, &mut cfg_buf);
                                let mut j = 0usize;
                                while j + 16 <= n_cfg {
                                    let buf_ptr = u64::from_le_bytes(
                                        cfg_buf[j..j + 8].try_into().unwrap_or([0; 8]),
                                    );
                                    let buf_len = u64::from_le_bytes(
                                        cfg_buf[j + 8..j + 16].try_into().unwrap_or([0; 8]),
                                    );
                                    if buf_len == 99
                                        && (USER_PTR_MIN..=USER_PTR_MAX).contains(&buf_ptr)
                                        && read_mem(proc_handle.0, buf_ptr as usize, &mut raw99)
                                            == 99
                                        && let Some(pair) = decode_xor_obfuscated_x_literal(
                                            &raw99,
                                            db_salts,
                                            &mut cached_pad,
                                        )
                                    {
                                        push_unique_literal(&mut seen_literals, pair);
                                    }
                                    j += 8;
                                }
                            }
                        }

                        // 若私有堆中亦出现锚点字符串，保留旧版启发式扫描与 PE 静态 XOR 常量兜底
                        for hit in anchor_finder.find_iter(&scan_slice) {
                            let abs_hit = (base + offset + hit).saturating_sub(overlap.len());
                            if !private_anchor_addrs.contains(&abs_hit) {
                                outcome.anchor_hits += 1;
                                private_anchor_addrs.push(abs_hit);
                            }
                        }
                        if !xor_constants.is_empty() && seen_literals.is_empty() {
                            for hit in anchor_finder.find_iter(&scan_slice) {
                                let lo = hit.saturating_sub(256);
                                let hi = (hit + 512).min(scan_slice.len());
                                for w in scan_slice[lo..hi].windows(32) {
                                    if w.iter().any(|&b| b != 0) {
                                        for xc in &xor_constants {
                                            let mut p = [0u8; 32];
                                            for idx in 0..32 {
                                                p[idx] = w[idx] ^ xc[idx];
                                            }
                                            seen_passphrases.insert(p);
                                        }
                                    }
                                }
                            }
                        }

                        let keep = n.min(128);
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

            // 私有堆锚点周边 `(ptr, len)` 兜底探测
            if !private_anchor_addrs.is_empty() {
                let mut ptr_buf = vec![0u8; 4096];
                let mut target_buf = [0u8; 128];
                for &hit_addr in &private_anchor_addrs {
                    let probe_start = hit_addr.saturating_sub(2048);
                    let n = read_mem(proc_handle.0, probe_start, &mut ptr_buf);
                    if n < 16 {
                        continue;
                    }
                    let mut i = 0usize;
                    while i + 16 <= n {
                        let ptr_val =
                            u64::from_le_bytes(ptr_buf[i..i + 8].try_into().unwrap_or([0; 8]));
                        let len_val =
                            u64::from_le_bytes(ptr_buf[i + 8..i + 16].try_into().unwrap_or([0; 8]));
                        if (USER_PTR_MIN..=USER_PTR_MAX).contains(&ptr_val)
                            && (30..=128).contains(&len_val)
                        {
                            let tn = read_mem(
                                proc_handle.0,
                                ptr_val as usize,
                                &mut target_buf[..len_val as usize],
                            );
                            if tn == 99
                                && let Some(pair) = decode_xor_obfuscated_x_literal(
                                    &target_buf[..99],
                                    db_salts,
                                    &mut cached_pad,
                                )
                            {
                                push_unique_literal(&mut seen_literals, pair);
                            } else if tn >= 99 {
                                scan_buffer_for_x_cipher_literals(
                                    &target_buf[..tn],
                                    &mut seen_literals,
                                );
                            }
                            if tn >= 32 && !xor_constants.is_empty() {
                                for xc in &xor_constants {
                                    let mut p = [0u8; 32];
                                    for idx in 0..32 {
                                        p[idx] = target_buf[idx] ^ xc[idx];
                                    }
                                    seen_passphrases.insert(p);
                                }
                            }
                        }
                        i += 8;
                    }
                }
            }
        }

        for (enc_key, salt) in seen_literals {
            outcome.candidates.push(KeyCandidate::EncKeyWithSalt {
                enc_key,
                salt,
                source: KeySource::Memory,
            });
        }
        for p in seen_passphrases {
            outcome.candidates.push(KeyCandidate::Passphrase {
                bytes: p.to_vec(),
                source: KeySource::PeStatic,
            });
        }
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_x_cipher_literals_without_panic() {
        let hex96 = format!("{}{}", "aa".repeat(32), "bb".repeat(16));
        let mut buf = Vec::new();
        buf.extend_from_slice(b"junk_prefix_");
        buf.extend_from_slice(format!("x'{hex96}'").as_bytes());
        buf.extend_from_slice(b"_junk_suffix");

        let mut out = Vec::new();
        scan_buffer_for_x_cipher_literals(&buf, &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].0, [0xaa; 32]);
        assert_eq!(out[0].1, [0xbb; 16]);
    }

    #[test]
    fn extracts_4x_mov_rdx_imm64_from_synthetic_pe() {
        // 构造最小 PE64，仅含一个 IMAGE_SCN_CNT_CODE 节
        let mut pe = vec![0u8; 0x400];
        pe[0..2].copy_from_slice(b"MZ");
        pe[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        pe[0x80..0x84].copy_from_slice(b"PE\0\0");
        // NumberOfSections = 1 at coff+2 (0x86), SizeOfOptionalHeader = 0 at coff+16 (0x94)
        pe[0x86..0x88].copy_from_slice(&1u16.to_le_bytes());
        pe[0x94..0x96].copy_from_slice(&0u16.to_le_bytes());
        // Section header at 0x84 + 20 = 0x98
        let sec_hdr = 0x98usize;
        pe[sec_hdr + 16..sec_hdr + 20].copy_from_slice(&0x100u32.to_le_bytes()); // SizeOfRawData
        pe[sec_hdr + 20..sec_hdr + 24].copy_from_slice(&0x200u32.to_le_bytes()); // PointerToRawData
        pe[sec_hdr + 36..sec_hdr + 40].copy_from_slice(&0x20u32.to_le_bytes()); // IMAGE_SCN_CNT_CODE

        // 写入 4× (48 BA <8B>) + (48 85 C0) 到 0x200
        let mut cursor = 0x200usize;
        for chunk in 1u8..=4 {
            pe[cursor] = 0x48;
            pe[cursor + 1] = 0xba;
            pe[cursor + 2..cursor + 10].copy_from_slice(&[chunk; 8]);
            cursor += 10;
        }
        pe[cursor..cursor + 3].copy_from_slice(&[0x48, 0x85, 0xc0]);

        let found = extract_pe_static_xor_constants(&pe);
        assert_eq!(found.len(), 1);
        assert_eq!(&found[0][0..8], &[1u8; 8]);
        assert_eq!(&found[0][24..32], &[4u8; 8]);
    }

    #[test]
    fn decode_xor_obfuscated_x_literal_handles_plain_xor_cache_and_rejects_wrong_salt() {
        let key1 = [0xa1u8; 32];
        let salt1 = [0x11u8; 16];
        let plain1 = format!("x'{}{}'", hex::encode(key1), hex::encode(salt1));
        assert_eq!(plain1.len(), 99);

        // 1. 4.0/4.1 明文 99B 直接解出（无需 cached_pad 与 db_salts）
        let mut cached_pad = None;
        assert_eq!(
            decode_xor_obfuscated_x_literal(plain1.as_bytes(), &[], &mut cached_pad),
            Some((key1, salt1))
        );
        assert_eq!(cached_pad, None);

        // 2. 4.2.x 32B 周期 XOR 密文 99B：通过 salt1 推导 pad32 并写入 cached_pad
        let pad32: [u8; 32] = core::array::from_fn(|i| ((i as u8).wrapping_mul(37)) ^ 0x5d);
        let obf1: Vec<u8> = plain1
            .as_bytes()
            .iter()
            .enumerate()
            .map(|(i, &b)| b ^ pad32[i % 32])
            .collect();

        // 错误 salt 必须被拒绝，且不污染 cached_pad
        let wrong_salt = [0x99u8; 16];
        assert_eq!(
            decode_xor_obfuscated_x_literal(&obf1, &[wrong_salt], &mut cached_pad),
            None
        );
        assert_eq!(cached_pad, None);

        // 正确 salt1 命中并缓存 pad32
        assert_eq!(
            decode_xor_obfuscated_x_literal(&obf1, &[wrong_salt, salt1], &mut cached_pad),
            Some((key1, salt1))
        );
        assert_eq!(cached_pad, Some(pad32));

        // 3. 复用 cached_pad 解码第二库（即使 db_salts 为空也能零循环秒解）
        let key2 = [0x7cu8; 32];
        let salt2 = [0x22u8; 16];
        let plain2 = format!("x'{}{}'", hex::encode(key2), hex::encode(salt2));
        let obf2: Vec<u8> = plain2
            .as_bytes()
            .iter()
            .enumerate()
            .map(|(i, &b)| b ^ pad32[i % 32])
            .collect();
        assert_eq!(
            decode_xor_obfuscated_x_literal(&obf2, &[], &mut cached_pad),
            Some((key2, salt2))
        );

        // 4. 大写 hex 混淆字面量（含 salt 尾段多位数字场景）也能正确推导 pad32 并解出
        let key_upper = [0xabu8; 32];
        let salt_upper = [0x01u8; 16]; // 末尾 2 字节全为数字 '0' / '1'，检验大小写一致性分支
        let plain_upper = format!(
            "X'{}{}'",
            hex::encode_upper(key_upper),
            hex::encode_upper(salt_upper)
        );
        let obf_upper: Vec<u8> = plain_upper
            .as_bytes()
            .iter()
            .enumerate()
            .map(|(i, &b)| b ^ pad32[i % 32])
            .collect();
        let mut upper_pad = None;
        assert_eq!(
            decode_xor_obfuscated_x_literal(&obf_upper, &[salt_upper], &mut upper_pad),
            Some((key_upper, salt_upper))
        );
        assert_eq!(upper_pad, Some(pad32));

        // 5. 非 99 字节或损坏的引号/十六进制被拒绝
        assert_eq!(
            decode_xor_obfuscated_x_literal(&obf2[..98], &[salt2], &mut cached_pad),
            None
        );
        let mut corrupt = obf2.clone();
        corrupt[10] ^= 0xff;
        let mut fresh_pad = None;
        assert_eq!(
            decode_xor_obfuscated_x_literal(&corrupt, &[salt2], &mut fresh_pad),
            None
        );
    }
}
