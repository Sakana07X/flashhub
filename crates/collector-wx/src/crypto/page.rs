//! SQLCipher 4 密钥派生与单页/整库 AES-256-CBC 解密。

use std::io::{Read, Write};
use std::path::Path;

use aes::Aes256;
use aes::cipher::{BlockModeDecrypt, KeyIvInit, block_padding::NoPadding};
use hmac::Hmac;
use pbkdf2::pbkdf2;
use sha2::Sha512;

use super::hmac::verify_page_hmac;
use crate::discover::open_read_shared;

pub const PAGE_SIZE: usize = 4096;
pub const SALT_SIZE: usize = 16;
pub const IV_SIZE: usize = 16;
pub const HMAC_SIZE: usize = 64;
pub const RESERVE_SIZE: usize = IV_SIZE + HMAC_SIZE; // 80
pub const PBKDF2_ROUNDS_KEY: u32 = 256_000;
pub const PBKDF2_ROUNDS_MAC: u32 = 2;
pub const SQLITE_HEADER: &[u8; 16] = b"SQLite format 3\0";

type Aes256CbcDec = cbc::Decryptor<Aes256>;
type HmacSha512 = Hmac<Sha512>;

/// 单个数据库的派生密钥对（仅驻留内存，绝不落盘）。
#[derive(Clone, PartialEq, Eq)]
pub struct DerivedDbKeys {
    pub enc_key: [u8; 32],
    pub mac_key: [u8; 32],
    pub salt: [u8; SALT_SIZE],
}

impl std::fmt::Debug for DerivedDbKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DerivedDbKeys")
            .field("enc_key", &"[REDACTED]")
            .field("mac_key", &"[REDACTED]")
            .field("salt", &hex::encode(self.salt))
            .finish()
    }
}

/// 从 passphrase 与 16B salt 派生 32B `enc_key`（PBKDF2-HMAC-SHA512, 256,000 轮）。
pub fn derive_enc_key(passphrase: &[u8], salt: &[u8; SALT_SIZE]) -> anyhow::Result<[u8; 32]> {
    let mut enc_key = [0u8; 32];
    pbkdf2::<HmacSha512>(passphrase, salt, PBKDF2_ROUNDS_KEY, &mut enc_key)
        .map_err(|e| anyhow::anyhow!("PBKDF2 派生 enc_key 失败: {e}"))?;
    Ok(enc_key)
}

/// 从 `enc_key` 与 `salt XOR 0x3a` 派生 32B `mac_key`（PBKDF2-HMAC-SHA512, 2 轮）。
pub fn derive_mac_key(enc_key: &[u8; 32], salt: &[u8; SALT_SIZE]) -> anyhow::Result<[u8; 32]> {
    let mac_salt = salt.map(|b| b ^ 0x3a);
    let mut mac_key = [0u8; 32];
    pbkdf2::<HmacSha512>(enc_key, &mac_salt, PBKDF2_ROUNDS_MAC, &mut mac_key)
        .map_err(|e| anyhow::anyhow!("PBKDF2 派生 mac_key 失败: {e}"))?;
    Ok(mac_key)
}

/// 由已知 `enc_key` 和 `salt` 构造 `DerivedDbKeys`。
pub fn derive_db_keys(enc_key: [u8; 32], salt: [u8; SALT_SIZE]) -> anyhow::Result<DerivedDbKeys> {
    let mac_key = derive_mac_key(&enc_key, &salt)?;
    Ok(DerivedDbKeys {
        enc_key,
        mac_key,
        salt,
    })
}

/// 解密单个 SQLCipher 4 页到 `out`（4096 字节）。
/// - 先验证 HMAC-SHA512；
/// - Page 1 解密 `page[16..4016]`，头部写入 `"SQLite format 3\0"`，尾部 80 字节清零；
/// - Page N (`N >= 2`) 解密 `page[0..4016]`，尾部 80 字节清零。
pub fn decrypt_page_into(
    keys: &DerivedDbKeys,
    page: &[u8],
    pgno: u32,
    out: &mut [u8],
) -> anyhow::Result<()> {
    if page.len() != PAGE_SIZE || out.len() != PAGE_SIZE {
        anyhow::bail!("页缓冲区长度必须为 {PAGE_SIZE} 字节");
    }
    if pgno == 0 {
        anyhow::bail!("页号必须从 1 开始");
    }
    if !verify_page_hmac(&keys.mac_key, page, pgno) {
        anyhow::bail!("页 {pgno} HMAC-SHA512 校验失败");
    }

    let iv_start = PAGE_SIZE - RESERVE_SIZE; // 4016
    let iv_end = iv_start + IV_SIZE; // 4032
    let iv: [u8; IV_SIZE] = page[iv_start..iv_end]
        .try_into()
        .map_err(|_| anyhow::anyhow!("提取 IV 失败"))?;

    let enc_start = if pgno == 1 {
        out[..SALT_SIZE].copy_from_slice(SQLITE_HEADER);
        SALT_SIZE
    } else {
        0
    };

    let dec = Aes256CbcDec::new(&keys.enc_key.into(), &iv.into());
    dec.decrypt_padded_b2b::<NoPadding>(&page[enc_start..iv_start], &mut out[enc_start..iv_start])
        .map_err(|e| anyhow::anyhow!("AES-256-CBC 解密页 {pgno} 失败: {e}"))?;

    out[iv_start..PAGE_SIZE].fill(0);
    Ok(())
}

/// 整库解密到目标明文路径（先写 `.tmp` 并 `sync_all`，再原子替换）。
pub fn decrypt_full_db(
    keys: &DerivedDbKeys,
    src_path: &Path,
    dst_path: &Path,
) -> anyhow::Result<u32> {
    if let Some(parent) = dst_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }

    let mut src = open_read_shared(src_path)
        .map_err(|e| anyhow::anyhow!("只读打开 {} 失败: {e}", src_path.display()))?;

    let mut tmp_os = dst_path.as_os_str().to_os_string();
    tmp_os.push(".tmp");
    let tmp_path = Path::new(&tmp_os).to_path_buf();

    let res = (|| -> anyhow::Result<u32> {
        let mut out_file = std::fs::File::create(&tmp_path)?;
        let mut in_buf = [0u8; PAGE_SIZE];
        let mut out_buf = [0u8; PAGE_SIZE];
        let mut pgno: u32 = 0;

        loop {
            let mut filled = 0usize;
            while filled < PAGE_SIZE {
                let n = src.read(&mut in_buf[filled..])?;
                if n == 0 {
                    break;
                }
                filled += n;
            }
            if filled == 0 {
                break;
            }
            if filled < PAGE_SIZE {
                anyhow::bail!("{} 尾部页不完整 ({filled} 字节)", src_path.display());
            }
            pgno += 1;
            decrypt_page_into(keys, &in_buf, pgno, &mut out_buf)?;
            out_file.write_all(&out_buf)?;
        }
        out_file.sync_all()?;
        Ok(pgno)
    })();

    match res {
        Ok(pages) => {
            if let Err(e) = std::fs::rename(&tmp_path, dst_path) {
                let _ = std::fs::remove_file(&tmp_path);
                return Err(anyhow::anyhow!("原子替换 {} 失败: {e}", dst_path.display()));
            }
            Ok(pages)
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp_path);
            Err(e)
        }
    }
}

/// 仅测试用途：将明文 SQLite 4096B 页按 SQLCipher 4 格式加密（含盐/IV/HMAC）。
#[cfg(test)]
pub fn encrypt_page_for_test(
    keys: &DerivedDbKeys,
    plain_page: &[u8],
    pgno: u32,
    iv: [u8; IV_SIZE],
) -> anyhow::Result<[u8; PAGE_SIZE]> {
    use aes::cipher::BlockModeEncrypt;

    type Aes256CbcEnc = cbc::Encryptor<Aes256>;

    if plain_page.len() != PAGE_SIZE || pgno == 0 {
        anyhow::bail!("测试加密页参数非法");
    }
    let mut out = [0u8; PAGE_SIZE];
    let iv_start = PAGE_SIZE - RESERVE_SIZE;
    let iv_end = iv_start + IV_SIZE;

    let enc_start = if pgno == 1 {
        out[..SALT_SIZE].copy_from_slice(&keys.salt);
        SALT_SIZE
    } else {
        0
    };

    let enc = Aes256CbcEnc::new(&keys.enc_key.into(), &iv.into());
    enc.encrypt_padded_b2b::<NoPadding>(
        &plain_page[enc_start..iv_start],
        &mut out[enc_start..iv_start],
    )
    .map_err(|e| anyhow::anyhow!("测试加密页 {pgno} 失败: {e}"))?;

    out[iv_start..iv_end].copy_from_slice(&iv);
    let tag = super::hmac::compute_page_hmac(&keys.mac_key, &out, pgno)?;
    out[iv_end..PAGE_SIZE].copy_from_slice(&tag);
    Ok(out)
}
