-- 0001_init.sql
CREATE TABLE IF NOT EXISTS messages (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    platform     TEXT NOT NULL,
    self_id      TEXT NOT NULL,
    group_id     TEXT NOT NULL DEFAULT '',
    group_name   TEXT,
    sender_id    TEXT NOT NULL,
    sender_name  TEXT,
    message_id   TEXT NOT NULL,
    text         TEXT NOT NULL DEFAULT '',
    ts           INTEGER NOT NULL,
    raw          TEXT,
    UNIQUE (platform, self_id, message_id)
);
CREATE INDEX IF NOT EXISTS idx_msg_group_ts ON messages (group_id, ts DESC);
CREATE INDEX IF NOT EXISTS idx_msg_ts ON messages (ts DESC);

CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5 (
    text,
    content='messages',
    content_rowid='id',
    tokenize='trigram'
);

CREATE TRIGGER IF NOT EXISTS messages_ai AFTER INSERT ON messages BEGIN
    INSERT INTO messages_fts (rowid, text) VALUES (new.id, new.text);
END;
CREATE TRIGGER IF NOT EXISTS messages_ad AFTER DELETE ON messages BEGIN
    INSERT INTO messages_fts (messages_fts, rowid, text) VALUES ('delete', old.id, old.text);
END;
CREATE TRIGGER IF NOT EXISTS messages_au AFTER UPDATE ON messages BEGIN
    INSERT INTO messages_fts (messages_fts, rowid, text) VALUES ('delete', old.id, old.text);
    INSERT INTO messages_fts (rowid, text) VALUES (new.id, new.text);
END;

CREATE TABLE IF NOT EXISTS media (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    hash            TEXT NOT NULL UNIQUE,
    mime            TEXT NOT NULL DEFAULT 'image/jpeg',
    bytes           INTEGER NOT NULL DEFAULT 0,
    width           INTEGER,
    height          INTEGER,
    path            TEXT NOT NULL,
    ocr_text        TEXT,
    vision_summary  TEXT,
    created_at      INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS message_media (
    message_id  INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    media_id    INTEGER NOT NULL REFERENCES media(id) ON DELETE CASCADE,
    ordinal     INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (message_id, media_id)
);

CREATE TABLE IF NOT EXISTS groups (
    id        INTEGER PRIMARY KEY AUTOINCREMENT,
    platform  TEXT NOT NULL,
    group_id  TEXT NOT NULL,
    name      TEXT,
    enabled   INTEGER NOT NULL DEFAULT 1,
    UNIQUE (platform, group_id)
);

CREATE TABLE IF NOT EXISTS rules (
    id        INTEGER PRIMARY KEY AUTOINCREMENT,
    kind      TEXT NOT NULL,
    pattern   TEXT NOT NULL DEFAULT '',
    action    TEXT NOT NULL DEFAULT 'include',
    priority  INTEGER NOT NULL DEFAULT 100,
    enabled   INTEGER NOT NULL DEFAULT 1
);

CREATE TABLE IF NOT EXISTS important (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    message_id  INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    score       REAL NOT NULL DEFAULT 0,
    category    TEXT NOT NULL DEFAULT '',
    summary     TEXT NOT NULL DEFAULT '',
    action      TEXT,
    deadline    TEXT,
    notified    INTEGER NOT NULL DEFAULT 0,
    created_at  INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_important_created ON important (created_at DESC);

CREATE TABLE IF NOT EXISTS pushes (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    kind        TEXT NOT NULL,
    payload     TEXT NOT NULL DEFAULT '',
    status      TEXT NOT NULL DEFAULT 'pending',
    retry       INTEGER NOT NULL DEFAULT 0,
    created_at  INTEGER NOT NULL,
    sent_at     INTEGER
);
CREATE INDEX IF NOT EXISTS idx_pushes_status ON pushes (status, created_at);

CREATE TABLE IF NOT EXISTS conversations (
    id        INTEGER PRIMARY KEY AUTOINCREMENT,
    conv_key  TEXT NOT NULL,
    role      TEXT NOT NULL,
    content   TEXT NOT NULL,
    ts        INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_conv_key_ts ON conversations (conv_key, ts DESC);

CREATE TABLE IF NOT EXISTS collectors (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    name       TEXT NOT NULL UNIQUE,
    platform   TEXT NOT NULL DEFAULT 'wechat',
    last_seen  INTEGER NOT NULL DEFAULT 0,
    version    TEXT
);

CREATE TABLE IF NOT EXISTS settings (
    key    TEXT PRIMARY KEY,
    value  TEXT NOT NULL
);
