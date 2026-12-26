-- Источники лидов, время на этапе, недели первого касания, контроль по людям, «Мой день» и сделки за каждой цифрой.
INSERT INTO users (id,name,email,password_hash) VALUES (2,'Маша','masha@example.test','x'),(3,'Петя','petya@example.test','x');
INSERT INTO pipelines (id,name,sort_order) VALUES (20,'Заявки',9);
INSERT INTO stages (id,pipeline_id,name,sort_order,kind) VALUES (21,20,'Новая',0,'active'),(22,20,'Написали',1,'active'),
  (23,20,'КП',2,'active'),(24,20,'Успешно',10002,'won');
INSERT INTO report_stage_roles (stage_id,role) VALUES (22,'first_touch'),(23,'proposal');
INSERT INTO deals (id,name,stage_id,owner_id,price,source,created_at,updated_at) VALUES
  (1,'Альфа',24,2,300000,'Сайт','2026-11-02 07:00:00','2026-11-02 07:00:00'),
  (2,'Бета',22,2,0,'Сайт','2026-11-04 07:00:00','2026-11-04 07:00:00'),
  (3,'Гамма',21,3,0,'','2026-11-05 07:00:00','2026-11-05 07:00:00');
INSERT INTO deal_stage_history (deal_id,from_stage_id,to_pipeline_id,to_stage_id,to_stage_name,user_id,created_at) VALUES
  (1,NULL,20,21,'x',2,'2026-11-02 07:00:00'),(1,21,20,22,'x',2,'2026-11-03 07:00:00'),(1,22,20,23,'x',2,'2026-11-05 07:00:00'),
  (1,23,20,24,'x',2,'2026-11-10 07:00:00'),(2,NULL,20,21,'x',2,'2026-11-04 07:00:00'),(2,21,20,22,'x',2,'2026-11-06 07:00:00'),
  (3,NULL,20,21,'x',3,'2026-11-05 07:00:00');
INSERT INTO tasks (created_at,title,task_type,deal_id,owner_id,due_at) VALUES ('2026-10-01 07:00:00','t','Связаться',3,3,'2026-11-20T10:00:00.000Z');
-- NOW 2026-11-25T12:00:00Z
-- GET boss /api/reports?pipeline_ids=20&from=2026-11-01&to=2026-11-30 | без источника — последним; «Новая»: прошли 2, медиана 1,5 дня, стоит Гамма; закрытых этапов во времени нет
-- GET boss /api/reports?pipeline_ids=20&from=2026-11-01&to=2026-11-30&drill=src.0.leads | Альфа, Бета
-- GET boss /api/reports?pipeline_ids=20&from=2026-11-01&to=2026-11-30&drill=src.0.won | Альфа
-- GET boss /api/reports?pipeline_ids=20&from=2026-11-01&to=2026-11-30&drill=st.21.passed | Альфа, Бета
-- GET boss /api/reports?pipeline_ids=20&from=2026-11-01&to=2026-11-30&drill=st.22.now | Бета
-- GET boss /api/reports?pipeline_ids=20&from=2026-11-01&to=2026-11-30&drill=coh.2026-11-02.proposal | Альфа
-- GET boss /api/reports?pipeline_ids=20&from=2026-11-01&to=2026-11-30&drill=ctl.3.overdue | Гамма
-- GET boss /api/reports?pipeline_ids=20&from=2026-11-01&to=2026-11-30&drill=ctl.all.open | Бета, Гамма
-- GET boss /api/reports?pipeline_ids=20&from=2026-11-01&to=2026-11-30&drill=ceo.check | средний чек — успешные с бюджетом: Альфа
-- GET boss /api/reports?pipeline_ids=20&from=2026-11-01&to=2026-11-30&drill=src.9.leads | неизвестная цифра — без списка
-- GET boss /api/reports/compare?pipeline_ids=20&from=2026-11-01&to=2026-11-30 | ячейки ниже — сделки этих цифр
-- GET boss /api/reports/compare?pipeline_ids=20&from=2026-11-01&to=2026-11-30&drill=c.2.first_touches | касания Маши
-- GET boss /api/reports/compare?pipeline_ids=20&from=2026-11-01&to=2026-11-30&drill=c.2.won | Альфа
-- GET boss /api/reports/compare?pipeline_ids=20&from=2026-11-01&to=2026-11-30&drill=c.2.no_task | Бета
-- GET boss /api/reports/compare?pipeline_ids=20&from=2026-11-01&to=2026-11-30&drill=c.2.nope | неизвестная ячейка
INSERT INTO inbox_leads (pipeline_id,title,created_at) VALUES (20,'Заявка с сайта','2026-11-25 07:00:00');
INSERT INTO activity (deal_id,user_id,event,created_at) VALUES (3,2,'Этап изменён','2026-11-25 08:00:00'),(3,3,'Своё','2026-11-25 08:00:00');
INSERT INTO tasks (created_at,title,task_type,deal_id,owner_id,due_at) VALUES ('2026-10-01 07:00:00','t','Связаться',3,3,'2026-11-25T18:00:00.000Z');
-- GET boss /api/reports/day?pipeline_ids=20&owner_id=3 | просрочена 1, на сегодня 1, без задач 0, заявка 1; свои действия в «изменилось» не попадают
-- GET boss /api/reports/day?pipeline_ids=20&owner_id=2 | без задачи — Бета
-- GET boss /api/reports/day?pipeline_ids=20&owner_id=3&drill=day.3.overdue | Гамма
