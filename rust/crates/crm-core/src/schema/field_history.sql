-- История полей сделки. Тихая загрузка (crm_quiet) её не пишет.
CREATE TABLE IF NOT EXISTS deal_field_history (
  id INTEGER PRIMARY KEY,
  deal_id INTEGER NOT NULL REFERENCES deals(id) ON DELETE CASCADE,
  field TEXT NOT NULL,
  old_value TEXT,
  new_value TEXT,
  user_id INTEGER REFERENCES users(id) ON DELETE SET NULL,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE INDEX IF NOT EXISTS idx_field_history_deal ON deal_field_history(deal_id, id);
CREATE INDEX IF NOT EXISTS idx_field_history_time ON deal_field_history(created_at);
CREATE TRIGGER IF NOT EXISTS trg_deal_field_price AFTER UPDATE OF price ON deals
  WHEN OLD.price IS NOT NEW.price AND crm_quiet()=0 BEGIN
  INSERT INTO deal_field_history (deal_id,field,old_value,new_value,user_id) VALUES (NEW.id,'price',OLD.price,NEW.price,crm_actor());
END;
CREATE TRIGGER IF NOT EXISTS trg_deal_field_responsible AFTER UPDATE OF owner_id ON deals
  WHEN OLD.owner_id IS NOT NEW.owner_id AND crm_quiet()=0 BEGIN
  INSERT INTO deal_field_history (deal_id,field,old_value,new_value,user_id) VALUES (NEW.id,'responsible',OLD.owner_id,NEW.owner_id,crm_actor());
END;
CREATE TRIGGER IF NOT EXISTS trg_deal_field_name AFTER UPDATE OF name ON deals
  WHEN OLD.name IS NOT NEW.name AND crm_quiet()=0 BEGIN
  INSERT INTO deal_field_history (deal_id,field,old_value,new_value,user_id) VALUES (NEW.id,'name',OLD.name,NEW.name,crm_actor());
END;
CREATE TRIGGER IF NOT EXISTS trg_deal_field_tags AFTER UPDATE OF tags ON deals
  WHEN OLD.tags IS NOT NEW.tags AND crm_quiet()=0 BEGIN
  INSERT INTO deal_field_history (deal_id,field,old_value,new_value,user_id) VALUES (NEW.id,'tags',OLD.tags,NEW.tags,crm_actor());
END;
CREATE TRIGGER IF NOT EXISTS trg_deal_field_loss_reason AFTER UPDATE OF loss_reason ON deals
  WHEN OLD.loss_reason IS NOT NEW.loss_reason AND crm_quiet()=0 BEGIN
  INSERT INTO deal_field_history (deal_id,field,old_value,new_value,user_id) VALUES (NEW.id,'loss_reason',OLD.loss_reason,NEW.loss_reason,crm_actor());
END;
CREATE TRIGGER IF NOT EXISTS trg_deal_field_contact AFTER UPDATE OF contact_id ON deals
  WHEN OLD.contact_id IS NOT NEW.contact_id AND crm_quiet()=0 BEGIN
  INSERT INTO deal_field_history (deal_id,field,old_value,new_value,user_id) VALUES (NEW.id,'contact',OLD.contact_id,NEW.contact_id,crm_actor());
END;
CREATE TRIGGER IF NOT EXISTS trg_deal_field_company AFTER UPDATE OF company_id ON deals
  WHEN OLD.company_id IS NOT NEW.company_id AND crm_quiet()=0 BEGIN
  INSERT INTO deal_field_history (deal_id,field,old_value,new_value,user_id) VALUES (NEW.id,'company',OLD.company_id,NEW.company_id,crm_actor());
END;
CREATE TRIGGER IF NOT EXISTS trg_deal_field_deleted AFTER UPDATE OF deleted_at ON deals
  WHEN OLD.deleted_at IS NOT NEW.deleted_at AND crm_quiet()=0 BEGIN
  INSERT INTO deal_field_history (deal_id,field,old_value,new_value,user_id) VALUES (NEW.id,'deleted',OLD.deleted_at,NEW.deleted_at,crm_actor());
END;
CREATE TRIGGER IF NOT EXISTS trg_deal_custom_insert AFTER INSERT ON custom_field_values
  WHEN NEW.value<>'' AND crm_quiet()=0 AND (SELECT entity_type FROM custom_fields WHERE id=NEW.field_id)='deal'
    AND (SELECT created_at FROM deals WHERE id=NEW.entity_id) < CURRENT_TIMESTAMP BEGIN
  INSERT INTO deal_field_history (deal_id,field,old_value,new_value,user_id) VALUES (NEW.entity_id,'custom:'||NEW.field_id,NULL,NEW.value,crm_actor());
END;
CREATE TRIGGER IF NOT EXISTS trg_deal_custom_update AFTER UPDATE OF value ON custom_field_values
  WHEN OLD.value IS NOT NEW.value AND crm_quiet()=0 AND (SELECT entity_type FROM custom_fields WHERE id=NEW.field_id)='deal'
    AND EXISTS (SELECT 1 FROM deals WHERE id=NEW.entity_id) BEGIN
  INSERT INTO deal_field_history (deal_id,field,old_value,new_value,user_id) VALUES (NEW.entity_id,'custom:'||NEW.field_id,OLD.value,NEW.value,crm_actor());
END;
CREATE TRIGGER IF NOT EXISTS trg_deal_custom_delete AFTER DELETE ON custom_field_values
  WHEN OLD.value<>'' AND crm_quiet()=0 AND (SELECT entity_type FROM custom_fields WHERE id=OLD.field_id)='deal'
    AND EXISTS (SELECT 1 FROM deals WHERE id=OLD.entity_id) BEGIN
  INSERT INTO deal_field_history (deal_id,field,old_value,new_value,user_id) VALUES (OLD.entity_id,'custom:'||OLD.field_id,OLD.value,NULL,crm_actor());
END;
