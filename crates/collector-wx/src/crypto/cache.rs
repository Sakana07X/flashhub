//! 内存态密钥缓存：按 `(account, rel_path, salt)` 缓存，salt 变更即自动失效。

use std::collections::HashMap;

use super::page::{DerivedDbKeys, SALT_SIZE};

#[derive(Debug, Default)]
pub struct DerivedDbKeyCache {
    entries: HashMap<(String, String, [u8; SALT_SIZE]), DerivedDbKeys>,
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

    pub fn insert(&mut self, account: &str, rel_path: &str, keys: DerivedDbKeys) {
        let key = (account.to_string(), rel_path.to_string(), keys.salt);
        // 同一 (account, rel_path) 若出现新 salt，清理旧 salt 缓存避免内存堆积
        self.entries
            .retain(|(acc, rel, s), _| !(acc == account && rel == rel_path && s != &keys.salt));
        self.entries.insert(key, keys);
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}
