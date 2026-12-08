//! SQLCipher 4 加密原语：HMAC-SHA512 校验、PBKDF2 派生、单页 AES-256-CBC 解密与内存缓存。

pub mod cache;
pub mod hmac;
pub mod page;

pub use cache::DerivedDbKeyCache;
pub use hmac::verify_page_hmac;
pub use page::{
    DerivedDbKeys, HMAC_SIZE, IV_SIZE, PAGE_SIZE, PBKDF2_ROUNDS_KEY, PBKDF2_ROUNDS_MAC,
    RESERVE_SIZE, SALT_SIZE, SQLITE_HEADER, decrypt_full_db, decrypt_page_into, derive_db_keys,
    derive_enc_key, derive_mac_key,
};

#[cfg(test)]
pub use page::encrypt_page_for_test;
