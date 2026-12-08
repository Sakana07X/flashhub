//! SQLCipher 4 页级 HMAC-SHA512 校验。

use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha512;
use subtle::ConstantTimeEq;

use super::page::{HMAC_SIZE, PAGE_SIZE, SALT_SIZE};

type HmacSha512 = Hmac<Sha512>;

/// 计算 SQLCipher 4 页的 HMAC-SHA512 摘要：
/// - Page 1: `page[16..4032] || 1u32.to_le_bytes()`
/// - Page N (`N >= 2`): `page[0..4032] || (N as u32).to_le_bytes()`
pub fn compute_page_hmac(
    mac_key: &[u8; 32],
    page: &[u8],
    pgno: u32,
) -> anyhow::Result<[u8; HMAC_SIZE]> {
    if page.len() != PAGE_SIZE {
        anyhow::bail!("页长度必须是 {PAGE_SIZE} 字节，实际 {}", page.len());
    }
    if pgno == 0 {
        anyhow::bail!("页号 pgno 必须从 1 开始");
    }
    let start = if pgno == 1 { SALT_SIZE } else { 0 };
    let mac_end = PAGE_SIZE - HMAC_SIZE; // 4032: 覆盖密文与 16B IV
    let mut mac = HmacSha512::new_from_slice(mac_key)
        .map_err(|e| anyhow::anyhow!("初始化 HMAC-SHA512 失败: {e}"))?;
    mac.update(&page[start..mac_end]);
    mac.update(&pgno.to_le_bytes());
    let tag = mac.finalize().into_bytes();
    let mut out = [0u8; HMAC_SIZE];
    out.copy_from_slice(&tag);
    Ok(out)
}

/// 常量时间校验 SQLCipher 4 单页 HMAC-SHA512。
pub fn verify_page_hmac(mac_key: &[u8; 32], page: &[u8], pgno: u32) -> bool {
    if page.len() != PAGE_SIZE || pgno == 0 {
        return false;
    }
    let Ok(expected) = compute_page_hmac(mac_key, page, pgno) else {
        return false;
    };
    let stored = &page[PAGE_SIZE - HMAC_SIZE..PAGE_SIZE];
    expected.ct_eq(stored).into()
}
