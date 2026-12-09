//! 服务共享状态。
use crate::hotcfg::HotCfg;
use crate::update_api::ServerUpdateManager;
use flash_hub_core::Config;
use flash_hub_core::aggregate::Aggregator;
use flash_hub_core::push::PushService;
use flash_hub_core::rules::Rule;
use sqlx::SqlitePool;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, RwLock};

/// 全局配对认领失败滑动窗口限频器（默认 5 分钟最多 15 次失败尝试）。
#[derive(Clone)]
pub struct PairRateLimiter {
    inner: Arc<Mutex<VecDeque<Instant>>>,
    window: Duration,
    max_failures: usize,
}

impl Default for PairRateLimiter {
    fn default() -> Self {
        Self::new(Duration::from_secs(300), 15)
    }
}

impl PairRateLimiter {
    pub fn new(window: Duration, max_failures: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(VecDeque::new())),
            window,
            max_failures,
        }
    }

    pub async fn is_limited(&self) -> bool {
        let now = Instant::now();
        let mut q = self.inner.lock().await;
        Self::prune(&mut q, now, self.window);
        q.len() >= self.max_failures
    }

    pub async fn record_failure(&self) {
        let now = Instant::now();
        let mut q = self.inner.lock().await;
        Self::prune(&mut q, now, self.window);
        q.push_back(now);
    }

    fn prune(q: &mut VecDeque<Instant>, now: Instant, window: Duration) {
        while let Some(&front) = q.front() {
            if now.duration_since(front) >= window {
                q.pop_front();
            } else {
                break;
            }
        }
    }
}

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
    pub pair_limiter: PairRateLimiter,
    /// 在线 OneBot v11 多实例注册表。
    pub onebot: flash_hub_core::onebot::ws_sink::OneBotRegistry,
    /// 服务端版本检查与自动/手动更新管理器。
    pub updater: ServerUpdateManager,
    /// 历史回溯补判单飞互斥标记（防止并发重复扫描）。
    pub backfill_running: Arc<AtomicBool>,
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
    /// 最近一次 LLM 判定失败的脱敏原因（UTF-8 安全截断 ≤ 300 字符），成功一次即清空。
    pub last_judge_error: Option<String>,
    /// 最近一次 LLM 判定失败的时间戳（毫秒，UTC），与 `last_judge_error` 同生命周期。
    pub last_judge_error_at: Option<i64>,
}
