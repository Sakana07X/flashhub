//! 推送队列：合并、频控、静默时段、失败重试。

use crate::config::PushConfig;
use crate::onebot::ws_sink::Sender;
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use std::collections::{HashMap, VecDeque};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PushPayload {
    pub group_id: String,
    #[serde(default)]
    pub group_name: Option<String>,
    pub summary: String,
    #[serde(default)]
    pub score: f32,
    #[serde(default)]
    pub deadline: Option<String>,
}

#[derive(Debug, Default, Clone)]
pub struct TickReport {
    pub sent: usize,
    pub merged_groups: usize,
    pub deferred_quiet: bool,
    pub rate_limited: bool,
    pub failed: usize,
}

pub struct PushService {
    pool: SqlitePool,
    cfg: PushConfig,
    owner_qq: String,
    sender: Sender,
    recent_sends: VecDeque<i64>,
}

impl PushService {
    pub fn new(pool: SqlitePool, cfg: PushConfig, owner_qq: String, sender: Sender) -> Self {
        Self {
            pool,
            cfg,
            owner_qq,
            sender,
            recent_sends: VecDeque::new(),
        }
    }

    /// 面板改了推送配置或管理员 QQ 后热替换，不必重启。
    pub fn set_runtime(&mut self, cfg: PushConfig, owner_qq: String) {
        self.cfg = cfg;
        self.owner_qq = owner_qq;
    }

    pub fn in_quiet_hours(&self, now_ms: i64) -> bool {
        is_quiet(&self.cfg.quiet_hours, self.cfg.tz_offset_minutes, now_ms)
    }

    pub async fn enqueue(&self, payload: &PushPayload) -> anyhow::Result<i64> {
        let body = serde_json::to_string(payload)?;
        let r = sqlx::query(
            "INSERT INTO pushes (kind, payload, status, retry, created_at)
             VALUES ('important', ?1, 'pending', 0, ?2)",
        )
        .bind(body)
        .bind(now_ms())
        .execute(&self.pool)
        .await?;
        Ok(r.last_insert_rowid())
    }

    pub async fn tick(&mut self) -> anyhow::Result<TickReport> {
        let mut report = TickReport::default();
        let now = now_ms();

        // 管理员 QQ 未配置时整轮跳过：不向空账号发信、不白耗 retry，也不留下失败出站记录。
        // 面板填入有效 QQ 后 `set_runtime` 会热更新，下一轮自然恢复消费。
        if self.owner_qq.trim().is_empty() {
            return Ok(report);
        }

        if self.in_quiet_hours(now) {
            report.deferred_quiet = true;
            return Ok(report);
        }

        let rows: Vec<(i64, String)> = sqlx::query_as(
            "SELECT id, payload FROM pushes
             WHERE status = 'pending' ORDER BY created_at ASC LIMIT 50",
        )
        .fetch_all(&self.pool)
        .await?;

        if rows.is_empty() {
            return Ok(report);
        }

        let mut groups: HashMap<String, Vec<(i64, PushPayload)>> = HashMap::new();
        for (id, body) in rows {
            if let Ok(p) = serde_json::from_str::<PushPayload>(&body) {
                groups.entry(p.group_id.clone()).or_default().push((id, p));
            }
        }
        report.merged_groups = groups.len();

        for (group_id, items) in groups {
            self.prune_window(now);
            if self.recent_sends.len() >= self.cfg.max_per_minute as usize {
                report.rate_limited = true;
                break;
            }

            let text = render(&group_id, &items);
            let ids: Vec<i64> = items.iter().map(|(id, _)| *id).collect();

            match self.sender.send_private_msg_id(&self.owner_qq, &text).await {
                Ok(mid) => {
                    self.recent_sends.push_back(now);
                    let _ = crate::outbound::record(
                        &self.pool,
                        "push",
                        &format!("private:{}", self.owner_qq),
                        &text,
                        Ok(mid),
                    )
                    .await;
                    report.sent += 1;
                    for id in ids {
                        let _ =
                            sqlx::query("UPDATE pushes SET status='sent', sent_at=?1 WHERE id=?2")
                                .bind(now)
                                .bind(id)
                                .execute(&self.pool)
                                .await;
                    }
                }
                Err(e) => {
                    report.failed += 1;
                    tracing::warn!(error = %e, group = %group_id, "推送失败");
                    let msg = e.to_string();
                    let _ = crate::outbound::record(
                        &self.pool,
                        "push",
                        &format!("private:{}", self.owner_qq),
                        &text,
                        Err(msg),
                    )
                    .await;
                    for id in ids {
                        let _ = sqlx::query(
                            "UPDATE pushes SET retry = retry + 1,
                                 status = CASE WHEN retry + 1 >= 3 THEN 'failed' ELSE 'pending' END
                             WHERE id = ?1",
                        )
                        .bind(id)
                        .execute(&self.pool)
                        .await;
                    }
                }
            }
        }

        Ok(report)
    }

    fn prune_window(&mut self, now: i64) {
        while let Some(&t) = self.recent_sends.front() {
            if now - t > 60_000 {
                self.recent_sends.pop_front();
            } else {
                break;
            }
        }
    }
}

fn render(group_id: &str, items: &[(i64, PushPayload)]) -> String {
    let name = items
        .iter()
        .find_map(|(_, p)| p.group_name.clone())
        .unwrap_or_else(|| group_id.to_string());

    let mut s = if items.len() == 1 {
        format!("🔴 重要 · {name}\n")
    } else {
        format!("🔴 重要 · {name}（{} 条）\n", items.len())
    };

    for (idx, (_, p)) in items.iter().enumerate() {
        if items.len() == 1 {
            s.push_str(&p.summary);
            if let Some(d) = &p.deadline {
                s.push_str(&format!("\n截止：{d}"));
            }
        } else {
            s.push_str(&format!("{}. {}", idx + 1, p.summary));
            if let Some(d) = &p.deadline {
                s.push_str(&format!("（截止 {d}）"));
            }
            s.push('\n');
        }
    }
    s.trim_end().to_string()
}

/// 纯函数：判断给定时刻是否落在静默区间（支持跨午夜）。
pub fn is_quiet(quiet_hours: &[String], tz_offset_minutes: i32, now_ms: i64) -> bool {
    if quiet_hours.len() < 2 || !quiet_hours.len().is_multiple_of(2) {
        return false;
    }
    let local = now_ms + (tz_offset_minutes as i64) * 60_000;
    let minute_of_day = (local / 60_000).rem_euclid(1440);
    // 支持多个区间：配置与面板都把一对起止时间视作一个区间。
    quiet_hours.as_chunks::<2>().0.iter().any(|w| {
        let (Some(start), Some(end)) = (parse_hhmm(&w[0]), parse_hhmm(&w[1])) else {
            return false;
        };
        if start <= end {
            minute_of_day >= start && minute_of_day < end
        } else {
            minute_of_day >= start || minute_of_day < end
        }
    })
}

fn parse_hhmm(s: &str) -> Option<i64> {
    let mut it = s.split(':');
    let h: i64 = it.next()?.trim().parse().ok()?;
    let m: i64 = it.next()?.trim().parse().ok()?;
    if !(0..24).contains(&h) || !(0..60).contains(&m) {
        return None;
    }
    Some(h * 60 + m)
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 建一个跑过迁移的独立库，用于验证 tick 的库内副作用。
    async fn fresh_pool() -> SqlitePool {
        let id = crate::devices::generate_device_id();
        let dir = std::env::temp_dir().join(format!("flashhub-push-{id}"));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let pool = crate::store::open(&dir.join("t.sqlite"))
            .await
            .expect("open");
        crate::store::migrate(&pool).await.expect("migrate");
        pool
    }

    /// 极简 OneBot HTTP 桩：`/send_private_msg` 读完请求体后一律回成功响应。
    async fn spawn_mock_onebot() -> (String, tokio::task::JoinHandle<()>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let header_end = loop {
                    let Ok(n) = stream.read(&mut tmp).await else {
                        break 0;
                    };
                    if n == 0 {
                        break 0;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos + 4;
                    }
                };
                // 读完请求体再回包，避免带着未读数据关闭连接触发 RST。
                let content_len = String::from_utf8_lossy(&buf[..header_end])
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
                    let Ok(n) = stream.read(&mut tmp).await else {
                        break;
                    };
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                let payload = r#"{"status":"ok","retcode":0,"data":{"message_id":42}}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    payload.len(),
                    payload
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });
        (format!("http://{addr}"), handle)
    }

    async fn push_row(pool: &SqlitePool, id: i64) -> (String, i64) {
        sqlx::query_as("SELECT status, retry FROM pushes WHERE id = ?1")
            .bind(id)
            .fetch_one(pool)
            .await
            .expect("row")
    }

    async fn outbound_count(pool: &SqlitePool) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM outbound")
            .fetch_one(pool)
            .await
            .expect("count")
    }

    /// 管理员 QQ 留空时 tick 必须整体跳过；补填后立即恢复消费既有 pending 推送。
    #[tokio::test]
    async fn tick_skips_when_owner_qq_is_empty() {
        let pool = fresh_pool().await;
        let (base, stub) = spawn_mock_onebot().await;
        // 发送通道本身可用（桩返回成功），因此「跳过」只可能来自 owner_qq 判定。
        let http = crate::onebot::api::OneBotHttp::new(&base, None).expect("onebot http");
        let mut svc = PushService::new(
            pool.clone(),
            PushConfig::default(),
            String::new(),
            Sender::Http(http),
        );
        let id = svc
            .enqueue(&PushPayload {
                group_id: "555".into(),
                group_name: Some("实验室群".into()),
                summary: "明天10点集合".into(),
                score: 0.9,
                deadline: None,
            })
            .await
            .expect("enqueue");

        // 阶段一：未配置管理员 QQ，整轮跳过且不改库
        let report = svc.tick().await.expect("tick");
        assert_eq!(report.sent, 0);
        assert_eq!(report.failed, 0);
        assert_eq!(report.merged_groups, 0);
        assert_eq!(push_row(&pool, id).await, ("pending".to_string(), 0));
        assert_eq!(outbound_count(&pool).await, 0, "不应留下出站记录");

        // 阶段二：面板填入管理员 QQ 后热更新，既有 pending 推送被正常消费
        svc.set_runtime(PushConfig::default(), "10001".to_string());
        let report = svc.tick().await.expect("tick");
        assert_eq!(report.sent, 1);
        assert_eq!(report.failed, 0);
        assert_eq!(push_row(&pool, id).await, ("sent".to_string(), 0));
        assert_eq!(outbound_count(&pool).await, 1);
        stub.abort();
    }

    #[test]
    fn quiet_hours_cross_midnight() {
        let q = vec!["23:00".to_string(), "07:00".to_string()];
        // 2026-12-04 00:30 +08
        let ts = 1764779400000i64;
        assert!(is_quiet(&q, 480, ts));
        assert!(!is_quiet(&q, 480, ts + 8 * 3600 * 1000));
    }

    #[test]
    fn quiet_hours_same_day() {
        let q = vec!["12:00".to_string(), "13:00".to_string()];
        let ts = 1764779400000i64; // 00:30
        assert!(!is_quiet(&q, 480, ts));
        assert!(is_quiet(&q, 480, ts + 12 * 3600 * 1000));
    }

    #[test]
    fn renders_single() {
        let single = render(
            "555",
            &[(
                1,
                PushPayload {
                    group_id: "555".into(),
                    group_name: Some("实验室群".into()),
                    summary: "明天10点集合".into(),
                    score: 0.9,
                    deadline: Some("2026-12-05T10:00".into()),
                },
            )],
        );
        assert!(single.contains("实验室群"));
        assert!(single.contains("截止：2026-12-05T10:00"));
    }

    #[test]
    fn renders_multi() {
        let multi = render(
            "555",
            &[
                (
                    1,
                    PushPayload {
                        group_id: "555".into(),
                        group_name: Some("三班群".into()),
                        summary: "交作业".into(),
                        score: 0.8,
                        deadline: None,
                    },
                ),
                (
                    2,
                    PushPayload {
                        group_id: "555".into(),
                        group_name: Some("三班群".into()),
                        summary: "停课".into(),
                        score: 0.7,
                        deadline: None,
                    },
                ),
            ],
        );
        assert!(multi.contains("（2 条）"));
        assert!(multi.contains("1. 交作业"));
    }
}
