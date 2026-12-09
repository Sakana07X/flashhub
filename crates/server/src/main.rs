mod api;
mod collector_api;
mod device_api;
mod hotcfg;
mod persona_api;
mod rule_api;
mod settings_api;
mod state;
mod update_api;

use crate::state::{AppState, PairRateLimiter, Stats};
use axum::extract::ws::{Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post, put};
use axum::{Json, Router};
use flash_hub_core::aggregate::Aggregator;
use flash_hub_core::bot::{self, BotRouteContext};
use flash_hub_core::filter::{Decision, evaluate};
use flash_hub_core::ingest::{Ingest, IngestOutcome};
use flash_hub_core::llm::client::LlmClient;
use flash_hub_core::onebot::AccountMode;
use flash_hub_core::onebot::api::OneBotHttp;
use flash_hub_core::onebot::event::Event;
use flash_hub_core::onebot::ws_sink::{ActionReq, OneBotRegistry, Sender};
use flash_hub_core::push::{PushPayload, PushService};
use flash_hub_core::rules;
use flash_hub_core::sources::{self, SourceStatus};
use flash_hub_core::{Config, store};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{Mutex, RwLock};

#[derive(Deserialize)]
struct SourcesQuery {
    status: Option<String>,
}

#[derive(Deserialize)]
struct SourcePatch {
    status: String,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let cfg_path = parse_args()?;
    let cfg = Config::load(&cfg_path)?;
    tracing::info!(version = flash_hub_core::VERSION, config = %cfg_path.display(), "flash-hub-server 启动");

    let api_addr: SocketAddr = cfg.server.bind.parse()?;
    let ws_addr: SocketAddr = cfg.onebot.ws_bind.parse()?;
    let db_path = cfg.server.data_dir.join("hub.sqlite");
    let preload = cfg.filter.group_allow.clone();
    let span_ms = (cfg.push.merge_window_sec as i64) * 1000;

    let pool = store::open(&db_path).await?;
    store::migrate(&pool).await?;
    flash_hub_core::persona::store::ensure_default(&pool).await?;
    if !preload.is_empty() {
        let n = sources::preload_enabled(&pool, "qq", &preload).await?;
        tracing::info!(count = n, "已预启用配置中的群");
    }
    let initial_rules = rules::load_enabled(&pool).await?;
    tracing::info!(count = initial_rules.len(), "已加载过滤规则");

    let overrides = flash_hub_core::runtime::load(&pool)
        .await
        .unwrap_or_default();
    let report = hotcfg::build(&cfg, &overrides);
    if let Some(err) = &report.error {
        tracing::warn!(%err, "运行时配置有问题");
    }
    let hot_cfg = report.cfg;
    if hot_cfg.llm.is_some() {
        tracing::info!(
            model = %hot_cfg.llm_text_model,
            api_key_source = hot_cfg.api_key_source,
            "LLM 判定已启用"
        );
    } else {
        tracing::warn!(
            api_key_source = hot_cfg.api_key_source,
            "LLM 未启用（缺少模型地址或 API Key），判定功能关闭"
        );
    }

    let onebot_http = OneBotHttp::new(
        &cfg.onebot.small.http,
        cfg.onebot.small.access_token.clone(),
    )?;
    // 通用多实例注册表：优先走在线且启用推送的可发送实例；配置 send = "http" 时在无在线实例时回退 HTTP。
    let onebot = OneBotRegistry::new();
    let fallback_http = if cfg.onebot.small.send.as_deref() == Some("http") {
        Some(onebot_http.clone())
    } else {
        None
    };
    let sender = Sender::Registry {
        registry: onebot.clone(),
        fallback_http,
    };

    let pusher = PushService::new(
        pool.clone(),
        hot_cfg.push.clone(),
        hot_cfg.owner_qq.clone(),
        sender.clone(),
    );
    tracing::info!(
        quiet = ?cfg.push.quiet_hours,
        max_per_minute = cfg.push.max_per_minute,
        "推送服务已初始化"
    );

    let collector_token_path = cfg.ingest.collector_token_file.clone();
    let updater = update_api::ServerUpdateManager::from_config(&cfg, &hot_cfg);
    let state = AppState {
        pool: pool.clone(),
        started_at: std::time::Instant::now(),
        cfg: Arc::new(cfg),
        rules: Arc::new(RwLock::new(initial_rules)),
        agg: Arc::new(Mutex::new(Aggregator::new(span_ms))),
        stats: Arc::new(Mutex::new(Stats::default())),
        push: Arc::new(Mutex::new(pusher)),
        hot: Arc::new(RwLock::new(Arc::new(hot_cfg))),
        collector_token: std::fs::read_to_string(&collector_token_path)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        pair_limiter: PairRateLimiter::default(),
        onebot,
        updater,
        backfill_running: Arc::new(std::sync::atomic::AtomicBool::new(false)),
    };

    spawn_rule_refresh(state.clone());
    spawn_batch_flush(state.clone());
    spawn_push_loop(state.clone());
    update_api::spawn_update_loop(state.clone());

    let api_app = build_api_router(state.clone());

    let ws_app = build_ws_router(state);

    let api_listener = tokio::net::TcpListener::bind(api_addr).await?;
    let ws_listener = tokio::net::TcpListener::bind(ws_addr).await?;
    tracing::info!(api = %api_addr, ws = %ws_addr, "监听中");

    let ws_task = tokio::spawn(async move {
        if let Err(e) = axum::serve(ws_listener, ws_app).await {
            tracing::error!(error = %e, "OneBot WS 服务退出");
        }
    });

    axum::serve(api_listener, api_app).await?;
    ws_task.abort();
    Ok(())
}

pub(crate) fn build_api_router(state: AppState) -> Router {
    let public_api = Router::new()
        .route("/api/health", get(health))
        .route("/api/pair/claim", post(device_api::claim_pair));
    let panel_api = Router::new()
        .route("/api/status", get(status))
        .route("/api/sources", get(list_sources))
        .route("/api/sources/{id}", patch(patch_source))
        .route("/api/messages", get(api::list_messages))
        .route("/api/important", get(api::list_important))
        .route("/api/important/backfill", post(api::backfill_important))
        .route("/api/important/{id}", patch(api::patch_important))
        .route("/api/collectors", get(collector_api::get_collectors))
        .route("/api/pushes", get(api::list_pushes))
        .route("/api/outbound", get(api::list_outbound))
        .route("/api/push/test", post(api::push_test))
        .route("/api/llm/test", post(api::llm_test))
        .route("/api/llm/models", post(api::llm_models))
        .route(
            "/api/settings",
            get(api::get_settings).put(settings_api::put_settings),
        )
        .route("/api/rules", get(rule_api::list).post(rule_api::create))
        .route(
            "/api/rules/{id}",
            patch(rule_api::update).delete(rule_api::remove),
        )
        .route(
            "/api/personas",
            get(persona_api::list_personas).post(persona_api::create_persona),
        )
        .route(
            "/api/personas/{id}",
            patch(persona_api::update_persona).delete(persona_api::delete_persona),
        )
        .route(
            "/api/persona-folders",
            get(persona_api::list_folders).post(persona_api::create_folder),
        )
        .route(
            "/api/persona-folders/{id}",
            delete(persona_api::delete_folder),
        )
        .route(
            "/api/persona-bindings",
            get(persona_api::list_bindings).post(persona_api::upsert_binding),
        )
        .route(
            "/api/persona-bindings/{id}",
            delete(persona_api::delete_binding),
        )
        .route("/api/pair/code", post(device_api::create_pair_code))
        .route("/api/devices", get(device_api::list_devices))
        .route(
            "/api/devices/{id}",
            delete(device_api::revoke_device).patch(device_api::update_device),
        )
        .route("/api/update/status", get(update_api::get_status))
        .route("/api/update/config", put(update_api::put_config))
        .route("/api/update/check", post(update_api::check_update))
        .route("/api/update/apply", post(update_api::apply_update))
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            api::require_token,
        ));
    let collector_api = Router::new()
        .route("/api/ingest", post(api::ingest))
        .route("/api/collector/heartbeat", post(collector_api::heartbeat))
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            api::require_collector,
        ));
    public_api
        .merge(panel_api)
        .merge(collector_api)
        .with_state(state)
}

fn spawn_rule_refresh(state: AppState) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(10));
        loop {
            tick.tick().await;
            match rules::load_enabled(&state.pool).await {
                Ok(rs) => *state.rules.write().await = rs,
                Err(e) => tracing::warn!(error = %e, "规则重载失败"),
            }
        }
    });
}

const JUDGE_RETRY_DELAYS: [Duration; 2] = [Duration::from_secs(3), Duration::from_secs(10)];

/// 判断 LLM 失败是否属于永久性错误（客户端参数/鉴权/模型不存在），命中则不再重试。
pub(crate) fn is_permanent_llm_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    for code in ["400", "401", "403", "404"] {
        if contains_status_token(&lower, code) {
            return true;
        }
    }
    [
        "invalid credential",
        "authentication_error",
        "invalid_api_key",
        "model_not_found",
    ]
    .iter()
    .any(|pat| lower.contains(pat))
}

fn contains_status_token(haystack: &str, code: &str) -> bool {
    let bytes = haystack.as_bytes();
    let needle = code.as_bytes();
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(code) {
        let abs = start + pos;
        let end = abs + needle.len();
        let before_ok = abs == 0 || !bytes[abs - 1].is_ascii_digit();
        let after_ok = end == bytes.len() || !bytes[end].is_ascii_digit();
        if before_ok && after_ok {
            return true;
        }
        start = abs + 1;
    }
    false
}

pub(crate) struct PersistOutcome {
    pub important_inserted: bool,
}

/// 统一判定落库助手：记录批次内已判定消息，并按阈值与防重检查写入 `important`（可选入推送队列）。
pub(crate) async fn persist_judgement(
    pool: &sqlx::SqlitePool,
    batch: &flash_hub_core::aggregate::Batch,
    j: &flash_hub_core::Judgement,
    threshold: f32,
    push: Option<&Arc<Mutex<PushService>>>,
) -> anyhow::Result<PersistOutcome> {
    let now = now_ms();
    let imp_flag: i64 = if j.important { 1 } else { 0 };
    let db_ids: Vec<i64> = batch
        .messages
        .iter()
        .filter_map(|m| m.db_id.filter(|&id| id > 0))
        .collect();

    let mut tx = pool.begin().await?;
    for &id in &db_ids {
        sqlx::query(
            "INSERT OR REPLACE INTO message_judgements (message_id, important, score, category, judged_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )
        .bind(id)
        .bind(imp_flag)
        .bind(j.score)
        .bind(&j.category)
        .bind(now)
        .execute(&mut *tx)
        .await?;
    }

    let mut important_inserted = false;
    if j.important && j.score >= threshold {
        let mid = batch
            .messages
            .last()
            .and_then(|m| m.db_id)
            .filter(|&id| id > 0);
        if let Some(mid) = mid {
            let mut qb: sqlx::QueryBuilder<sqlx::Sqlite> =
                sqlx::QueryBuilder::new("SELECT 1 FROM important WHERE message_id IN (");
            {
                let mut sep = qb.separated(", ");
                for &id in &db_ids {
                    sep.push_bind(id);
                }
            }
            qb.push(") LIMIT 1");
            let exists: Option<(i64,)> = qb.build_query_as().fetch_optional(&mut *tx).await?;
            if exists.is_none() {
                sqlx::query(
                    "INSERT INTO important (message_id, score, category, summary, action, deadline, notified, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7)",
                )
                .bind(mid)
                .bind(j.score)
                .bind(&j.category)
                .bind(&j.summary)
                .bind(j.action.as_deref())
                .bind(j.deadline.as_deref())
                .bind(now)
                .execute(&mut *tx)
                .await?;
                important_inserted = true;
            }
        }
    }
    tx.commit().await?;

    if important_inserted && let Some(push_svc) = push {
        let payload = PushPayload {
            group_id: batch.group_id.clone(),
            group_name: batch.group_name.clone(),
            summary: j.summary.clone(),
            score: j.score,
            deadline: j.deadline.clone(),
        };
        if let Err(e) = push_svc.lock().await.enqueue(&payload).await {
            tracing::warn!(error = %e, group = %batch.group_id, "重要消息入推送队列失败");
        }
    }

    Ok(PersistOutcome { important_inserted })
}

async fn judge_with_retry_delays(
    client: &LlmClient,
    batch: &flash_hub_core::aggregate::Batch,
    categories: &[String],
    tz_offset_minutes: i32,
    reference_ms: Option<i64>,
    delays: &[Duration],
    max_total: Duration,
) -> anyhow::Result<flash_hub_core::Judgement> {
    let started = std::time::Instant::now();
    let mut attempt = 0usize;
    loop {
        let remaining = max_total.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            anyhow::bail!("LLM 判定总超时");
        }
        let res = match tokio::time::timeout(
            remaining,
            flash_hub_core::llm::judge_with_context(
                client,
                batch,
                categories,
                tz_offset_minutes,
                reference_ms,
            ),
        )
        .await
        {
            Ok(inner) => inner,
            Err(_) => anyhow::bail!("LLM 判定总超时"),
        };

        match res {
            Ok(j) => return Ok(j),
            Err(e) => {
                if is_permanent_llm_error(&e.to_string()) || attempt >= delays.len() {
                    return Err(e);
                }
                let delay = delays[attempt];
                attempt += 1;
                if started.elapsed() + delay >= max_total {
                    return Err(e);
                }
                tracing::warn!(
                    attempt,
                    delay_ms = delay.as_millis() as u64,
                    error = %e,
                    "LLM 判定瞬态失败，准备退避重试"
                );
                tokio::time::sleep(delay).await;
            }
        }
    }
}

/// 批次出窗口后的统一出口：计数 → 无 LLM 时只记日志 → 有 LLM 时异步判定并写入重要消息与推送队列。
///
/// 定时 `flush_expired` 与 `Aggregator::push` 的「窗口到期提前落批」都必须走这里，
/// 否则 `push` 提前吐出的批次会被静默丢弃，永远进不了 LLM 判定与推送。
pub(crate) async fn dispatch_batch(state: AppState, batch: flash_hub_core::aggregate::Batch) {
    state.stats.lock().await.batches += 1;
    let hot = state.snapshot().await;
    let Some(llm) = hot.llm.clone() else {
        tracing::info!(
            group = %batch.group_id,
            count = batch.messages.len(),
            preview = %batch.joined_text().chars().take(80).collect::<String>(),
            "批次已聚合（LLM 未配置，跳过判定）"
        );
        return;
    };
    let pool = state.pool.clone();
    let stats = state.stats.clone();
    let push_for_judge = state.push.clone();
    let threshold = hot.push.important_threshold;
    let tz_offset_minutes = hot.push.tz_offset_minutes;
    let categories = hot.categories.clone();
    let max_total = Duration::from_millis(
        state
            .cfg
            .llm
            .timeout_ms
            .saturating_mul(3)
            .saturating_add(15_000)
            .min(180_000),
    );
    // 判定失败要落进面板可见的错误摘要，构造错误文本时用它做脱敏。
    let api_key = hot.llm_api_key.clone();
    tokio::spawn(async move {
        match judge_with_retry_delays(
            &llm,
            &batch,
            &categories,
            tz_offset_minutes,
            Some(now_ms()),
            &JUDGE_RETRY_DELAYS,
            max_total,
        )
        .await
        {
            Ok(j) => {
                tracing::info!(
                    group = %batch.group_id,
                    important = j.important,
                    score = j.score,
                    category = %j.category,
                    summary = %j.summary,
                    "判定完成"
                );
                let important_inserted =
                    match persist_judgement(&pool, &batch, &j, threshold, Some(&push_for_judge))
                        .await
                    {
                        Ok(out) => out.important_inserted,
                        Err(e) => {
                            tracing::warn!(error = %e, group = %batch.group_id, "判定结果落库失败");
                            false
                        }
                    };
                let mut s = stats.lock().await;
                s.judged += 1;
                if important_inserted {
                    s.important += 1;
                }
                // 判定恢复成功即刻清空上一次的错误摘要，面板不再显示过期报错。
                s.last_judge_error = None;
                s.last_judge_error_at = None;
            }
            Err(e) => {
                let mut s = stats.lock().await;
                s.judge_failed += 1;
                s.last_judge_error = Some(sanitize_llm_error(&e.to_string(), api_key.as_deref()));
                s.last_judge_error_at = Some(now_ms());
                drop(s);
                tracing::warn!(error = %e, "LLM 判定失败");
            }
        }
    });
}

fn spawn_batch_flush(state: AppState) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(2));
        loop {
            tick.tick().await;
            let batches = {
                let mut agg = state.agg.lock().await;
                agg.flush_expired(now_ms())
            };
            for batch in batches {
                dispatch_batch(state.clone(), batch).await;
            }
        }
    });
}

fn spawn_push_loop(state: AppState) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        loop {
            tick.tick().await;
            let mut svc = state.push.lock().await;
            match svc.tick().await {
                Ok(r) if r.sent > 0 || r.failed > 0 => {
                    tracing::info!(
                        sent = r.sent,
                        failed = r.failed,
                        groups = r.merged_groups,
                        "推送完成"
                    )
                }
                Ok(r) if r.rate_limited => tracing::warn!("推送触达频控上限，剩余留待下一轮"),
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e, "推送轮询失败"),
            }
        }
    });
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 脱敏 LLM 错误文本：抹掉清洗后的 API Key 与 `Bearer` 令牌、剔除控制字符、
/// 把换行与重复空白压成单空格，最后按**字符**（不是字节）截断到 300 字符，保证 UTF-8 安全。
///
/// 输出会直接进面板与 `/api/status`，因此绝不允许把密钥原样带出。
pub(crate) fn sanitize_llm_error(raw: &str, api_key: Option<&str>) -> String {
    const MAX_CHARS: usize = 300;
    const REDACTED: &str = "[已隐去]";

    let secret = api_key.map(str::trim).filter(|k| !k.is_empty());
    let mut words: Vec<String> = Vec::new();
    let mut expect_bearer_value = false;

    for word in raw.split_whitespace() {
        // `split_whitespace` 会吃掉换行与制表，剩余控制字符逐个剔除。
        let cleaned: String = word.chars().filter(|c| !c.is_control()).collect();
        if cleaned.is_empty() {
            continue;
        }
        if expect_bearer_value {
            expect_bearer_value = false;
            words.push(REDACTED.to_string());
            continue;
        }

        // 上游常把密钥原样回显在错误体里（含放在 URL 查询串中），先按值替换。
        let masked = match secret {
            Some(key) => cleaned.replace(key, REDACTED),
            None => cleaned,
        };
        // 兜底：任何形如 `sk-xxxxxxxx` 的独立片段同样视为密钥。
        let masked = if masked.len() >= 12 && masked.to_ascii_lowercase().starts_with("sk-") {
            REDACTED.to_string()
        } else {
            masked
        };

        if masked.eq_ignore_ascii_case("bearer") {
            expect_bearer_value = true;
        }
        words.push(masked);
    }

    words.join(" ").chars().take(MAX_CHARS).collect::<String>()
}

fn parse_args() -> anyhow::Result<PathBuf> {
    let mut args = std::env::args().skip(1);
    let mut cfg = PathBuf::from("/etc/flashhub/config.toml");
    while let Some(a) = args.next() {
        match a.as_str() {
            "--config" => {
                if let Some(v) = args.next() {
                    cfg = PathBuf::from(v);
                }
            }
            "--help" | "-h" => {
                println!("用法: flash-hub-server [--config <path>]");
                std::process::exit(0);
            }
            other => anyhow::bail!("未知参数: {other}"),
        }
    }
    Ok(cfg)
}

async fn health(State(s): State<AppState>) -> Json<Value> {
    // 只取一次热配置：owner_qq 已经过占位符清洗，空串与 __OWNER_QQ__ 都会落到 ""。
    let hot = s.snapshot().await;
    Json(json!({
        "ok": true,
        "version": flash_hub_core::VERSION,
        "uptime_s": s.started_at.elapsed().as_secs(),
        "owner_configured": !hot.owner_qq.is_empty(),
        "llm_enabled": hot.llm.is_some(),
    }))
}

async fn status(
    State(s): State<AppState>,
    axum::Extension(auth): axum::Extension<api::CallerAuth>,
) -> Json<Value> {
    let counts: (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM messages),
                (SELECT COUNT(*) FROM important),
                (SELECT COUNT(*) FROM pushes WHERE status='pending'),
                (SELECT COUNT(*) FROM sources WHERE status='pending')",
    )
    .fetch_one(&s.pool)
    .await
    .unwrap_or((0, 0, 0, 0));

    let st = s.stats.lock().await;
    let pending = s.agg.lock().await.pending();
    let rules = s.rules.read().await.len();
    let collectors = collector_api::list_collectors(&s.pool, now_ms())
        .await
        .unwrap_or_default();
    let small_state = if s.onebot.is_connected("small").await {
        "online"
    } else {
        "offline"
    };
    let big_state = if s.onebot.is_connected("big").await {
        "online"
    } else {
        "offline"
    };
    let instances = s.onebot.snapshots().await;
    let auth_json = match &auth {
        api::CallerAuth::Master => json!({
            "kind": "master",
            "device_id": Value::Null,
            "can_collect": true,
        }),
        api::CallerAuth::Device { id, can_collect } => json!({
            "kind": "device",
            "device_id": id,
            "can_collect": can_collect,
        }),
    };

    Json(json!({
        "ok": true,
        "version": flash_hub_core::VERSION,
        "auth": auth_json,
        "messages": counts.0,
        "important": counts.1,
        "pending_push": counts.2,
        "pending_sources": counts.3,
        "filter": { "passed": st.passed, "rejected": st.rejected },
        "aggregate": { "pending_windows": pending, "batches": st.batches },
        "llm": { "enabled": s.snapshot().await.llm.is_some(), "judged": st.judged, "important": st.important, "failed": st.judge_failed, "last_error": st.last_judge_error, "last_error_at": st.last_judge_error_at },
        "rules": rules,
        "onebot": { "small": small_state, "big": big_state, "instances": instances },
        "collectors": collectors,
    }))
}

async fn list_sources(State(s): State<AppState>, Query(q): Query<SourcesQuery>) -> Json<Value> {
    let status = q.status.as_deref().and_then(SourceStatus::parse);
    match sources::list(&s.pool, status).await {
        Ok(items) => Json(json!({ "ok": true, "items": items })),
        Err(e) => {
            Json(json!({ "ok": false, "error": { "code": "INTERNAL", "message": e.to_string() } }))
        }
    }
}

async fn patch_source(
    State(s): State<AppState>,
    Path(id): Path<i64>,
    Json(body): Json<SourcePatch>,
) -> Json<Value> {
    let Some(status) = SourceStatus::parse(&body.status) else {
        return Json(
            json!({ "ok": false, "error": { "code": "VALIDATION", "message": "status 非法" } }),
        );
    };
    match sources::set_status(&s.pool, id, status).await {
        Ok(true) => Json(json!({ "ok": true, "id": id, "status": status.as_str() })),
        Ok(false) => {
            Json(json!({ "ok": false, "error": { "code": "NOT_FOUND", "message": "来源不存在" } }))
        }
        Err(e) => {
            Json(json!({ "ok": false, "error": { "code": "INTERNAL", "message": e.to_string() } }))
        }
    }
}

pub(crate) fn build_ws_router(state: AppState) -> Router {
    Router::new()
        .route("/onebot/{account}", get(onebot_ws))
        .with_state(state)
}

#[derive(Debug, Default, Deserialize)]
struct OneBotWsQuery {
    access_token: Option<String>,
    mode: Option<String>,
    push: Option<String>,
    bot: Option<String>,
    relay_ingested: Option<String>,
}

struct OneBotConnParams {
    account: String,
    mode: AccountMode,
    use_for_push: bool,
    bot_enabled: bool,
    relay_ingested: bool,
}

fn is_valid_instance_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 32
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn header_or_query<'a>(
    headers: &'a HeaderMap,
    header_name: &str,
    query_val: Option<&'a str>,
) -> Option<&'a str> {
    headers
        .get(header_name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| query_val.map(str::trim).filter(|s| !s.is_empty()))
}

fn ws_err(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(json!({ "ok": false, "error": { "code": code, "message": message } })),
    )
        .into_response()
}

fn extract_self_id(v: &Value) -> Option<String> {
    match v.get("self_id") {
        Some(Value::Number(n)) => n.as_i64().filter(|&id| id > 0).map(|id| id.to_string()),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if !trimmed.is_empty() && trimmed != "0" {
                Some(trimmed.to_string())
            } else {
                None
            }
        }
        _ => None,
    }
}

async fn onebot_ws(
    ws: WebSocketUpgrade,
    Path(account): Path<String>,
    headers: HeaderMap,
    Query(query): Query<OneBotWsQuery>,
    State(st): State<AppState>,
) -> Response {
    if !is_valid_instance_id(&account) {
        return ws_err(
            StatusCode::BAD_REQUEST,
            "VALIDATION",
            "OneBot 实例 ID 必须为 1-32 位字母、数字、下划线或连字符",
        );
    }

    let bearer_header = api::extract_bearer_token(&headers);
    let bearer_token = bearer_header.filter(|s| !s.is_empty());
    let query_access_token = query
        .access_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let collector_header = headers
        .get("x-collector-token")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let static_cfg = match account.as_str() {
        "small" => Some(&st.cfg.onebot.small),
        "big" => Some(&st.cfg.onebot.big),
        _ => None,
    };

    if let Some(raw_bearer) = bearer_header {
        let static_access_ok = bearer_token
            .zip(static_cfg.and_then(|c| {
                c.access_token
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            }))
            .is_some_and(|(t, expected)| api::constant_time_eq(t, expected));
        let dynamic_collector_ok = static_cfg.is_none()
            && bearer_token
                .zip(st.collector_token.as_deref())
                .is_some_and(|(t, expected)| api::constant_time_eq(t, expected));
        if !static_access_ok && !dynamic_collector_ok {
            match api::authenticate_bearer_token(&st, raw_bearer).await {
                Some(auth) if auth.can_collect() => {}
                Some(_) => {
                    return api::collector_forbidden(
                        "当前设备令牌仅限面板访问，未授权桌面采集权限",
                    );
                }
                None => {
                    let msg = if static_cfg.is_some() {
                        "OneBot 鉴权失败"
                    } else {
                        "动态 OneBot 实例鉴权失败"
                    };
                    return ws_err(StatusCode::UNAUTHORIZED, "UNAUTHORIZED", msg);
                }
            }
        }
    } else if let Some(acct_cfg) = static_cfg {
        if let Some(expected) = acct_cfg
            .access_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let access_ok = query_access_token
                .map(|t| api::constant_time_eq(t, expected))
                .unwrap_or(false);
            let collector_ok = st
                .collector_token
                .as_deref()
                .and_then(|ct| collector_header.map(|h| api::constant_time_eq(h, ct)))
                .unwrap_or(false);
            if !access_ok && !collector_ok {
                return ws_err(StatusCode::UNAUTHORIZED, "UNAUTHORIZED", "OneBot 鉴权失败");
            }
        }
    } else {
        let Some(expected_collector) = st.collector_token.as_deref() else {
            return ws_err(
                StatusCode::UNAUTHORIZED,
                "UNAUTHORIZED",
                "动态 OneBot 实例鉴权失败：服务端未配置采集令牌",
            );
        };
        let collector_ok = collector_header
            .map(|h| api::constant_time_eq(h, expected_collector))
            .unwrap_or(false);
        if !collector_ok {
            return ws_err(
                StatusCode::UNAUTHORIZED,
                "UNAUTHORIZED",
                "动态 OneBot 实例鉴权失败",
            );
        }
    }

    let static_mode = static_cfg.and_then(|c| AccountMode::parse(&c.role));
    let locked_readonly = account == "big" || static_mode == Some(AccountMode::ReceiveOnly);

    let (mode, use_for_push, bot_enabled) = if locked_readonly {
        // 静态只读账号硬锁定 ReceiveOnly，无视任何提权请求头或查询参数。
        (AccountMode::ReceiveOnly, false, false)
    } else {
        let mode = match header_or_query(&headers, "x-onebot-mode", query.mode.as_deref()) {
            Some(raw) => match AccountMode::parse(raw) {
                Some(m) => m,
                None => {
                    return ws_err(
                        StatusCode::BAD_REQUEST,
                        "VALIDATION",
                        "x-onebot-mode 仅支持 receive_only / bidirectional / send_only",
                    );
                }
            },
            None => {
                if account == "small" {
                    static_mode.unwrap_or(AccountMode::Bidirectional)
                } else {
                    AccountMode::ReceiveOnly
                }
            }
        };

        let push_flag = match header_or_query(&headers, "x-onebot-push", query.push.as_deref()) {
            Some(raw) => match flash_hub_core::runtime::parse_bool_flag(raw) {
                Some(b) => b,
                None => {
                    return ws_err(
                        StatusCode::BAD_REQUEST,
                        "VALIDATION",
                        "x-onebot-push 必须为布尔值",
                    );
                }
            },
            None => mode.can_send(),
        };

        let bot_flag = match header_or_query(&headers, "x-onebot-bot", query.bot.as_deref()) {
            Some(raw) => match flash_hub_core::runtime::parse_bool_flag(raw) {
                Some(b) => b,
                None => {
                    return ws_err(
                        StatusCode::BAD_REQUEST,
                        "VALIDATION",
                        "x-onebot-bot 必须为布尔值",
                    );
                }
            },
            None => mode.can_send(),
        };

        (
            mode,
            mode.can_send() && push_flag,
            mode.can_send() && bot_flag,
        )
    };

    let relay_ingested = match header_or_query(
        &headers,
        "x-onebot-relay-ingested",
        query.relay_ingested.as_deref(),
    ) {
        Some(raw) => match flash_hub_core::runtime::parse_bool_flag(raw) {
            Some(b) => b,
            None => {
                return ws_err(
                    StatusCode::BAD_REQUEST,
                    "VALIDATION",
                    "x-onebot-relay-ingested 必须为布尔值",
                );
            }
        },
        None => false,
    };

    let params = OneBotConnParams {
        account,
        mode,
        use_for_push,
        bot_enabled,
        relay_ingested,
    };
    ws.on_upgrade(move |socket| handle_socket(socket, params, st))
}

async fn handle_socket(socket: WebSocket, params: OneBotConnParams, st: AppState) {
    let OneBotConnParams {
        account,
        mode,
        use_for_push,
        bot_enabled,
        relay_ingested,
    } = params;

    tracing::info!(
        %account,
        mode = mode.as_str(),
        use_for_push,
        bot_enabled,
        relay_ingested,
        "OneBot 实例已连接"
    );

    let (mut sink, mut stream) = socket.split();
    let (action_tx, mut action_rx) = if mode.can_send() {
        let (tx, rx) = tokio::sync::mpsc::channel::<ActionReq>(128);
        (Some(tx), Some(rx))
    } else {
        (None, None)
    };
    let (instance_sink, conn_id) = st
        .onebot
        .register(account.clone(), mode, use_for_push, bot_enabled, action_tx)
        .await;

    loop {
        let msg = tokio::select! {
            maybe = stream.next() => match maybe {
                Some(Ok(m)) => m,
                Some(Err(e)) => {
                    tracing::debug!(error = %e, "OneBot 读取失败");
                    break;
                }
                None => break,
            },
            Some(req) = async {
                match action_rx.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                if let Err(e) = sink.send(WsMessage::Text(req.payload.to_string().into())).await {
                    tracing::warn!(error = %e, "OneBot action 回写失败");
                    break;
                }
                continue;
            }
        };
        match msg {
            WsMessage::Text(t) => {
                let text = t.as_str();
                if let Ok(v) = serde_json::from_str::<Value>(text) {
                    if let Some(sid) = extract_self_id(&v) {
                        st.onebot.update_self_id(&account, sid).await;
                    }
                    // 带 echo 的是 action 响应，先交给等待方，别当事件解析。
                    if let Some(echo) = v.get("echo").and_then(Value::as_str).map(str::to_string) {
                        instance_sink.resolve(&echo, v).await;
                        continue;
                    }
                }
                match serde_json::from_str::<Event>(text) {
                    Ok(ev) => {
                        let hot = st.snapshot().await;
                        let ctx = BotRouteContext {
                            instance_id: &account,
                            mode,
                            instance_bot_enabled: bot_enabled,
                            owner_qq: &hot.owner_qq,
                            policy: &hot.bot,
                        };
                        if let Some(action) = bot::route(&ev, &ctx) {
                            let pool = st.pool.clone();
                            let llm = hot.llm.clone();
                            let qa_cfg = hot.qa.clone();
                            let registry = st.onebot.clone();
                            let reply_sink = instance_sink.clone();
                            let policy = hot.bot.clone();
                            tokio::spawn(async move {
                                bot::execute(
                                    &pool,
                                    llm.as_deref(),
                                    &qa_cfg,
                                    &registry,
                                    &reply_sink,
                                    &policy,
                                    action,
                                )
                                .await;
                            });
                            continue;
                        }
                        if !relay_ingested && mode.can_ingest() {
                            let ingest = Ingest::new(st.pool.clone(), hot.owner_qq.clone());
                            match ingest.handle(mode.as_str(), ev, text).await {
                                Ok(IngestOutcome::Stored { id, message }) => {
                                    let decision = {
                                        let rs = st.rules.read().await;
                                        evaluate(&message, &hot.filter, &rs)
                                    };
                                    match decision {
                                        Decision::Pass { reason } => {
                                            st.stats.lock().await.passed += 1;
                                            tracing::info!(id, %reason, "通过过滤");
                                            let flushed = {
                                                let mut agg = st.agg.lock().await;
                                                agg.push(message, now_ms())
                                            };
                                            if let Some(batch) = flushed {
                                                crate::dispatch_batch(st.clone(), batch).await;
                                            }
                                        }
                                        Decision::Reject { reason } => {
                                            st.stats.lock().await.rejected += 1;
                                            tracing::debug!(id, %reason, "被过滤");
                                        }
                                    }
                                }
                                Ok(IngestOutcome::PendingSource) => {
                                    tracing::info!(%account, "发现新的消息源，等待确认");
                                }
                                Ok(other) => tracing::trace!(?other, "跳过的消息"),
                                Err(e) => tracing::warn!(error = %e, "入库失败"),
                            }
                        }
                    }
                    Err(e) => tracing::debug!(error = %e, "事件解析失败"),
                }
            }
            WsMessage::Ping(_) | WsMessage::Pong(_) => {}
            WsMessage::Close(_) => break,
            WsMessage::Binary(_) => {}
        }
    }

    st.onebot.unregister(&account, conn_id).await;
    tracing::info!(%account, "OneBot 实例断开");
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Method, Request, header};
    use flash_hub_core::config::{
        Config, FilterConfig, IngestConfig, LlmConfig, OneBotAccount, OneBotConfig, OwnerConfig,
        PushConfig, QaConfig, ServerConfig, VisionConfig,
    };
    use flash_hub_core::devices;
    use std::collections::BTreeMap;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;
    use tower::ServiceExt;

    const MASTER_TOKEN: &str = "srv-main-master-token";
    const COLLECTOR_TOKEN: &str = "srv-collector-secret";

    async fn test_state(collector_token: Option<&str>) -> AppState {
        test_state_with_llm(collector_token, None).await
    }

    /// 与 `test_state` 一致，但可把 LLM 指向给定回环端点并写入有效密钥文件，用于判定成功/失败路径。
    async fn test_state_with_llm(
        collector_token: Option<&str>,
        llm_base_url: Option<&str>,
    ) -> AppState {
        let dir =
            std::env::temp_dir().join(format!("flashhub-ws-{}", devices::generate_device_id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let pool = store::open(&dir.join("t.sqlite")).await.expect("open");
        store::migrate(&pool).await.expect("migrate");
        flash_hub_core::persona::store::ensure_default(&pool)
            .await
            .expect("default persona");

        let (llm_base_url, llm_key_file, llm_text_model) = match llm_base_url {
            Some(url) => {
                let key_path = dir.join("llm.key");
                std::fs::write(&key_path, "sk-live-judge-123456\n").expect("write key");
                (url.to_string(), key_path, "judge-model".to_string())
            }
            None => (String::new(), PathBuf::from("nonexistent"), String::new()),
        };

        let cfg = Config {
            server: ServerConfig {
                bind: "127.0.0.1:0".into(),
                token: MASTER_TOKEN.into(),
                data_dir: dir.clone(),
                media_dir: dir.join("media"),
            },
            onebot: OneBotConfig {
                ws_bind: "127.0.0.1:0".into(),
                small: OneBotAccount {
                    ws_path: "/onebot/small".into(),
                    http: "http://127.0.0.1:1".into(),
                    access_token: Some("small-tok".into()),
                    send: None,
                    role: "interactive".into(),
                },
                big: OneBotAccount {
                    ws_path: "/onebot/big".into(),
                    http: "http://127.0.0.1:1".into(),
                    access_token: None,
                    send: None,
                    role: "readonly".into(),
                },
            },
            owner: OwnerConfig { qq: "10001".into() },
            ingest: IngestConfig::default(),
            filter: FilterConfig::default(),
            llm: LlmConfig {
                base_url: llm_base_url,
                api_key_file: llm_key_file,
                text_model: llm_text_model,
                vision_model: None,
                timeout_ms: 1000,
            },
            vision: VisionConfig::default(),
            push: PushConfig::default(),
            qa: QaConfig::default(),
        };

        let hot = hotcfg::build(&cfg, &BTreeMap::new()).cfg;
        let onebot = OneBotRegistry::new();
        let onebot_http = OneBotHttp::new(&cfg.onebot.small.http, None).expect("onebot");
        let sender = Sender::Registry {
            registry: onebot.clone(),
            fallback_http: Some(onebot_http),
        };
        let pusher = PushService::new(pool.clone(), hot.push.clone(), hot.owner_qq.clone(), sender);
        let updater = update_api::ServerUpdateManager::from_config(&cfg, &hot);

        AppState {
            pool,
            started_at: std::time::Instant::now(),
            cfg: Arc::new(cfg),
            rules: Arc::new(RwLock::new(Vec::new())),
            agg: Arc::new(Mutex::new(Aggregator::new(30_000))),
            stats: Arc::new(Mutex::new(Stats::default())),
            hot: Arc::new(RwLock::new(Arc::new(hot))),
            push: Arc::new(Mutex::new(pusher)),
            collector_token: collector_token.map(str::to_string),
            pair_limiter: PairRateLimiter::default(),
            onebot,
            updater,
            backfill_running: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    async fn spawn_ws_server(st: AppState) -> (SocketAddr, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        let app = build_ws_router(st);
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (addr, handle)
    }

    async fn ws_handshake(
        addr: SocketAddr,
        path: &str,
        extra_headers: &[(&str, &str)],
    ) -> Result<TcpStream, String> {
        let mut stream = TcpStream::connect(addr).await.expect("connect");
        let mut req = format!(
            "GET {path} HTTP/1.1\r\n\
             Host: {addr}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
             Sec-WebSocket-Version: 13\r\n"
        );
        for (k, v) in extra_headers {
            req.push_str(&format!("{k}: {v}\r\n"));
        }
        req.push_str("\r\n");
        stream.write_all(req.as_bytes()).await.expect("write");

        let mut buf = Vec::new();
        let mut tmp = [0u8; 1024];
        loop {
            let n = stream.read(&mut tmp).await.expect("read");
            if n == 0 {
                return Err(String::from_utf8_lossy(&buf).to_string());
            }
            buf.extend_from_slice(&tmp[..n]);
            if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
        let head = String::from_utf8_lossy(&buf).to_string();
        if head.starts_with("HTTP/1.1 101") {
            Ok(stream)
        } else {
            Err(head)
        }
    }

    async fn ws_send_text(stream: &mut TcpStream, text: &str) {
        let payload = text.as_bytes();
        let mask = [0x11u8, 0x22, 0x33, 0x44];
        let mut frame = Vec::with_capacity(14 + payload.len());
        frame.push(0x81); // FIN + text
        if payload.len() < 126 {
            frame.push(0x80 | (payload.len() as u8));
        } else if payload.len() <= u16::MAX as usize {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        } else {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
        }
        frame.extend_from_slice(&mask);
        for (i, &b) in payload.iter().enumerate() {
            frame.push(b ^ mask[i % 4]);
        }
        stream.write_all(&frame).await.expect("ws write");
    }

    async fn ws_read_text(stream: &mut TcpStream) -> Option<String> {
        loop {
            let mut hdr = [0u8; 2];
            if stream.read_exact(&mut hdr).await.is_err() {
                return None;
            }
            let opcode = hdr[0] & 0x0f;
            let masked = (hdr[1] & 0x80) != 0;
            let len_code = hdr[1] & 0x7f;
            let len: usize = match len_code {
                126 => {
                    let mut b = [0u8; 2];
                    stream.read_exact(&mut b).await.ok()?;
                    u16::from_be_bytes(b) as usize
                }
                127 => {
                    let mut b = [0u8; 8];
                    stream.read_exact(&mut b).await.ok()?;
                    u64::from_be_bytes(b) as usize
                }
                n => n as usize,
            };
            let mask = if masked {
                let mut m = [0u8; 4];
                stream.read_exact(&mut m).await.ok()?;
                Some(m)
            } else {
                None
            };
            let mut payload = vec![0u8; len];
            stream.read_exact(&mut payload).await.ok()?;
            if let Some(m) = mask {
                for (i, b) in payload.iter_mut().enumerate() {
                    *b ^= m[i % 4];
                }
            }
            match opcode {
                0x1 => return String::from_utf8(payload).ok(),
                0x8 => return None,
                0x9 => {
                    // Ping -> Pong
                    let mut pong = vec![0x8A, 0x80];
                    pong.extend_from_slice(&[0, 0, 0, 0]);
                    let _ = stream.write_all(&pong).await;
                }
                _ => {}
            }
        }
    }

    async fn api_status(api: &Router) -> Value {
        let req = Request::builder()
            .method(Method::GET)
            .uri("/api/status")
            .header(header::AUTHORIZATION, format!("Bearer {MASTER_TOKEN}"))
            .body(Body::empty())
            .expect("req");
        let resp = api.clone().oneshot(req).await.expect("oneshot");
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .expect("bytes");
        serde_json::from_slice(&bytes).expect("json")
    }

    /// 本地回环 LLM 桩：按队列顺序返回 `(状态码, 响应体)`，队列空时兜底 200 `{}`。
    async fn spawn_llm_stub(
        responses: Vec<(u16, &'static str)>,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let (base, _log, handle) = test_support::spawn_llm_stub(responses).await;
        (base, handle)
    }

    /// 轮询统计直到满足条件，避免依赖固定 sleep 造成的偶发失败。
    async fn wait_for_stats<F: Fn(&Stats) -> bool>(st: &AppState, done: F) {
        for _ in 0..300 {
            let stats = st.stats.lock().await;
            if done(&stats) {
                return;
            }
            drop(stats);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("等待判定统计更新超时");
    }

    fn sample_batch() -> flash_hub_core::aggregate::Batch {
        flash_hub_core::aggregate::Batch {
            group_id: "g-llm".into(),
            group_name: None,
            platform: "qq".into(),
            messages: Vec::new(),
            started_at: 1,
            ended_at: 2,
        }
    }

    /// 判定失败要在 `GET /api/status` 的 `llm.last_error` 里透出脱敏原因，成功一次后清空。
    #[tokio::test]
    async fn status_exposes_then_clears_last_judge_error() {
        let (base, srv) = spawn_llm_stub(vec![
            (
                400,
                r#"{"error":{"message":"model_not_found","type":"invalid_request_error"}}"#,
            ),
            (
                200,
                r#"{"choices":[{"message":{"role":"assistant","content":"{\"important\":false,\"score\":0.1,\"category\":\"其他\",\"summary\":\"闲聊\"}"}}]}"#,
            ),
        ])
        .await;
        let st = test_state_with_llm(None, Some(&base)).await;
        let api = build_api_router(st.clone());

        // 初始态：没有判定过，两个字段都是 null
        let body = api_status(&api).await;
        assert!(body["llm"]["last_error"].is_null());
        assert!(body["llm"]["last_error_at"].is_null());

        dispatch_batch(st.clone(), sample_batch()).await;
        wait_for_stats(&st, |s| s.judge_failed == 1).await;

        let body = api_status(&api).await;
        assert_eq!(body["llm"]["failed"].as_u64(), Some(1));
        let raw_err = body["llm"]["last_error"]
            .as_str()
            .expect("判定失败后必须透出 last_error");
        assert!(raw_err.contains("400"), "应带状态码，实际：{raw_err}");
        assert!(
            raw_err.contains("model_not_found"),
            "应带上游原因，实际：{raw_err}"
        );
        assert!(
            !raw_err.contains("sk-live-judge-123456"),
            "绝不泄露密钥，实际：{raw_err}"
        );
        assert!(
            raw_err.chars().count() <= 300,
            "错误摘要必须 ≤ 300 字符，实际：{}",
            raw_err.chars().count()
        );
        assert!(body["llm"]["last_error_at"].as_i64().is_some_and(|v| v > 0));

        // 下一次判定成功必须把上一次的错误摘要与时间戳一起清空
        dispatch_batch(st.clone(), sample_batch()).await;
        wait_for_stats(&st, |s| s.judged == 1).await;

        let body = api_status(&api).await;
        assert_eq!(body["llm"]["judged"].as_u64(), Some(1));
        assert!(body["llm"]["last_error"].is_null());
        assert!(body["llm"]["last_error_at"].is_null());

        srv.abort();
    }

    /// 脱敏函数自身的契约：抹密钥与 `Bearer`、压换行、按字符截断且 UTF-8 安全。
    #[test]
    fn sanitize_llm_error_redacts_secrets_and_bounds_length() {
        // 密钥原值（含出现在 URL 查询串里的形态）必须被抹掉
        let raw = "LLM 返回 401: {\"error\":\"invalid key sk-abcdefghijklmnop for https://hub.example/v1?key=sk-abcdefghijklmnop\"}";
        let cleaned = sanitize_llm_error(raw, Some("sk-abcdefghijklmnop"));
        assert!(!cleaned.contains("sk-abcdefghijklmnop"), "实际：{cleaned}");
        assert!(cleaned.contains("401"));

        // Bearer 令牌一律抹掉
        let cleaned = sanitize_llm_error(
            "上游拒绝: Authorization: Bearer abc123def456 无效",
            Some("unrelated-key"),
        );
        assert!(!cleaned.contains("abc123def456"), "实际：{cleaned}");
        assert!(cleaned.contains("Authorization:"));

        // 换行与重复空白压成单空格
        let cleaned = sanitize_llm_error("第一行\n\n第二行\t第三行   第四行", None);
        assert_eq!(cleaned, "第一行 第二行 第三行 第四行");

        // 长文本按字符截断到 300，绝不产生半截 UTF-8
        let cleaned = sanitize_llm_error(&"错".repeat(500), None);
        assert_eq!(cleaned.chars().count(), 300);

        // 空输入与空密钥不 panic
        assert_eq!(sanitize_llm_error("", None), "");
        assert_eq!(sanitize_llm_error("   \n  ", Some("   ")), "");
    }

    #[test]
    fn permanent_llm_error_detects_client_errors_without_port_false_positives() {
        for err in [
            "LLM 返回 400 Bad Request",
            "LLM 返回 401 Unauthorized",
            "LLM 返回 403 Forbidden",
            "LLM 返回 404 Not Found",
            "upstream: Invalid Credential",
            "error: authentication_error",
            "invalid_api_key provided",
            "model_not_found: gpt-x",
        ] {
            assert!(is_permanent_llm_error(err), "应判为永久错误：{err}");
        }
        for transient in [
            "LLM 返回 429 Too Many Requests",
            "LLM 返回 502 Bad Gateway",
            "error sending request for url (http://127.0.0.1:54001/v1/chat/completions): connection reset",
            "operation timed out",
        ] {
            assert!(
                !is_permanent_llm_error(transient),
                "不应判为永久错误：{transient}"
            );
        }
    }

    #[tokio::test]
    async fn judge_with_retry_retries_transient_errors_and_stops_on_permanent() {
        // 瞬态 500 失败后重试一次成功
        let (base, reqs, srv) = test_support::spawn_llm_stub(vec![
            (500, r#"{"error":{"message":"server busy"}}"#),
            (
                200,
                r#"{"choices":[{"message":{"role":"assistant","content":"{\"important\":false,\"score\":0.1,\"category\":\"闲聊\",\"summary\":\"寒暄\"}"}}]}"#,
            ),
        ])
        .await;
        let client = LlmClient::new(&base, "sk-test", "m", Duration::from_secs(2)).expect("client");
        let batch = sample_batch();
        let cats = flash_hub_core::runtime::default_categories();
        let res = judge_with_retry_delays(
            &client,
            &batch,
            &cats,
            480,
            Some(now_ms()),
            &[Duration::from_millis(10), Duration::from_millis(20)],
            Duration::from_secs(5),
        )
        .await;
        assert!(res.is_ok(), "瞬态失败重试后应成功：{res:?}");
        assert_eq!(reqs.lock().await.len(), 2);
        srv.abort();

        // 永久 401 不重试，立即失败
        let (base2, reqs2, srv2) = test_support::spawn_llm_stub(vec![
            (401, r#"{"error":{"message":"invalid_api_key"}}"#),
            (
                200,
                r#"{"choices":[{"message":{"role":"assistant","content":"{\"important\":false,\"score\":0.1,\"category\":\"闲聊\",\"summary\":\"寒暄\"}"}}]}"#,
            ),
        ])
        .await;
        let client2 =
            LlmClient::new(&base2, "sk-test", "m", Duration::from_secs(2)).expect("client2");
        let res2 = judge_with_retry_delays(
            &client2,
            &batch,
            &cats,
            480,
            Some(now_ms()),
            &[Duration::from_millis(10), Duration::from_millis(20)],
            Duration::from_secs(5),
        )
        .await;
        assert!(res2.is_err());
        assert_eq!(reqs2.lock().await.len(), 1, "永久错误不得重试");
        srv2.abort();
    }

    #[tokio::test]
    async fn onebot_ws_auth_big_lock_relay_ingested_and_status_instances() {
        let st = test_state(Some(COLLECTOR_TOKEN)).await;
        let api = build_api_router(st.clone());
        let (addr, srv) = spawn_ws_server(st.clone()).await;

        // 1. 非法实例 ID 返回 400
        let bad_id = ws_handshake(
            addr,
            "/onebot/bad$id",
            &[("x-collector-token", COLLECTOR_TOKEN)],
        )
        .await
        .unwrap_err();
        assert!(bad_id.starts_with("HTTP/1.1 400"), "实际：{bad_id}");

        // 2. 动态实例未带采集令牌返回 401
        let unauth = ws_handshake(addr, "/onebot/bot-main", &[])
            .await
            .unwrap_err();
        assert!(unauth.starts_with("HTTP/1.1 401"), "实际：{unauth}");

        // 3. 静态 big 账号即使带提权头也硬锁定 receive_only，且绝不触发机器人发送
        let mut big_ws = ws_handshake(
            addr,
            "/onebot/big",
            &[
                ("x-onebot-mode", "bidirectional"),
                ("x-onebot-push", "true"),
                ("x-onebot-bot", "true"),
            ],
        )
        .await
        .expect("big 应能连接");

        // 4. 动态实例 bot-main 携采集令牌连接（bidirectional + relay_ingested=1）
        let mut bot_ws = ws_handshake(
            addr,
            "/onebot/bot-main",
            &[
                ("x-collector-token", COLLECTOR_TOKEN),
                ("x-onebot-mode", "bidirectional"),
                ("x-onebot-push", "true"),
                ("x-onebot-bot", "true"),
                ("x-onebot-relay-ingested", "1"),
            ],
        )
        .await
        .expect("bot-main 应能连接");

        // 等待注册完成并上报 self_id
        ws_send_text(
            &mut bot_ws,
            r#"{"post_type":"meta_event","meta_event_type":"heartbeat","self_id":200000000}"#,
        )
        .await;
        tokio::time::sleep(Duration::from_millis(80)).await;

        let status_v = api_status(&api).await;
        assert_eq!(status_v["onebot"]["big"], "online");
        assert_eq!(status_v["onebot"]["small"], "offline");
        let instances = status_v["onebot"]["instances"].as_array().unwrap();
        assert_eq!(instances.len(), 2);

        let big_snap = instances.iter().find(|i| i["id"] == "big").unwrap();
        assert_eq!(big_snap["mode"], "receive_only");
        assert_eq!(big_snap["connected"], true);
        assert_eq!(big_snap["can_send"], false);
        assert_eq!(big_snap["use_for_push"], false);
        assert_eq!(big_snap["bot_enabled"], false);

        let bot_snap = instances.iter().find(|i| i["id"] == "bot-main").unwrap();
        assert_eq!(bot_snap["mode"], "bidirectional");
        assert_eq!(bot_snap["connected"], true);
        assert_eq!(bot_snap["self_id"], "200000000");
        assert_eq!(bot_snap["can_send"], true);
        assert_eq!(bot_snap["use_for_push"], true);
        assert_eq!(bot_snap["bot_enabled"], true);
        assert!(bot_snap["connected_at"].as_i64().unwrap() > 0);

        // big 上发送 /ping 绝不会收到任何回写
        ws_send_text(
            &mut big_ws,
            r#"{"post_type":"message","message_type":"private","self_id":300,"user_id":10001,"message_id":"b1","time":1700000001,"message":[{"type":"text","data":{"text":"/ping"}}]}"#,
        )
        .await;
        let big_reply =
            tokio::time::timeout(Duration::from_millis(120), ws_read_text(&mut big_ws)).await;
        assert!(big_reply.is_err(), "big 不应收到任何发送动作");

        // bot-main 开启了 relay_ingested=1，群消息不入库也不新建待确认来源
        ws_send_text(
            &mut bot_ws,
            r#"{"post_type":"message","message_type":"group","self_id":200000000,"user_id":99999,"group_id":777001,"message_id":"g1","time":1700000002,"message":[{"type":"text","data":{"text":"这是一条已由relay入库的群消息"}}]}"#,
        )
        .await;
        tokio::time::sleep(Duration::from_millis(80)).await;
        let msg_cnt: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM messages")
            .fetch_one(&st.pool)
            .await
            .unwrap();
        let src_cnt: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM sources")
            .fetch_one(&st.pool)
            .await
            .unwrap();
        assert_eq!(msg_cnt.0, 0);
        assert_eq!(src_cnt.0, 0);

        // bot-main 上主人发 /ping，应经同一个实例 WS 收到 send_private_msg
        ws_send_text(
            &mut bot_ws,
            r#"{"post_type":"message","message_type":"private","self_id":200000000,"user_id":10001,"message_id":"p1","time":1700000003,"message":[{"type":"text","data":{"text":"/ping"}}]}"#,
        )
        .await;
        let action_raw = tokio::time::timeout(Duration::from_secs(2), ws_read_text(&mut bot_ws))
            .await
            .expect("应收到 /ping 回复")
            .expect("帧应合法");
        let action_v: Value = serde_json::from_str(&action_raw).unwrap();
        assert_eq!(action_v["action"], "send_private_msg");
        assert_eq!(action_v["params"]["user_id"], "10001");
        let reply_text = action_v["params"]["message"].as_str().unwrap();
        assert_eq!(
            reply_text,
            format!(
                "pong · FlashHub v{}（实例 bot-main）",
                flash_hub_core::VERSION
            )
        );
        let echo = action_v["echo"].as_str().unwrap();
        ws_send_text(
            &mut bot_ws,
            &json!({"status":"ok","retcode":0,"data":{"message_id":888},"echo":echo}).to_string(),
        )
        .await;
        tokio::time::sleep(Duration::from_millis(80)).await;

        let outbound_rows = flash_hub_core::outbound::recent(&st.pool, 5).await.unwrap();
        assert_eq!(outbound_rows.len(), 1);
        assert_eq!(outbound_rows[0].status, "sent");
        assert_eq!(outbound_rows[0].msg_id, Some(888));

        // 断开 bot-main 与 big，/api/status 实时更新为 offline 且 instances 清空
        drop(bot_ws);
        drop(big_ws);
        tokio::time::sleep(Duration::from_millis(120)).await;
        let after_drop = api_status(&api).await;
        assert_eq!(after_drop["onebot"]["big"], "offline");
        assert!(
            after_drop["onebot"]["instances"]
                .as_array()
                .unwrap()
                .is_empty()
        );

        srv.abort();
    }

    /// 提前落批的批次必须走统一出口计数，不能被静默丢弃（OneBot WS 路径与 /api/ingest 共用）。
    #[tokio::test]
    async fn dispatch_batch_counts_batches_without_llm() {
        let st = test_state(None).await;
        let batch = flash_hub_core::aggregate::Batch {
            group_id: "g-ws".into(),
            group_name: None,
            platform: "qq".into(),
            messages: Vec::new(),
            started_at: 1,
            ended_at: 1,
        };
        dispatch_batch(st.clone(), batch).await;
        assert_eq!(st.stats.lock().await.batches, 1);
        assert_eq!(st.stats.lock().await.judged, 0);
    }

    #[tokio::test]
    async fn onebot_ws_accepts_panel_and_device_bearer_without_collector_token() {
        let st = test_state(None).await;
        let (addr, srv) = spawn_ws_server(st.clone()).await;

        // 1. collector_token = None 且无 Bearer 时，动态实例拒绝建连
        let unauth = ws_handshake(addr, "/onebot/bot-desktop", &[])
            .await
            .unwrap_err();
        assert!(unauth.starts_with("HTTP/1.1 401"), "实际：{unauth}");

        // 2. 无效或空 Bearer 拒绝
        for bad_hdr in ["Bearer invalid-token", "Bearer", "Bearer   "] {
            let bad_auth = ws_handshake(addr, "/onebot/bot-desktop", &[("Authorization", bad_hdr)])
                .await
                .unwrap_err();
            assert!(bad_auth.starts_with("HTTP/1.1 401"), "实际：{bad_auth}");
        }

        // 3. 面板主令牌 Bearer（含大小写不敏感 scheme）可直连动态实例（无需 collector_token）
        let master_ws = ws_handshake(
            addr,
            "/onebot/bot-desktop",
            &[
                ("Authorization", &format!("BEARER {MASTER_TOKEN}")),
                ("x-onebot-mode", "bidirectional"),
            ],
        )
        .await
        .expect("面板主令牌应能连入动态 OneBot WS");
        drop(master_ws);

        // 4. 配对签发的采集设备令牌（can_collect=true）Bearer 可连入动态实例与静态 small；
        //    普通面板设备令牌（can_collect=false）一律返回 403 COLLECTOR_FORBIDDEN（即使附带合法 X-Collector-Token）
        let pair_ro =
            flash_hub_core::devices::create_pair_code(&st.pool, Some("phone"), 300_000, false)
                .await
                .expect("pair code");
        let dev_ro = flash_hub_core::devices::claim_pair_code(&st.pool, &pair_ro.code, None)
            .await
            .expect("claim");
        for path in ["/onebot/bot-dev", "/onebot/small", "/onebot/big"] {
            let forbidden = ws_handshake(
                addr,
                path,
                &[("Authorization", &format!("Bearer {}", dev_ro.token))],
            )
            .await
            .unwrap_err();
            assert!(
                forbidden.starts_with("HTTP/1.1 403"),
                "path={path} 实际：{forbidden}"
            );
            assert!(
                forbidden.contains("COLLECTOR_FORBIDDEN"),
                "实际：{forbidden}"
            );
        }

        let pair =
            flash_hub_core::devices::create_pair_code(&st.pool, Some("desktop"), 300_000, true)
                .await
                .expect("pair code");
        let dev = flash_hub_core::devices::claim_pair_code(&st.pool, &pair.code, None)
            .await
            .expect("claim");

        let dev_ws = ws_handshake(
            addr,
            "/onebot/bot-dev",
            &[("Authorization", &format!("Bearer {}", dev.token))],
        )
        .await
        .expect("有效采集设备令牌应能连入动态 OneBot WS");
        drop(dev_ws);

        // 静态 small 配置了 access_token="small-tok"，同样放行面板/采集设备 Bearer，但不接受查询参数透传面板令牌
        let small_query_denied = ws_handshake(
            addr,
            &format!("/onebot/small?access_token={MASTER_TOKEN}"),
            &[],
        )
        .await
        .unwrap_err();
        assert!(
            small_query_denied.starts_with("HTTP/1.1 401"),
            "实际：{small_query_denied}"
        );

        let small_dev_ws = ws_handshake(
            addr,
            "/onebot/small",
            &[("Authorization", &format!("Bearer {}", dev.token))],
        )
        .await
        .expect("有效采集设备令牌应能连入静态 small OneBot WS");
        drop(small_dev_ws);

        assert!(
            flash_hub_core::devices::revoke_device(&st.pool, &dev.id)
                .await
                .expect("revoke")
        );
        let revoked_dyn = ws_handshake(
            addr,
            "/onebot/bot-dev",
            &[("Authorization", &format!("Bearer {}", dev.token))],
        )
        .await
        .unwrap_err();
        assert!(
            revoked_dyn.starts_with("HTTP/1.1 401"),
            "实际：{revoked_dyn}"
        );

        let revoked_small = ws_handshake(
            addr,
            "/onebot/small",
            &[("Authorization", &format!("Bearer {}", dev.token))],
        )
        .await
        .unwrap_err();
        assert!(
            revoked_small.starts_with("HTTP/1.1 401"),
            "实际：{revoked_small}"
        );

        srv.abort();

        // 5. 配置 collector_token 时，can_collect=false 设备即使同时携带合法 X-Collector-Token 仍被拒为 403
        let st_ct = test_state(Some(COLLECTOR_TOKEN)).await;
        let (addr_ct, srv_ct) = spawn_ws_server(st_ct.clone()).await;
        let pair_ct_ro =
            flash_hub_core::devices::create_pair_code(&st_ct.pool, Some("phone"), 300_000, false)
                .await
                .expect("pair code");
        let dev_ct_ro =
            flash_hub_core::devices::claim_pair_code(&st_ct.pool, &pair_ct_ro.code, None)
                .await
                .expect("claim");
        for path in ["/onebot/bot-dev", "/onebot/small"] {
            let forbidden = ws_handshake(
                addr_ct,
                path,
                &[
                    ("Authorization", &format!("Bearer {}", dev_ct_ro.token)),
                    ("x-collector-token", COLLECTOR_TOKEN),
                ],
            )
            .await
            .unwrap_err();
            assert!(
                forbidden.starts_with("HTTP/1.1 403"),
                "path={path} 实际：{forbidden}"
            );
            assert!(
                forbidden.contains("COLLECTOR_FORBIDDEN"),
                "实际：{forbidden}"
            );
        }
        srv_ct.abort();
    }
}

/// 用例共享的本地回环桩服务，避免测试依赖外部网络与真实上游。
#[cfg(test)]
pub(crate) mod test_support {
    use serde_json::Value;
    use std::collections::VecDeque;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::sync::Mutex;

    /// 桩服务收到的一次请求，供用例断言路径、鉴权头与请求体。
    #[derive(Debug, Clone)]
    pub(crate) struct StubRequest {
        pub path: String,
        pub authorization: Option<String>,
        pub body: Value,
    }

    /// 启动按队列顺序返回 `(状态码, 响应体)` 的 LLM 桩；队列空时兜底 200 `{}`。
    ///
    /// 返回 `(base_url, 请求记录, 任务句柄)`，调用方负责在结束时 `abort()`。
    pub(crate) async fn spawn_llm_stub(
        responses: Vec<(u16, &'static str)>,
    ) -> (
        String,
        Arc<Mutex<Vec<StubRequest>>>,
        tokio::task::JoinHandle<()>,
    ) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_bg = seen.clone();
        let queue = Arc::new(Mutex::new(VecDeque::from(responses)));
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                // 读完整个请求头与请求体，避免客户端写端被提前关闭打断。
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let header_end = loop {
                    match stream.read(&mut tmp).await {
                        Ok(0) | Err(_) => break 0,
                        Ok(n) => {
                            buf.extend_from_slice(&tmp[..n]);
                            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                break pos + 4;
                            }
                        }
                    }
                };
                if header_end == 0 {
                    continue;
                }
                let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
                let content_len = head
                    .lines()
                    .find_map(|line| {
                        let (k, v) = line.split_once(':')?;
                        k.trim()
                            .eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                while buf.len() < header_end + content_len {
                    match stream.read(&mut tmp).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => buf.extend_from_slice(&tmp[..n]),
                    }
                }

                let path = head
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or_default()
                    .to_string();
                let authorization = head.lines().find_map(|line| {
                    let (k, v) = line.split_once(':')?;
                    k.trim()
                        .eq_ignore_ascii_case("authorization")
                        .then(|| v.trim().to_string())
                });
                let body =
                    serde_json::from_slice::<Value>(&buf[header_end..]).unwrap_or(Value::Null);
                seen_bg.lock().await.push(StubRequest {
                    path,
                    authorization,
                    body,
                });

                let (code, body) = queue.lock().await.pop_front().unwrap_or((200, "{}"));
                let reason = if code == 200 { "OK" } else { "Bad Request" };
                let resp = format!(
                    "HTTP/1.1 {code} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });
        (format!("http://{addr}/v1"), seen, handle)
    }
}
