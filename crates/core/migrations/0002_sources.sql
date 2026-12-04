-- 0002_sources.sql
-- 用 sources 取代旧的 groups：支持群聊/私聊两种来源，并带待确认状态。
DROP TABLE IF EXISTS groups;

CREATE TABLE IF NOT EXISTS sources (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    platform      TEXT NOT NULL,
    scope         TEXT NOT NULL,              -- group | private
    external_id   TEXT NOT NULL,              -- group_id 或 user_id
    name          TEXT,
    status        TEXT NOT NULL DEFAULT 'pending',  -- pending | enabled | ignored
    last_seen_at  INTEGER NOT NULL DEFAULT 0,
    message_count INTEGER NOT NULL DEFAULT 0,
    preview       TEXT,
    UNIQUE (platform, scope, external_id)
);
CREATE INDEX IF NOT EXISTS idx_sources_status ON sources (status, last_seen_at DESC);
