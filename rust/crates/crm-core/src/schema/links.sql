-- Подключения телефонии, мессенджеров и почты. channel_peers помнит, какой контакт стоит за ником без номера телефона.
CREATE TABLE IF NOT EXISTS integration_links (
  id INTEGER PRIMARY KEY,
  name TEXT NOT NULL,
  kind TEXT NOT NULL CHECK(kind IN ('telephony','messaging','mail')),
  channels_json TEXT NOT NULL DEFAULT '[]',
  pipeline_id INTEGER REFERENCES pipelines(id) ON DELETE SET NULL,
  missed_task INTEGER NOT NULL DEFAULT 1 CHECK(missed_task IN (0,1)),
  webhook_endpoint_id INTEGER REFERENCES webhook_endpoints(id) ON DELETE SET NULL,
  api_key_id INTEGER REFERENCES api_keys(id) ON DELETE SET NULL,
  active INTEGER NOT NULL DEFAULT 1 CHECK(active IN (0,1)),
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  mailbox TEXT,
  mail_personal INTEGER NOT NULL DEFAULT 0 CHECK(mail_personal IN (0,1)),
  mail_owner_id INTEGER REFERENCES users(id) ON DELETE SET NULL,
  mail_inbox INTEGER NOT NULL DEFAULT 1 CHECK(mail_inbox IN (0,1))
);
CREATE TABLE IF NOT EXISTS messenger_senders (
  integration_id INTEGER NOT NULL REFERENCES integration_links(id) ON DELETE CASCADE,
  user_id INTEGER NOT NULL REFERENCES users(id),
  PRIMARY KEY(integration_id,user_id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS idx_messenger_senders_user ON messenger_senders(user_id);
CREATE TABLE IF NOT EXISTS messenger_daily (
  integration_id INTEGER NOT NULL REFERENCES integration_links(id) ON DELETE CASCADE,
  day TEXT NOT NULL,
  sent INTEGER NOT NULL,
  PRIMARY KEY(integration_id,day)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS channel_peers (
  integration_id INTEGER NOT NULL REFERENCES integration_links(id) ON DELETE CASCADE,
  channel TEXT NOT NULL,
  peer TEXT NOT NULL,
  contact_id INTEGER NOT NULL REFERENCES contacts(id) ON DELETE CASCADE,
  PRIMARY KEY(integration_id, channel, peer)
);
-- собеседник контакта в канале («Написать» контакту) и удаление контакта (каскад) — по индексу
CREATE INDEX IF NOT EXISTS idx_channel_peers_contact ON channel_peers(contact_id);
