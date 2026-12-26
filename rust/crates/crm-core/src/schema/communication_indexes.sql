-- idx_deal_communications_external не даёт повтору события завести дубль. Частичные индексы reply и link нужны внешним
-- ключам: без них удаление одной строки ленты перебирало бы всю таблицу.
CREATE UNIQUE INDEX IF NOT EXISTS idx_deal_communications_external ON deal_communications(integration_id, external_id)
  WHERE external_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_deal_communications_deal ON deal_communications(deal_id, id);
CREATE INDEX IF NOT EXISTS idx_deal_communications_contact ON deal_communications(contact_id, created_at);
CREATE INDEX IF NOT EXISTS idx_deal_communications_inbox ON deal_communications(inbox_lead_id);
CREATE INDEX IF NOT EXISTS idx_deal_communications_unseen ON deal_communications(deal_id)
  WHERE direction='incoming' AND seen_at IS NULL;
CREATE INDEX IF NOT EXISTS idx_deal_communications_created ON deal_communications(created_at);
CREATE INDEX IF NOT EXISTS idx_deal_communications_conv ON deal_communications(deal_id, conv_key, id);
CREATE INDEX IF NOT EXISTS idx_deal_communications_reply ON deal_communications(reply_to_id)
  WHERE reply_to_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_deal_communications_link ON deal_communications(integration_id)
  WHERE integration_id IS NOT NULL;
