-- 出站审计：每一次主动发出的消息都留痕，便于核对推送是否真的送达。
CREATE TABLE IF NOT EXISTS outbound (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    kind       TEXT NOT NULL,
    target     TEXT NOT NULL,
    text       TEXT NOT NULL,
    status     TEXT NOT NULL,
    error      TEXT,
    created_at INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_outbound_created ON outbound (created_at DESC);
