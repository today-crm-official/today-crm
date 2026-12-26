-- Автор сделки и автор последней правки. Столбцы появляются после истории: старым сделкам авторов дают её строки.
CREATE TRIGGER IF NOT EXISTS trg_deal_created_by AFTER INSERT ON deals BEGIN
  UPDATE deals SET created_by=COALESCE(NEW.created_by,crm_actor()), updated_by=COALESCE(NEW.updated_by,crm_actor()) WHERE id=NEW.id;
END;
CREATE TRIGGER IF NOT EXISTS trg_deal_updated_by AFTER UPDATE OF updated_at ON deals BEGIN
  UPDATE deals SET updated_by=crm_actor() WHERE id=NEW.id AND crm_actor() IS NOT NULL;
END;
