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
use axum::response::Response;
use axum::routing::{delete, get, patch, post, put};
use axum::{Json, Router};
use flash_hub_core::aggregate::Aggregator;
use flash_hub_core::filter::{Decision, evaluate};
use flash_hub_core::ingest::{Ingest, IngestOutcome};
use flash_hub_core::llm::client::LlmClient;
use flash_hub_core::onebot::api::OneBotHttp;
use flash_hub_core::onebot::event::Event;
use flash_hub_core::onebot::ws_sink::{ActionReq, Sender, WsSink};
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

    let _llm = match std::fs::read_to_string(&cfg.llm.api_key_file) {
        Ok(key) if !key.trim().is_empty() => {
            let client = LlmClient::new(
                &cfg.llm.base_url,
                key.trim(),
                &cfg.llm.text_model,
                Duration::from_millis(cfg.llm.timeout_ms),
            )?;
            tracing::info!(model = client.model(), "LLM 判定已启用");
            Some(Arc::new(client))
        }
        _ => {
            tracing::warn!("未读取到 LLM 密钥，判定功能关闭");
            None
        }
    };

    let overrides = flash_hub_core::runtime::load(&pool)
        .await
        .unwrap_or_default();
    let report = hotcfg::build(&cfg, &overrides);
    if let Some(err) = &report.error {
        tracing::warn!(%err, "运行时配置有问题");
    }
    let hot_cfg = report.cfg;

    let onebot_http = OneBotHttp::new(
        &cfg.onebot.small.http,
        cfg.onebot.small.access_token.clone(),
    )?;
    // 反向 WS 发送槽：small 账号的 socket 连上后挂载；配置 send = "http" 时退回 HTTP。
    let ws_small = WsSink::new();
    let sender = if cfg.onebot.small.send.as_deref() == Some("http") {
        Sender::Http(onebot_http.clone())
    } else {
        Sender::Ws(ws_small.clone())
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
        ws_small: ws_small.clone(),
        sender: sender.clone(),
        updater,
    };

    spawn_rule_refresh(state.clone());
    spawn_batch_flush(state.clone());
    spawn_push_loop(state.clone());
    update_api::spawn_update_loop(state.clone());

    let api_app = build_api_router(state.clone());

    let ws_app = Router::new()
        .route("/onebot/{account}", get(onebot_ws))
        .with_state(state);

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
        .route("/api/important/{id}", patch(api::patch_important))
        .route("/api/collectors", get(collector_api::get_collectors))
        .route("/api/pushes", get(api::list_pushes))
        .route("/api/outbound", get(api::list_outbound))
        .route("/api/push/test", post(api::push_test))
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
        .route("/api/devices/{id}", delete(device_api::revoke_device))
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
                state.stats.lock().await.batches += 1;
                let hot = state.snapshot().await;
                let Some(llm) = hot.llm.clone() else {
                    tracing::info!(
                        group = %batch.group_id,
                        count = batch.messages.len(),
                        preview = %batch.joined_text().chars().take(80).collect::<String>(),
                        "批次已聚合（LLM 未配置，跳过判定）"
                    );
                    continue;
                };
                let pool = state.pool.clone();
                let stats = state.stats.clone();
                let push_for_judge = state.push.clone();
                let threshold = hot.push.important_threshold;
                let categories = hot.categories.clone();
                tokio::spawn(async move {
                    match flash_hub_core::llm::judge_with_categories(&llm, &batch, &categories)
                        .await
                    {
                        Ok(j) => {
                            let mut s = stats.lock().await;
                            s.judged += 1;
                            drop(s);
                            tracing::info!(
                                group = %batch.group_id,
                                important = j.important,
                                score = j.score,
                                category = %j.category,
                                summary = %j.summary,
                                "判定完成"
                            );
                            if j.important && j.score >= threshold {
                                let mid = batch.messages.last().and_then(|m| m.db_id).unwrap_or(0);
                                if mid > 0 {
                                    let _ = sqlx::query(
                                        "INSERT INTO important (message_id, score, category, summary, action, deadline, notified, created_at)
                                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7)",
                                    )
                                    .bind(mid)
                                    .bind(j.score)
                                    .bind(&j.category)
                                    .bind(&j.summary)
                                    .bind(j.action.as_deref())
                                    .bind(j.deadline.as_deref())
                                    .bind(now_ms())
                                    .execute(&pool)
                                    .await;
                                    stats.lock().await.important += 1;
                                    let payload = PushPayload {
                                        group_id: batch.group_id.clone(),
                                        group_name: None,
                                        summary: j.summary.clone(),
                                        score: j.score,
                                        deadline: j.deadline.clone(),
                                    };
                                    let _ = push_for_judge.lock().await.enqueue(&payload).await;
                                }
                            }
                        }
                        Err(e) => {
                            stats.lock().await.judge_failed += 1;
                            tracing::warn!(error = %e, "LLM 判定失败");
                        }
                    }
                });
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
    Json(json!({
        "ok": true,
        "version": flash_hub_core::VERSION,
        "uptime_s": s.started_at.elapsed().as_secs(),
        "owner_configured": !s.snapshot().await.owner_qq.is_empty(),
        "llm_enabled": s.snapshot().await.llm.is_some(),
    }))
}

async fn status(State(s): State<AppState>) -> Json<Value> {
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

    Json(json!({
        "ok": true,
        "version": flash_hub_core::VERSION,
        "messages": counts.0,
        "important": counts.1,
        "pending_push": counts.2,
        "pending_sources": counts.3,
        "filter": { "passed": st.passed, "rejected": st.rejected },
        "aggregate": { "pending_windows": pending, "batches": st.batches },
        "llm": { "enabled": s.snapshot().await.llm.is_some(), "judged": st.judged, "important": st.important, "failed": st.judge_failed },
        "rules": rules,
        "onebot": {"small": "unknown", "big": "unknown"},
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

async fn onebot_ws(
    ws: WebSocketUpgrade,
    Path(account): Path<String>,
    State(st): State<AppState>,
) -> Response {
    ws.on_upgrade(move |socket| handle_socket(socket, account, st))
}

async fn handle_socket(mut socket: WebSocket, account: String, st: AppState) {
    let role = match account.as_str() {
        "small" => "interactive",
        "big" => "readonly",
        _ => {
            tracing::warn!(%account, "未知 OneBot 账号路径");
            let _ = socket.send(WsMessage::Close(None)).await;
            return;
        }
    };

    let ingest = Ingest::new(st.pool.clone(), st.snapshot().await.owner_qq.clone());
    tracing::info!(%account, %role, "OneBot 实例已连接");

    let (mut sink, mut stream) = socket.split();
    let (action_tx, mut action_rx) = tokio::sync::mpsc::channel::<ActionReq>(128);
    // 只有 small 账号会把反向 WS 当作发送通道挂上去。
    let conn_id = if account == "small" {
        Some(st.ws_small.attach(action_tx).await)
    } else {
        None
    };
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
            Some(req) = action_rx.recv() => {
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
                // 带 echo 的是 action 响应，先交给等待方，别当事件解析。
                if let Ok(v) = serde_json::from_str::<Value>(text)
                    && let Some(echo) = v.get("echo").and_then(Value::as_str)
                {
                    let echo = echo.to_string();
                    st.ws_small.resolve(&echo, v).await;
                    continue;
                }
                match serde_json::from_str::<Event>(text) {
                    Ok(ev) => {
                        if let Some(q) =
                            flash_hub_core::qa::pick(&ev, role, &st.snapshot().await.owner_qq)
                        {
                            let pool = st.pool.clone();
                            let llm = st.snapshot().await.llm.clone();
                            let onebot = st.sender.clone();
                            let qa_cfg = st.snapshot().await.qa.clone();
                            tokio::spawn(async move {
                                let Some(llm) = llm else {
                                    let _ = flash_hub_core::qa::send_text(
                                        &onebot,
                                        &q.target,
                                        "问答未启用：缺少 LLM 配置",
                                    )
                                    .await;
                                    return;
                                };
                                match flash_hub_core::qa::answer(&pool, &llm, &onebot, &qa_cfg, &q)
                                    .await
                                {
                                    Ok(o) => {
                                        tracing::info!(persona = %o.persona_id, chars = o.reply.chars().count(), "问答完成")
                                    }
                                    Err(e) => {
                                        tracing::warn!(error = %e, "问答失败");
                                        let _ = flash_hub_core::qa::send_text(
                                            &onebot,
                                            &q.target,
                                            "问答失败，稍后再试",
                                        )
                                        .await;
                                    }
                                }
                            });
                            continue;
                        }
                        match ingest.handle(role, ev, text).await {
                            Ok(IngestOutcome::Stored { id, message }) => {
                                let decision = {
                                    let rs = st.rules.read().await;
                                    evaluate(&message, &st.snapshot().await.filter, &rs)
                                };
                                match decision {
                                    Decision::Pass { reason } => {
                                        st.stats.lock().await.passed += 1;
                                        tracing::info!(id, %reason, "通过过滤");
                                        let flushed = {
                                            let mut agg = st.agg.lock().await;
                                            agg.push(message, now_ms())
                                        };
                                        if let Some(b) = flushed {
                                            tracing::info!(group = %b.group_id, count = b.messages.len(), "窗口超时提前落批");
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
                    Err(e) => tracing::debug!(error = %e, "事件解析失败"),
                }
            }
            WsMessage::Ping(_) | WsMessage::Pong(_) => {}
            WsMessage::Close(_) => break,
            WsMessage::Binary(_) => {}
        }
    }

    if let Some(id) = conn_id {
        st.ws_small.detach(id).await;
    }
    tracing::info!(%account, "OneBot 实例断开");
}
