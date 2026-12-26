-- Поиск заявок в «Диалогах»: только слова и номера, без копии текста. Триггеры обходятся без своих функций.
CREATE VIRTUAL TABLE chat_leads_fts USING fts5(title,contact_name,company_name,
  content='',contentless_delete=1);
INSERT INTO chat_leads_fts(rowid,title,contact_name,company_name) SELECT id,replace(replace(title,'ё','е'),'Ё','Е'),replace(replace(contact_name,'ё','е'),'Ё','Е'),replace(replace(company_name,'ё','е'),'Ё','Е') FROM inbox_leads;
CREATE TRIGGER chat_leads_insert AFTER INSERT ON inbox_leads BEGIN INSERT INTO chat_leads_fts(rowid,title,contact_name,company_name) VALUES (NEW.id,replace(replace(NEW.title,'ё','е'),'Ё','Е'),replace(replace(NEW.contact_name,'ё','е'),'Ё','Е'),replace(replace(NEW.company_name,'ё','е'),'Ё','Е')); END;
CREATE TRIGGER chat_leads_update AFTER UPDATE OF title,contact_name,company_name ON inbox_leads
  BEGIN DELETE FROM chat_leads_fts WHERE rowid=OLD.id; INSERT INTO chat_leads_fts(rowid,title,contact_name,company_name) VALUES (NEW.id,replace(replace(NEW.title,'ё','е'),'Ё','Е'),replace(replace(NEW.contact_name,'ё','е'),'Ё','Е'),replace(replace(NEW.company_name,'ё','е'),'Ё','Е')); END;
CREATE TRIGGER chat_leads_delete AFTER DELETE ON inbox_leads BEGIN DELETE FROM chat_leads_fts WHERE rowid=OLD.id; END;
