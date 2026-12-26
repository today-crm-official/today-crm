-- Переезд из другой CRM: задания и карта «номер там → номер здесь».
CREATE TABLE IF NOT EXISTS migration_jobs (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  owner_id INTEGER,
  account_url TEXT NOT NULL DEFAULT '',
  account_name TEXT NOT NULL DEFAULT '',
  token TEXT,
  status TEXT NOT NULL DEFAULT 'connected' CHECK(status IN ('connected','exporting','planned','loading','done','paused_auth','failed','failed_export','cancelled')),
  settings_json TEXT NOT NULL DEFAULT '{}',
  progress_json TEXT NOT NULL DEFAULT '{}',
  report_json TEXT NOT NULL DEFAULT '{}',
  error TEXT NOT NULL DEFAULT '',
  created_at TEXT NOT NULL DEFAULT (datetime('now')),
  exported_at TEXT,
  finished_at TEXT,
  seen_at TEXT,
  updated_at TEXT NOT NULL DEFAULT (datetime('now'))
);
CREATE TABLE IF NOT EXISTS migration_map (
  kind TEXT NOT NULL CHECK(kind IN ('user','stage','field','company','contact','deal','note','task')),
  src_id TEXT NOT NULL,
  crm_id INTEGER NOT NULL,
  job_id INTEGER,
  merged INTEGER NOT NULL DEFAULT 0,
  reason TEXT,
  PRIMARY KEY (kind, src_id)
);
CREATE TABLE IF NOT EXISTS migration_merges (
  job_id INTEGER NOT NULL,
  kind TEXT NOT NULL,
  crm_id INTEGER NOT NULL,
  src_ids_json TEXT NOT NULL DEFAULT '[]',
  reason TEXT,
  added_json TEXT NOT NULL DEFAULT '{}'
);
CREATE INDEX IF NOT EXISTS idx_migration_merges_job ON migration_merges(job_id);
-- записи ОМА, склеенные в одну карточку CRM в этом задании (load-people.js, MERGE_SRC_SQL): без индекса запрос
-- перебирал все строки вида (8,8 мс на 150 000 контактов на машине разработчика, ×13 на боевом) на каждую склеенную карточку
CREATE INDEX IF NOT EXISTS idx_migration_map_crm ON migration_map(kind, crm_id, job_id);
