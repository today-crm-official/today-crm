-- «Сравнение менеджеров»: активность, результат по этапам, дисциплина, прошлый период.
INSERT INTO users (id,name,email,password_hash) VALUES (2,'Маша','masha@example.test','x'),(3,'Петя','petya@example.test','x'),
  (4,'Без сделок','idle@example.test','x');
INSERT INTO pipelines (id,name,sort_order) VALUES (20,'База',9);
INSERT INTO stages (id,pipeline_id,name,sort_order,kind) VALUES (21,20,'База',0,'active'),(22,20,'Написали',1,'active'),
  (23,20,'Пинг',2,'active'),(24,20,'Ответил',3,'active'),(25,20,'КП',4,'active'),(26,20,'Встреча',5,'active'),
  (27,20,'Успешно',10005,'won'),(28,20,'Закрыто',11005,'lost');
INSERT INTO report_stage_roles (stage_id,role) VALUES (22,'first_touch'),(23,'ping'),(24,'replied'),(25,'proposal'),(26,'meeting');
INSERT INTO deals (id,name,stage_id,owner_id,price,created_at,updated_at) VALUES
  (1,'Сделка',27,2,500000,'2026-11-02 07:00:00','2026-11-02 07:00:00'),
  (2,'Сделка',22,2,0,'2026-11-03 07:00:00','2026-11-03 07:00:00'),
  (3,'Сделка',21,2,0,'2026-11-03 07:00:00','2026-11-03 07:00:00'),
  (4,'Сделка',22,3,0,'2026-10-20 07:00:00','2026-10-20 07:00:00');
INSERT INTO deal_stage_history (deal_id,from_stage_id,to_pipeline_id,to_stage_id,to_stage_name,user_id,created_at) VALUES
  -- дошла от базы до успеха
  (1,NULL,20,21,'x',2,'2026-11-02 07:00:00'),(1,21,20,22,'x',2,'2026-11-02 08:00:00'),(1,22,20,23,'x',2,'2026-11-04 08:00:00'),
  (1,23,20,24,'x',2,'2026-11-05 10:10:00'),(1,24,20,26,'x',2,'2026-11-10 09:00:00'),(1,26,20,27,'x',2,'2026-11-12 09:00:00'),
  -- касание без задачи
  (2,NULL,20,21,'x',2,'2026-11-03 07:00:00'),(2,21,20,22,'x',2,'2026-11-03 09:00:00');
INSERT INTO tasks (created_at,title,task_type,deal_id,owner_id,due_at,completed_at) VALUES
  -- пинг этапом и задачей в один день — один пинг; КП закрыта после срока
  ('2026-10-01 07:00:00','t','пинг',1,2,'2026-11-04T20:59:00.000Z','2026-11-04 09:00:00'),('2026-10-01 07:00:00','t','КП',1,2,'2026-11-06T10:00:00.000Z','2026-11-07 10:00:00'),
  ('2026-10-01 07:00:00','t','Связаться',3,2,'2026-11-20T10:00:00.000Z',NULL),('2026-10-01 07:00:00','t','Связаться',4,3,'2026-12-30T10:00:00.000Z',NULL);
INSERT INTO deal_communications (deal_id,user_id,kind,direction,body,created_at) VALUES (1,NULL,'message','incoming','x','2026-11-05 10:00:00'),
  -- сообщение без автора (загрузка, интеграция) — не работа менеджера
  (4,3,'message','outgoing','x','2026-10-21 07:00:00'),(4,NULL,'message','outgoing','x','2026-11-11 07:00:00');
-- NOW 2026-11-25T12:00:00Z
-- GET boss /api/reports/compare?pipeline_ids=20&from=2026-11-01&to=2026-11-30 | в строках только Маша и Петя: у третьего данных нет
-- GET boss /api/reports/compare?pipeline_ids=20&from=2026-11-01&to=2026-11-30&owner_ids=4,3 | выбранные вручную показываются и без данных
-- Сделки ячейки «Сообщения» с равным временем создания — в порядке первого сообщения за период: 13, 12, 11.
INSERT INTO deals (id,name,stage_id,owner_id,created_at,updated_at) VALUES (11,'Сделка',22,3,'2026-11-02 07:00:00','2026-11-02 07:00:00'),
  (12,'Сделка',22,3,'2026-11-02 07:00:00','2026-11-02 07:00:00'),(13,'Сделка',22,3,'2026-11-02 07:00:00','2026-11-02 07:00:00');
INSERT INTO deal_communications (deal_id,user_id,kind,direction,body,created_at) VALUES (13,3,'message','outgoing','x','2026-11-05 08:00:00'),
  (11,3,'message','outgoing','x','2026-11-05 10:00:00'),(12,3,'message','outgoing','x','2026-11-05 09:00:00'),
  (13,3,'message','outgoing','x','2026-11-06 08:00:00');
-- GET boss /api/reports/compare?pipeline_ids=20&from=2026-11-01&to=2026-11-30&drill=c.3.messages | порядок сделок ячейки
