//! 实时增量轮询与文件监听（`notify` 50ms debounce + 100ms `-wal` mtime 兜底）及端到端单轮管线。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use sqlx::SqlitePool;
use tokio::sync::{Mutex, mpsc, watch};

use crate::crypto::{DerivedDbKeyCache, DerivedDbKeys};
use crate::decode::decode_raw_row;
use crate::discover::{DiscoveryResult, discover_environment, file_mtime_ns, now_ms};
use crate::key::KeySource;
use crate::key::manual::parse_manual_key_input;
use crate::key::mem_scan::scan_weixin_process;
use crate::key::verify::{collect_db_salts, verify_candidates_against_dbs};
use crate::schema::contact::{ContactBook, load_contact_book};
use crate::schema::{compute_initial_cursor, fetch_messages_after, inspect_message_db};
use crate::sink::{RuntimeMetaSnapshot, WxTelemetry, enqueue_decoded_message};
use crate::state;
use crate::wal::{SyncDbOutcome, sync_db_to_plaintext};
use crate::{WxCapabilities, WxCollectorConfig};

const NOTIFY_DEBOUNCE: Duration = Duration::from_millis(50);
const FALLBACK_POLL_INTERVAL: Duration = Duration::from_millis(100);
const FETCH_BATCH_LIMIT: i64 = 500;

/// 运行期核心引擎状态（由 `WxCollectorHandle` 持有，支持安全热重扫密钥）。
pub struct CollectorEngine {
    pub cfg: Arc<WxCollectorConfig>,
    pub state_pool: SqlitePool,
    pub outbox_pool: SqlitePool,
    pub telemetry: Arc<WxTelemetry>,
    pub key_cache: Mutex<DerivedDbKeyCache>,
    pub manual_key: Mutex<Option<String>>,
    pub media_key: Mutex<Option<[u8; 16]>>,
    pub last_mtimes: Mutex<HashMap<String, u128>>,
    pub contacts_cache: Mutex<Option<(String, ContactBook)>>,
    pub key_source: Mutex<KeySource>,
}

impl CollectorEngine {
    pub async fn run_key_discovery_and_sync(&self, force_rescan: bool) -> anyhow::Result<()> {
        let disc = discover_environment(self.cfg.data_dir.as_deref(), self.cfg.account.as_deref());
        self.telemetry
            .last_checked_at
            .store(now_ms(), Ordering::Relaxed);

        let Some(account) = disc.account.clone() else {
            self.telemetry.update_meta(RuntimeMetaSnapshot {
                wechat_running: disc.wechat_running,
                wechat_version: disc.wechat_version.clone(),
                data_dir: disc.data_dir.as_ref().map(|p| p.display().to_string()),
                account: None,
                key_source: KeySource::None.as_str().to_string(),
                capabilities: WxCapabilities::default(),
            });
            if disc.data_dir.is_none() {
                self.telemetry
                    .record_error("未找到微信 xwechat_files 数据目录，请手动配置 data_dir");
            } else {
                self.telemetry
                    .record_error("未发现有效的微信账号 db_storage 目录");
            }
            return Ok(());
        };

        let verified = self
            .collect_verified_keys(&account, &disc, force_rescan)
            .await;

        let key_source = *self.key_source.lock().await;
        let key_found = !verified.is_empty();
        let has_media_key = self.media_key.lock().await.is_some();
        self.telemetry
            .decrypted_dbs
            .store(verified.len() as u64, Ordering::Relaxed);

        if !key_found {
            self.telemetry.update_meta(RuntimeMetaSnapshot {
                wechat_running: disc.wechat_running,
                wechat_version: disc.wechat_version,
                data_dir: disc.data_dir.as_ref().map(|p| p.display().to_string()),
                account: Some(account),
                key_source: key_source.as_str().to_string(),
                capabilities: WxCapabilities {
                    key_found: false,
                    schema_ok: false,
                    realtime: false,
                    history: false,
                    media: has_media_key,
                },
            });
            return Ok(());
        }

        // 执行本轮 WAL 增量同步 + 消息解码入库
        let (schema_ok, any_synced) = self.sync_account_dbs(&account, &disc, &verified).await?;

        self.telemetry.update_meta(RuntimeMetaSnapshot {
            wechat_running: disc.wechat_running,
            wechat_version: disc.wechat_version,
            data_dir: disc.data_dir.as_ref().map(|p| p.display().to_string()),
            account: Some(account),
            key_source: key_source.as_str().to_string(),
            capabilities: WxCapabilities {
                key_found: true,
                schema_ok,
                realtime: schema_ok,
                history: schema_ok,
                media: has_media_key,
            },
        });
        if any_synced {
            self.telemetry.clear_error();
        }
        Ok(())
    }

    async fn collect_verified_keys(
        &self,
        account: &str,
        disc: &DiscoveryResult,
        force_rescan: bool,
    ) -> HashMap<String, DerivedDbKeys> {
        let mut cache = self.key_cache.lock().await;
        let manual = self.manual_key.lock().await.clone();

        // 若未强制重扫且缓存已有有效命中，直接对现有库核对一次（仅读首页 4KB 并校验缓存 salt）
        if !force_rescan && !cache.is_empty() {
            let report = verify_candidates_against_dbs(account, &disc.db_files, &[], &mut cache);
            if !report.verified_dbs.is_empty() {
                if report.key_source != KeySource::None {
                    *self.key_source.lock().await = report.key_source;
                }
                return report.verified_dbs;
            }
        }

        // 1. 优先尝试手动提供的密钥（若存在）
        if let Some(ref manual_raw) = manual
            && !manual_raw.trim().is_empty()
        {
            match parse_manual_key_input(manual_raw) {
                Ok(cands) => {
                    let report =
                        verify_candidates_against_dbs(account, &disc.db_files, &cands, &mut cache);
                    if !report.verified_dbs.is_empty() {
                        *self.key_source.lock().await = KeySource::Manual;
                        self.telemetry.push_log(format!(
                            "手动密钥验真通过: {} 个数据库",
                            report.verified_dbs.len()
                        ));
                        return report.verified_dbs;
                    }
                    self.telemetry
                        .record_error("手动密钥未通过任何数据库首页 HMAC 验真");
                }
                Err(e) => {
                    self.telemetry
                        .record_error(format!("手动密钥格式无效: {e}"));
                }
            }
        }

        // 2. 自动扫描微信进程内存 + Weixin.dll 静态常量
        if !disc.wechat_pids.is_empty() {
            let db_salts = collect_db_salts(&disc.db_files);
            let outcome = scan_weixin_process(
                &disc.wechat_pids,
                disc.install_path.as_deref(),
                disc.wechat_version.as_deref(),
                &db_salts,
            );
            if !outcome.candidates.is_empty() {
                let report = verify_candidates_against_dbs(
                    account,
                    &disc.db_files,
                    &outcome.candidates,
                    &mut cache,
                );
                if !report.verified_dbs.is_empty() {
                    let src = report.key_source;
                    *self.key_source.lock().await = src;
                    self.telemetry.push_log(format!(
                        "密钥验真通过 (source={} dbs={})",
                        src.as_str(),
                        report.verified_dbs.len()
                    ));
                    return report.verified_dbs;
                }
            }
            self.telemetry.record_error(
                "已检测到 Weixin.exe，但未提取到通过首页 HMAC 验真的密钥（可尝试手动输入密钥）",
            );
        } else {
            self.telemetry
                .record_error("未检测到 Weixin.exe 进程且未提供有效手动密钥");
        }

        HashMap::new()
    }

    async fn sync_account_dbs(
        &self,
        account: &str,
        disc: &DiscoveryResult,
        verified: &HashMap<String, DerivedDbKeys>,
    ) -> anyhow::Result<(bool, bool)> {
        let account_work_dir = self.cfg.work_dir.join(account);
        std::fs::create_dir_all(&account_work_dir)?;

        let mut any_updated = false;
        let mut contact_updated = false;

        // 先同步 contact.db 和 message_*.db 到明文工作副本
        for entry in &disc.db_files {
            if entry.rel_path != "contact/contact.db"
                && !entry.rel_path.starts_with("message/message_")
            {
                continue;
            }
            let Some(keys) = verified.get(&entry.rel_path) else {
                continue;
            };
            let plain_path = account_work_dir.join(&entry.rel_path);
            let prev_cursor = state::load_wal_cursor(&self.state_pool, account, &entry.rel_path)
                .await
                .unwrap_or(None);

            match sync_db_to_plaintext(keys, entry, &plain_path, prev_cursor.as_ref()) {
                Ok(SyncDbOutcome::Unchanged) => {}
                Ok(SyncDbOutcome::Updated {
                    cursor,
                    full_rebuild,
                    patched_pages,
                }) => {
                    state::save_wal_cursor(&self.state_pool, account, &entry.rel_path, &cursor)
                        .await?;
                    any_updated = true;
                    if entry.rel_path == "contact/contact.db" {
                        contact_updated = true;
                    }
                    self.telemetry.push_log(format!(
                        "同步明文副本 {} ({} pages={patched_pages})",
                        entry.rel_path,
                        if full_rebuild {
                            "全量重建"
                        } else {
                            "WAL增量"
                        }
                    ));
                }
                Err(e) => {
                    self.telemetry
                        .record_error(format!("同步 {} 失败: {e}", entry.rel_path));
                }
            }
        }

        // 加载或刷新联系人映射
        let mut contacts = {
            let guard = self.contacts_cache.lock().await;
            match guard.as_ref() {
                Some((acc, book)) if acc == account && !contact_updated => book.clone(),
                _ => ContactBook::default(),
            }
        };
        if contacts.names.is_empty() || contact_updated {
            let contact_plain = account_work_dir.join("contact/contact.db");
            if contact_plain.is_file() {
                match load_contact_book(&contact_plain).await {
                    Ok(book) => {
                        *self.contacts_cache.lock().await =
                            Some((account.to_string(), book.clone()));
                        contacts = book;
                    }
                    Err(e) => {
                        self.telemetry
                            .record_error(format!("读取 contact.db 联系人失败: {e}"));
                    }
                }
            }
        }

        // 解析并增量采集每个 message_*.db
        let mut schema_ok = false;
        let allowed_set: HashSet<String> = self
            .cfg
            .allowed_chats
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        for entry in &disc.db_files {
            if !entry.rel_path.starts_with("message/message_")
                || !verified.contains_key(&entry.rel_path)
            {
                continue;
            }
            let plain_db = account_work_dir.join(&entry.rel_path);
            if !plain_db.is_file() {
                continue;
            }

            let inspect = match inspect_message_db(&plain_db).await {
                Ok(v) => v,
                Err(e) => {
                    self.telemetry
                        .record_error(format!("探测 {} 表结构失败: {e}", entry.rel_path));
                    continue;
                }
            };
            if inspect.schema_ok {
                schema_ok = true;
            }

            // 合并 Name2Id 中的用户名到 MD5 查找表，补齐不在 contact.db 中的会话
            let mut local_contacts = contacts.clone();
            for uname in inspect.md5_to_username.values() {
                local_contacts.register_username(uname);
            }

            for table in &inspect.tables {
                let chat_username = local_contacts
                    .resolve_md5(&table.shard_md5)
                    .map(str::to_string)
                    .unwrap_or_else(|| table.shard_md5.clone());

                let is_group = chat_username.ends_with("@chatroom");
                let scope_allowed = if is_group {
                    self.cfg.include_groups
                } else {
                    self.cfg.include_private
                };
                if !scope_allowed {
                    continue;
                }
                if !allowed_set.is_empty() && !allowed_set.contains(&chat_username) {
                    continue;
                }

                // 查询或按 backfill_hours 初始化该分片游标
                let mut cursor_id =
                    match state::load_msg_cursor(&self.state_pool, account, &table.shard_md5).await
                    {
                        Ok(Some(id)) => id,
                        Ok(None) => {
                            let cutoff_sec = (now_ms() / 1000)
                                .saturating_sub((self.cfg.backfill_hours as i64) * 3600);
                            let init_id = compute_initial_cursor(
                                &plain_db,
                                table,
                                cutoff_sec,
                                self.cfg.backfill_hours,
                            )
                            .await
                            .unwrap_or(0);
                            state::save_msg_cursor(
                                &self.state_pool,
                                account,
                                &table.shard_md5,
                                init_id,
                            )
                            .await?;
                            init_id
                        }
                        Err(e) => {
                            self.telemetry
                                .record_error(format!("读取游标失败 ({}): {e}", table.table_name));
                            continue;
                        }
                    };

                loop {
                    let rows =
                        match fetch_messages_after(&plain_db, table, cursor_id, FETCH_BATCH_LIMIT)
                            .await
                        {
                            Ok(r) => r,
                            Err(e) => {
                                self.telemetry.record_error(format!(
                                    "查询 {} 增量消息失败: {e}",
                                    table.table_name
                                ));
                                break;
                            }
                        };
                    if rows.is_empty() {
                        break;
                    }
                    let mut batch_max_id = cursor_id;
                    for row in &rows {
                        batch_max_id = batch_max_id.max(row.local_id);
                        if let Some(decoded) =
                            decode_raw_row(row, &chat_username, &local_contacts, &inspect.name2id)
                        {
                            enqueue_decoded_message(
                                &self.outbox_pool,
                                account,
                                &table.shard_md5,
                                &decoded,
                            )
                            .await?;
                        }
                    }
                    cursor_id = batch_max_id;
                    state::save_msg_cursor(&self.state_pool, account, &table.shard_md5, cursor_id)
                        .await?;
                    if (rows.len() as i64) < FETCH_BATCH_LIMIT {
                        break;
                    }
                }
            }
        }

        Ok((schema_ok, any_updated))
    }

    /// 检查 `db_storage/` 中 `.db` 与 `-wal` 文件 mtime 是否发生任何变化。
    pub async fn detect_file_changes(&self) -> bool {
        let disc = discover_environment(self.cfg.data_dir.as_deref(), self.cfg.account.as_deref());
        let mut current: HashMap<String, u128> = HashMap::new();
        for entry in &disc.db_files {
            if entry.rel_path != "contact/contact.db"
                && !entry.rel_path.starts_with("message/message_")
            {
                continue;
            }
            current.insert(
                format!("db:{}", entry.rel_path),
                file_mtime_ns(&entry.abs_path),
            );
            current.insert(
                format!("wal:{}", entry.rel_path),
                file_mtime_ns(&entry.wal_path),
            );
        }

        let mut guard = self.last_mtimes.lock().await;
        if *guard == current {
            false
        } else {
            *guard = current;
            true
        }
    }
}

fn spawn_fs_watcher(watch_dir: &Path, wake_tx: mpsc::Sender<()>) -> Option<RecommendedWatcher> {
    if !watch_dir.is_dir() {
        return None;
    }
    let mut watcher = notify::recommended_watcher(move |res: Result<Event, notify::Error>| {
        if let Ok(ev) = res {
            let relevant = ev.paths.iter().any(|p| {
                let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                name.ends_with(".db") || name.ends_with(".db-wal")
            });
            if relevant {
                let _ = wake_tx.try_send(());
            }
        }
    })
    .ok()?;
    if watcher.watch(watch_dir, RecursiveMode::Recursive).is_err() {
        return None;
    }
    Some(watcher)
}

/// 后台主监听循环：`notify` 50ms debounce + 100ms `-wal` mtime 兜底轮询。
pub async fn run_watcher_loop(
    engine: Arc<CollectorEngine>,
    mut rescan_rx: mpsc::Receiver<()>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let (fs_tx, mut fs_rx) = mpsc::channel::<()>(32);
    let mut _watcher: Option<RecommendedWatcher> = None;
    let mut watched_dir: Option<PathBuf> = None;

    // 启动即执行一轮发现与同步
    if let Err(e) = engine.run_key_discovery_and_sync(false).await {
        engine.telemetry.record_error(format!("首轮同步异常: {e}"));
    }

    let disc = discover_environment(
        engine.cfg.data_dir.as_deref(),
        engine.cfg.account.as_deref(),
    );
    if let Some(dir) = disc.db_storage_dir {
        _watcher = spawn_fs_watcher(&dir, fs_tx.clone());
        watched_dir = Some(dir);
    }

    let mut fallback_tick = tokio::time::interval(FALLBACK_POLL_INTERVAL);
    fallback_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        if *shutdown_rx.borrow() {
            break;
        }
        tokio::select! {
            _ = shutdown_rx.changed() => break,
            Some(()) = rescan_rx.recv() => {
                if let Err(e) = engine.run_key_discovery_and_sync(true).await {
                    engine.telemetry.record_error(format!("重扫密钥异常: {e}"));
                }
                let next_disc = discover_environment(
                    engine.cfg.data_dir.as_deref(),
                    engine.cfg.account.as_deref(),
                );
                if next_disc.db_storage_dir != watched_dir {
                    _watcher = next_disc.db_storage_dir.as_deref().and_then(|d| spawn_fs_watcher(d, fs_tx.clone()));
                    watched_dir = next_disc.db_storage_dir;
                }
            }
            Some(()) = fs_rx.recv() => {
                // 50ms debounce 合并连续 WAL 写入通知
                tokio::time::sleep(NOTIFY_DEBOUNCE).await;
                while fs_rx.try_recv().is_ok() {}
                if engine.detect_file_changes().await
                    && let Err(e) = engine.run_key_discovery_and_sync(false).await
                {
                    engine.telemetry.record_error(format!("增量同步异常: {e}"));
                }
            }
            _ = fallback_tick.tick() => {
                if engine.detect_file_changes().await
                    && let Err(e) = engine.run_key_discovery_and_sync(false).await
                {
                    engine.telemetry.record_error(format!("轮询同步异常: {e}"));
                }
            }
        }
    }
}
