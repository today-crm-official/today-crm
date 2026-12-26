-- Исходящая воронка: работа — только действия людей, база не брошена и не «без задачи», «ping 1» — пинг,
-- пинги и касания в отчёте и в «Сравнении» сходятся.
INSERT INTO users (id,name,email,password_hash) VALUES (2,'Маша','masha@example.test','x'),(3,'Claude','claude@example.test','x');
INSERT INTO pipelines (id,name,sort_order) VALUES (20,'Холод',9);
INSERT INTO stages (id,pipeline_id,name,sort_order,kind) VALUES (21,20,'База 1',0,'active'),(22,20,'Написали в холод',1,'active'),
  (23,20,'ping 1',2,'active'),(24,20,'Успешно',10000,'won');
INSERT INTO deals (id,name,stage_id,owner_id,created_at,updated_at) VALUES
  -- Claude оставил примечание при загрузке: касания нет, в брошенные не идёт
  (1,'База',21,2,'2026-11-02 07:00:00','2026-11-02 07:00:00'),
  -- перенос без автора на «Написали в холод»: касания нет, сделка не в базе
  (2,'Перенос',22,2,'2026-11-02 07:00:00','2026-11-02 07:00:00'),
  (3,'Работа',23,2,'2026-11-02 07:00:00','2026-11-06 07:00:00');
INSERT INTO deal_stage_history (deal_id,to_pipeline_id,to_stage_id,to_stage_name,user_id,created_at) VALUES
  (1,20,21,'x',NULL,'2026-11-02 07:00:00'),(2,20,22,'x',NULL,'2026-11-02 07:01:00'),(3,20,21,'x',NULL,'2026-11-02 07:00:00'),
  (3,20,22,'x',2,'2026-11-03 07:00:00'),(3,20,23,'x',2,'2026-11-05 07:00:00');
INSERT INTO notes (deal_id,user_id,body,created_at) VALUES (1,3,'x','2026-11-02 07:00:00'),(3,2,'x','2026-11-06 07:00:00');
-- NOW 2026-12-05T12:00:00Z
-- GET boss /api/reports?pipeline_ids=20&from=2026-11-01&to=2026-11-30 | 3 в базе, касание одно, ждут 2, корзины базы — в днях
-- GET boss /api/reports?pipeline_ids=20&from=2026-11-01&to=2026-11-30&drill=m.all.abandoned | Перенос, Работа
-- GET[en] boss /api/reports?pipeline_ids=20&from=2026-11-01&to=2026-11-30&drill=m.all.abandoned | All managers · abandoned now
-- GET boss /api/reports?pipeline_ids=20&from=2026-11-01&to=2026-11-30&drill=m.all.followup | Работа
-- GET boss /api/reports?pipeline_ids=20&from=2026-11-01&to=2026-11-30&drill=ctl.all.no_task | Работа: без задачи в базе — после простоя дольше порога
-- GET boss /api/reports/compare?pipeline_ids=20&from=2026-11-01&to=2026-11-30 | только Маша, пинг один, без переписки строки сообщений нет
-- GET boss /api/reports/day?pipeline_ids=20&owner_id=2 | «без задач» 2: база в него не идёт
-- Сохранённый выбор служебных учёток важнее угадывания по имени и почте.
INSERT INTO app_settings (key,value) VALUES ('report_settings','{"service_users":[]}') ON CONFLICT(key) DO UPDATE SET value=excluded.value;
-- GET boss /api/reports?pipeline_ids=20&from=2026-11-01&to=2026-11-30 | примечание Claude теперь касание
-- GET boss /api/reports/team?pipeline_ids=20 | Claude теперь в «Команде»
DELETE FROM app_settings WHERE key='report_settings';
-- Правила порознь: роли этапов по названиям, один пинг в день, без автора не пинг, после ответа не пинг,
-- «ping 1» стоит после «ЗАИНТЕРЕсован», но ответом не считается.
INSERT INTO pipelines (id,name,sort_order) VALUES (30,'Правила',10),(40,'Входящие',11);
INSERT INTO stages (id,pipeline_id,name,sort_order,kind) VALUES (31,30,'База 1',0,'active'),(32,30,'Написали в холод',1,'active'),
  (33,30,'ЗАИНТЕРЕсован',2,'active'),(34,30,'ping 1',3,'active'),(35,30,'Успешно',10000,'won'),(41,40,'Новая заявка',0,'active');
INSERT INTO deals (id,name,stage_id,owner_id,created_at,updated_at) VALUES (31,'Касание Маши',34,2,'2026-11-02 09:00:00','2026-11-02 09:00:00'),
  (32,'Пинги',34,2,'2026-11-02 09:00:00','2026-11-02 09:00:00'),(33,'Пинг не ответ',34,2,'2026-11-02 09:00:00','2026-11-02 09:00:00'),
  (34,'Свежая',32,2,'2026-12-05 09:00:00','2026-12-05 09:00:00');
INSERT INTO deal_stage_history (deal_id,to_pipeline_id,to_stage_id,to_stage_name,user_id,created_at) VALUES
  (31,30,32,'x',NULL,'2026-11-02 10:00:00'),(31,30,32,'x',2,'2026-11-02 14:00:00'),
  (32,30,32,'x',2,'2026-11-02 14:00:00'),(32,30,34,'x',2,'2026-11-03 09:00:00'),(32,30,34,'x',NULL,'2026-11-04 09:00:00'),
  (32,30,34,'x',2,'2026-11-07 09:00:00'),(33,30,34,'x',2,'2026-11-03 09:00:00'),(34,30,32,'x',2,'2026-12-05 09:30:00');
INSERT INTO notes (deal_id,user_id,body,created_at) VALUES (31,3,'x','2026-11-02 11:00:00');
INSERT INTO tasks (created_at,title,task_type,deal_id,owner_id,due_at,completed_at) VALUES ('2026-10-01 07:00:00','t','пинг',32,2,'2026-11-03T20:00:00.000Z','2026-11-03 10:00:00');
INSERT INTO deal_communications (deal_id,user_id,kind,direction,body,created_at) VALUES (32,2,'message','outgoing','x','2026-11-05 09:00:00'),
  (32,NULL,'message','incoming','x','2026-11-06 09:00:00');
-- GET boss /api/reports?pipeline_ids=30,40&from=2026-11-01&to=2026-12-05 | касание — 14:00 Маши; пингов два; ответили 1
-- GET boss /api/reports?pipeline_ids=30&from=2026-11-01&to=2026-12-05&drill=m.all.replied | Пинги
-- GET boss /api/reports?pipeline_ids=30&from=2026-11-01&to=2026-12-05&drill=ctl.all.no_task | «Свежая» без задачи — не проблема: в исходящей после холодного сообщения задачу не ставят
-- GET boss /api/reports/compare?pipeline_ids=30&from=2026-11-01&to=2026-12-05 | те же касания и пинги
