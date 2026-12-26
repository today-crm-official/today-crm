-- «Сумма в работе», затем ответы: «ответил» — только после первого касания, скорость — от первого неотвеченного входящего.
INSERT INTO users (id,name,email,password_hash) VALUES (2,'Оля','olya@example.test','x'),(3,'Маша','masha@example.test','x');
INSERT INTO pipelines (id,name,sort_order) VALUES (20,'Продажи',1);
INSERT INTO stages (id,pipeline_id,name,sort_order,kind) VALUES (21,20,'Новая заявка',0,'active'),(22,20,'Отправили КП',1,'active'),
  (23,20,'Договор',2,'active'),(24,20,'Успешно',10000,'won');
INSERT INTO deals (id,name,stage_id,owner_id,price,created_at,updated_at) VALUES (1,'Ранняя',21,2,100,'2026-11-10 09:00:00','2026-11-10 09:00:00'),
  (2,'На КП',22,2,200,'2026-11-10 09:00:00','2026-11-10 09:00:00'),(3,'Договор без бюджета',23,2,0,'2026-11-10 09:00:00','2026-11-10 09:00:00'),
  (4,'Выиграна',24,2,500,'2026-11-10 09:00:00','2026-11-10 09:00:00');
-- NOW 2026-12-05T12:00:00Z
-- GET boss /api/reports?pipeline_ids=20&from=2026-11-01&to=2026-11-30 | в работе 2 сделки на 200, с бюджетом одна
-- GET boss /api/reports?pipeline_ids=20&from=2026-11-01&to=2026-11-30&drill=m.all.late | Договор без бюджета, На КП
UPDATE stages SET name='Думает' WHERE id=22;
-- GET boss /api/reports?pipeline_ids=20&from=2026-11-01&to=2026-11-30 | без этапов КП и встречи считать не с чего
INSERT INTO pipelines (id,name,sort_order) VALUES (30,'Заявки',9);
INSERT INTO stages (id,pipeline_id,name,sort_order,kind) VALUES (31,30,'Новая заявка',0,'active'),(32,30,'Взяли в работу',1,'active'),
  (33,30,'Успешно',10000,'won');
INSERT INTO deals (id,name,stage_id,owner_id,created_at,updated_at) VALUES (11,'А',31,3,'2026-11-10 07:00:00','2026-11-10 07:00:00'),
  (12,'Б',31,3,'2026-11-10 07:00:00','2026-11-10 07:00:00'),(13,'В',31,3,'2026-11-10 07:00:00','2026-11-10 07:00:00');
INSERT INTO deal_communications (deal_id,user_id,kind,direction,body,created_at) VALUES
  -- А: заявка, ответ менеджера, два вопроса подряд, один ответ через 3 часа после первого вопроса
  (11,NULL,'message','incoming','x','2026-11-10 07:00:00'),(11,3,'message','outgoing','x','2026-11-10 08:00:00'),
  (11,NULL,'message','incoming','x','2026-11-10 09:00:00'),(11,NULL,'message','incoming','x','2026-11-10 10:00:00'),
  (11,3,'message','outgoing','x','2026-11-10 12:00:00'),
  -- Б: менеджер написал, клиент молчит. В: никто не написал
  (12,NULL,'message','incoming','x','2026-11-10 07:00:00'),(12,3,'message','outgoing','x','2026-11-10 08:00:00'),
  (13,NULL,'message','incoming','x','2026-11-10 07:00:00');
-- GET boss /api/reports?pipeline_ids=30&from=2026-11-01&to=2026-11-30&scope=new | касаний 2, ответил 1 (50%), ответ за 180 минут
-- GET boss /api/reports?pipeline_ids=30&from=2026-11-01&to=2026-11-30 | вопрос директору — про одного лида без касания, про бюджет вопроса нет
-- GET boss /api/reports?pipeline_ids=30&from=2026-11-01&to=2026-11-30&drill=m.all.replied | А
-- GET boss /api/reports/compare?pipeline_ids=30&from=2026-11-01&to=2026-11-30 | «Сравнение» считает так же
