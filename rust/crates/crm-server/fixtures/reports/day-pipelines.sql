-- «Мой день» и «Команда»: задачи только из отмеченных воронок, без сделки — при всех воронках.
INSERT INTO users (id,name,email,password_hash) VALUES (2,'Анна','anna@example.test','x');
INSERT INTO pipelines (id,name,sort_order) VALUES (20,'CRG',9),(30,'Другая',9);
INSERT INTO stages (id,pipeline_id,name,sort_order,kind) VALUES (21,20,'В работе',0,'active'),(31,30,'В работе',0,'active');
INSERT INTO contacts (id,name) VALUES (1,'Без сделки');
INSERT INTO deals (id,name,stage_id,owner_id,created_at,updated_at) VALUES (1,'с',21,2,'2026-12-01','2026-12-01'),(2,'с',31,2,'2026-12-01','2026-12-01'),
  (3,'с',21,2,'2026-12-01','2026-12-01'),(4,'с',31,2,'2026-12-01','2026-12-01'),(5,'с',21,2,'2026-12-01','2026-12-01'),
  (6,'с',21,2,'2026-12-01','2026-12-01'),(7,'с',31,2,'2026-12-01','2026-12-01');
INSERT INTO tasks (created_at,id,title,task_type,deal_id,contact_id,owner_id,due_at,completed_at) VALUES
  ('2026-10-01 07:00:00',1,'t','Связаться',1,NULL,2,'2026-12-03T15:00:00.000Z',NULL),('2026-10-01 07:00:00',2,'t','Связаться',2,NULL,2,'2026-12-03T15:00:00.000Z',NULL),
  ('2026-10-01 07:00:00',3,'t','Связаться',NULL,1,2,'2026-12-02T15:00:00.000Z',NULL),
  ('2026-10-01 07:00:00',4,'t','Связаться',3,NULL,2,'2026-12-04T06:00:00.000Z','2026-12-04T07:00:00.000Z'),
  ('2026-10-01 07:00:00',5,'t','Связаться',4,NULL,2,'2026-12-04T06:00:00.000Z','2026-12-04T07:00:00.000Z'),
  -- срок сегодня в 10:00, сейчас 12:00 — своя группа «Сегодня»
  ('2026-10-01 07:00:00',6,'t','Связаться',5,NULL,2,'2026-12-04T07:00:00.000Z',NULL);
INSERT INTO activity (deal_id,user_id,event,created_at) VALUES (6,2,'Этап изменён','2026-12-04 08:00:00'),(7,2,'Этап изменён','2026-12-04 08:00:00');
-- NOW 2026-12-04T09:00:00Z
-- GET boss /api/reports/day?pipeline_ids=20&owner_id=2 | просрочены 1 и 6, выполнено 1, действие одно — только CRG
-- GET boss /api/reports/day?pipeline_ids=1,20,30&owner_id=2 | все воронки — и задача без сделки
-- GET boss /api/reports/team?pipeline_ids=20 | «Команда» считает так же: 2, 1, 1
-- GET boss /api/reports/team?pipeline_ids=1,20,30 | все воронки
