-- Планы загрузки таблиц. Строки плана — персональные данные, их удаляют после применения или по сроку.
-- Индексы ниже нужны поиску «того же человека»: без них загрузка перебирала бы контакты на каждую строку. Почта —
-- на встроенном lower(): своя функция в индексе сломала бы скрипты, которые открывают базу без сервера.
CREATE TABLE IF NOT EXISTS import_plans (
  id INTEGER PRIMARY KEY,
  user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  kind TEXT NOT NULL CHECK(kind IN ('new_deals','update_deals')),
  settings_json TEXT NOT NULL,
  columns_json TEXT NOT NULL DEFAULT '[]',
  status TEXT NOT NULL DEFAULT 'collecting'
    CHECK(status IN ('collecting','computing','ready','blocked','applying','applied','failed')),
  rows_count INTEGER NOT NULL DEFAULT 0,
  rows_bytes INTEGER NOT NULL DEFAULT 0,
  summary_json TEXT,
  result_json TEXT,
  created_at INTEGER NOT NULL,
  expires_at INTEGER NOT NULL,
  applied_at INTEGER
);
CREATE INDEX IF NOT EXISTS idx_import_plans_user ON import_plans(user_id, status);
CREATE INDEX IF NOT EXISTS idx_import_plans_expires ON import_plans(expires_at);
CREATE TABLE IF NOT EXISTS import_plan_rows (
  plan_id INTEGER NOT NULL REFERENCES import_plans(id) ON DELETE CASCADE,
  seq INTEGER NOT NULL,
  row_json TEXT NOT NULL,
  PRIMARY KEY(plan_id, seq)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS idx_contacts_phone ON contacts(phone);
CREATE INDEX IF NOT EXISTS idx_contacts_work_phone ON contacts(work_phone);
CREATE INDEX IF NOT EXISTS idx_contacts_email_lower ON contacts(lower(email));
CREATE INDEX IF NOT EXISTS idx_custom_values_value ON custom_field_values(field_id, value);
