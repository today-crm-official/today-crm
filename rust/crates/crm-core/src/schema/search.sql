-- Строки поиска и отметки «пересчитать». Триграммы и триггеры создаёт schema/search.rs.
CREATE TABLE IF NOT EXISTS search_index (entity_type TEXT NOT NULL, entity_id INTEGER NOT NULL, text TEXT NOT NULL DEFAULT '', PRIMARY KEY(entity_type,entity_id)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS search_dirty (entity_type TEXT NOT NULL, entity_id INTEGER NOT NULL, PRIMARY KEY(entity_type,entity_id)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS search_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
