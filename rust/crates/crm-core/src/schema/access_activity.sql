-- Журнал ролей, сотрудников и приглашений. Имя записи хранится на момент действия: удалённая роль остаётся под своим.
CREATE TABLE IF NOT EXISTS access_activity (
  id INTEGER PRIMARY KEY,
  target_type TEXT NOT NULL CHECK(target_type IN ('role','user','invite')),
  target_id INTEGER NOT NULL,
  target_name TEXT NOT NULL DEFAULT '',
  user_id INTEGER REFERENCES users(id) ON DELETE SET NULL,
  event TEXT NOT NULL,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
