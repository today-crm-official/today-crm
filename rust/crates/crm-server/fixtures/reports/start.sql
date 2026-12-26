-- Общее начало всех сценариев: владелец «Директор» и менеджер, который видит только свои сделки.
-- Время каждой записи сценарий задаёт сам: по умолчанию база поставила бы настоящее «сейчас».
INSERT INTO roles (id,name,kind,rights_json,deal_scope,updated_at) VALUES (101,'Отчёты: владелец','owner','[]','all',0),
  (102,'Отчёты: свои сделки','staff','["reports.ceo","reports.rop","reports.control","reports.compare","reports.day","see.notes","see.comms","see.amounts"]','own',0),
  (103,'Отчёты: без примечаний','staff','["reports.day","see.amounts"]','all',0);
INSERT INTO users (id,name,email,password_hash,role_id) VALUES (1,'Директор','boss@example.test','x',101);
-- История пишется сценарием: свои моменты времени, а не «сейчас».
DROP TRIGGER trg_deal_stage_insert;
DROP TRIGGER trg_deal_stage_update;
