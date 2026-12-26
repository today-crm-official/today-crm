-- Роли. Номер новой роли выдаёт next_role (schema/roles.rs): номер удалённой роли занят её историей.
CREATE TABLE IF NOT EXISTS roles (
  id INTEGER PRIMARY KEY,
  name TEXT NOT NULL UNIQUE,
  kind TEXT NOT NULL CHECK(kind IN ('owner','staff','guest')),
  builtin TEXT,
  rights_json TEXT NOT NULL DEFAULT '[]',
  deal_scope TEXT NOT NULL DEFAULT 'own' CHECK(deal_scope IN ('all','group','own')),
  pipeline_scope TEXT NOT NULL DEFAULT 'all' CHECK(pipeline_scope IN ('all','assigned')),
  updated_at INTEGER NOT NULL
);
