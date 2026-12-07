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
}

#[derive(Debug, Clone, Serialize)]
pub struct ClaimedDevice {
    pub id: String,
    pub name: String,
    pub token: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct DeviceRow {
    pub id: String,
    pub name: String,
    pub created_at: i64,
    pub last_seen_at: Option<i64>,
    pub revoked_at: Option<i64>,
    pub active: bool,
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
    format!("fh_dev_{}", hex::encode(bytes))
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

fn truncate_name(raw: &str) -> String {
    raw.trim().chars().take(MAX_NAME_CHARS).collect()
}

fn is_unique_violation(err: &sqlx::Error) -> bool {
    matches!(err, sqlx::Error::Database(db) if db.is_unique_violation())
}

/// 创建一次性配对码（明文仅此次返回，库内只存 SHA-256 哈希）。
pub async fn create_pair_code(
    pool: &SqlitePool,
    default_name: Option<&str>,
    ttl_ms: i64,
) -> Result<CreatedPairCode, DeviceError> {
    let now = now_ms();
    let expires_at = now.saturating_add(ttl_ms);
    let ttl_sec = ttl_ms.max(0) / 1000;
    let name = default_name.map(truncate_name).unwrap_or_default();

    sqlx::query("DELETE FROM pair_codes WHERE used_at IS NULL AND expires_at <= ?1")
        .bind(now)
        .execute(pool)
        .await?;

    for attempt in 0..MAX_CODE_GEN_ATTEMPTS {
        let code = generate_code();
        let code_hash = hash_secret(&code);
        let res = sqlx::query(
            "INSERT INTO pair_codes (code_hash, name, created_at, expires_at)
             VALUES (?1, ?2, ?3, ?4)",
        )
        .bind(&code_hash)
        .bind(&name)
        .bind(now)
        .bind(expires_at)
        .execute(pool)
        .await;

        match res {
            Ok(_) => {
                return Ok(CreatedPairCode {
                    code,
                    expires_at,
                    ttl_sec,
                });
            }
            Err(e) if is_unique_violation(&e) && attempt + 1 < MAX_CODE_GEN_ATTEMPTS => continue,
            Err(e) => return Err(DeviceError::Db(e)),
        }
    }

    unreachable!("循环内最终分支会直接返回错误或成功")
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

    let preset_name: String =
        sqlx::query_scalar("SELECT name FROM pair_codes WHERE code_hash = ?1")
            .bind(&code_hash)
            .fetch_one(&mut *tx)
            .await?;

    let req_name = device_name.map(truncate_name).unwrap_or_default();
    let fallback_name = truncate_name(&preset_name);
    let final_name = if !req_name.is_empty() {
        req_name
    } else if !fallback_name.is_empty() {
        fallback_name
    } else {
        "未命名设备".to_string()
    };

    let id = generate_device_id();
    let token = generate_token();
    let token_hash = hash_secret(&token);

    sqlx::query(
        "INSERT INTO devices (id, name, token_hash, created_at, last_seen_at)
         VALUES (?1, ?2, ?3, ?4, ?4)",
    )
    .bind(&id)
    .bind(&final_name)
    .bind(&token_hash)
    .bind(now)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;

    Ok(ClaimedDevice {
        id,
        name: final_name,
        token,
        created_at: now,
    })
}

/// 校验设备令牌；有效则刷新 `last_seen_at` 并返回设备 ID。
pub async fn authenticate_device(
    pool: &SqlitePool,
    token: &str,
) -> Result<Option<String>, DeviceError> {
    if token.trim().is_empty() {
        return Ok(None);
    }
    let token_hash = hash_secret(token);
    let now = now_ms();
    let id: Option<String> = sqlx::query_scalar(
        "UPDATE devices
         SET last_seen_at = ?1
         WHERE token_hash = ?2 AND revoked_at IS NULL
         RETURNING id",
    )
    .bind(now)
    .bind(&token_hash)
    .fetch_optional(pool)
    .await?;

    Ok(id)
}

/// 按创建时间倒序返回设备列表（不含 `token_hash`）。
pub async fn list_devices(pool: &SqlitePool) -> Result<Vec<DeviceRow>, DeviceError> {
    let rows = sqlx::query_as::<_, DeviceRow>(
        "SELECT id, name, created_at, last_seen_at, revoked_at, (revoked_at IS NULL) AS active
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
        let created = create_pair_code(&pool, Some("实验室 iPad"), DEFAULT_PAIR_TTL_MS)
            .await
            .expect("create code");
        assert_eq!(created.code.len(), 6);
        assert_eq!(created.ttl_sec, 300);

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
        let expired = create_pair_code(&pool, None, -1000)
            .await
            .expect("create expired");
        let err = claim_pair_code(&pool, &expired.code, Some("Phone"))
            .await
            .expect_err("expired must fail");
        assert!(matches!(err, DeviceError::InvalidOrExpiredCode));

        // 再次创建配对码时应自动清理过期未使用的旧配对码
        let _fresh = create_pair_code(&pool, None, DEFAULT_PAIR_TTL_MS)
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
        let c1 = create_pair_code(&pool, None, DEFAULT_PAIR_TTL_MS)
            .await
            .unwrap();
        let d1 = claim_pair_code(&pool, &c1.code, None).await.unwrap();
        assert_eq!(d1.name, "未命名设备");

        let long = "x".repeat(100);
        let c2 = create_pair_code(&pool, Some("preset"), DEFAULT_PAIR_TTL_MS)
            .await
            .unwrap();
        let d2 = claim_pair_code(&pool, &c2.code, Some(&long)).await.unwrap();
        assert_eq!(d2.name.chars().count(), 64);
    }

    #[tokio::test]
    async fn concurrent_claim_only_succeeds_once() {
        let pool = fresh_pool().await;
        let created = create_pair_code(&pool, Some("并发测试"), DEFAULT_PAIR_TTL_MS)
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
}
