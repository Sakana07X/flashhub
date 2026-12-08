//! 跨平台全量脱敏端到端测试：合成 SQLCipher 4 加密库 + WAL 增量提交帧 + zstd/XML 解码 + Outbox 断网补投 + Mock HTTP。

use std::collections::HashMap;
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex as StdMutex};

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{Value, json};
use sqlx::AssertSqlSafe;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use tokio::sync::Mutex;

use crate::crypto::{
    DerivedDbKeyCache, DerivedDbKeys, PAGE_SIZE, SALT_SIZE, derive_db_keys, derive_enc_key,
    encrypt_page_for_test,
};
use crate::decode::{decode_content_bytes, extract_xml_title, strip_group_sender_prefix};
use crate::discover::{DbFileEntry, now_ms};
use crate::key::KeySource;
use crate::poll::CollectorEngine;
use crate::schema::contact::md5_hex;
use crate::sink::{
    WxTelemetry, forward_once, make_idempotency_key, sanitize_wx_log, send_heartbeat_once,
};
use crate::state;
use crate::wal::parse::{WAL_FRAME_HEADER_SIZE, WAL_HEADER_SIZE, WAL_MAGIC_LE, wal_checksum};
use crate::{WxCollectorConfig, outbox, store};

/// 创建带 `page_size = 4096`、`reserve = 80` 的合法空 SQLite 3 文件，供后续按 SQLCipher 4 格式逐页加密。
fn create_empty_sqlite_with_reserve_80(path: &Path) {
    let mut page = vec![0u8; PAGE_SIZE];
    page[0..16].copy_from_slice(b"SQLite format 3\0");
    page[16..18].copy_from_slice(&(PAGE_SIZE as u16).to_be_bytes());
    page[18] = 1;
    page[19] = 1;
    page[20] = 80; // reserve = 80 (SQLCipher 4)
    page[21] = 64;
    page[22] = 32;
    page[23] = 32;
    page[28..32].copy_from_slice(&1u32.to_be_bytes());
    page[44..48].copy_from_slice(&4u32.to_be_bytes());
    page[56..60].copy_from_slice(&1u32.to_be_bytes());
    // Page 1 B-tree header (starts at offset 100)
    page[100] = 0x0d; // leaf table b-tree
    page[105..107].copy_from_slice(&((PAGE_SIZE - 80) as u16).to_be_bytes());
    std::fs::write(path, page).unwrap();
}

/// 构造合法的 zstd Raw Uncompressed Block 帧（无需外部 C zstd 编码器）。
fn encode_zstd_raw_frame(payload: &[u8]) -> Vec<u8> {
    assert!(payload.len() < (1 << 21));
    let mut out = Vec::with_capacity(8 + payload.len());
    // Magic
    out.extend_from_slice(&[0x28, 0xb5, 0x2f, 0xfd]);
    // Frame_Header_Descriptor: Single_Segment=0, FCS_Flag=0, Content_Checksum=0 -> 0x00, Window_Descriptor=0x00
    out.push(0x00);
    out.push(0x00);
    // Block Header (3 bytes LE): Last_Block=1 | Block_Type=0 (Raw) << 1 | Block_Size << 3
    let hdr = 1u32 | ((payload.len() as u32) << 3);
    out.push((hdr & 0xff) as u8);
    out.push(((hdr >> 8) & 0xff) as u8);
    out.push(((hdr >> 16) & 0xff) as u8);
    out.extend_from_slice(payload);
    out
}

/// 将整个明文 SQLite 文件按 4096B 页加密为 SQLCipher 4 文件，并返回明文各页切片。
fn encrypt_sqlite_file(plain_path: &Path, enc_path: &Path, keys: &DerivedDbKeys) -> Vec<Vec<u8>> {
    let raw = std::fs::read(plain_path).expect("read plain db");
    assert_eq!(raw.len() % PAGE_SIZE, 0);
    if let Some(p) = enc_path.parent() {
        std::fs::create_dir_all(p).unwrap();
    }
    let mut out = std::fs::File::create(enc_path).unwrap();
    let mut plain_pages = Vec::new();
    for (idx, chunk) in raw.as_chunks::<PAGE_SIZE>().0.iter().enumerate() {
        let pgno = (idx + 1) as u32;
        let iv = [0x30u8.wrapping_add(idx as u8); 16];
        let ct = encrypt_page_for_test(keys, chunk, pgno, iv).unwrap();
        out.write_all(&ct).unwrap();
        plain_pages.push(chunk.to_vec());
    }
    out.sync_all().unwrap();
    plain_pages
}

struct WalBuilder {
    buf: Vec<u8>,
    salt1: u32,
    salt2: u32,
    csum: (u32, u32),
}

impl WalBuilder {
    fn new(salt1: u32, salt2: u32) -> Self {
        let mut buf = vec![0u8; WAL_HEADER_SIZE];
        buf[0..4].copy_from_slice(&WAL_MAGIC_LE.to_be_bytes());
        buf[4..8].copy_from_slice(&3_007_000u32.to_be_bytes());
        buf[8..12].copy_from_slice(&(PAGE_SIZE as u32).to_be_bytes());
        buf[12..16].copy_from_slice(&1u32.to_be_bytes());
        buf[16..20].copy_from_slice(&salt1.to_be_bytes());
        buf[20..24].copy_from_slice(&salt2.to_be_bytes());
        let csum = wal_checksum(&buf[0..24], true, (0, 0));
        buf[24..28].copy_from_slice(&csum.0.to_be_bytes());
        buf[28..32].copy_from_slice(&csum.1.to_be_bytes());
        Self {
            buf,
            salt1,
            salt2,
            csum,
        }
    }

    fn push_encrypted_frame(&mut self, pgno: u32, dbsize_after_commit: u32, enc_page: &[u8]) {
        assert_eq!(enc_page.len(), PAGE_SIZE);
        let mut hdr = [0u8; WAL_FRAME_HEADER_SIZE];
        hdr[0..4].copy_from_slice(&pgno.to_be_bytes());
        hdr[4..8].copy_from_slice(&dbsize_after_commit.to_be_bytes());
        hdr[8..12].copy_from_slice(&self.salt1.to_be_bytes());
        hdr[12..16].copy_from_slice(&self.salt2.to_be_bytes());
        let c1 = wal_checksum(&hdr[0..8], true, self.csum);
        let c2 = wal_checksum(enc_page, true, c1);
        self.csum = c2;
        hdr[16..20].copy_from_slice(&c2.0.to_be_bytes());
        hdr[20..24].copy_from_slice(&c2.1.to_be_bytes());
        self.buf.extend_from_slice(&hdr);
        self.buf.extend_from_slice(enc_page);
    }
}

type RecordedRequests = Arc<StdMutex<Vec<(Option<String>, Value)>>>;

#[derive(Clone, Default)]
struct MockServerState {
    fail_ingest: Arc<std::sync::atomic::AtomicBool>,
    ingests: RecordedRequests,
    heartbeats: RecordedRequests,
}

async fn mock_ingest_handler(
    State(st): State<MockServerState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let tok = headers
        .get("x-collector-token")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    if st.fail_ingest.load(std::sync::atomic::Ordering::Relaxed) {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "ok": false, "error": "offline" })),
        );
    }
    st.ingests.lock().unwrap().push((tok, body));
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "accepted": 1, "duplicated": 0 })),
    )
}

async fn mock_hb_handler(
    State(st): State<MockServerState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let tok = headers
        .get("x-collector-token")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    st.heartbeats.lock().unwrap().push((tok, body));
    (StatusCode::OK, Json(json!({ "ok": true })))
}

#[tokio::test]
async fn end_to_end_synthetic_sqlcipher4_wal_decode_and_outbox() {
    let base = std::env::temp_dir().join(format!(
        "flashhub-wx-e2e-{}-{}",
        std::process::id(),
        now_ms()
    ));
    let _ = std::fs::remove_dir_all(&base);
    let data_root = base.join("xwechat_files");
    let account = "wxid_demo_test";
    let db_storage = data_root.join(account).join("db_storage");
    let plain_seed = base.join("seed");
    std::fs::create_dir_all(&plain_seed).unwrap();
    std::fs::create_dir_all(db_storage.join("contact")).unwrap();
    std::fs::create_dir_all(db_storage.join("message")).unwrap();

    // 1. 构建明文 contact.db（page_size=4096, journal_mode=DELETE）
    let plain_contact = plain_seed.join("contact.db");
    {
        create_empty_sqlite_with_reserve_80(&plain_contact);
        let opts = SqliteConnectOptions::new()
            .filename(&plain_contact)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Delete);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(opts)
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE contact (username TEXT PRIMARY KEY, remark TEXT, nick_name TEXT, alias TEXT)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO contact (username, remark, nick_name, alias) VALUES
             ('123456@chatroom', '', '产品研发群', ''),
             ('wxid_alice', 'Alice备注', 'Alice昵称', ''),
             ('wxid_bob', '', 'Bob', ''),
             ('wxid_carol', '', 'Carol', '')",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;
    }

    // 2. 构建明文 message_0.db
    let group_id = "123456@chatroom";
    let shard = md5_hex(group_id);
    let table_name = format!("Msg_{shard}");
    let now_sec = now_ms() / 1000;
    let plain_msg = plain_seed.join("message_0.db");
    create_empty_sqlite_with_reserve_80(&plain_msg);
    let msg_pool = {
        let opts = SqliteConnectOptions::new()
            .filename(&plain_msg)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Delete);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(opts)
            .await
            .unwrap();
        sqlx::query("CREATE TABLE Name2Id (user_name TEXT NOT NULL)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO Name2Id (user_name) VALUES ('wxid_alice'), ('wxid_bob'), ('123456@chatroom')")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(AssertSqlSafe(format!(
            "CREATE TABLE \"{table_name}\" (
                local_id INTEGER PRIMARY KEY,
                server_id INTEGER,
                create_time INTEGER NOT NULL,
                local_type INTEGER NOT NULL,
                message_content BLOB,
                packed_info BLOB,
                real_sender_id INTEGER
            )"
        )))
        .execute(&pool)
        .await
        .unwrap();

        // 旧消息（超过 24h 回溯窗口），首次初始化游标应跳过
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO \"{table_name}\" VALUES (1, 1001, ?1, 1, ?2, X'', 1)"
        )))
        .bind(now_sec - 48 * 3600)
        .bind(b"wxid_alice:\nold history msg".as_slice())
        .execute(&pool)
        .await
        .unwrap();

        // 近期消息 2：zstd 压缩群文本
        let zstd_msg = encode_zstd_raw_frame("wxid_alice:\n项目进度请查收".as_bytes());
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO \"{table_name}\" VALUES (2, 1002, ?1, 1, ?2, X'', 1)"
        )))
        .bind(now_sec - 60)
        .bind(zstd_msg.as_slice())
        .execute(&pool)
        .await
        .unwrap();

        // 近期消息 3：49 XML 卡片
        let card_xml = b"wxid_bob:\n<msg><appmsg><title><![CDATA[Q4 \xE4\xBA\xA4\xE4\xBB\x98 & \xE9\xAA\x8C\xE6\x94\xB6]]></title></appmsg></msg>";
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO \"{table_name}\" VALUES (3, 1003, ?1, 49, ?2, X'', 2)"
        )))
        .bind(now_sec - 30)
        .bind(card_xml.as_slice())
        .execute(&pool)
        .await
        .unwrap();

        // 近期消息 4：10000 系统消息（跳过）与 3 图片
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO \"{table_name}\" VALUES (4, 1004, ?1, 10000, ?2, X'', 1)"
        )))
        .bind(now_sec - 20)
        .bind(b"system notice".as_slice())
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO \"{table_name}\" VALUES (5, 1005, ?1, 3, ?2, X'', 2)"
        )))
        .bind(now_sec - 10)
        .bind(b"<msg><img /></msg>".as_slice())
        .execute(&pool)
        .await
        .unwrap();
        pool
    };
    msg_pool.close().await;

    // 3. 用统一 passphrase 派生两库独立密钥并加密落盘
    let passphrase = "test-wx-passphrase-synthetic";
    let salt_contact = [0x11u8; SALT_SIZE];
    let salt_msg = [0x22u8; SALT_SIZE];
    let enc_contact = derive_enc_key(passphrase.as_bytes(), &salt_contact).unwrap();
    let keys_contact = derive_db_keys(enc_contact, salt_contact).unwrap();
    let enc_msg = derive_enc_key(passphrase.as_bytes(), &salt_msg).unwrap();
    let keys_msg = derive_db_keys(enc_msg, salt_msg).unwrap();

    let enc_contact_path = db_storage.join("contact").join("contact.db");
    let enc_msg_path = db_storage.join("message").join("message_0.db");
    encrypt_sqlite_file(&plain_contact, &enc_contact_path, &keys_contact);
    let base_pages = encrypt_sqlite_file(&plain_msg, &enc_msg_path, &keys_msg);

    // 4. 追加新消息 6 到明文 message_0.db，仅把变更页加密写入 -wal（外加 1 帧未提交尾帧）
    {
        let opts = SqliteConnectOptions::new()
            .filename(&plain_msg)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Delete);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(opts)
            .await
            .unwrap();
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO \"{table_name}\" VALUES (6, 1006, ?1, 1, ?2, X'', 2)"
        )))
        .bind(now_sec - 5)
        .bind(b"wxid_bob:\nWAL committed message".as_slice())
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;
    }
    let after_wal1_raw = std::fs::read(&plain_msg).unwrap();
    let total_pages_1 = (after_wal1_raw.len() / PAGE_SIZE) as u32;
    let mut wal = WalBuilder::new(0xAAAA_0001, 0xBBBB_0001);
    let mut changed_pgnos = Vec::new();
    for (idx, chunk) in after_wal1_raw.as_chunks::<PAGE_SIZE>().0.iter().enumerate() {
        let pgno = (idx + 1) as u32;
        if base_pages.get(idx).map(Vec::as_slice) != Some(chunk.as_slice()) {
            changed_pgnos.push((pgno, chunk.as_slice()));
        }
    }
    assert!(!changed_pgnos.is_empty());
    for (i, (pgno, page)) in changed_pgnos.iter().enumerate() {
        let dbsize = if i + 1 == changed_pgnos.len() {
            total_pages_1
        } else {
            0
        };
        let enc_page = encrypt_page_for_test(&keys_msg, page, *pgno, [0x77; 16]).unwrap();
        wal.push_encrypted_frame(*pgno, dbsize, &enc_page);
    }
    // 附带一个未提交帧（dbsize == 0），必须被忽略直到后续提交
    let uncommitted_pos = wal.buf.len();
    let dummy_enc =
        encrypt_page_for_test(&keys_msg, &after_wal1_raw[0..PAGE_SIZE], 1, [0x88; 16]).unwrap();
    wal.push_encrypted_frame(1, 0, &dummy_enc);

    let wal_path = db_storage.join("message").join("message_0.db-wal");
    std::fs::write(&wal_path, &wal.buf).unwrap();

    // 5. 启动 Mock HTTP 服务（先模拟断网 503）
    let mock_state = MockServerState::default();
    mock_state
        .fail_ingest
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let app = Router::new()
        .route("/api/ingest", post(mock_ingest_handler))
        .route("/api/collector/heartbeat", post(mock_hb_handler))
        .with_state(mock_state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv_task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    // 6. 构建 CollectorEngine 执行首次发现、验真、WAL 解密、入队
    let state_db = base.join("wx-state.sqlite");
    let outbox_db = base.join("wx-outbox.sqlite");
    let work_dir = base.join("wx-work");
    let state_pool = store::open(&state_db).await.unwrap();
    state::init(&state_pool).await.unwrap();
    let outbox_pool = store::open(&outbox_db).await.unwrap();
    outbox::init(&outbox_pool).await.unwrap();

    let cfg = Arc::new(WxCollectorConfig {
        server: format!("http://{addr}"),
        collector_token: "tok-wx-secret-123".into(),
        bearer_token: None,
        state_db,
        outbox_db,
        work_dir,
        data_dir: Some(data_root.display().to_string()),
        account: Some(account.into()),
        backfill_hours: 24,
        include_groups: true,
        include_private: false,
        allowed_chats: Vec::new(),
        manual_key: Some(passphrase.into()),
        initial_media_key: None,
    });

    let telemetry = Arc::new(WxTelemetry::default());
    let engine = CollectorEngine {
        cfg: cfg.clone(),
        state_pool: state_pool.clone(),
        outbox_pool: outbox_pool.clone(),
        telemetry: telemetry.clone(),
        key_cache: Mutex::new(DerivedDbKeyCache::new()),
        manual_key: Mutex::new(Some(passphrase.into())),
        media_key: Mutex::new(None),
        last_mtimes: Mutex::new(HashMap::new()),
        contacts_cache: Mutex::new(None),
        key_source: Mutex::new(KeySource::None),
    };

    let (_shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    engine
        .run_key_discovery_and_sync(false, &shutdown_rx)
        .await
        .unwrap();

    let meta = telemetry.meta_snapshot();
    assert!(
        meta.capabilities.key_found,
        "key_found=false, err={:?}, logs={:?}",
        telemetry.last_error(),
        telemetry.recent_logs()
    );
    assert!(
        meta.capabilities.schema_ok,
        "schema_ok=false, err={:?}, logs={:?}",
        telemetry.last_error(),
        telemetry.recent_logs()
    );
    assert_eq!(meta.key_source, "manual");
    assert_eq!(
        telemetry
            .decrypted_dbs
            .load(std::sync::atomic::Ordering::Relaxed),
        2
    );

    // 预期：跳过 local_id=1（超 24h）和 local_id=4（10000 系统消息），入队 2, 3, 5, 6 共 4 条
    let s1 = outbox::stats(&outbox_pool).await.unwrap();
    assert_eq!(s1.pending, 4, "应入队 4 条消息，实际 {}", s1.pending);
    let queued = outbox::due(&outbox_pool, now_ms() + 1000, 20)
        .await
        .unwrap();
    assert_eq!(
        queued[0].external_id,
        make_idempotency_key(account, &shard, 2)
    );
    let p0: Value = serde_json::from_str(&queued[0].payload_json).unwrap();
    assert_eq!(p0["platform"], "wechat");
    assert_eq!(p0["scope"], "group");
    assert_eq!(p0["external_id"], group_id);
    assert_eq!(p0["name"], "产品研发群");
    assert_eq!(p0["messages"][0]["sender_id"], "wxid_alice");
    assert_eq!(p0["messages"][0]["sender_name"], "Alice备注");
    assert_eq!(p0["messages"][0]["text"], "项目进度请查收");

    let p1: Value = serde_json::from_str(&queued[1].payload_json).unwrap();
    assert_eq!(p1["messages"][0]["text"], "[卡片] Q4 交付 & 验收");

    // 7. 模拟第二轮：在 WAL 截掉未提交帧的位置追加新事务（消息 7），测试增量 patch
    {
        let opts = SqliteConnectOptions::new()
            .filename(&plain_msg)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Delete);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(opts)
            .await
            .unwrap();
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO \"{table_name}\" VALUES (7, 1007, ?1, 1, ?2, X'', 1)"
        )))
        .bind(now_sec - 1)
        .bind(b"wxid_alice:\nsecond incremental tx".as_slice())
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;
    }
    let after_wal2_raw = std::fs::read(&plain_msg).unwrap();
    let total_pages_2 = (after_wal2_raw.len() / PAGE_SIZE) as u32;
    // 回退到上次已提交的校验和位置
    wal.buf.truncate(uncommitted_pos);
    let saved_cursor = state::load_wal_cursor(&state_pool, account, "message/message_0.db")
        .await
        .unwrap()
        .unwrap();
    wal.csum = (saved_cursor.last_csum1, saved_cursor.last_csum2);
    let mut changed2 = Vec::new();
    for (idx, chunk) in after_wal2_raw.as_chunks::<PAGE_SIZE>().0.iter().enumerate() {
        let pgno = (idx + 1) as u32;
        if after_wal1_raw.get(idx * PAGE_SIZE..(idx + 1) * PAGE_SIZE) != Some(chunk.as_slice()) {
            changed2.push((pgno, chunk.as_slice()));
        }
    }
    for (i, (pgno, page)) in changed2.iter().enumerate() {
        let dbsize = if i + 1 == changed2.len() {
            total_pages_2
        } else {
            0
        };
        let enc_page = encrypt_page_for_test(&keys_msg, page, *pgno, [0x99; 16]).unwrap();
        wal.push_encrypted_frame(*pgno, dbsize, &enc_page);
    }
    std::fs::write(&wal_path, &wal.buf).unwrap();

    // 验证增量 merge_wal 精确命中（非全量重建）
    let plain_work_msg = cfg.work_dir.join(account).join("message/message_0.db");
    let entry_msg = DbFileEntry {
        rel_path: "message/message_0.db".into(),
        abs_path: enc_msg_path.clone(),
        wal_path: wal_path.clone(),
    };
    let sync_out = crate::wal::sync_db_to_plaintext(
        &keys_msg,
        &entry_msg,
        &plain_work_msg,
        Some(&saved_cursor),
    )
    .unwrap();
    match sync_out {
        crate::wal::SyncDbOutcome::Updated {
            cursor,
            full_rebuild,
            patched_pages,
        } => {
            assert!(!full_rebuild, "同 salt 下新提交应走增量 WAL patch");
            assert!(patched_pages > 0);
            state::save_wal_cursor(&state_pool, account, "message/message_0.db", &cursor)
                .await
                .unwrap();
        }
        crate::wal::SyncDbOutcome::Unchanged => panic!("预期应同步新增已提交 WAL 帧"),
    }

    engine
        .run_key_discovery_and_sync(false, &shutdown_rx)
        .await
        .unwrap();
    let s2 = outbox::stats(&outbox_pool).await.unwrap();
    assert_eq!(s2.pending, 5, "增量后应共 5 条待发且历史 4 条不重复");

    // 8. 断网期间尝试转发失败 → 恢复网络后全量补投清空队列
    let client = reqwest::Client::new();
    let sent_offline = forward_once(
        &outbox_pool,
        &client,
        &cfg.server,
        &cfg.collector_token,
        cfg.bearer_token.as_deref(),
        &telemetry,
        20,
    )
    .await
    .unwrap();
    assert_eq!(sent_offline, 0);
    assert_eq!(
        telemetry.failed.load(std::sync::atomic::Ordering::Relaxed),
        1
    );

    // 恢复网络并跳过退避窗口验证补投（重置测试行 next_at 模拟等待退避到期）
    sqlx::query("UPDATE pending_ingest SET next_at = 0")
        .execute(&outbox_pool)
        .await
        .unwrap();
    mock_state
        .fail_ingest
        .store(false, std::sync::atomic::Ordering::Relaxed);

    let sent_online = forward_once(
        &outbox_pool,
        &client,
        &cfg.server,
        &cfg.collector_token,
        cfg.bearer_token.as_deref(),
        &telemetry,
        20,
    )
    .await
    .unwrap();
    assert_eq!(sent_online, 5);
    assert_eq!(outbox::stats(&outbox_pool).await.unwrap().pending, 0);
    assert_eq!(mock_state.ingests.lock().unwrap().len(), 5);

    // 9. 心跳验证
    send_heartbeat_once(
        &outbox_pool,
        &client,
        &cfg.server,
        &cfg.collector_token,
        cfg.bearer_token.as_deref(),
        &telemetry,
    )
    .await
    .unwrap();
    {
        let hbs = mock_state.heartbeats.lock().unwrap();
        assert_eq!(hbs.len(), 1);
        assert_eq!(hbs[0].0.as_deref(), Some("tok-wx-secret-123"));
        assert_eq!(hbs[0].1["name"], "win-wx-native");
        assert_eq!(hbs[0].1["platform"], "wechat");
        assert_eq!(hbs[0].1["meta"]["capabilities"]["key_found"], true);
    }

    srv_task.abort();
    state_pool.close().await;
    outbox_pool.close().await;
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn decode_and_log_sanitization_helpers_work() {
    let z = encode_zstd_raw_frame("hello zstd 微信".as_bytes());
    assert_eq!(decode_content_bytes(&z), "hello zstd 微信");

    let (sender, body) = strip_group_sender_prefix("wxid_12345:\n第一行\n第二行");
    assert_eq!(sender.as_deref(), Some("wxid_12345"));
    assert_eq!(body, "第一行\n第二行");

    assert_eq!(
        extract_xml_title("<msg><appmsg><title>周报 &amp; 计划</title></appmsg></msg>").as_deref(),
        Some("周报 & 计划")
    );

    let secret96 = format!("{}{}", "ab".repeat(32), "cd".repeat(16));
    let hex32 = "12".repeat(16);
    let hex128 = "34".repeat(64);
    let dirty = format!(
        "key=x'{secret96}' collector_token=my-secret-tok raw64={} salt32={hex32} long128={hex128}",
        "ef".repeat(32)
    );
    let clean = sanitize_wx_log(&dirty);
    assert!(!clean.contains("abab"));
    assert!(!clean.contains("my-secret-tok"));
    assert!(!clean.contains("efef"));
    assert!(!clean.contains(&hex32));
    assert!(!clean.contains(&hex128));

    let cfg = WxCollectorConfig {
        server: "https://hub.example.org".into(),
        collector_token: "super-secret-collector-tok".into(),
        bearer_token: Some("super-secret-bearer-tok".into()),
        state_db: std::path::PathBuf::from("wx-state.sqlite"),
        outbox_db: std::path::PathBuf::from("wx-outbox.sqlite"),
        work_dir: std::path::PathBuf::from("wx-work"),
        data_dir: None,
        account: None,
        backfill_hours: 24,
        include_groups: true,
        include_private: false,
        allowed_chats: Vec::new(),
        manual_key: Some("deadbeef-secret-passphrase".into()),
        initial_media_key: Some([0x42; 16]),
    };
    let dbg = format!("{cfg:?}");
    assert!(!dbg.contains("super-secret-collector-tok"));
    assert!(!dbg.contains("super-secret-bearer-tok"));
    assert!(!dbg.contains("deadbeef-secret-passphrase"));
    assert!(!dbg.contains("424242"));
    assert!(dbg.contains("<redacted>"));

    let bearer_dirty = "Authorization: Bearer jwt-secret-999, bearer_token=btok-888";
    let bearer_clean = sanitize_wx_log(bearer_dirty);
    assert!(!bearer_clean.contains("jwt-secret-999"));
    assert!(!bearer_clean.contains("btok-888"));
}

#[tokio::test]
async fn bearer_token_auth_headers_work_for_ingest_and_heartbeat() {
    type CapturedAuths = Arc<StdMutex<Vec<(String, Option<String>, Option<String>)>>>;
    let captured: CapturedAuths = Arc::new(StdMutex::new(Vec::new()));

    let app = Router::new()
        .route(
            "/api/ingest",
            post({
                let cap = captured.clone();
                move |headers: HeaderMap, Json(_body): Json<Value>| {
                    let cap = cap.clone();
                    async move {
                        let xtok = headers
                            .get("x-collector-token")
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_string);
                        let auth = headers
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_string);
                        cap.lock().unwrap().push(("ingest".into(), xtok, auth));
                        (StatusCode::OK, Json(json!({ "ok": true })))
                    }
                }
            }),
        )
        .route(
            "/api/collector/heartbeat",
            post({
                let cap = captured.clone();
                move |headers: HeaderMap, Json(_body): Json<Value>| {
                    let cap = cap.clone();
                    async move {
                        let xtok = headers
                            .get("x-collector-token")
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_string);
                        let auth = headers
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_string);
                        cap.lock().unwrap().push(("heartbeat".into(), xtok, auth));
                        (StatusCode::OK, Json(json!({ "ok": true })))
                    }
                }
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv_task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let base = std::env::temp_dir().join(format!(
        "flashhub-wx-bearer-{}-{}",
        std::process::id(),
        now_ms()
    ));
    std::fs::create_dir_all(&base).unwrap();
    let outbox_pool = store::open(&base.join("outbox.sqlite")).await.unwrap();
    outbox::init(&outbox_pool).await.unwrap();
    let telemetry = WxTelemetry::default();
    let client = reqwest::Client::new();
    let server = format!("http://{addr}");

    // 1. 无 collector_token 时走 Authorization: Bearer
    crate::sink::post_ingest(&client, &server, "", Some("jwt-wx-bearer-1"), "{}")
        .await
        .unwrap();
    send_heartbeat_once(
        &outbox_pool,
        &client,
        &server,
        "",
        Some("jwt-wx-bearer-1"),
        &telemetry,
    )
    .await
    .unwrap();

    // 2. 两者兼有时优先 X-Collector-Token
    crate::sink::post_ingest(
        &client,
        &server,
        "col-wx-tok-2",
        Some("jwt-wx-bearer-1"),
        "{}",
    )
    .await
    .unwrap();

    let rows = captured.lock().unwrap().clone();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].0, "ingest");
    assert_eq!(rows[0].1, None);
    assert_eq!(rows[0].2.as_deref(), Some("Bearer jwt-wx-bearer-1"));
    assert_eq!(rows[1].0, "heartbeat");
    assert_eq!(rows[1].1, None);
    assert_eq!(rows[1].2.as_deref(), Some("Bearer jwt-wx-bearer-1"));
    assert_eq!(rows[2].0, "ingest");
    assert_eq!(rows[2].1.as_deref(), Some("col-wx-tok-2"));
    assert_eq!(rows[2].2, None);

    srv_task.abort();
    outbox_pool.close().await;
    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn cross_db_shard_cursor_isolation_prevents_archive_backfill() {
    let base = std::env::temp_dir().join(format!(
        "flashhub-wx-crossdb-{}-{}",
        std::process::id(),
        now_ms()
    ));
    let _ = std::fs::remove_dir_all(&base);
    let data_root = base.join("xwechat_files");
    let account = "wxid_crossdb_test";
    let db_storage = data_root.join(account).join("db_storage");
    let plain_seed = base.join("seed");
    std::fs::create_dir_all(&plain_seed).unwrap();
    std::fs::create_dir_all(db_storage.join("contact")).unwrap();
    std::fs::create_dir_all(db_storage.join("message")).unwrap();

    let group_id = "654321@chatroom";
    let shard = md5_hex(group_id);
    let table_name = format!("Msg_{shard}");
    let now_sec = now_ms() / 1000;

    // 1. contact.db
    let plain_contact = plain_seed.join("contact.db");
    {
        create_empty_sqlite_with_reserve_80(&plain_contact);
        let opts = SqliteConnectOptions::new()
            .filename(&plain_contact)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Delete);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(opts)
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE contact (username TEXT PRIMARY KEY, remark TEXT, nick_name TEXT, alias TEXT)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO contact (username, remark, nick_name, alias) VALUES
             ('654321@chatroom', '', '归档隔离测试群', ''),
             ('wxid_alice', 'Alice', 'Alice', '')",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;
    }

    // 2. message_0.db：近期消息 local_id 1..=10（均在 24h 窗口内）
    let plain_msg0 = plain_seed.join("message_0.db");
    {
        create_empty_sqlite_with_reserve_80(&plain_msg0);
        let opts = SqliteConnectOptions::new()
            .filename(&plain_msg0)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Delete);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(opts)
            .await
            .unwrap();
        sqlx::query("CREATE TABLE Name2Id (user_name TEXT NOT NULL)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO Name2Id (user_name) VALUES ('wxid_alice'), ('654321@chatroom')")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(AssertSqlSafe(format!(
            "CREATE TABLE \"{table_name}\" (
                local_id INTEGER PRIMARY KEY,
                server_id INTEGER,
                create_time INTEGER NOT NULL,
                local_type INTEGER NOT NULL,
                message_content BLOB,
                packed_info BLOB,
                real_sender_id INTEGER
            )"
        )))
        .execute(&pool)
        .await
        .unwrap();
        for id in 1..=10i64 {
            let txt = format!("wxid_alice:\nrecent-msg-{id}");
            sqlx::query(AssertSqlSafe(format!(
                "INSERT INTO \"{table_name}\" VALUES (?1, ?2, ?3, 1, ?4, X'', 1)"
            )))
            .bind(id)
            .bind(1000 + id)
            .bind(now_sec - 600 + id)
            .bind(txt.as_bytes())
            .execute(&pool)
            .await
            .unwrap();
        }
        pool.close().await;
    }

    // 3. message_1.db：同名 Msg_<same_md5> 表，含 200 条超过 72h 的历史归档消息
    let plain_msg1 = plain_seed.join("message_1.db");
    {
        create_empty_sqlite_with_reserve_80(&plain_msg1);
        let opts = SqliteConnectOptions::new()
            .filename(&plain_msg1)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Delete);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(opts)
            .await
            .unwrap();
        sqlx::query("CREATE TABLE Name2Id (user_name TEXT NOT NULL)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO Name2Id (user_name) VALUES ('wxid_alice'), ('654321@chatroom')")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(AssertSqlSafe(format!(
            "CREATE TABLE \"{table_name}\" (
                local_id INTEGER PRIMARY KEY,
                server_id INTEGER,
                create_time INTEGER NOT NULL,
                local_type INTEGER NOT NULL,
                message_content BLOB,
                packed_info BLOB,
                real_sender_id INTEGER
            )"
        )))
        .execute(&pool)
        .await
        .unwrap();
        for id in 1..=200i64 {
            let txt = format!("wxid_alice:\narchive-msg-{id}");
            sqlx::query(AssertSqlSafe(format!(
                "INSERT INTO \"{table_name}\" VALUES (?1, ?2, ?3, 1, ?4, X'', 1)"
            )))
            .bind(id)
            .bind(2000 + id)
            .bind(now_sec - 96 * 3600 + id)
            .bind(txt.as_bytes())
            .execute(&pool)
            .await
            .unwrap();
        }
        pool.close().await;
    }

    // 4. 加密落盘
    let passphrase = "test-wx-crossdb-passphrase";
    let salt_contact = [0x11u8; SALT_SIZE];
    let salt_msg0 = [0x22u8; SALT_SIZE];
    let salt_msg1 = [0x33u8; SALT_SIZE];
    let keys_contact = derive_db_keys(
        derive_enc_key(passphrase.as_bytes(), &salt_contact).unwrap(),
        salt_contact,
    )
    .unwrap();
    let keys_msg0 = derive_db_keys(
        derive_enc_key(passphrase.as_bytes(), &salt_msg0).unwrap(),
        salt_msg0,
    )
    .unwrap();
    let keys_msg1 = derive_db_keys(
        derive_enc_key(passphrase.as_bytes(), &salt_msg1).unwrap(),
        salt_msg1,
    )
    .unwrap();

    encrypt_sqlite_file(
        &plain_contact,
        &db_storage.join("contact").join("contact.db"),
        &keys_contact,
    );
    encrypt_sqlite_file(
        &plain_msg0,
        &db_storage.join("message").join("message_0.db"),
        &keys_msg0,
    );
    encrypt_sqlite_file(
        &plain_msg1,
        &db_storage.join("message").join("message_1.db"),
        &keys_msg1,
    );

    let state_db = base.join("wx-state.sqlite");
    let outbox_db = base.join("wx-outbox.sqlite");
    let work_dir = base.join("wx-work");
    let state_pool = store::open(&state_db).await.unwrap();
    state::init(&state_pool).await.unwrap();
    let outbox_pool = store::open(&outbox_db).await.unwrap();
    outbox::init(&outbox_pool).await.unwrap();

    let cfg = Arc::new(WxCollectorConfig {
        server: "http://127.0.0.1:9".into(),
        collector_token: "tok-crossdb".into(),
        bearer_token: None,
        state_db,
        outbox_db,
        work_dir,
        data_dir: Some(data_root.display().to_string()),
        account: Some(account.into()),
        backfill_hours: 24,
        include_groups: true,
        include_private: false,
        allowed_chats: Vec::new(),
        manual_key: Some(passphrase.into()),
        initial_media_key: None,
    });
    let telemetry = Arc::new(WxTelemetry::default());
    let engine = CollectorEngine {
        cfg,
        state_pool: state_pool.clone(),
        outbox_pool: outbox_pool.clone(),
        telemetry,
        key_cache: Mutex::new(DerivedDbKeyCache::new()),
        manual_key: Mutex::new(Some(passphrase.into())),
        media_key: Mutex::new(None),
        last_mtimes: Mutex::new(HashMap::new()),
        contacts_cache: Mutex::new(None),
        key_source: Mutex::new(KeySource::None),
    };

    let (_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    engine
        .run_key_discovery_and_sync(false, &shutdown_rx)
        .await
        .unwrap();

    // 仅 message_0.db 的 10 条近期消息入队；message_1.db 历史归档 0 条入队
    let stats = outbox::stats(&outbox_pool).await.unwrap();
    assert_eq!(stats.pending, 10, "应仅入队 message_0.db 的 10 条近期消息");
    let queued = outbox::due(&outbox_pool, now_ms() + 1000, 50)
        .await
        .unwrap();
    assert_eq!(queued.len(), 10);
    for (idx, row) in queued.iter().enumerate() {
        let v: Value = serde_json::from_str(&row.payload_json).unwrap();
        let text = v["messages"][0]["text"].as_str().unwrap();
        assert_eq!(text, format!("recent-msg-{}", idx + 1));
    }

    assert_eq!(
        state::load_msg_cursor(
            &state_pool,
            account,
            &format!("message/message_0.db:{shard}")
        )
        .await
        .unwrap(),
        Some(10)
    );
    assert_eq!(
        state::load_msg_cursor(
            &state_pool,
            account,
            &format!("message/message_1.db:{shard}")
        )
        .await
        .unwrap(),
        Some(200)
    );

    state_pool.close().await;
    outbox_pool.close().await;
    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn stop_graceful_exits_promptly_when_server_is_blackhole() {
    let blackhole = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bh_addr = blackhole.local_addr().unwrap();
    let accept_task = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = blackhole.accept().await {
            held.push(stream);
        }
    });

    let base = std::env::temp_dir().join(format!(
        "flashhub-wx-stop-blackhole-{}-{}",
        std::process::id(),
        now_ms()
    ));
    let _ = std::fs::remove_dir_all(&base);
    let data_dir = base.join("missing_wx_data");
    std::fs::create_dir_all(&base).unwrap();

    let outbox_db = base.join("wx-outbox.sqlite");
    {
        let pool = store::open(&outbox_db).await.unwrap();
        outbox::init(&pool).await.unwrap();
        outbox::enqueue(&pool, "wx:acc:shard:1", "{}", now_ms())
            .await
            .unwrap();
        pool.close().await;
    }

    let cfg = WxCollectorConfig {
        server: format!("http://{bh_addr}"),
        collector_token: "tok-blackhole".into(),
        bearer_token: None,
        state_db: base.join("wx-state.sqlite"),
        outbox_db,
        work_dir: base.join("wx-work"),
        data_dir: Some(data_dir.display().to_string()),
        account: Some("wxid_bh".into()),
        backfill_hours: 24,
        include_groups: true,
        include_private: false,
        allowed_chats: Vec::new(),
        manual_key: None,
        initial_media_key: None,
    };

    let handle = crate::start_wx_collector(cfg).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;

    tokio::time::timeout(std::time::Duration::from_secs(4), handle.stop_graceful())
        .await
        .expect("stop_graceful 必须在 4 秒内完成");

    accept_task.abort();
    let _ = std::fs::remove_dir_all(&base);
}
