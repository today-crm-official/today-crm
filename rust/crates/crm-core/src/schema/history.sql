-- История этапов: строка на каждое попадание сделки в этап. Пишут триггеры, поэтому неважно, каким путём этап сменили.
CREATE TABLE IF NOT EXISTS deal_stage_history (
  id INTEGER PRIMARY KEY,
  deal_id INTEGER NOT NULL REFERENCES deals(id) ON DELETE CASCADE,
  from_pipeline_id INTEGER, from_stage_id INTEGER, from_stage_name TEXT,
  to_pipeline_id INTEGER NOT NULL, to_stage_id INTEGER NOT NULL, to_stage_name TEXT NOT NULL,
  user_id INTEGER REFERENCES users(id) ON DELETE SET NULL,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE INDEX IF NOT EXISTS idx_stage_history_deal ON deal_stage_history(deal_id, id);
CREATE INDEX IF NOT EXISTS idx_stage_history_time ON deal_stage_history(created_at);
CREATE INDEX IF NOT EXISTS idx_stage_history_to ON deal_stage_history(to_stage_id, created_at);
CREATE TRIGGER IF NOT EXISTS trg_deal_stage_insert AFTER INSERT ON deals BEGIN
  INSERT INTO deal_stage_history (deal_id,to_pipeline_id,to_stage_id,to_stage_name,user_id,created_at)
  SELECT NEW.id, s.pipeline_id, s.id, s.name, crm_actor(), NEW.created_at FROM stages s WHERE s.id=NEW.stage_id;
END;
CREATE TRIGGER IF NOT EXISTS trg_deal_stage_update AFTER UPDATE OF stage_id ON deals WHEN OLD.stage_id IS NOT NEW.stage_id BEGIN
  INSERT INTO deal_stage_history (deal_id,from_pipeline_id,from_stage_id,from_stage_name,to_pipeline_id,to_stage_id,to_stage_name,user_id)
  SELECT NEW.id, o.pipeline_id, o.id, o.name, n.pipeline_id, n.id, n.name, crm_actor()
  FROM stages n LEFT JOIN stages o ON o.id=OLD.stage_id WHERE n.id=NEW.stage_id;
END;
