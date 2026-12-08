//! 将 WAL 增量已提交页解密并 patch 到私有明文工作副本；salt 变动或损坏时整库重建。

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use crate::crypto::{DerivedDbKeys, PAGE_SIZE, decrypt_full_db, decrypt_page_into};
use crate::discover::{DbFileEntry, file_mtime_ms, open_read_shared};

use super::delta::{WalCursorState, WalDeltaOutcome, extract_wal_delta};

#[derive(Debug, Clone)]
pub enum SyncDbOutcome {
    /// 无新增已提交帧且主库未变更。
    Unchanged,
    /// 已通过增量页 patch 或全量重建更新明文副本，附带新的游标状态。
    Updated {
        cursor: WalCursorState,
        full_rebuild: bool,
        patched_pages: usize,
    },
}

fn read_wal_bytes(wal_path: &Path) -> std::io::Result<Vec<u8>> {
    if !wal_path.exists() {
        return Ok(Vec::new());
    }
    let mut file = open_read_shared(wal_path)?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf)?;
    Ok(buf)
}

fn decrypt_pages_map(
    keys: &DerivedDbKeys,
    encrypted: &BTreeMap<u32, Vec<u8>>,
) -> anyhow::Result<Vec<(u32, [u8; PAGE_SIZE])>> {
    let mut decrypted = Vec::with_capacity(encrypted.len());
    for (&pgno, cipher_page) in encrypted {
        let mut plain = [0u8; PAGE_SIZE];
        decrypt_page_into(keys, cipher_page, pgno, &mut plain)?;
        decrypted.push((pgno, plain));
    }
    Ok(decrypted)
}

fn apply_pages_to_file(
    path: &Path,
    pages: &[(u32, [u8; PAGE_SIZE])],
    dbsize_after_commit: u32,
) -> anyhow::Result<()> {
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    for (pgno, plain) in pages {
        let offset = ((*pgno as u64).saturating_sub(1)) * (PAGE_SIZE as u64);
        file.seek(SeekFrom::Start(offset))?;
        file.write_all(plain)?;
    }
    if dbsize_after_commit > 0 {
        let new_len = (dbsize_after_commit as u64) * (PAGE_SIZE as u64);
        file.set_len(new_len)?;
    }
    file.sync_data()?;
    Ok(())
}

/// 将指定 `.db` 及其 `-wal` 的增量变更同步到 `plain_path`。
pub fn sync_db_to_plaintext(
    keys: &DerivedDbKeys,
    db_entry: &DbFileEntry,
    plain_path: &Path,
    prev_cursor: Option<&WalCursorState>,
) -> anyhow::Result<SyncDbOutcome> {
    let db_mtime_ms = file_mtime_ms(&db_entry.abs_path);
    let wal_bytes = read_wal_bytes(&db_entry.wal_path).unwrap_or_default();

    // 尝试增量路径：明文副本已存在、主库 mtime 未变化、且游标存在
    if plain_path.is_file()
        && let Some(prev) = prev_cursor
        && prev.db_mtime_ms == db_mtime_ms
    {
        if wal_bytes.is_empty() {
            return Ok(SyncDbOutcome::Unchanged);
        }
        match extract_wal_delta(&wal_bytes, Some(prev)) {
            WalDeltaOutcome::Empty => return Ok(SyncDbOutcome::Unchanged),
            WalDeltaOutcome::Delta(delta) => {
                if delta.pages.is_empty() {
                    return Ok(SyncDbOutcome::Unchanged);
                }
                if let Ok(decrypted) = decrypt_pages_map(keys, &delta.pages)
                    && apply_pages_to_file(plain_path, &decrypted, delta.dbsize_after_commit)
                        .is_ok()
                {
                    let next_cursor = WalCursorState {
                        last_frame: delta.last_committed_frame,
                        last_csum1: delta.last_committed_csum.0,
                        last_csum2: delta.last_committed_csum.1,
                        salt1: delta.header.salt1,
                        salt2: delta.header.salt2,
                        db_mtime_ms,
                    };
                    return Ok(SyncDbOutcome::Updated {
                        cursor: next_cursor,
                        full_rebuild: false,
                        patched_pages: decrypted.len(),
                    });
                }
                // 增量解密或 patch 失败，自动跌落全量重建
            }
            WalDeltaOutcome::NeedsFullRebuild => {}
        }
    }

    // 全量重建：先在临时文件解密主库，再一次性应用 WAL 全部已提交帧，最后原子替换
    let mut tmp_os = plain_path.as_os_str().to_os_string();
    tmp_os.push(".rebuild");
    let rebuild_tmp = Path::new(&tmp_os).to_path_buf();
    let _ = std::fs::remove_file(&rebuild_tmp);

    let main_pages = decrypt_full_db(keys, &db_entry.abs_path, &rebuild_tmp)?;
    let mut patched_pages = main_pages as usize;
    let mut next_cursor = WalCursorState {
        last_frame: 0,
        last_csum1: 0,
        last_csum2: 0,
        salt1: 0,
        salt2: 0,
        db_mtime_ms,
    };

    if !wal_bytes.is_empty()
        && let WalDeltaOutcome::Delta(delta) = extract_wal_delta(&wal_bytes, None)
    {
        if !delta.pages.is_empty() {
            let decrypted = decrypt_pages_map(keys, &delta.pages)?;
            patched_pages += decrypted.len();
            apply_pages_to_file(&rebuild_tmp, &decrypted, delta.dbsize_after_commit)?;
        }
        next_cursor = WalCursorState {
            last_frame: delta.last_committed_frame,
            last_csum1: delta.last_committed_csum.0,
            last_csum2: delta.last_committed_csum.1,
            salt1: delta.header.salt1,
            salt2: delta.header.salt2,
            db_mtime_ms,
        };
    }

    if let Err(e) = std::fs::rename(&rebuild_tmp, plain_path) {
        let _ = std::fs::remove_file(&rebuild_tmp);
        return Err(anyhow::anyhow!(
            "原子替换明文副本 {} 失败: {e}",
            plain_path.display()
        ));
    }

    Ok(SyncDbOutcome::Updated {
        cursor: next_cursor,
        full_rebuild: true,
        patched_pages,
    })
}
