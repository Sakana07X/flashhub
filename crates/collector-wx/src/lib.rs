//! 微信 4.2.x 原生只读增量采集核心库（W-0 ~ W-3）。
//!
//! - 仅做本机只读发现、只读内存取 Key、SQLCipher 4 页解密、WAL 增量解码、
//!   本地 SQLite Outbox 补投（`POST /api/ingest`）与心跳上报（`POST /api/collector/heartbeat`）。
//! - 绝不注入、绝不修改微信进程或微信目录文件、绝不打包第三方专有或腾讯二进制、绝不做消息发送。

pub mod crypto;
pub mod decode;
pub mod discover;
pub mod key;
pub mod poll;
pub mod schema;
pub mod sink;
pub mod state;
pub mod wal;

#[cfg(test)]
mod e2e_tests;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use flash_hub_core::{outbox, store};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, mpsc, watch};
use tokio::task::JoinHandle;

pub use discover::{DiscoveryResult, discover_environment};
pub use key::KeySource;
pub use sink::{HEARTBEAT_NAME, sanitize_wx_log};

use crypto::DerivedDbKeyCache;
use poll::{CollectorEngine, run_watcher_loop};
use sink::{WxTelemetry, run_forwarder_loop, run_heartbeat_loop};

/// 微信原生采集器运行配置。
#[derive(Clone)]
pub struct WxCollectorConfig {
    pub server: String,
    pub collector_token: String,
    pub state_db: PathBuf,
    pub outbox_db: PathBuf,
    pub work_dir: PathBuf,
    pub data_dir: Option<String>,
    pub account: Option<String>,
    pub backfill_hours: u32,
    pub include_groups: bool,
    pub include_private: bool,
    pub allowed_chats: Vec<String>,
    /// 仅驻留内存，绝不落盘或写入日志。
    pub manual_key: Option<String>,
}

impl std::fmt::Debug for WxCollectorConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let token_dbg = if self.collector_token.trim().is_empty() {
            ""
        } else {
            "<redacted>"
        };
        let key_dbg = self
            .manual_key
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(|_| "<redacted>");
        f.debug_struct("WxCollectorConfig")
            .field("server", &self.server)
            .field("collector_token", &token_dbg)
            .field("state_db", &self.state_db)
            .field("outbox_db", &self.outbox_db)
            .field("work_dir", &self.work_dir)
            .field("data_dir", &self.data_dir)
            .field("account", &self.account)
            .field("backfill_hours", &self.backfill_hours)
            .field("include_groups", &self.include_groups)
            .field("include_private", &self.include_private)
            .field("allowed_chats", &self.allowed_chats)
            .field("manual_key", &key_dbg)
            .finish()
    }
}

/// 能力位（对应文档 §9 与桌面端 IPC）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WxCapabilities {
    pub key_found: bool,
    pub schema_ok: bool,
    pub realtime: bool,
    pub history: bool,
    pub media: bool,
}

/// 微信原生采集器运行态快照。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WxCollectorStatus {
    pub running: bool,
    pub wechat_running: bool,
    pub wechat_version: Option<String>,
    pub data_dir: Option<String>,
    pub account: Option<String>,
    pub key_source: KeySource,
    pub capabilities: WxCapabilities,
    pub decrypted_dbs: u32,
    pub pending: i64,
    pub dead: i64,
    pub forwarded: u64,
    pub failed: u64,
    pub last_heartbeat_at: Option<i64>,
    pub last_checked_at: Option<i64>,
    pub last_error: Option<String>,
}

/// 微信原生采集器托管句柄。
pub struct WxCollectorHandle {
    engine: Arc<CollectorEngine>,
    rescan_tx: mpsc::Sender<()>,
    shutdown_tx: watch::Sender<bool>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

impl WxCollectorHandle {
    /// 读取实时运行状态（含 Outbox 队列统计）。
    pub async fn status(&self) -> WxCollectorStatus {
        let outbox_stats = outbox::stats(&self.engine.outbox_pool)
            .await
            .unwrap_or_default();
        let meta = self.engine.telemetry.meta_snapshot();
        let key_source = *self.engine.key_source.lock().await;
        let last_hb = self
            .engine
            .telemetry
            .last_heartbeat_at
            .load(Ordering::Relaxed);
        let last_chk = self
            .engine
            .telemetry
            .last_checked_at
            .load(Ordering::Relaxed);

        WxCollectorStatus {
            running: !*self.shutdown_tx.borrow(),
            wechat_running: meta.wechat_running,
            wechat_version: meta.wechat_version,
            data_dir: meta.data_dir,
            account: meta.account,
            key_source,
            capabilities: meta.capabilities,
            decrypted_dbs: self.engine.telemetry.decrypted_dbs.load(Ordering::Relaxed) as u32,
            pending: outbox_stats.pending,
            dead: outbox_stats.dead,
            forwarded: self.engine.telemetry.forwarded.load(Ordering::Relaxed),
            failed: self.engine.telemetry.failed.load(Ordering::Relaxed),
            last_heartbeat_at: (last_hb != 0).then_some(last_hb),
            last_checked_at: (last_chk != 0).then_some(last_chk),
            last_error: self.engine.telemetry.last_error(),
        }
    }

    /// 更新可选内存手动密钥并立即触发一轮密钥重扫与验真。
    pub async fn rescan_keys(
        &self,
        manual_key: Option<String>,
    ) -> anyhow::Result<WxCollectorStatus> {
        if let Some(mk) = manual_key
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            *self.engine.manual_key.lock().await = Some(mk);
        }
        self.engine.run_key_discovery_and_sync(true).await?;
        let _ = self.rescan_tx.try_send(());
        Ok(self.status().await)
    }

    /// 返回最近 80 条已脱敏日志。
    pub fn recent_logs(&self) -> Vec<String> {
        self.engine.telemetry.recent_logs()
    }

    /// 优雅停机并释放本地 SQLite 连接池。
    pub async fn stop_graceful(&self) {
        let _ = self.shutdown_tx.send(true);
        self.engine.telemetry.push_log("正在停止微信原生采集器...");
        let handles = {
            let mut guard = self.tasks.lock().await;
            std::mem::take(&mut *guard)
        };
        for h in handles {
            let _ = h.await;
        }
        self.engine.state_pool.close().await;
        self.engine.outbox_pool.close().await;
        self.engine.telemetry.push_log("微信原生采集器已停止");
    }
}

/// 启动微信原生只读增量采集器。
pub async fn start_wx_collector(cfg: WxCollectorConfig) -> anyhow::Result<WxCollectorHandle> {
    if cfg.server.trim().is_empty() {
        anyhow::bail!("server 地址不能为空");
    }
    std::fs::create_dir_all(&cfg.work_dir)?;

    let state_pool = store::open(&cfg.state_db).await?;
    state::init(&state_pool).await?;

    let outbox_pool = store::open(&cfg.outbox_db).await?;
    outbox::init(&outbox_pool).await?;

    let manual_key = cfg
        .manual_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let cfg = Arc::new(cfg);
    let telemetry = Arc::new(WxTelemetry::default());
    telemetry.push_log("微信原生采集器初始化完成");

    let engine = Arc::new(CollectorEngine {
        cfg: cfg.clone(),
        state_pool: state_pool.clone(),
        outbox_pool: outbox_pool.clone(),
        telemetry: telemetry.clone(),
        key_cache: Mutex::new(DerivedDbKeyCache::new()),
        manual_key: Mutex::new(manual_key),
        last_mtimes: Mutex::new(Default::default()),
        contacts_cache: Mutex::new(None),
        key_source: Mutex::new(KeySource::None),
    });

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let (rescan_tx, rescan_rx) = mpsc::channel(8);

    let tasks = vec![
        tokio::spawn(run_watcher_loop(
            engine.clone(),
            rescan_rx,
            shutdown_rx.clone(),
        )),
        tokio::spawn(run_forwarder_loop(
            outbox_pool.clone(),
            cfg.clone(),
            telemetry.clone(),
            shutdown_rx.clone(),
        )),
        tokio::spawn(run_heartbeat_loop(
            outbox_pool.clone(),
            cfg.clone(),
            telemetry.clone(),
            shutdown_rx,
        )),
    ];

    Ok(WxCollectorHandle {
        engine,
        rescan_tx,
        shutdown_tx,
        tasks: Mutex::new(tasks),
    })
}
