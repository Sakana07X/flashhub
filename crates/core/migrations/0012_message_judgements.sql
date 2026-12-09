-- 0012_message_judgements.sql
CREATE TABLE IF NOT EXISTS message_judgements (
    message_id  INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
    important   INTEGER NOT NULL DEFAULT 0,
    score       REAL NOT NULL DEFAULT 0,
    category    TEXT NOT NULL DEFAULT '',
    judged_at   INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_msg_judgements_at ON message_judgements (judged_at DESC);
