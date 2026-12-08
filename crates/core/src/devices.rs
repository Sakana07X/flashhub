//! 配对码与设备令牌管理：生成、哈希存储、一次性认领、鉴权与吊销。

use rand::Rng;
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use std::time::{SystemTime, UNIX_EPOCH};

/// 默认配对码有效期（5 分钟）。
pub const DEFAULT_PAIR_TTL_MS: i64 = 300_000;

/// 设备名最大字符数。
const MAX_NAME_CHARS: usize = 64;

/// 设备名为空（或清洗后为空）时使用的回退名。
pub const DEFAULT_DEVICE_NAME: &str = "未命名设备";

/// 设备令牌前缀。
const DEVICE_TOKEN_PREFIX: &str = "fh_dev_";

/// 设备令牌前缀后十六进制段长度（32 字节 → 64 字符）。
const DEVICE_TOKEN_HEX_LEN: usize = 64;

/// `last_seen_at` 的最小刷新间隔（60 秒）：高频轮询不再每次写库，降低 SQLite 写锁竞争。
const LAST_SEEN_REFRESH_MS: i64 = 60_000;

/// 唯一约束冲突时的最大重试次数（6 位配对码碰撞概率极低）。
const MAX_CODE_GEN_ATTEMPTS: usize = 8;

#[derive(Debug, thiserror::Error)]
pub enum DeviceError {
    #[error("配对码无效或已过期")]
    InvalidOrExpiredCode,
    #[error("设备不存在")]
    NotFound,
    #[error("数据库错误: {0}")]
    Db(#[from] sqlx::Error),
}

#[derive(Debug, Clone, Serialize)]
pub struct CreatedPairCode {
    pub code: String,
    pub expires_at: i64,
    pub ttl_sec: i64,
    pub can_collect: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ClaimedDevice {
    pub id: String,
    pub name: String,
    pub token: String,
    pub created_at: i64,
    pub can_collect: bool,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct DeviceRow {
    pub id: String,
    pub name: String,
    pub created_at: i64,
    pub last_seen_at: Option<i64>,
    pub revoked_at: Option<i64>,
    pub active: bool,
    pub can_collect: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthenticatedDevice {
    pub id: String,
    pub can_collect: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetDeviceScopeOutcome {
    Updated,
    NotFound,
    Revoked,
}

/// 计算原始密钥/配对码的 SHA-256 小写十六进制摘要。
pub fn hash_secret(raw: &str) -> String {
    let digest = Sha256::digest(raw.as_bytes());
    hex::encode(digest)
}

/// 使用 CSPRNG 生成 6 位十进制配对码（000000-999999）。
pub fn generate_code() -> String {
    let n: u32 = rand::rng().random_range(0..1_000_000);
    format!("{n:06}")
}

/// 使用 CSPRNG 生成 32 字节设备令牌，编码为 `fh_dev_` + 64 位小写 hex。
pub fn generate_token() -> String {
    let mut bytes = [0u8; 32];
    rand::rng().fill(&mut bytes);
    format!("{DEVICE_TOKEN_PREFIX}{}", hex::encode(bytes))
}

/// 设备令牌格式预筛：必须是 `fh_dev_` + 恰好 64 个 ASCII 十六进制字符（总长 71）。
///
/// 用于在触库前挡掉垃圾 Bearer 令牌，避免无效请求引发 SQLite 写尝试。
pub fn is_device_token_format(token: &str) -> bool {
    token.strip_prefix(DEVICE_TOKEN_PREFIX).is_some_and(|hex| {
        hex.len() == DEVICE_TOKEN_HEX_LEN && hex.bytes().all(|b| b.is_ascii_hexdigit())
    })
}

/// 使用 CSPRNG 生成唯一设备短 ID（`dev_` + 16 位小写 hex）。
pub fn generate_device_id() -> String {
    let mut bytes = [0u8; 8];
    rand::rng().fill(&mut bytes);
    format!("dev_{}", hex::encode(bytes))
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 清洗设备名：控制字符与多余空白折叠为单个空格，去掉首尾空白后截断至 `MAX_NAME_CHARS` 字符。
fn clean_device_name(raw: &str) -> String {
    let flattened: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let mut collapsed = String::with_capacity(flattened.len());
    for word in flattened.split_whitespace() {
        if !collapsed.is_empty() {
            collapsed.push(' ');
        }
        collapsed.push_str(word);
    }
    let truncated: String = collapsed.chars().take(MAX_NAME_CHARS).collect();
    truncated.trim_end().to_string()
}

/// 规范化设备名：清洗控制字符与多余空白后截断，清洗后为空时回退为默认设备名。
pub fn normalize_device_name(raw: &str) -> String {
    let cleaned = clean_device_name(raw);
    if cleaned.is_empty() {
        DEFAULT_DEVICE_NAME.to_string()
    } else {
        cleaned
    }
}

fn is_unique_violation(err: &sqlx::Error) -> bool {
    matches!(err, sqlx::Error::Database(db) if db.is_unique_violation())
}

/// 创建一次性配对码（明文仅此次返回，库内只存 SHA-256 哈希）。
pub async fn create_pair_code(
    pool: &SqlitePool,
    default_name: Option<&str>,
    ttl_ms: i64,
    can_collect: bool,
) -> Result<CreatedPairCode, DeviceError> {
    let now = now_ms();
    let expires_at = now.saturating_add(ttl_ms);
    let ttl_sec = ttl_ms.max(0) / 1000;
    let name = default_name.map(clean_device_name).unwrap_or_default();
    let can_collect_flag: i64 = i64::from(can_collect);

    sqlx::query("DELETE FROM pair_codes WHERE used_at IS NULL AND expires_at <= ?1")
        .bind(now)
        .execute(pool)
        .await?;

    for attempt in 0..MAX_CODE_GEN_ATTEMPTS {
        let code = generate_code();
        let code_hash = hash_secret(&code);
        let res = sqlx::query(
            "INSERT INTO pair_codes (code_hash, name, created_at, expires_at, can_collect)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )
        .bind(&code_hash)
        .bind(&name)
        .bind(now)
        .bind(expires_at)
        .bind(can_collect_flag)
        .execute(pool)
        .await;

        match res {
            Ok(_) => {
                return Ok(CreatedPairCode {
                    code,
                    expires_at,
                    ttl_sec,
                    can_collect,
                });
            }
            Err(e) if is_unique_violation(&e) && attempt + 1 < MAX_CODE_GEN_ATTEMPTS => continue,
            Err(e) => return Err(DeviceError::Db(e)),
        }
    }

    Err(DeviceError::Db(sqlx::Error::Protocol(
        "pair code generation attempts exhausted".to_string(),
    )))
}

/// 原子消费配对码并签发新设备令牌（明文令牌仅此次返回）。
pub async fn claim_pair_code(
    pool: &SqlitePool,
    code: &str,
    device_name: Option<&str>,
) -> Result<ClaimedDevice, DeviceError> {
    let trimmed = code.trim();
    if trimmed.len() != 6 || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return Err(DeviceError::InvalidOrExpiredCode);
    }

    let now = now_ms();
    let code_hash = hash_secret(trimmed);
    let mut tx = pool.begin().await?;

    let upd = sqlx::query(
        "UPDATE pair_codes
         SET used_at = ?1
         WHERE code_hash = ?2 AND used_at IS NULL AND expires_at > ?1",
    )
    .bind(now)
    .bind(&code_hash)
    .execute(&mut *tx)
    .await?;

    if upd.rows_affected() != 1 {
        tx.rollback().await?;
        return Err(DeviceError::InvalidOrExpiredCode);
    }

    let (preset_name, can_collect_flag): (String, i64) =
        sqlx::query_as("SELECT name, can_collect FROM pair_codes WHERE code_hash = ?1")
            .bind(&code_hash)
            .fetch_one(&mut *tx)
            .await?;
    let can_collect = can_collect_flag != 0;

    let req_name = device_name.map(clean_device_name).unwrap_or_default();
    let fallback_name = clean_device_name(&preset_name);
    let final_name = if !req_name.is_empty() {
        req_name
    } else if !fallback_name.is_empty() {
        fallback_name
    } else {
        DEFAULT_DEVICE_NAME.to_string()
    };

    let id = generate_device_id();
    let token = generate_token();
    let token_hash = hash_secret(&token);

    sqlx::query(
        "INSERT INTO devices (id, name, token_hash, created_at, last_seen_at, can_collect)
         VALUES (?1, ?2, ?3, ?4, ?4, ?5)",
    )
    .bind(&id)
    .bind(&final_name)
    .bind(&token_hash)
    .bind(now)
    .bind(can_collect_flag)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;

    Ok(ClaimedDevice {
        id,
        name: final_name,
        token,
        created_at: now,
        can_collect,
    })
}

/// 校验设备令牌；有效则按 60 秒节流刷新 `last_seen_at` 并返回设备信息（含 `can_collect` 权限）。
///
/// 格式不符的令牌直接返回 `Ok(None)`，不触库；已吊销设备同样视为无效。
pub async fn authenticate_device_info(
    pool: &SqlitePool,
    token: &str,
) -> Result<Option<AuthenticatedDevice>, DeviceError> {
    if !is_device_token_format(token) {
        return Ok(None);
    }
    let token_hash = hash_secret(token);
    let now = now_ms();

    let found: Option<(String, Option<i64>, i64)> = sqlx::query_as(
        "SELECT id, last_seen_at, can_collect FROM devices
         WHERE token_hash = ?1 AND revoked_at IS NULL",
    )
    .bind(&token_hash)
    .fetch_optional(pool)
    .await?;

    let Some((id, last_seen_at, can_collect_flag)) = found else {
        return Ok(None);
    };

    if last_seen_at.is_none_or(|ts| now.saturating_sub(ts) >= LAST_SEEN_REFRESH_MS) {
        sqlx::query("UPDATE devices SET last_seen_at = ?1 WHERE id = ?2")
            .bind(now)
            .bind(&id)
            .execute(pool)
            .await?;
    }

    Ok(Some(AuthenticatedDevice {
        id,
        can_collect: can_collect_flag != 0,
    }))
}

/// 校验设备令牌；有效则返回设备 ID（兼容仅需识别身份的调用方）。
pub async fn authenticate_device(
    pool: &SqlitePool,
    token: &str,
) -> Result<Option<String>, DeviceError> {
    Ok(authenticate_device_info(pool, token).await?.map(|d| d.id))
}

/// 修改未吊销设备的采集权限；区分不存在与已吊销状态。
pub async fn set_device_can_collect(
    pool: &SqlitePool,
    id: &str,
    can_collect: bool,
) -> Result<SetDeviceScopeOutcome, DeviceError> {
    let flag: i64 = i64::from(can_collect);
    let res = sqlx::query(
        "UPDATE devices
         SET can_collect = ?1
         WHERE id = ?2 AND revoked_at IS NULL",
    )
    .bind(flag)
    .bind(id)
    .execute(pool)
    .await?;

    if res.rows_affected() > 0 {
        return Ok(SetDeviceScopeOutcome::Updated);
    }

    let exists: Option<(Option<i64>,)> =
        sqlx::query_as("SELECT revoked_at FROM devices WHERE id = ?1")
            .bind(id)
            .fetch_optional(pool)
            .await?;
    match exists {
        None => Ok(SetDeviceScopeOutcome::NotFound),
        Some(_) => Ok(SetDeviceScopeOutcome::Revoked),
    }
}

/// 按创建时间倒序返回设备列表（不含 `token_hash`）。
pub async fn list_devices(pool: &SqlitePool) -> Result<Vec<DeviceRow>, DeviceError> {
    let rows = sqlx::query_as::<_, DeviceRow>(
        "SELECT id, name, created_at, last_seen_at, revoked_at,
                (revoked_at IS NULL) AS active,
                (can_collect != 0) AS can_collect
         FROM devices
         ORDER BY created_at DESC",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// 吊销指定设备；设备不存在返回 `false`。
pub async fn revoke_device(pool: &SqlitePool, id: &str) -> Result<bool, DeviceError> {
    let now = now_ms();
    let res = sqlx::query(
        "UPDATE devices
         SET revoked_at = COALESCE(revoked_at, ?1)
         WHERE id = ?2",
    )
    .bind(now)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(res.rows_affected() > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store as db;

    async fn fresh_pool() -> SqlitePool {
        let dir = std::env::temp_dir().join(format!("flashhub-dev-{}", generate_device_id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let pool = db::open(&dir.join("t.sqlite")).await.expect("open");
        db::migrate(&pool).await.expect("migrate");
        pool
    }

    #[test]
    fn generators_and_hash_format() {
        let code = generate_code();
        assert_eq!(code.len(), 6);
        assert!(code.bytes().all(|b| b.is_ascii_digit()));

        let token = generate_token();
        assert!(token.starts_with("fh_dev_"));
        let hex_part = token.strip_prefix("fh_dev_").expect("prefix");
        assert_eq!(hex_part.len(), 64);
        assert!(hex_part.bytes().all(|b| b.is_ascii_hexdigit()));

        let id = generate_device_id();
        assert!(id.starts_with("dev_"));
        assert_eq!(id.len(), 20);

        let h1 = hash_secret(&token);
        let h2 = hash_secret(&token);
        assert_eq!(h1, h2);
        assert_eq!(h1.len(), 64);
        assert!(h1.chars().all(|c| !c.is_ascii_uppercase()));
    }

    #[tokio::test]
    async fn pair_claim_auth_revoke_lifecycle() {
        let pool = fresh_pool().await;
        let created = create_pair_code(&pool, Some("实验室 iPad"), DEFAULT_PAIR_TTL_MS, false)
            .await
            .expect("create code");
        assert_eq!(created.code.len(), 6);
        assert_eq!(created.ttl_sec, 300);
        assert!(!created.can_collect);

        // 库内仅存哈希，不存明文配对码
        let raw_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM pair_codes WHERE code_hash = ?1")
                .bind(&created.code)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(raw_count, 0);

        // 认领时未传设备名，应回退到配对码默认名
        let claimed = claim_pair_code(&pool, &created.code, None)
            .await
            .expect("claim");
        assert_eq!(claimed.name, "实验室 iPad");
        assert!(claimed.token.starts_with("fh_dev_"));

        // 库内仅存 token_hash，不存明文 token
        let token_plain_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM devices WHERE token_hash = ?1")
                .bind(&claimed.token)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(token_plain_count, 0);

        // 重复认领同一个配对码必须失败
        let err = claim_pair_code(&pool, &created.code, Some("Replay"))
            .await
            .expect_err("replay must fail");
        assert!(matches!(err, DeviceError::InvalidOrExpiredCode));

        // 鉴权成功
        let auth_id = authenticate_device(&pool, &claimed.token)
            .await
            .expect("auth")
            .expect("device id");
        assert_eq!(auth_id, claimed.id);

        // 列表查询
        let list = list_devices(&pool).await.expect("list");
        assert_eq!(list.len(), 1);
        assert!(list[0].active);
        assert!(list[0].revoked_at.is_none());

        // 吊销后再鉴权应返回 None
        assert!(revoke_device(&pool, &claimed.id).await.expect("revoke"));
        assert!(
            authenticate_device(&pool, &claimed.token)
                .await
                .expect("auth after revoke")
                .is_none()
        );
        // 幂等吊销仍返回 true，不存在返回 false
        assert!(revoke_device(&pool, &claimed.id).await.expect("re-revoke"));
        assert!(
            !revoke_device(&pool, "dev_nonexistent")
                .await
                .expect("missing")
        );

        let list2 = list_devices(&pool).await.expect("list2");
        assert!(!list2[0].active);
        assert!(list2[0].revoked_at.is_some());
    }

    #[tokio::test]
    async fn expired_and_invalid_codes_are_rejected() {
        let pool = fresh_pool().await;
        // 过期配对码
        let expired = create_pair_code(&pool, None, -1000, false)
            .await
            .expect("create expired");
        let err = claim_pair_code(&pool, &expired.code, Some("Phone"))
            .await
            .expect_err("expired must fail");
        assert!(matches!(err, DeviceError::InvalidOrExpiredCode));

        // 再次创建配对码时应自动清理过期未使用的旧配对码
        let _fresh = create_pair_code(&pool, None, DEFAULT_PAIR_TTL_MS, false)
            .await
            .expect("create fresh");
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM pair_codes")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 1);

        // 格式非法配对码
        for bad in ["", "12345", "1234567", "abcdef"] {
            let e = claim_pair_code(&pool, bad, None)
                .await
                .expect_err("bad format");
            assert!(matches!(e, DeviceError::InvalidOrExpiredCode));
        }
    }

    #[tokio::test]
    async fn name_fallback_and_truncation() {
        let pool = fresh_pool().await;
        let c1 = create_pair_code(&pool, None, DEFAULT_PAIR_TTL_MS, false)
            .await
            .unwrap();
        let d1 = claim_pair_code(&pool, &c1.code, None).await.unwrap();
        assert_eq!(d1.name, "未命名设备");

        let long = "x".repeat(100);
        let c2 = create_pair_code(&pool, Some("preset"), DEFAULT_PAIR_TTL_MS, false)
            .await
            .unwrap();
        let d2 = claim_pair_code(&pool, &c2.code, Some(&long)).await.unwrap();
        assert_eq!(d2.name.chars().count(), 64);

        // 控制字符在落库前被折叠为单个空格
        let c3 = create_pair_code(&pool, Some("会议室\r\n\t投影"), DEFAULT_PAIR_TTL_MS, false)
            .await
            .unwrap();
        let d3 = claim_pair_code(&pool, &c3.code, Some("前台\r\n\r\n平板"))
            .await
            .unwrap();
        assert_eq!(d3.name, "前台 平板");
        assert!(d3.name.chars().all(|c| !c.is_control()));
    }

    #[test]
    fn device_token_format_prefilter() {
        let token = generate_token();
        assert_eq!(token.len(), 71);
        assert!(is_device_token_format(&token));

        let hex64 = "a".repeat(64);
        assert!(is_device_token_format(&format!("fh_dev_{hex64}")));

        let mut bad_cases = vec![
            String::new(),
            "junk".to_string(),
            "fh_dev_".to_string(),
            format!("fh_dev_{}", "a".repeat(63)),
            format!("fh_dev_{}", "a".repeat(65)),
            format!("fh_dev_{}", "z".repeat(64)),
            format!("fh_dev_{}", format!("{} ", "a".repeat(63))),
            format!("fh_dev{}", "a".repeat(64)),
            format!("FH_DEV_{hex64}"),
            format!(" fh_dev_{hex64}"),
            format!("fh_dev_{hex64} "),
        ];
        bad_cases.push("fh_dev_".to_string() + &"a".repeat(64) + "\n");
        for bad in bad_cases {
            assert!(!is_device_token_format(&bad), "不应通过格式预筛: {bad:?}");
        }
    }

    #[test]
    fn normalize_name_strips_control_chars_and_collapses_spaces() {
        assert_eq!(normalize_device_name("办公室\r\n\tiPad"), "办公室 iPad");
        assert_eq!(normalize_device_name("  a \t\r\n b  "), "a b");
        assert_eq!(normalize_device_name("平板\u{0}电脑"), "平板 电脑");
        assert_eq!(normalize_device_name(""), DEFAULT_DEVICE_NAME);
        assert_eq!(normalize_device_name(" \r\n\t "), DEFAULT_DEVICE_NAME);

        let long = format!("{}\r\n{}", "x".repeat(50), "y".repeat(50));
        let normalized = normalize_device_name(&long);
        assert_eq!(normalized.chars().count(), 64);
        assert!(normalized.chars().all(|c| !c.is_control()));
        assert_eq!(normalized, format!("{} {}", "x".repeat(50), "y".repeat(13)));
    }

    async fn read_last_seen(pool: &SqlitePool, id: &str) -> Option<i64> {
        sqlx::query_scalar("SELECT last_seen_at FROM devices WHERE id = ?1")
            .bind(id)
            .fetch_one(pool)
            .await
            .expect("读取 last_seen_at")
    }

    #[tokio::test]
    async fn authenticate_device_rejects_garbage_tokens_without_db_write() {
        let pool = fresh_pool().await;
        let created = create_pair_code(&pool, None, DEFAULT_PAIR_TTL_MS, false)
            .await
            .unwrap();
        let claimed = claim_pair_code(&pool, &created.code, Some("垃圾令牌"))
            .await
            .unwrap();
        let before = read_last_seen(&pool, &claimed.id).await;

        // 非 fh_dev_ 格式直接返回 Ok(None)，不触库
        for garbage in [
            String::new(),
            "junk".to_string(),
            "Bearer junk".to_string(),
            "fh_dev_short".to_string(),
            "a".repeat(71),
        ] {
            let r = authenticate_device(&pool, &garbage)
                .await
                .expect("不应报错");
            assert!(r.is_none(), "垃圾令牌不应通过: {garbage:?}");
        }

        // 格式合法但库中不存在同样 Ok(None)
        let unknown = format!("fh_dev_{}", "b".repeat(64));
        assert!(
            authenticate_device(&pool, &unknown)
                .await
                .expect("不应报错")
                .is_none()
        );

        assert_eq!(
            read_last_seen(&pool, &claimed.id).await,
            before,
            "垃圾令牌不应刷新 last_seen_at"
        );

        // 连接池关闭后垃圾令牌仍返回 Ok(None)，而合法格式令牌报错：
        // 证明格式预筛确实发生在触库之前。
        pool.close().await;
        assert!(
            authenticate_device(&pool, "junk")
                .await
                .expect("格式非法不应触库")
                .is_none()
        );
        assert!(
            authenticate_device(&pool, &claimed.token).await.is_err(),
            "合法格式令牌应触发数据库访问并因连接池关闭而报错"
        );
    }

    #[tokio::test]
    async fn authenticate_device_throttles_last_seen_writes() {
        let pool = fresh_pool().await;
        let created = create_pair_code(&pool, None, DEFAULT_PAIR_TTL_MS, false)
            .await
            .unwrap();
        let claimed = claim_pair_code(&pool, &created.code, Some("节流设备"))
            .await
            .unwrap();

        // 60 秒内重复鉴权不重复写库
        let recent = now_ms();
        sqlx::query("UPDATE devices SET last_seen_at = ?1 WHERE id = ?2")
            .bind(recent)
            .bind(&claimed.id)
            .execute(&pool)
            .await
            .unwrap();
        for _ in 0..3 {
            let id = authenticate_device(&pool, &claimed.token)
                .await
                .expect("鉴权应成功")
                .expect("设备应存在");
            assert_eq!(id, claimed.id);
        }
        assert_eq!(read_last_seen(&pool, &claimed.id).await, Some(recent));

        // last_seen_at 为空时必须刷新
        sqlx::query("UPDATE devices SET last_seen_at = NULL WHERE id = ?1")
            .bind(&claimed.id)
            .execute(&pool)
            .await
            .unwrap();
        assert!(
            authenticate_device(&pool, &claimed.token)
                .await
                .expect("鉴权应成功")
                .is_some()
        );
        let after_null = read_last_seen(&pool, &claimed.id).await.expect("应写入");
        assert!(after_null >= recent);

        // 超过 60 秒后必须刷新
        let stale = now_ms() - 61_000;
        sqlx::query("UPDATE devices SET last_seen_at = ?1 WHERE id = ?2")
            .bind(stale)
            .bind(&claimed.id)
            .execute(&pool)
            .await
            .unwrap();
        let refreshed_at = now_ms();
        assert!(
            authenticate_device(&pool, &claimed.token)
                .await
                .expect("鉴权应成功")
                .is_some()
        );
        let after_stale = read_last_seen(&pool, &claimed.id).await.expect("应刷新");
        assert!(
            after_stale > stale,
            "超过 60 秒应刷新: {after_stale} vs {stale}"
        );
        assert!(
            after_stale >= refreshed_at.saturating_sub(1_000),
            "刷新后的时间应接近当前时刻: {after_stale} vs {refreshed_at}"
        );
    }

    #[tokio::test]
    async fn concurrent_claim_only_succeeds_once() {
        let pool = fresh_pool().await;
        let created = create_pair_code(&pool, Some("并发测试"), DEFAULT_PAIR_TTL_MS, false)
            .await
            .unwrap();

        let mut handles = Vec::new();
        for i in 0..8 {
            let p = pool.clone();
            let c = created.code.clone();
            handles.push(tokio::spawn(async move {
                claim_pair_code(&p, &c, Some(&format!("dev-{i}"))).await
            }));
        }

        let mut ok_count = 0usize;
        let mut invalid_count = 0usize;
        for h in handles {
            match h.await.unwrap() {
                Ok(_) => ok_count += 1,
                Err(DeviceError::InvalidOrExpiredCode) => invalid_count += 1,
                Err(e) => panic!("unexpected error: {e}"),
            }
        }

        assert_eq!(ok_count, 1);
        assert_eq!(invalid_count, 7);
    }

    #[tokio::test]
    async fn device_collector_scope_lifecycle_and_revoked_guard() {
        let pool = fresh_pool().await;

        // 1. 默认配对码 can_collect = false
        let c_panel = create_pair_code(&pool, Some("手机 PWA"), DEFAULT_PAIR_TTL_MS, false)
            .await
            .unwrap();
        assert!(!c_panel.can_collect);
        let d_panel = claim_pair_code(&pool, &c_panel.code, None).await.unwrap();
        assert!(!d_panel.can_collect);
        let info_panel = authenticate_device_info(&pool, &d_panel.token)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            info_panel,
            AuthenticatedDevice {
                id: d_panel.id.clone(),
                can_collect: false,
            }
        );

        // 2. 显式授权桌面采集配对码 can_collect = true
        let c_desk = create_pair_code(&pool, Some("桌面采集"), DEFAULT_PAIR_TTL_MS, true)
            .await
            .unwrap();
        assert!(c_desk.can_collect);
        let d_desk = claim_pair_code(&pool, &c_desk.code, None).await.unwrap();
        assert!(d_desk.can_collect);
        let info_desk = authenticate_device_info(&pool, &d_desk.token)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            info_desk,
            AuthenticatedDevice {
                id: d_desk.id.clone(),
                can_collect: true,
            }
        );

        // 3. list_devices 正确返回 can_collect
        let list = list_devices(&pool).await.unwrap();
        assert_eq!(list.len(), 2);
        let row_panel = list.iter().find(|r| r.id == d_panel.id).unwrap();
        let row_desk = list.iter().find(|r| r.id == d_desk.id).unwrap();
        assert!(!row_panel.can_collect);
        assert!(row_desk.can_collect);

        // 4. 动态升级/降级与不存在/已吊销设备边界
        assert_eq!(
            set_device_can_collect(&pool, &d_panel.id, true)
                .await
                .unwrap(),
            SetDeviceScopeOutcome::Updated
        );
        assert!(
            authenticate_device_info(&pool, &d_panel.token)
                .await
                .unwrap()
                .unwrap()
                .can_collect
        );

        assert_eq!(
            set_device_can_collect(&pool, &d_panel.id, false)
                .await
                .unwrap(),
            SetDeviceScopeOutcome::Updated
        );
        assert!(
            !authenticate_device_info(&pool, &d_panel.token)
                .await
                .unwrap()
                .unwrap()
                .can_collect
        );

        assert_eq!(
            set_device_can_collect(&pool, "dev_missing", true)
                .await
                .unwrap(),
            SetDeviceScopeOutcome::NotFound
        );

        assert!(revoke_device(&pool, &d_panel.id).await.unwrap());
        assert_eq!(
            set_device_can_collect(&pool, &d_panel.id, true)
                .await
                .unwrap(),
            SetDeviceScopeOutcome::Revoked
        );
    }
}
