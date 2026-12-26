-- user_pipelines: назначенные воронки хранятся у сотрудника, роль одна на всех.
-- invites: в базе только sha256 токена; access_json хранит срок, как его прислали, он считается при принятии.
-- Индексы по владельцу нужны спискам «своё» (сделки, задачи, контакты и компании без «Базы»).
CREATE TABLE IF NOT EXISTS user_pipelines (
  user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  pipeline_id INTEGER NOT NULL REFERENCES pipelines(id) ON DELETE CASCADE,
  PRIMARY KEY (user_id, pipeline_id)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS invites (
  id INTEGER PRIMARY KEY,
  token_hash TEXT NOT NULL UNIQUE,
  role_id INTEGER NOT NULL REFERENCES roles(id),
  pipeline_ids_json TEXT NOT NULL,
  access_json TEXT NOT NULL,
  note TEXT NOT NULL DEFAULT '',
  created_by INTEGER REFERENCES users(id) ON DELETE SET NULL,
  created_at INTEGER NOT NULL,
  expires_at INTEGER NOT NULL,
  accepted_at INTEGER,
  user_id INTEGER REFERENCES users(id) ON DELETE SET NULL,
  revoked_at INTEGER
);

CREATE INDEX IF NOT EXISTS idx_api_keys_user ON api_keys(user_id, revoked_at);
CREATE INDEX IF NOT EXISTS idx_deals_owner_live ON deals(owner_id, deleted_at);
CREATE INDEX IF NOT EXISTS idx_tasks_owner_live ON tasks(owner_id, deleted_at, completed_at);
CREATE INDEX IF NOT EXISTS idx_contacts_owner_live ON contacts(owner_id, deleted_at);
CREATE INDEX IF NOT EXISTS idx_companies_owner_live ON companies(owner_id, deleted_at);
CREATE INDEX IF NOT EXISTS idx_access_activity_target ON access_activity(target_type, target_id, created_at);
CREATE INDEX IF NOT EXISTS idx_invites_role ON invites(role_id);
