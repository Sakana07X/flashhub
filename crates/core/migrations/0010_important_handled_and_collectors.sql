-- 0010_important_handled_and_collectors.sql
ALTER TABLE important ADD COLUMN handled INTEGER NOT NULL DEFAULT 0;
ALTER TABLE important ADD COLUMN handled_at INTEGER;
CREATE INDEX IF NOT EXISTS idx_important_cat_created ON important (category, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_important_handled ON important (handled, created_at DESC);
ALTER TABLE collectors ADD COLUMN status TEXT NOT NULL DEFAULT 'online';
ALTER TABLE collectors ADD COLUMN meta TEXT;
