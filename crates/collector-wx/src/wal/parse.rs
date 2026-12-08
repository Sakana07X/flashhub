//! SQLite WAL 二进制头与帧解析，及累积校验和计算。

use crate::crypto::PAGE_SIZE;

pub const WAL_MAGIC_LE: u32 = 0x377f_0682;
pub const WAL_MAGIC_BE: u32 = 0x377f_0683;
pub const WAL_FORMAT_VERSION: u32 = 3_007_000;
pub const WAL_HEADER_SIZE: usize = 32;
pub const WAL_FRAME_HEADER_SIZE: usize = 24;
pub const WAL_FRAME_TOTAL_SIZE: usize = WAL_FRAME_HEADER_SIZE + PAGE_SIZE;

/// 32 字节 SQLite WAL 头。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WalHeader {
    pub little_endian_checksum: bool,
    pub page_size: u32,
    pub checkpoint_seq: u32,
    pub salt1: u32,
    pub salt2: u32,
    pub csum1: u32,
    pub csum2: u32,
}

/// 24 字节 WAL 帧头 + 4096 字节加密页切片。
#[derive(Debug, Clone, Copy)]
pub struct WalFrame<'a> {
    pub frame_index: u32,
    pub pgno: u32,
    pub dbsize_after_commit: u32,
    pub salt1: u32,
    pub salt2: u32,
    pub csum1: u32,
    pub csum2: u32,
    pub page: &'a [u8],
}

fn read_u32_be(buf: &[u8]) -> Option<u32> {
    let arr: [u8; 4] = buf.get(..4)?.try_into().ok()?;
    Some(u32::from_be_bytes(arr))
}

/// SQLite WAL 累积校验和（8 字节对齐步进）。
pub fn wal_checksum(data: &[u8], little_endian_words: bool, init: (u32, u32)) -> (u32, u32) {
    let (mut s0, mut s1) = init;
    for chunk in data.as_chunks::<8>().0 {
        let b0: [u8; 4] = [chunk[0], chunk[1], chunk[2], chunk[3]];
        let b1: [u8; 4] = [chunk[4], chunk[5], chunk[6], chunk[7]];
        let (x0, x1) = if little_endian_words {
            (u32::from_le_bytes(b0), u32::from_le_bytes(b1))
        } else {
            (u32::from_be_bytes(b0), u32::from_be_bytes(b1))
        };
        s0 = s0.wrapping_add(x0).wrapping_add(s1);
        s1 = s1.wrapping_add(x1).wrapping_add(s0);
    }
    (s0, s1)
}

/// 解析并校验 32 字节 SQLite WAL 头。
pub fn parse_wal_header(bytes: &[u8]) -> anyhow::Result<WalHeader> {
    if bytes.len() < WAL_HEADER_SIZE {
        anyhow::bail!("WAL 头不足 {WAL_HEADER_SIZE} 字节");
    }
    let magic = read_u32_be(&bytes[0..4]).unwrap_or(0);
    let little_endian_checksum = match magic {
        WAL_MAGIC_LE => true,
        WAL_MAGIC_BE => false,
        _ => anyhow::bail!("无效 WAL magic: 0x{magic:08x}"),
    };
    let version = read_u32_be(&bytes[4..8]).unwrap_or(0);
    if version != WAL_FORMAT_VERSION {
        anyhow::bail!("不支持的 WAL 格式版本: {version}");
    }
    let page_size = read_u32_be(&bytes[8..12]).unwrap_or(0);
    if page_size as usize != PAGE_SIZE {
        anyhow::bail!("不支持的 WAL 页大小: {page_size}");
    }
    let checkpoint_seq = read_u32_be(&bytes[12..16]).unwrap_or(0);
    let salt1 = read_u32_be(&bytes[16..20]).unwrap_or(0);
    let salt2 = read_u32_be(&bytes[20..24]).unwrap_or(0);
    let csum1 = read_u32_be(&bytes[24..28]).unwrap_or(0);
    let csum2 = read_u32_be(&bytes[28..32]).unwrap_or(0);

    let calc = wal_checksum(&bytes[0..24], little_endian_checksum, (0, 0));
    if calc != (csum1, csum2) {
        anyhow::bail!("WAL 头校验和不匹配");
    }

    Ok(WalHeader {
        little_endian_checksum,
        page_size,
        checkpoint_seq,
        salt1,
        salt2,
        csum1,
        csum2,
    })
}

/// 解析从指定偏移起始的单个 WAL 帧（24B 帧头 + 4096B 页），并校验 salt 与累积校验和。
pub fn parse_wal_frame<'a>(
    buf: &'a [u8],
    frame_index: u32,
    header: &WalHeader,
    prev_csum: (u32, u32),
) -> Option<WalFrame<'a>> {
    if buf.len() < WAL_FRAME_TOTAL_SIZE {
        return None;
    }
    let pgno = read_u32_be(&buf[0..4])?;
    if pgno == 0 {
        return None;
    }
    let dbsize_after_commit = read_u32_be(&buf[4..8])?;
    let salt1 = read_u32_be(&buf[8..12])?;
    let salt2 = read_u32_be(&buf[12..16])?;
    if salt1 != header.salt1 || salt2 != header.salt2 {
        return None;
    }
    let csum1 = read_u32_be(&buf[16..20])?;
    let csum2 = read_u32_be(&buf[20..24])?;
    let page = &buf[WAL_FRAME_HEADER_SIZE..WAL_FRAME_TOTAL_SIZE];

    let c1 = wal_checksum(&buf[0..8], header.little_endian_checksum, prev_csum);
    let c2 = wal_checksum(page, header.little_endian_checksum, c1);
    if c2 != (csum1, csum2) {
        return None;
    }

    Some(WalFrame {
        frame_index,
        pgno,
        dbsize_after_commit,
        salt1,
        salt2,
        csum1,
        csum2,
        page,
    })
}
