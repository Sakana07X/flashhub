//! 服务共享状态。
use crate::hotcfg::HotCfg;
use flash_hub_core::Config;
use flash_hub_core::aggregate::Aggregator;
use flash_hub_core::push::PushService;
use flash_hub_core::rules::Rule;
use sqlx::SqlitePool;
use std::sync::Arc;
use tokio::sync::{Mutex, RwLock};

#[derive(Clone)]
pub struct AppState {
    pub pool: SqlitePool,
    pub started_at: std::time::Instant,
    pub cfg: Arc<Config>,
    pub rules: Arc<RwLock<Vec<Rule>>>,
    pub agg: Arc<Mutex<Aggregator>>,
    pub stats: Arc<Mutex<Stats>>,
    pub hot: Arc<RwLock<Arc<HotCfg>>>,
    pub push: Arc<Mutex<PushService>>,
    pub collector_token: Option<String>,
    /// small 账号的反向 WS 发送槽（协议端连上后由 socket 任务挂载）。
    pub ws_small: flash_hub_core::onebot::ws_sink::WsSink,
    /// 出站发送通道（small 账号，默认走反向 WS）。
    pub sender: flash_hub_core::onebot::ws_sink::Sender,
}

impl AppState {
    /// 取一份运行时配置快照（只克隆 Arc，代价极小）。
    pub async fn snapshot(&self) -> Arc<HotCfg> {
        self.hot.read().await.clone()
    }

    pub async fn set_hot(&self, cfg: HotCfg) {
        *self.hot.write().await = Arc::new(cfg);
    }
}

#[derive(Default)]
pub struct Stats {
    pub passed: u64,
    pub rejected: u64,
    pub batches: u64,
    pub judged: u64,
    pub important: u64,
    pub judge_failed: u64,
}
