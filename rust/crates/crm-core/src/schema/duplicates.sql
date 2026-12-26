-- Защита от дублей: правило держит сама база. Ключи записи лежат в entity_keys, триггеры отменяют запись с чужим ключом.
-- Общий номер у разных людей одной компании — не дубль. После правки этого файла поднимите RULES в schema/duplicates.rs:
-- при новой версии триггеры создаются заново и ключи всей базы пересчитываются.
CREATE TABLE IF NOT EXISTS entity_keys (
  kind TEXT NOT NULL CHECK(kind IN ('contact','company')),
  key TEXT NOT NULL,
  entity_id INTEGER NOT NULL,
  company_id INTEGER,
  person TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS idx_entity_keys_key ON entity_keys(kind, key);
CREATE INDEX IF NOT EXISTS idx_entity_keys_entity ON entity_keys(entity_id, kind);

CREATE TRIGGER IF NOT EXISTS dup_contacts_insert BEFORE INSERT ON contacts
  WHEN NEW.deleted_at IS NULL AND COALESCE(NEW.duplicate_ok,0)=0 AND dup_allowed()=0 BEGIN
  SELECT RAISE(ABORT, 'DUPLICATE contact') WHERE EXISTS (
    SELECT 1 FROM json_each(dup_keys('contact', NEW.phone, NEW.work_phone, NEW.email || ',' || NEW.email2 || ',' || NEW.email3, NULL)) j CROSS JOIN entity_keys k ON k.kind='contact' AND k.key=j.value
    WHERE 1 AND NOT (NEW.company_id IS NOT NULL AND k.company_id=NEW.company_id AND k.person<>dup_person(NEW.name)));
END;
-- флаг duplicate_ok пускает только уже признанные совпадения: новые ключи проверяются и у такой записи. Без проверки —
-- только сама отметка флага (0 → 1) и запись под allowingDuplicates (dup_allowed)
CREATE TRIGGER IF NOT EXISTS dup_contacts_update BEFORE UPDATE OF phone, work_phone, email, email2, email3, deleted_at, duplicate_ok ON contacts
  WHEN NEW.deleted_at IS NULL AND dup_allowed()=0
  AND NOT (COALESCE(NEW.duplicate_ok,0)=1 AND COALESCE(OLD.duplicate_ok,0)=0 AND NEW.phone IS OLD.phone AND NEW.work_phone IS OLD.work_phone AND NEW.email IS OLD.email AND NEW.email2 IS OLD.email2 AND NEW.email3 IS OLD.email3 AND NEW.deleted_at IS OLD.deleted_at) BEGIN
  SELECT RAISE(ABORT, 'DUPLICATE contact') WHERE EXISTS (
    SELECT 1 FROM json_each(dup_keys('contact', NEW.phone, NEW.work_phone, NEW.email || ',' || NEW.email2 || ',' || NEW.email3, NULL)) j
      CROSS JOIN entity_keys k ON k.kind='contact' AND k.key=j.value AND k.entity_id<>NEW.id
    WHERE (OLD.deleted_at IS NOT NULL OR (COALESCE(OLD.duplicate_ok,0)=1 AND COALESCE(NEW.duplicate_ok,0)=0)
           OR j.value NOT IN (SELECT value FROM json_each(dup_keys('contact', OLD.phone, OLD.work_phone, OLD.email || ',' || OLD.email2 || ',' || OLD.email3, NULL)))) AND NOT (NEW.company_id IS NOT NULL AND k.company_id=NEW.company_id AND k.person<>dup_person(NEW.name)));
  SELECT RAISE(ABORT, 'DUPLICATE contact') WHERE OLD.deleted_at IS NOT NULL AND EXISTS (
    SELECT 1 FROM (SELECT 'inn:' || dup_inn(v.value) key FROM custom_field_values v JOIN custom_fields f ON f.id=v.field_id
  WHERE f.entity_type='contact' AND dup_inn_field(f.name)=1 AND v.entity_id=NEW.id AND dup_inn(v.value)<>'') i
      CROSS JOIN entity_keys k ON k.kind='contact' AND k.key=i.key AND k.entity_id<>NEW.id);
END;
CREATE TRIGGER IF NOT EXISTS dup_contacts_keys_insert AFTER INSERT ON contacts BEGIN
  INSERT INTO entity_keys (kind,key,entity_id,company_id,person)
  SELECT 'contact', key, NEW.id, NEW.company_id, dup_person(NEW.name) FROM (SELECT value key FROM json_each(dup_keys('contact', NEW.phone, NEW.work_phone, NEW.email || ',' || NEW.email2 || ',' || NEW.email3, NULL)) UNION SELECT 'inn:' || dup_inn(v.value) key FROM custom_field_values v JOIN custom_fields f ON f.id=v.field_id
  WHERE f.entity_type='contact' AND dup_inn_field(f.name)=1 AND v.entity_id=NEW.id AND dup_inn(v.value)<>'') WHERE NEW.deleted_at IS NULL;
END;
CREATE TRIGGER IF NOT EXISTS dup_contacts_keys_update AFTER UPDATE OF phone, work_phone, email, email2, email3, name, company_id, deleted_at ON contacts BEGIN
  DELETE FROM entity_keys WHERE kind='contact' AND entity_id=OLD.id;
  INSERT INTO entity_keys (kind,key,entity_id,company_id,person)
  SELECT 'contact', key, NEW.id, NEW.company_id, dup_person(NEW.name) FROM (SELECT value key FROM json_each(dup_keys('contact', NEW.phone, NEW.work_phone, NEW.email || ',' || NEW.email2 || ',' || NEW.email3, NULL)) UNION SELECT 'inn:' || dup_inn(v.value) key FROM custom_field_values v JOIN custom_fields f ON f.id=v.field_id
  WHERE f.entity_type='contact' AND dup_inn_field(f.name)=1 AND v.entity_id=NEW.id AND dup_inn(v.value)<>'') WHERE NEW.deleted_at IS NULL;
END;
CREATE TRIGGER IF NOT EXISTS dup_contacts_keys_delete AFTER DELETE ON contacts BEGIN
  DELETE FROM entity_keys WHERE kind='contact' AND entity_id=OLD.id;
END;

CREATE TRIGGER IF NOT EXISTS dup_companies_insert BEFORE INSERT ON companies
  WHEN NEW.deleted_at IS NULL AND COALESCE(NEW.duplicate_ok,0)=0 AND dup_allowed()=0 BEGIN
  SELECT RAISE(ABORT, 'DUPLICATE company') WHERE EXISTS (
    SELECT 1 FROM json_each(dup_keys('company', NEW.phone, NULL, NEW.email || ',' || NEW.email2 || ',' || NEW.email3, NEW.website)) j CROSS JOIN entity_keys k ON k.kind='company' AND k.key=j.value
    WHERE 1);
END;
-- флаг duplicate_ok пускает только уже признанные совпадения: новые ключи проверяются и у такой записи. Без проверки —
-- только сама отметка флага (0 → 1) и запись под allowingDuplicates (dup_allowed)
CREATE TRIGGER IF NOT EXISTS dup_companies_update BEFORE UPDATE OF phone, email, email2, email3, website, deleted_at, duplicate_ok ON companies
  WHEN NEW.deleted_at IS NULL AND dup_allowed()=0
  AND NOT (COALESCE(NEW.duplicate_ok,0)=1 AND COALESCE(OLD.duplicate_ok,0)=0 AND NEW.phone IS OLD.phone AND NEW.email IS OLD.email AND NEW.email2 IS OLD.email2 AND NEW.email3 IS OLD.email3 AND NEW.website IS OLD.website AND NEW.deleted_at IS OLD.deleted_at) BEGIN
  SELECT RAISE(ABORT, 'DUPLICATE company') WHERE EXISTS (
    SELECT 1 FROM json_each(dup_keys('company', NEW.phone, NULL, NEW.email || ',' || NEW.email2 || ',' || NEW.email3, NEW.website)) j
      CROSS JOIN entity_keys k ON k.kind='company' AND k.key=j.value AND k.entity_id<>NEW.id
    WHERE (OLD.deleted_at IS NOT NULL OR (COALESCE(OLD.duplicate_ok,0)=1 AND COALESCE(NEW.duplicate_ok,0)=0)
           OR j.value NOT IN (SELECT value FROM json_each(dup_keys('company', OLD.phone, NULL, OLD.email || ',' || OLD.email2 || ',' || OLD.email3, OLD.website)))));
  SELECT RAISE(ABORT, 'DUPLICATE company') WHERE OLD.deleted_at IS NOT NULL AND EXISTS (
    SELECT 1 FROM (SELECT 'inn:' || dup_inn(v.value) key FROM custom_field_values v JOIN custom_fields f ON f.id=v.field_id
  WHERE f.entity_type='company' AND dup_inn_field(f.name)=1 AND v.entity_id=NEW.id AND dup_inn(v.value)<>'') i
      CROSS JOIN entity_keys k ON k.kind='company' AND k.key=i.key AND k.entity_id<>NEW.id);
END;
CREATE TRIGGER IF NOT EXISTS dup_companies_keys_insert AFTER INSERT ON companies BEGIN
  INSERT INTO entity_keys (kind,key,entity_id,company_id,person)
  SELECT 'company', key, NEW.id, NULL, '' FROM (SELECT value key FROM json_each(dup_keys('company', NEW.phone, NULL, NEW.email || ',' || NEW.email2 || ',' || NEW.email3, NEW.website)) UNION SELECT 'inn:' || dup_inn(v.value) key FROM custom_field_values v JOIN custom_fields f ON f.id=v.field_id
  WHERE f.entity_type='company' AND dup_inn_field(f.name)=1 AND v.entity_id=NEW.id AND dup_inn(v.value)<>'' UNION SELECT 'name:' || dup_company(NEW.name) WHERE dup_company(NEW.name)<>'') WHERE NEW.deleted_at IS NULL;
END;
CREATE TRIGGER IF NOT EXISTS dup_companies_keys_update AFTER UPDATE OF phone, email, email2, email3, website, name, deleted_at ON companies BEGIN
  DELETE FROM entity_keys WHERE kind='company' AND entity_id=OLD.id;
  INSERT INTO entity_keys (kind,key,entity_id,company_id,person)
  SELECT 'company', key, NEW.id, NULL, '' FROM (SELECT value key FROM json_each(dup_keys('company', NEW.phone, NULL, NEW.email || ',' || NEW.email2 || ',' || NEW.email3, NEW.website)) UNION SELECT 'inn:' || dup_inn(v.value) key FROM custom_field_values v JOIN custom_fields f ON f.id=v.field_id
  WHERE f.entity_type='company' AND dup_inn_field(f.name)=1 AND v.entity_id=NEW.id AND dup_inn(v.value)<>'' UNION SELECT 'name:' || dup_company(NEW.name) WHERE dup_company(NEW.name)<>'') WHERE NEW.deleted_at IS NULL;
END;
CREATE TRIGGER IF NOT EXISTS dup_companies_keys_delete AFTER DELETE ON companies BEGIN
  DELETE FROM entity_keys WHERE kind='company' AND entity_id=OLD.id;
END;

CREATE TRIGGER IF NOT EXISTS dup_inn_insert BEFORE INSERT ON custom_field_values
  WHEN dup_inn(NEW.value)<>'' AND dup_allowed()=0 BEGIN
  SELECT RAISE(ABORT, 'DUPLICATE inn') WHERE EXISTS (
    SELECT 1 FROM custom_fields f CROSS JOIN entity_keys k
      ON k.kind=f.entity_type AND k.key='inn:' || dup_inn(NEW.value) AND k.entity_id<>NEW.entity_id
    WHERE f.id=NEW.field_id AND f.entity_type IN ('contact','company') AND dup_inn_field(f.name)=1
      AND CASE f.entity_type
  WHEN 'contact' THEN (SELECT deleted_at IS NULL FROM contacts WHERE id=NEW.entity_id)
  WHEN 'company' THEN (SELECT deleted_at IS NULL FROM companies WHERE id=NEW.entity_id)
  END=1
      -- запись поля идёт через INSERT … ON CONFLICT: BEFORE INSERT срабатывает и на перезапись. ИНН, который у записи
      -- уже есть (то же или другое написание), — не новый
      AND NOT EXISTS (SELECT 1 FROM entity_keys s WHERE s.kind=f.entity_type
        AND s.key='inn:' || dup_inn(NEW.value) AND s.entity_id=NEW.entity_id));
END;
CREATE TRIGGER IF NOT EXISTS dup_inn_update BEFORE UPDATE OF value ON custom_field_values
  WHEN dup_inn(NEW.value)<>'' AND dup_allowed()=0 AND dup_inn(NEW.value)<>dup_inn(OLD.value) BEGIN
  SELECT RAISE(ABORT, 'DUPLICATE inn') WHERE EXISTS (
    SELECT 1 FROM custom_fields f CROSS JOIN entity_keys k
      ON k.kind=f.entity_type AND k.key='inn:' || dup_inn(NEW.value) AND k.entity_id<>NEW.entity_id
    WHERE f.id=NEW.field_id AND f.entity_type IN ('contact','company') AND dup_inn_field(f.name)=1
      AND CASE f.entity_type
  WHEN 'contact' THEN (SELECT deleted_at IS NULL FROM contacts WHERE id=NEW.entity_id)
  WHEN 'company' THEN (SELECT deleted_at IS NULL FROM companies WHERE id=NEW.entity_id)
  END=1
      -- запись поля идёт через INSERT … ON CONFLICT: BEFORE INSERT срабатывает и на перезапись. ИНН, который у записи
      -- уже есть (то же или другое написание), — не новый
      AND NOT EXISTS (SELECT 1 FROM entity_keys s WHERE s.kind=f.entity_type
        AND s.key='inn:' || dup_inn(NEW.value) AND s.entity_id=NEW.entity_id));
END;
-- У записи может быть два поля «ИНН»: правка одного собирает ключи заново по всем. Node оставлял ключ только последнего
-- записанного, и вторую такую же карточку по другому ИНН давал завести.
CREATE TRIGGER IF NOT EXISTS dup_inn_keys_insert AFTER INSERT ON custom_field_values BEGIN
  DELETE FROM entity_keys WHERE key LIKE 'inn:%' AND entity_id=NEW.entity_id
    AND kind=(SELECT entity_type FROM custom_fields WHERE id=NEW.field_id AND dup_inn_field(name)=1);
  INSERT INTO entity_keys (kind,key,entity_id,company_id,person)
    SELECT DISTINCT f.entity_type, 'inn:' || dup_inn(v.value), v.entity_id,
      CASE f.entity_type WHEN 'contact' THEN (SELECT company_id FROM contacts WHERE id=v.entity_id) END,
      CASE f.entity_type WHEN 'contact' THEN (SELECT dup_person(name) FROM contacts WHERE id=v.entity_id) ELSE '' END
    FROM custom_fields changed CROSS JOIN custom_fields f ON f.entity_type=changed.entity_type
    CROSS JOIN custom_field_values v ON v.field_id=f.id AND v.entity_id=NEW.entity_id
    WHERE changed.id=NEW.field_id AND changed.entity_type IN ('contact','company') AND dup_inn_field(changed.name)=1
      AND dup_inn_field(f.name)=1 AND dup_inn(v.value)<>'' AND CASE f.entity_type
  WHEN 'contact' THEN (SELECT deleted_at IS NULL FROM contacts WHERE id=v.entity_id)
  WHEN 'company' THEN (SELECT deleted_at IS NULL FROM companies WHERE id=v.entity_id)
  END=1;
END;
CREATE TRIGGER IF NOT EXISTS dup_inn_keys_update AFTER UPDATE OF value ON custom_field_values BEGIN
  DELETE FROM entity_keys WHERE key LIKE 'inn:%' AND entity_id=NEW.entity_id
    AND kind=(SELECT entity_type FROM custom_fields WHERE id=NEW.field_id AND dup_inn_field(name)=1);
  INSERT INTO entity_keys (kind,key,entity_id,company_id,person)
    SELECT DISTINCT f.entity_type, 'inn:' || dup_inn(v.value), v.entity_id,
      CASE f.entity_type WHEN 'contact' THEN (SELECT company_id FROM contacts WHERE id=v.entity_id) END,
      CASE f.entity_type WHEN 'contact' THEN (SELECT dup_person(name) FROM contacts WHERE id=v.entity_id) ELSE '' END
    FROM custom_fields changed CROSS JOIN custom_fields f ON f.entity_type=changed.entity_type
    CROSS JOIN custom_field_values v ON v.field_id=f.id AND v.entity_id=NEW.entity_id
    WHERE changed.id=NEW.field_id AND changed.entity_type IN ('contact','company') AND dup_inn_field(changed.name)=1
      AND dup_inn_field(f.name)=1 AND dup_inn(v.value)<>'' AND CASE f.entity_type
  WHEN 'contact' THEN (SELECT deleted_at IS NULL FROM contacts WHERE id=v.entity_id)
  WHEN 'company' THEN (SELECT deleted_at IS NULL FROM companies WHERE id=v.entity_id)
  END=1;
END;
CREATE TRIGGER IF NOT EXISTS dup_inn_keys_delete AFTER DELETE ON custom_field_values BEGIN
  DELETE FROM entity_keys WHERE key LIKE 'inn:%' AND entity_id=OLD.entity_id
    AND kind=(SELECT entity_type FROM custom_fields WHERE id=OLD.field_id AND dup_inn_field(name)=1);
  INSERT INTO entity_keys (kind,key,entity_id,company_id,person)
    SELECT DISTINCT f.entity_type, 'inn:' || dup_inn(v.value), v.entity_id,
      CASE f.entity_type WHEN 'contact' THEN (SELECT company_id FROM contacts WHERE id=v.entity_id) END,
      CASE f.entity_type WHEN 'contact' THEN (SELECT dup_person(name) FROM contacts WHERE id=v.entity_id) ELSE '' END
    FROM custom_fields changed CROSS JOIN custom_fields f ON f.entity_type=changed.entity_type
    CROSS JOIN custom_field_values v ON v.field_id=f.id AND v.entity_id=OLD.entity_id
    WHERE changed.id=OLD.field_id AND changed.entity_type IN ('contact','company') AND dup_inn_field(changed.name)=1
      AND dup_inn_field(f.name)=1 AND dup_inn(v.value)<>'' AND CASE f.entity_type
  WHEN 'contact' THEN (SELECT deleted_at IS NULL FROM contacts WHERE id=v.entity_id)
  WHEN 'company' THEN (SELECT deleted_at IS NULL FROM companies WHERE id=v.entity_id)
  END=1;
END;
