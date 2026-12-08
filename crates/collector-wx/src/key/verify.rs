//! 候选密钥对 `db_storage/*.db` 首页 HMAC-SHA512 验真与缓存填充。

use std::collections::HashMap;
use std::io::Read;

use crate::crypto::{
    DerivedDbKeyCache, DerivedDbKeys, PAGE_SIZE, SALT_SIZE, derive_db_keys, derive_enc_key,
    verify_page_hmac,
};
use crate::discover::{DbFileEntry, open_read_shared};

use super::{KeyCandidate, KeySource};

#[derive(Debug, Default)]
pub struct VerifyReport {
    pub verified_dbs: HashMap<String, DerivedDbKeys>,
    pub key_source: KeySource,
}

/// 只读读取某个 `.db` 文件的第一页（4096 字节）。
pub fn read_first_page(path: &std::path::Path) -> anyhow::Result<[u8; PAGE_SIZE]> {
    let mut file = open_read_shared(path)?;
    let mut page = [0u8; PAGE_SIZE];
    let mut filled = 0usize;
    while filled < PAGE_SIZE {
        let n = file.read(&mut page[filled..])?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    if filled < PAGE_SIZE {
        anyhow::bail!("{} 不足一页 ({filled} 字节)", path.display());
    }
    Ok(page)
}

fn match_per_db_map<'a>(
    entries: &'a HashMap<String, [u8; 32]>,
    rel_path: &str,
) -> Option<&'a [u8; 32]> {
    if let Some(v) = entries.get(rel_path) {
        return Some(v);
    }
    let file_name = rel_path.rsplit('/').next().unwrap_or(rel_path);
    entries.get(file_name)
}

/// 仅读取每个 `.db` 文件前 16 字节明文 salt（纯只读共享打开，去重后返回）。
pub fn collect_db_salts(db_files: &[DbFileEntry]) -> Vec<[u8; SALT_SIZE]> {
    let mut salts = Vec::new();
    for db in db_files {
        let Ok(mut file) = open_read_shared(&db.abs_path) else {
            continue;
        };
        let mut salt = [0u8; SALT_SIZE];
        if file.read_exact(&mut salt).is_ok() && !salts.contains(&salt) {
            salts.push(salt);
        }
    }
    salts
}

/// 对发现的所有 `.db` 文件执行首页 HMAC 验真，只保留验真通过的密钥并写入内存缓存。
pub fn verify_candidates_against_dbs(
    account: &str,
    db_files: &[DbFileEntry],
    candidates: &[KeyCandidate],
    cache: &mut DerivedDbKeyCache,
) -> VerifyReport {
    let mut report = VerifyReport::default();
    if db_files.is_empty() {
        return report;
    }

    // 先读取所有可用库的首页
    let mut pages: Vec<(&DbFileEntry, [u8; PAGE_SIZE], [u8; SALT_SIZE])> = Vec::new();
    for db in db_files {
        let Ok(page1) = read_first_page(&db.abs_path) else {
            continue;
        };
        let mut salt = [0u8; SALT_SIZE];
        salt.copy_from_slice(&page1[..SALT_SIZE]);
        pages.push((db, page1, salt));
    }
    if pages.is_empty() {
        return report;
    }

    // 若之前缓存里已有未过期的同 salt 密钥，直接复用
    for (db, page1, salt) in &pages {
        if let Some(cached) = cache.get(account, &db.rel_path, salt)
            && verify_page_hmac(&cached.mac_key, page1, 1)
        {
            report
                .verified_dbs
                .insert(db.rel_path.clone(), cached.clone());
            if report.key_source == KeySource::None
                && let Some(src) = cache.get_source(account, &db.rel_path, salt)
            {
                report.key_source = src;
            }
        }
    }

    if candidates.is_empty() {
        return report;
    }

    // 针对尚未命中的库逐一验真
    let mut verified_passphrase: Option<(Vec<u8>, KeySource)> = None;

    for cand in candidates {
        match cand {
            KeyCandidate::EncKeyWithSalt {
                enc_key,
                salt,
                source,
            } => {
                let Ok(keys) = derive_db_keys(*enc_key, *salt) else {
                    continue;
                };
                for (db, page1, db_salt) in &pages {
                    if report.verified_dbs.contains_key(&db.rel_path) || db_salt != salt {
                        continue;
                    }
                    if verify_page_hmac(&keys.mac_key, page1, 1) {
                        cache.insert_with_source(account, &db.rel_path, keys.clone(), *source);
                        report
                            .verified_dbs
                            .insert(db.rel_path.clone(), keys.clone());
                        if report.key_source == KeySource::None {
                            report.key_source = *source;
                        }
                    }
                }
            }
            KeyCandidate::RawEncKey { enc_key, source } => {
                for (db, page1, db_salt) in &pages {
                    if report.verified_dbs.contains_key(&db.rel_path) {
                        continue;
                    }
                    let Ok(keys) = derive_db_keys(*enc_key, *db_salt) else {
                        continue;
                    };
                    if verify_page_hmac(&keys.mac_key, page1, 1) {
                        cache.insert_with_source(account, &db.rel_path, keys.clone(), *source);
                        report.verified_dbs.insert(db.rel_path.clone(), keys);
                        if report.key_source == KeySource::None {
                            report.key_source = *source;
                        }
                    }
                }
            }
            KeyCandidate::PerDbMap { entries, source } => {
                for (db, page1, db_salt) in &pages {
                    if report.verified_dbs.contains_key(&db.rel_path) {
                        continue;
                    }
                    let Some(enc_key) = match_per_db_map(entries, &db.rel_path) else {
                        continue;
                    };
                    let Ok(keys) = derive_db_keys(*enc_key, *db_salt) else {
                        continue;
                    };
                    if verify_page_hmac(&keys.mac_key, page1, 1) {
                        cache.insert_with_source(account, &db.rel_path, keys.clone(), *source);
                        report.verified_dbs.insert(db.rel_path.clone(), keys);
                        if report.key_source == KeySource::None {
                            report.key_source = *source;
                        }
                    }
                }
            }
            KeyCandidate::Passphrase { bytes, source } => {
                if verified_passphrase.is_some() {
                    continue;
                }
                // 先拿优先级最高的库（contact.db / message_0.db）试 1 次 256k PBKDF2，避免对 25 个库盲算 25 倍耗时
                if let Some((_probe_db, probe_page1, probe_salt)) = pages
                    .iter()
                    .find(|(db, _, _)| !report.verified_dbs.contains_key(&db.rel_path))
                {
                    let Ok(enc_key) = derive_enc_key(bytes, probe_salt) else {
                        continue;
                    };
                    let Ok(keys) = derive_db_keys(enc_key, *probe_salt) else {
                        continue;
                    };
                    if verify_page_hmac(&keys.mac_key, probe_page1, 1) {
                        verified_passphrase = Some((bytes.clone(), *source));
                    }
                }
            }
        }
    }

    // 若账号级 passphrase 验真通过，为其余未缓存库派生每库 enc_key 并逐一验真
    if let Some((pass_bytes, source)) = verified_passphrase {
        for (db, page1, db_salt) in &pages {
            if report.verified_dbs.contains_key(&db.rel_path) {
                continue;
            }
            let Ok(enc_key) = derive_enc_key(&pass_bytes, db_salt) else {
                continue;
            };
            let Ok(keys) = derive_db_keys(enc_key, *db_salt) else {
                continue;
            };
            if verify_page_hmac(&keys.mac_key, page1, 1) {
                cache.insert_with_source(account, &db.rel_path, keys.clone(), source);
                report.verified_dbs.insert(db.rel_path.clone(), keys);
                if report.key_source == KeySource::None {
                    report.key_source = source;
                }
            }
        }
    }

    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::encrypt_page_for_test;
    use std::path::PathBuf;

    #[test]
    fn verify_reuses_cached_keys_when_candidates_is_empty() {
        let dir = std::env::temp_dir().join(format!("flashhub-wx-verify-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let enc_key = [0x42u8; 32];
        let salt = [0x11u8; 16];
        let keys = derive_db_keys(enc_key, salt).unwrap();
        let plain = [0x5au8; PAGE_SIZE];
        let page1 = encrypt_page_for_test(&keys, &plain, 1, [0x22u8; 16]).unwrap();
        let db_path = dir.join("contact.db");
        std::fs::write(&db_path, page1).unwrap();

        let entries = vec![DbFileEntry {
            rel_path: "contact/contact.db".into(),
            abs_path: db_path,
            wal_path: PathBuf::from("contact.db-wal"),
        }];
        assert_eq!(collect_db_salts(&entries), vec![salt]);

        let mut cache = DerivedDbKeyCache::new();
        let cands = vec![KeyCandidate::EncKeyWithSalt {
            enc_key,
            salt,
            source: KeySource::Memory,
        }];
        let first = verify_candidates_against_dbs("wxid_test", &entries, &cands, &mut cache);
        assert_eq!(first.verified_dbs.len(), 1);
        assert_eq!(first.key_source, KeySource::Memory);

        // 传入空 candidates 时，必须命中内存缓存并保留 key_source
        let cached = verify_candidates_against_dbs("wxid_test", &entries, &[], &mut cache);
        assert_eq!(cached.verified_dbs.len(), 1);
        assert_eq!(cached.key_source, KeySource::Memory);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
