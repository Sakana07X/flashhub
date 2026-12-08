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

/// 执行只读进程内存与 PE 静态特征扫描（Windows 实装，非 Windows 返回空结果）。
pub fn scan_weixin_process(
    pids: &[u32],
    install_path: Option<&Path>,
    wechat_version: Option<&str>,
) -> MemoryScanOutcome {
    #[cfg(windows)]
    {
        windows_impl::scan_weixin_process_win(pids, install_path, wechat_version)
    }
    #[cfg(not(windows))]
    {
        let _ = (pids, install_path, wechat_version);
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
        MEM_COMMIT, MEM_PRIVATE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ,
        PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_NOACCESS, PAGE_READONLY,
        PAGE_READWRITE, PAGE_WRITECOPY, VirtualQueryEx,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ,
    };

    use super::{
        MemoryScanOutcome, extract_pe_static_xor_constants, scan_buffer_for_x_cipher_literals,
    };
    use crate::key::{KeyCandidate, KeySource};

    const MAX_REGION_BYTES: usize = 64 * 1024 * 1024;
    const CHUNK_SIZE: usize = 4 * 1024 * 1024;
    const ANCHOR_STR: &[u8] = b"com.Tencent.WCDB.Config.Cipher";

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

    fn is_readable_private(mbi: &MEMORY_BASIC_INFORMATION) -> bool {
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

    pub(super) fn scan_weixin_process_win(
        pids: &[u32],
        install_path: Option<&Path>,
        wechat_version: Option<&str>,
    ) -> MemoryScanOutcome {
        let mut outcome = MemoryScanOutcome::default();
        let mut seen_literals: Vec<([u8; 32], [u8; 16])> = Vec::new();
        let mut seen_passphrases: HashSet<[u8; 32]> = HashSet::new();

        // 若存在 Weixin.dll，先提取 4× `mov rdx, imm64` 静态 XOR 常量
        let xor_constants = find_weixin_dll(install_path, wechat_version)
            .and_then(|dll| std::fs::read(dll).ok())
            .map(|bytes| extract_pe_static_xor_constants(&bytes))
            .unwrap_or_default();
        outcome.pe_xor_hits = xor_constants.len();

        let anchor_finder = memchr::memmem::Finder::new(ANCHOR_STR);
        let mut anchor_addrs: Vec<(u32, usize)> = Vec::new();

        for &pid in pids {
            let raw_handle =
                unsafe { OpenProcess(PROCESS_VM_READ | PROCESS_QUERY_INFORMATION, 0, pid) };
            if raw_handle.is_null() {
                continue;
            }
            let proc_handle = ProcessHandle(raw_handle);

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

                if is_readable_private(&mbi) {
                    outcome.scanned_regions += 1;
                    // 分块读取并保留 128 字节重叠，避免跨块截断 99B 模式或锚点字符串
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

                        scan_buffer_for_x_cipher_literals(&scan_slice, &mut seen_literals);

                        for hit in anchor_finder.find_iter(&scan_slice) {
                            outcome.anchor_hits += 1;
                            let abs_hit = base + offset + hit - overlap.len();
                            anchor_addrs.push((pid, abs_hit));
                        }

                        // 若静态 XOR 常量命中，尝试提取相邻 32 字节并做 XOR
                        if !xor_constants.is_empty() && seen_literals.is_empty() {
                            // 仅在扫描到 Config.Cipher 或指针结构体附近提取候选 32B，避免盲扫爆炸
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

            // 针对每个 Config.Cipher 锚点，按「指针 + 长度」16B 对探测邻近堆区域（4.2.1.11 实测路径）
            if !anchor_addrs.is_empty() {
                let mut ptr_buf = vec![0u8; 4096];
                let mut target_buf = [0u8; 128];
                for &(hit_pid, hit_addr) in &anchor_addrs {
                    if hit_pid != pid {
                        continue;
                    }
                    let probe_start = hit_addr.saturating_sub(2048);
                    let n = read_mem(proc_handle.0, probe_start, &mut ptr_buf);
                    if n < 16 {
                        continue;
                    }
                    // 枚举 8 字节对齐的 `(ptr: u64, len: u64)` 对，若 len 落在 30..=128 之间，读取目标内存
                    let mut i = 0usize;
                    while i + 16 <= n {
                        let ptr_val =
                            u64::from_le_bytes(ptr_buf[i..i + 8].try_into().unwrap_or([0; 8]));
                        let len_val =
                            u64::from_le_bytes(ptr_buf[i + 8..i + 16].try_into().unwrap_or([0; 8]));
                        if (0x10000..=0x0000_7fff_ffff_ffff).contains(&ptr_val)
                            && (30..=128).contains(&len_val)
                        {
                            let tn = read_mem(
                                proc_handle.0,
                                ptr_val as usize,
                                &mut target_buf[..len_val as usize],
                            );
                            if tn >= 99 {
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
}
