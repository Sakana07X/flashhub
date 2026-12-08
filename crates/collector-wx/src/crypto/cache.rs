//! 内存态密钥缓存：按 `(account, rel_path, salt)` 缓存，salt 变更即自动失效。

use std::collections::HashMap;

use crate::key::KeySource;

use super::page::{DerivedDbKeys, SALT_SIZE};

#[derive(Debug, Default, Clone)]
pub struct DerivedDbKeyCache {
    entries: HashMap<(String, String, [u8; SALT_SIZE]), DerivedDbKeys>,
    sources: HashMap<(String, String, [u8; SALT_SIZE]), KeySource>,
}

impl DerivedDbKeyCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(
        &self,
        account: &str,
        rel_path: &str,
        salt: &[u8; SALT_SIZE],
    ) -> Option<&DerivedDbKeys> {
        self.entries
            .get(&(account.to_string(), rel_path.to_string(), *salt))
    }

    pub fn get_source(
        &self,
        account: &str,
        rel_path: &str,
        salt: &[u8; SALT_SIZE],
    ) -> Option<KeySource> {
        self.sources
            .get(&(account.to_string(), rel_path.to_string(), *salt))
            .copied()
    }

    pub fn insert(&mut self, account: &str, rel_path: &str, keys: DerivedDbKeys) {
        self.insert_with_source(account, rel_path, keys, KeySource::None);
    }

    pub fn insert_with_source(
        &mut self,
        account: &str,
        rel_path: &str,
        keys: DerivedDbKeys,
        source: KeySource,
    ) {
        let key = (account.to_string(), rel_path.to_string(), keys.salt);
        // 同一 (account, rel_path) 若出现新 salt，清理旧 salt 缓存避免内存堆积
        self.entries
            .retain(|(acc, rel, s), _| !(acc == account && rel == rel_path && s != &keys.salt));
        self.sources
            .retain(|(acc, rel, s), _| !(acc == account && rel == rel_path && s != &keys.salt));
        self.entries.insert(key.clone(), keys);
        if source != KeySource::None {
            self.sources.insert(key, source);
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.sources.clear();
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn merge_from(&mut self, other: &Self) {
        for ((account, rel_path, salt), keys) in &other.entries {
            let source = other
                .sources
                .get(&(account.clone(), rel_path.clone(), *salt))
                .copied()
                .unwrap_or(KeySource::None);
            self.insert_with_source(account, rel_path, keys.clone(), source);
        }
    }
}
