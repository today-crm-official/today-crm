-- Основа базы: таблицы, индексы и триггеры вебхуков. Выполняется при каждом запуске, поэтому везде IF NOT EXISTS.
-- Существующую таблицу этот файл не меняет: новый столбец дописывается в schema.rs, чтобы его получила и старая база.
-- Сотрудники, вход и личные настройки
CREATE TABLE IF NOT EXISTS users (
  id INTEGER PRIMARY KEY,
  name TEXT NOT NULL,
  email TEXT NOT NULL UNIQUE,
  password_hash TEXT NOT NULL,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE TABLE IF NOT EXISTS user_groups (
  id INTEGER PRIMARY KEY,
  name TEXT NOT NULL UNIQUE,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE TABLE IF NOT EXISTS app_settings (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS sessions (
  token_hash TEXT PRIMARY KEY,
  user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  expires_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS deal_list_columns (
  user_id INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
  columns_json TEXT NOT NULL
);
-- «Отчёты» у пользователя: последние фильтры каждой вкладки и сохранённые отчёты («Мои отчёты»)
CREATE TABLE IF NOT EXISTS report_prefs (
  user_id INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
  state_json TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS saved_reports (
  id INTEGER PRIMARY KEY,
  user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  name TEXT NOT NULL,
  tab TEXT NOT NULL,
  filters_json TEXT NOT NULL,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  UNIQUE(user_id,name)
);
-- время в CRM: минуты UTC 'ГГГГ-ММ-ДД ЧЧ:ММ', когда вкладка открыта и человек в ней что-то делал
CREATE TABLE IF NOT EXISTS user_presence (
  user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  minute TEXT NOT NULL,
  PRIMARY KEY(user_id,minute)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS tag_colors (
  tag_key TEXT PRIMARY KEY,
  color TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS deal_saved_filters (
  id INTEGER PRIMARY KEY,
  user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  name TEXT NOT NULL,
  filter_json TEXT NOT NULL,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  UNIQUE(user_id,name)
);
CREATE TABLE IF NOT EXISTS entity_list_columns (
  user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  kind TEXT NOT NULL CHECK(kind IN ('contact','company','all')),
  columns_json TEXT NOT NULL,
  PRIMARY KEY(user_id,kind)
);

-- Воронки и этапы
CREATE TABLE IF NOT EXISTS pipelines (
  id INTEGER PRIMARY KEY,
  name TEXT NOT NULL,
  sort_order INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS deal_card_layouts (
  pipeline_id INTEGER PRIMARY KEY REFERENCES pipelines(id) ON DELETE CASCADE,
  fields_json TEXT NOT NULL,
  show_avatar INTEGER NOT NULL DEFAULT 1 CHECK(show_avatar IN (0,1))
);
CREATE TABLE IF NOT EXISTS stages (
  id INTEGER PRIMARY KEY,
  pipeline_id INTEGER NOT NULL REFERENCES pipelines(id) ON DELETE CASCADE,
  name TEXT NOT NULL,
  color TEXT NOT NULL DEFAULT '#dce7fb',
  sort_order INTEGER NOT NULL DEFAULT 0,
  kind TEXT NOT NULL DEFAULT 'active' CHECK(kind IN ('active','won','lost'))
);
CREATE TABLE IF NOT EXISTS stage_automations (
  stage_id INTEGER PRIMARY KEY REFERENCES stages(id) ON DELETE CASCADE,
  task_title TEXT NOT NULL,
  due_days INTEGER NOT NULL DEFAULT 0 CHECK(due_days BETWEEN 0 AND 365)
);

-- Компании, контакты, сделки
CREATE TABLE IF NOT EXISTS companies (
  id INTEGER PRIMARY KEY,
  name TEXT NOT NULL,
  owner_id INTEGER REFERENCES users(id) ON DELETE SET NULL,
  website TEXT NOT NULL DEFAULT '',
  address TEXT NOT NULL DEFAULT '',
  phone TEXT NOT NULL DEFAULT '',
  email TEXT NOT NULL DEFAULT '',
  notes TEXT NOT NULL DEFAULT '',
  tags TEXT NOT NULL DEFAULT '',
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  deleted_at TEXT
);
CREATE TABLE IF NOT EXISTS contacts (
  id INTEGER PRIMARY KEY,
  name TEXT NOT NULL,
  company_id INTEGER REFERENCES companies(id) ON DELETE SET NULL,
  owner_id INTEGER REFERENCES users(id) ON DELETE SET NULL,
  phone TEXT NOT NULL DEFAULT '',
  email TEXT NOT NULL DEFAULT '',
  position TEXT NOT NULL DEFAULT '',
  notes TEXT NOT NULL DEFAULT '',
  tags TEXT NOT NULL DEFAULT '',
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  deleted_at TEXT
);
CREATE TABLE IF NOT EXISTS deals (
  id INTEGER PRIMARY KEY,
  name TEXT NOT NULL,
  stage_id INTEGER NOT NULL REFERENCES stages(id),
  company_id INTEGER REFERENCES companies(id) ON DELETE SET NULL,
  contact_id INTEGER REFERENCES contacts(id) ON DELETE SET NULL,
  owner_id INTEGER REFERENCES users(id) ON DELETE SET NULL,
  price INTEGER NOT NULL DEFAULT 0,
  source TEXT NOT NULL DEFAULT '',
  tags TEXT NOT NULL DEFAULT '',
  description TEXT NOT NULL DEFAULT '',
  loss_reason TEXT NOT NULL DEFAULT '',
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  deleted_at TEXT
);
CREATE TABLE IF NOT EXISTS deal_contacts (
  deal_id INTEGER NOT NULL REFERENCES deals(id) ON DELETE CASCADE,
  contact_id INTEGER NOT NULL REFERENCES contacts(id) ON DELETE CASCADE,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  PRIMARY KEY(deal_id,contact_id)
);

-- Входящие заявки и веб-формы
CREATE TABLE IF NOT EXISTS inbox_leads (
  id INTEGER PRIMARY KEY,
  pipeline_id INTEGER NOT NULL REFERENCES pipelines(id),
  title TEXT NOT NULL,
  contact_name TEXT NOT NULL DEFAULT '',
  company_name TEXT NOT NULL DEFAULT '',
  phone TEXT NOT NULL DEFAULT '',
  email TEXT NOT NULL DEFAULT '',
  website TEXT NOT NULL DEFAULT '',
  source TEXT NOT NULL DEFAULT '',
  message TEXT NOT NULL DEFAULT '',
  status TEXT NOT NULL DEFAULT 'pending' CHECK(status IN ('pending','accepted','rejected')),
  deal_id INTEGER REFERENCES deals(id) ON DELETE SET NULL,
  created_by INTEGER REFERENCES users(id) ON DELETE SET NULL,
  resolved_by INTEGER REFERENCES users(id) ON DELETE SET NULL,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  resolved_at TEXT
);
CREATE TABLE IF NOT EXISTS lead_forms (
  id INTEGER PRIMARY KEY,
  pipeline_id INTEGER NOT NULL REFERENCES pipelines(id),
  title TEXT NOT NULL,
  token TEXT NOT NULL UNIQUE,
  active INTEGER NOT NULL DEFAULT 1 CHECK(active IN (0,1)),
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);

-- Интеграции: ключи API и вебхуки
CREATE TABLE IF NOT EXISTS api_keys (
  id INTEGER PRIMARY KEY,
  name TEXT NOT NULL,
  token_hash TEXT NOT NULL UNIQUE,
  prefix TEXT NOT NULL,
  scopes_json TEXT NOT NULL,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  last_used_at TEXT,
  revoked_at TEXT
);
CREATE TABLE IF NOT EXISTS api_idempotency (
  api_key_id INTEGER NOT NULL REFERENCES api_keys(id) ON DELETE CASCADE,
  idempotency_key TEXT NOT NULL,
  request_hash TEXT NOT NULL,
  lead_id INTEGER NOT NULL REFERENCES inbox_leads(id) ON DELETE CASCADE,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  PRIMARY KEY(api_key_id,idempotency_key)
);
CREATE TABLE IF NOT EXISTS webhook_endpoints (
  id INTEGER PRIMARY KEY,
  name TEXT NOT NULL,
  url TEXT NOT NULL,
  secret TEXT NOT NULL,
  events_json TEXT NOT NULL,
  active INTEGER NOT NULL DEFAULT 1 CHECK(active IN (0,1)),
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE TABLE IF NOT EXISTS webhook_events (
  id INTEGER PRIMARY KEY,
  event_type TEXT NOT NULL,
  payload_json TEXT NOT NULL,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE TABLE IF NOT EXISTS webhook_deliveries (
  id INTEGER PRIMARY KEY,
  endpoint_id INTEGER NOT NULL REFERENCES webhook_endpoints(id) ON DELETE CASCADE,
  event_id INTEGER NOT NULL REFERENCES webhook_events(id) ON DELETE CASCADE,
  status TEXT NOT NULL DEFAULT 'pending' CHECK(status IN ('pending','delivered','failed')),
  attempts INTEGER NOT NULL DEFAULT 0,
  next_attempt_at INTEGER NOT NULL DEFAULT 0,
  locked_until INTEGER,
  response_status INTEGER,
  last_error TEXT NOT NULL DEFAULT '',
  delivered_at TEXT,
  UNIQUE(endpoint_id,event_id)
);

-- Задачи, примечания, коммуникации, история
CREATE TABLE IF NOT EXISTS tasks (
  id INTEGER PRIMARY KEY,
  title TEXT NOT NULL,
  task_type TEXT NOT NULL DEFAULT 'Связаться',
  due_at TEXT,
  completed_at TEXT,
  completion_result TEXT NOT NULL DEFAULT '',
  deal_id INTEGER REFERENCES deals(id) ON DELETE CASCADE,
  contact_id INTEGER REFERENCES contacts(id) ON DELETE CASCADE,
  company_id INTEGER REFERENCES companies(id) ON DELETE CASCADE,
  owner_id INTEGER REFERENCES users(id) ON DELETE SET NULL,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
-- чек-лист задачи: пункт по порядку, отметка «сделано» с датой и автором.
-- Задача удаляется мягко (tasks.deleted_at), пункты остаются и возвращаются из корзины вместе с ней
CREATE TABLE IF NOT EXISTS task_checklist_items (
  id INTEGER PRIMARY KEY,
  task_id INTEGER NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
  text TEXT NOT NULL,
  sort_order INTEGER NOT NULL,
  done_at TEXT,
  done_by INTEGER REFERENCES users(id) ON DELETE SET NULL,
  created_by INTEGER REFERENCES users(id) ON DELETE SET NULL,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE TABLE IF NOT EXISTS notes (
  id INTEGER PRIMARY KEY,
  deal_id INTEGER NOT NULL REFERENCES deals(id) ON DELETE CASCADE,
  user_id INTEGER REFERENCES users(id) ON DELETE SET NULL,
  body TEXT NOT NULL,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
-- прежний вид таблицы: обновление пересобирает её (schema/comms.rs): deal_id необязателен, колонки звонков и переписки из подключений
CREATE TABLE IF NOT EXISTS deal_communications (
  id INTEGER PRIMARY KEY,
  deal_id INTEGER NOT NULL REFERENCES deals(id) ON DELETE CASCADE,
  user_id INTEGER REFERENCES users(id) ON DELETE SET NULL,
  kind TEXT NOT NULL CHECK(kind IN ('call','email','message')),
  direction TEXT NOT NULL CHECK(direction IN ('incoming','outgoing')),
  subject TEXT NOT NULL DEFAULT '',
  body TEXT NOT NULL,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE TABLE IF NOT EXISTS entity_notes (
  id INTEGER PRIMARY KEY,
  entity_type TEXT NOT NULL CHECK(entity_type IN ('contact','company')),
  entity_id INTEGER NOT NULL,
  user_id INTEGER REFERENCES users(id) ON DELETE SET NULL,
  body TEXT NOT NULL,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE TABLE IF NOT EXISTS entity_activity (
  id INTEGER PRIMARY KEY,
  entity_type TEXT NOT NULL CHECK(entity_type IN ('contact','company')),
  entity_id INTEGER NOT NULL,
  user_id INTEGER REFERENCES users(id) ON DELETE SET NULL,
  event TEXT NOT NULL,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE TABLE IF NOT EXISTS activity (
  id INTEGER PRIMARY KEY,
  deal_id INTEGER REFERENCES deals(id) ON DELETE CASCADE,
  user_id INTEGER REFERENCES users(id) ON DELETE SET NULL,
  event TEXT NOT NULL,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);

-- Свои поля и файлы
CREATE TABLE IF NOT EXISTS custom_fields (
  id INTEGER PRIMARY KEY,
  entity_type TEXT NOT NULL CHECK(entity_type IN ('deal','contact','company')),
  name TEXT NOT NULL,
  field_type TEXT NOT NULL CHECK(field_type IN ('text','number','date','url','select')),
  options_json TEXT NOT NULL DEFAULT '[]',
  sort_order INTEGER NOT NULL DEFAULT 0,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE TABLE IF NOT EXISTS custom_field_values (
  field_id INTEGER NOT NULL REFERENCES custom_fields(id) ON DELETE CASCADE,
  entity_id INTEGER NOT NULL,
  value TEXT NOT NULL DEFAULT '',
  PRIMARY KEY(field_id,entity_id)
);
CREATE TABLE IF NOT EXISTS attachments (
  id INTEGER PRIMARY KEY,
  entity_type TEXT NOT NULL CHECK(entity_type IN ('deal','contact','company')),
  entity_id INTEGER NOT NULL,
  user_id INTEGER REFERENCES users(id) ON DELETE SET NULL,
  filename TEXT NOT NULL,
  mime_type TEXT NOT NULL,
  byte_size INTEGER NOT NULL,
  stored_name TEXT NOT NULL UNIQUE,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);

CREATE INDEX IF NOT EXISTS idx_deals_stage ON deals(stage_id);
CREATE INDEX IF NOT EXISTS idx_deals_contact_live ON deals(contact_id,deleted_at);
CREATE INDEX IF NOT EXISTS idx_deals_company_live ON deals(company_id,deleted_at);
CREATE INDEX IF NOT EXISTS idx_deal_contacts_contact ON deal_contacts(contact_id,deal_id);
CREATE INDEX IF NOT EXISTS idx_inbox_pipeline_status ON inbox_leads(pipeline_id,status,id);
CREATE INDEX IF NOT EXISTS idx_webhook_deliveries_due ON webhook_deliveries(status,next_attempt_at,locked_until);
CREATE INDEX IF NOT EXISTS idx_tasks_due ON tasks(due_at, completed_at);
CREATE INDEX IF NOT EXISTS idx_tasks_deal ON tasks(deal_id, completed_at);
CREATE INDEX IF NOT EXISTS idx_task_checklist_task ON task_checklist_items(task_id, sort_order);
CREATE INDEX IF NOT EXISTS idx_activity_deal ON activity(deal_id, created_at);
CREATE INDEX IF NOT EXISTS idx_activity_user ON activity(user_id, created_at);
CREATE INDEX IF NOT EXISTS idx_deal_communications ON deal_communications(deal_id, created_at);
CREATE INDEX IF NOT EXISTS idx_entity_notes ON entity_notes(entity_type, entity_id, created_at);
CREATE INDEX IF NOT EXISTS idx_entity_activity ON entity_activity(entity_type, entity_id, created_at);
CREATE INDEX IF NOT EXISTS idx_custom_fields_type ON custom_fields(entity_type, sort_order);
CREATE INDEX IF NOT EXISTS idx_attachments_entity ON attachments(entity_type, entity_id, created_at);
CREATE TRIGGER IF NOT EXISTS trg_webhook_delivery_enqueue AFTER INSERT ON webhook_events BEGIN
  INSERT INTO webhook_deliveries (endpoint_id,event_id)
  SELECT w.id,NEW.id FROM webhook_endpoints w WHERE w.active=1 AND EXISTS (SELECT 1 FROM json_each(w.events_json) WHERE value=NEW.event_type);
END;
CREATE TRIGGER IF NOT EXISTS trg_webhook_lead_created AFTER INSERT ON inbox_leads BEGIN
  INSERT INTO webhook_events (event_type,payload_json) VALUES ('lead.created',json_object('id',NEW.id,'pipeline_id',NEW.pipeline_id,'title',NEW.title,'contact_name',NEW.contact_name,'company_name',NEW.company_name,'phone',NEW.phone,'email',NEW.email,'source',NEW.source,'status',NEW.status));
END;
CREATE TRIGGER IF NOT EXISTS trg_webhook_deal_created AFTER INSERT ON deals BEGIN
  INSERT INTO webhook_events (event_type,payload_json) VALUES ('deal.created',json_object('id',NEW.id,'pipeline_id',(SELECT pipeline_id FROM stages WHERE id=NEW.stage_id),'stage_id',NEW.stage_id,'name',NEW.name,'price',NEW.price,'owner_id',NEW.owner_id,'source',NEW.source));
END;
CREATE TRIGGER IF NOT EXISTS trg_webhook_deal_stage_changed AFTER UPDATE OF stage_id ON deals WHEN OLD.stage_id<>NEW.stage_id BEGIN
  INSERT INTO webhook_events (event_type,payload_json) VALUES ('deal.stage_changed',json_object('id',NEW.id,'pipeline_id',(SELECT pipeline_id FROM stages WHERE id=NEW.stage_id),'previous_stage_id',OLD.stage_id,'stage_id',NEW.stage_id,'name',NEW.name,'price',NEW.price,'owner_id',NEW.owner_id));
END;
