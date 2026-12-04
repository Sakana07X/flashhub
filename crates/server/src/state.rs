//! 服务共享状态。
use im_hub_core::aggregate::Aggregator;
use crate::hotcfg::HotCfg;
use im_hub_core::llm::client::LlmClient;
use im_hub_core::push::PushService;
use im_hub_core::rules::Rule;
use im_hub_core::Config;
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
    pub llm: Option<Arc<LlmClient>>,
    pub push: Arc<Mutex<PushService>>,
    pub collector_token: Option<String>,
    pub onebot: im_hub_core::onebot::api::OneBotHttp,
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
