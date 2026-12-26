-- Правила этапов, роли этапов в отчётах, отмена действий и слияние дублей.
CREATE TABLE IF NOT EXISTS stage_triggers (
  id INTEGER PRIMARY KEY,
  stage_id INTEGER NOT NULL REFERENCES stages(id) ON DELETE CASCADE,
  event TEXT NOT NULL DEFAULT 'enter' CHECK(event IN ('enter','idle')),
  idle_days INTEGER NOT NULL DEFAULT 0 CHECK(idle_days BETWEEN 0 AND 365),
  action TEXT NOT NULL DEFAULT 'task' CHECK(action IN ('task','tag','owner','stage')),
  config_json TEXT NOT NULL DEFAULT '{}',
  position INTEGER NOT NULL DEFAULT 0,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE INDEX IF NOT EXISTS idx_stage_triggers_stage ON stage_triggers(stage_id, position, id);
CREATE TABLE IF NOT EXISTS stage_trigger_runs (
  trigger_id INTEGER NOT NULL REFERENCES stage_triggers(id) ON DELETE CASCADE,
  deal_id INTEGER NOT NULL REFERENCES deals(id) ON DELETE CASCADE,
  fired_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE INDEX IF NOT EXISTS idx_trigger_runs ON stage_trigger_runs(trigger_id, deal_id, fired_at);

CREATE TABLE IF NOT EXISTS report_stage_roles (
stage_id INTEGER PRIMARY KEY REFERENCES stages(id) ON DELETE CASCADE,
role TEXT NOT NULL CHECK(role IN ('first_touch','ping','replied','proposal','meeting')));

CREATE TABLE IF NOT EXISTS undo_actions (
  token TEXT PRIMARY KEY,
  user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  label TEXT NOT NULL,
  changes_json TEXT NOT NULL,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  used_at TEXT
);

CREATE TABLE IF NOT EXISTS entity_merges (
  id INTEGER PRIMARY KEY,
  kind TEXT NOT NULL CHECK(kind IN ('contact','company')),
  target_id INTEGER NOT NULL,
  source_ids_json TEXT NOT NULL,
  label TEXT NOT NULL,
  snapshot_json TEXT NOT NULL,
  user_id INTEGER REFERENCES users(id) ON DELETE SET NULL,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  undone_at TEXT,
  undone_by INTEGER REFERENCES users(id) ON DELETE SET NULL
);
CREATE INDEX IF NOT EXISTS idx_entity_merges_kind ON entity_merges(kind, id);
CREATE TABLE IF NOT EXISTS duplicate_dismissals (
  kind TEXT NOT NULL CHECK(kind IN ('contact','company')),
  a_id INTEGER NOT NULL,
  b_id INTEGER NOT NULL,
  user_id INTEGER REFERENCES users(id) ON DELETE SET NULL,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  PRIMARY KEY (kind, a_id, b_id)
);
