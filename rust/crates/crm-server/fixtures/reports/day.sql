-- «Мой день» и «Команда»: важные, давность просрочки, завтра, итог, следующая задача сделки, периоды.
INSERT INTO users (id,name,email,password_hash,role_id) VALUES (2,'Анна','anna@example.test','x',102),(3,'Борис','boris@example.test','x',102),
  (5,'Вера','vera@example.test','x',103);
INSERT INTO pipelines (id,name,sort_order) VALUES (20,'Продажи',9);
INSERT INTO stages (id,pipeline_id,name,sort_order,kind) VALUES (21,20,'В работе',0,'active');
INSERT INTO deals (id,name,stage_id,owner_id,created_at,updated_at) VALUES (1,'Альфа',21,2,'2026-12-01','2026-12-01'),
  (2,'Бета',21,2,'2026-12-01','2026-12-01'),(3,'Гамма',21,2,'2026-12-01','2026-12-01'),(4,'Дельта',21,3,'2026-12-01','2026-12-01');
INSERT INTO tasks (created_at,id,title,task_type,deal_id,owner_id,due_at,completed_at,important) VALUES
  ('2026-10-01 07:00:00',1,'вчера','Связаться',1,2,'2026-12-03T15:00:00.000Z',NULL,0),
  ('2026-10-01 07:00:00',2,'на этой неделе','Связаться',2,2,'2026-11-30T15:00:00.000Z',NULL,0),
  ('2026-10-01 07:00:00',3,'давно, важная','Связаться',3,2,'2026-10-01T15:00:00.000Z',NULL,1),
  ('2026-10-01 07:00:00',4,'сегодня в 15:00','Связаться',1,2,'2026-12-04T12:00:00.000Z',NULL,0),
  ('2026-10-01 07:00:00',5,'выполнена сегодня','Связаться',2,2,'2026-12-04T06:00:00.000Z','2026-12-04T07:00:00.000Z',0),
  ('2026-10-01 07:00:00',6,'завтра','Связаться',3,2,'2026-12-05T07:00:00.000Z',NULL,0),
  ('2026-10-01 07:00:00',7,'следующая неделя','Связаться',3,2,'2026-12-09T07:00:00.000Z',NULL,0);
INSERT INTO activity (deal_id,user_id,event,created_at) VALUES (1,2,'Этап изменён','2026-12-04 08:30:00');
-- Пятница 4 декабря 2026, 12:00 по Москве.
-- NOW 2026-12-04T09:00:00Z
-- GET boss /api/reports/day?pipeline_ids=20&owner_id=2 | просрочено 3 (вчера, неделя, давно), свежая сверху; у «Альфы» есть следующий срок; завтра 1
-- GET anna /api/reports/day?pipeline_ids=20 | свой день без номера сотрудника
-- GET anna /api/reports/day?pipeline_ids=20&owner_id=3 | чужой день вне видимости — открывается свой
INSERT INTO tasks (created_at,id,title,task_type,deal_id,owner_id,due_at,completed_at) VALUES
  ('2026-10-01 07:00:00',8,'срок на прошлой неделе, выполнена в среду','Связаться',2,2,'2026-11-20T07:00:00.000Z','2026-12-02T09:00:00.000Z');
-- GET boss /api/reports/day?pipeline_ids=20&owner_id=2&period=week | выполненная в среду — на среде; столбики сходятся с итогом
INSERT INTO users (id,name,email,password_hash) VALUES (4,'claude','robot@example.test','x');
INSERT INTO activity (id,deal_id,user_id,event,created_at) VALUES (11,1,3,'Теги изменены','2026-12-04 07:00:00'),
  (12,1,3,'Теги изменены','2026-12-01 10:00:00'),(13,1,NULL,'Теги изменены','2026-12-03 20:00:00'),(14,1,4,'Теги изменены','2026-12-04 07:30:00');
-- GET boss /api/reports/day?pipeline_ids=20&owner_id=2 | «изменилось»: чужие руки и автоматика за сутки — 2, загрузчик не считается
-- GET boss /api/reports/day?pipeline_ids=20&owner_id=2&period=week | за неделю — 3
DELETE FROM activity WHERE id BETWEEN 11 AND 14;
INSERT INTO tasks (created_at,id,title,task_type,deal_id,owner_id,due_at,completed_at) VALUES
  ('2026-10-01 07:00:00',9,'вчера выполнена','Связаться',2,2,'2026-12-03T08:00:00.000Z','2026-12-03T09:00:00.000Z');
-- GET boss /api/reports/day?pipeline_ids=20&owner_id=2&date=2026-12-03 | прошедший день — его план: невыполненные сверху, «Завтра» нет
INSERT INTO activity (deal_id,user_id,event,created_at) VALUES (2,2,'Примечание добавлено','2026-12-03 06:10:00'),
  (3,2,'Этап изменён','2026-12-03 14:45:00'),(3,3,'Теги изменены','2026-12-03 10:00:00');
-- GET boss /api/reports/day?pipeline_ids=20&owner_id=2&date=2026-12-03 | свои действия того дня, последние сверху, и работа по часам
-- GET vera /api/reports/day?pipeline_ids=20&owner_id=2&date=2026-12-03 | без права see.notes — без списка действий
DELETE FROM activity WHERE created_at LIKE '2026-12-03%';
-- GET boss /api/reports/team?pipeline_ids=20 | действие Анны в 11:30 по Москве; у Бориса сделка без задачи и действий нет
-- GET boss /api/reports/team?pipeline_ids=20&period=week | план — сегодня и завтра, выполненное за неделю
-- GET boss /api/reports/team?pipeline_ids=20&date=2026-12-03 | вчера: план вперёд пуст, выполненное — за тот день
INSERT INTO deals (id,name,stage_id,owner_id,created_at,updated_at,deleted_at) VALUES
  (5,'Удалённая',21,2,'2026-12-01','2026-12-01','2026-12-04 08:00:00');
INSERT INTO tasks (created_at,id,title,task_type,deal_id,owner_id,due_at) VALUES ('2026-10-01 07:00:00',10,'в корзине','Связаться',5,2,'2026-12-02T15:00:00.000Z'),
  ('2026-10-01 07:00:00',11,'в корзине','Связаться',5,2,'2026-12-04T13:00:00.000Z');
-- GET boss /api/reports/day?pipeline_ids=20&owner_id=2 | задач сделки из корзины не видно
-- GET boss /api/reports/team?pipeline_ids=20 | и в «Команде»
INSERT INTO contacts (id,name) VALUES (1,'Мария Соколова');
INSERT INTO companies (id,name) VALUES (1,'ООО «Ривьера Групп»');
UPDATE deals SET contact_id=1,company_id=1 WHERE id=1;
-- GET boss /api/reports/day?pipeline_ids=20&owner_id=2 | у задачи — главный контакт и компания сделки
UPDATE contacts SET deleted_at='2026-12-04 08:00:00' WHERE id=1;
-- GET boss /api/reports/day?pipeline_ids=20&owner_id=2 | контакт в корзине — без имени
-- Границы периодов по Москве. Суббота 5 декабря, 23:30 по Москве — в UTC ещё 20:30.
-- NOW 2026-12-05T20:30:00Z
-- GET boss /api/reports/day?pipeline_ids=20&owner_id=2 | 5 декабря
-- GET boss /api/reports/day?pipeline_ids=20&owner_id=2&period=week | с понедельника 30 ноября по 6 декабря
-- GET boss /api/reports/day?pipeline_ids=20&owner_id=2&period=month | декабрь, следующий период — январь
-- GET boss /api/reports/day?pipeline_ids=20&owner_id=2&date=2026-11-03 | выбранная дата
-- GET boss /api/reports/day?pipeline_ids=20&owner_id=2&period=year | неизвестный период — день
-- GET boss /api/reports/day?pipeline_ids=20&owner_id=2&period=range&date=2026-12-10&to=2026-12-03 | оба дня включительно, порядок не важен
-- GET boss /api/reports/day?pipeline_ids=20&owner_id=2&period=range&date=2026-01-01&to=2026-12-31 | не длиннее 93 дней
-- GET boss /api/reports/day?pipeline_ids=20&owner_id=2&period=range&date=2026-12-03 | период без конца — день
