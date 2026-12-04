-- 0006_persona.sql
-- 角色卡：字段与语义对齐 AstrBot Persona，实现独立。

CREATE TABLE IF NOT EXISTS persona_folders (
  folder_id   TEXT PRIMARY KEY,
  name        TEXT NOT NULL,
  parent_id   TEXT REFERENCES persona_folders(folder_id) ON DELETE SET NULL,
  description TEXT,
  sort_order  INTEGER NOT NULL DEFAULT 0,
  created_at  INTEGER NOT NULL,
  updated_at  INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS personas (
  persona_id           TEXT PRIMARY KEY,
  name                 TEXT NOT NULL DEFAULT '',
  system_prompt        TEXT NOT NULL,
  begin_dialogs        TEXT NOT NULL DEFAULT '[]',
  tools                TEXT,
  skills               TEXT,
  custom_error_message TEXT,
  folder_id            TEXT REFERENCES persona_folders(folder_id) ON DELETE SET NULL,
  sort_order           INTEGER NOT NULL DEFAULT 0,
  created_at           INTEGER NOT NULL,
  updated_at           INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_personas_folder ON personas (folder_id, sort_order);

CREATE TABLE IF NOT EXISTS persona_bindings (
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  persona_id TEXT NOT NULL REFERENCES personas(persona_id) ON DELETE CASCADE,
  scope      TEXT NOT NULL,
  target     TEXT NOT NULL DEFAULT '',
  priority   INTEGER NOT NULL DEFAULT 0,
  created_at INTEGER NOT NULL,
  UNIQUE (scope, target)
);
CREATE INDEX IF NOT EXISTS idx_bindings_persona ON persona_bindings (persona_id);
