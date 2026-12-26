-- Диалоги до заявки и поиск по имени собеседника.
CREATE TABLE IF NOT EXISTS chat_rooms (
  id INTEGER PRIMARY KEY AUTOINCREMENT, conv_key TEXT NOT NULL UNIQUE, peer_key TEXT NOT NULL,
  pipeline_id INTEGER NOT NULL REFERENCES pipelines(id), title TEXT NOT NULL,
  contact_name TEXT NOT NULL, source TEXT NOT NULL, contact_id INTEGER REFERENCES contacts(id) ON DELETE SET NULL
);

CREATE VIRTUAL TABLE IF NOT EXISTS chat_rooms_fts USING fts5(contact_name,content='',contentless_delete=1);
CREATE TRIGGER IF NOT EXISTS chat_rooms_insert AFTER INSERT ON chat_rooms BEGIN
  INSERT INTO chat_rooms_fts(rowid,contact_name) VALUES(NEW.id,replace(replace(NEW.contact_name,'ё','е'),'Ё','Е'));
END;
CREATE TRIGGER IF NOT EXISTS chat_rooms_delete AFTER DELETE ON chat_rooms BEGIN
  DELETE FROM chat_rooms_fts WHERE rowid=OLD.id;
END;
