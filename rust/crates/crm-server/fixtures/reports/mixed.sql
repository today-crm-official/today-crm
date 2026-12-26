-- Две воронки, COUNT сделок (подставляет тест): переходы в одну секунду, события до создания и после закрытия, непонятные
-- даты, задачи в корзине, сделки без владельца. Одинаковые даты делают порядок сделок видимым.
INSERT INTO users (id,name,email,password_hash,role_id) VALUES (2,'anna','anna@example.test','x',102),(3,'boris','boris@example.test','x',102),
  (4,'bot','bot@example.test','x',102);
INSERT INTO pipelines (id,name,sort_order) VALUES (20,'Заявки',9),(30,'Холодная база',9);
INSERT INTO stages (id,pipeline_id,name,sort_order,kind) VALUES (21,20,'Новая',1,'active'),(22,20,'КП',2,'active'),(23,20,'Успех',3,'won'),
  (24,20,'Отказ',4,'lost'),(31,30,'База',1,'active'),(32,30,'Контакт',2,'active'),(33,30,'Пинг',3,'active');
INSERT INTO report_stage_roles (stage_id,role) VALUES (32,'first_touch'),(33,'ping');
CREATE TEMP TABLE n AS WITH RECURSIVE n(i) AS (VALUES(0) UNION ALL SELECT i+1 FROM n WHERE i<COUNT-1)
  SELECT i,i+1 id,CASE i%7 WHEN 0 THEN 21 WHEN 1 THEN 22 WHEN 2 THEN 23 WHEN 3 THEN 24 WHEN 4 THEN 31 WHEN 5 THEN 32 ELSE 33 END stage,
    CASE i%5 WHEN 0 THEN 2 WHEN 1 THEN 3 WHEN 3 THEN 4 WHEN 4 THEN 2 END owner,
    CASE WHEN i%4 THEN '2026-11-01 21:00:00' ELSE '2026-10-30 21:00:00' END made FROM n;
INSERT INTO deals (id,name,stage_id,owner_id,price,source,loss_reason,created_at,updated_at)
  SELECT id,'Обращение '||i,stage,owner,CASE WHEN i%3 THEN 150.25 ELSE 0 END,CASE WHEN i%3 THEN ' сайт ' ELSE '' END,
    CASE WHEN i%4 THEN 'цена' ELSE '' END,made,'2026-11-30 20:59:59' FROM n;
INSERT INTO deal_stage_history (deal_id,from_stage_id,to_pipeline_id,to_stage_id,to_stage_name,user_id,created_at)
  SELECT id,was,pipe,stage,'этап',who,at FROM (
    SELECT id,1 step,NULL was,20 pipe,21 stage,NULL who,made at FROM n WHERE i%11
    UNION ALL SELECT id,2,21,30,32,3,'2026-11-01 21:00:00' FROM n WHERE i%11
    UNION ALL SELECT id,3,32,30,33,2,'2026-11-02 21:01:00' FROM n WHERE i%11 AND i%2
    UNION ALL SELECT id,4,32,CASE WHEN stage>=31 THEN 30 ELSE 20 END,stage,owner,'2026-11-30 20:59:59' FROM n WHERE i%11
    -- строки старого этапа добавили после закрытия, несколько переходов в одну секунду
    UNION ALL SELECT id,5,stage,20,21,3,'2026-11-01 21:00:00' FROM n WHERE i%11 AND i%5=0
    UNION ALL SELECT id,6,21,CASE WHEN stage>=31 THEN 30 ELSE 20 END,stage,2,'2026-11-01 21:00:00' FROM n WHERE i%11 AND i%5=0
  ) ORDER BY id,step;
INSERT INTO tasks (title,deal_id,owner_id,task_type,created_at,due_at,completed_at,deleted_at)
  SELECT 'тест',id,who,type,made,due,done,gone FROM (
    SELECT id,1 step,2 who,'пинг' type,'2026-10-30 21:00:00' made,'2026-11-01 21:00:00' due,
      CASE WHEN i%5 THEN '2026-11-01 21:00:00' END done,CASE WHEN i%13=0 THEN '2026-11-30 20:59:59' END gone FROM n WHERE i%11
    UNION ALL SELECT id,2,3,CASE WHEN i%2 THEN 'КП' ELSE 'Встреча' END,'2026-11-01 21:00:00','2026-10-30 21:00:00',
      CASE WHEN i%7=0 THEN '2026-11-30 20:59:59' END,NULL FROM n WHERE i%11
    UNION ALL SELECT id,3,2,'пинг','2026-11-30 20:59:59',NULL,NULL,NULL FROM n WHERE i%11 AND i%17=0
  ) ORDER BY id,step;
INSERT INTO notes (deal_id,user_id,body,created_at)
  SELECT id,owner,'тест',CASE WHEN i%9 THEN '2026-11-01 21:00:00' ELSE 'не дата' END FROM n WHERE i%11 ORDER BY id;
INSERT INTO deal_communications (deal_id,user_id,kind,direction,body,created_at)
  SELECT id,who,'message',way,'тест',at FROM n,(SELECT 1 step,NULL who,'incoming' way,'2026-10-30 21:00:00' at
    UNION ALL SELECT 2,3,'outgoing','2026-11-01 21:00:00' UNION ALL SELECT 3,4,'outgoing','2026-11-02 21:02:00'
    UNION ALL SELECT 4,2,'outgoing','2026-11-02 21:03:00' UNION ALL SELECT 5,NULL,'incoming','2026-11-03 08:00:00'
    UNION ALL SELECT 6,NULL,'incoming','2026-11-03 09:00:00' UNION ALL SELECT 7,2,'outgoing','2026-11-30 20:59:59')
  ORDER BY id DESC,step;
UPDATE deals SET deleted_at='2026-11-30 20:59:59' WHERE id=COUNT;
-- NOW 2026-12-15T12:00:00Z
-- GET boss /api/reports/team?pipeline_ids=20,30 | все воронки
-- GET boss /api/reports/team?pipeline_ids=20&period=week | одна воронка, неделя
-- GET anna /api/reports/team?pipeline_ids=30 | только свои сделки
-- GET boss /api/reports?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30 | весь отчёт
-- GET boss /api/reports?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30&tab=ceo | вкладка
-- GET boss /api/reports?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30&tab=rop | вкладка
-- GET boss /api/reports?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30&tab=control | вкладка
-- GET[en] boss /api/reports?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30&scope=new&owner_ids=2 | лиды периода одного менеджера, по-английски
-- GET boss /api/reports?pipeline_ids=30&from=2026-11-01&to=2026-11-30&scope=new | исходящая воронка
-- GET[sr] boss /api/reports?pipeline_ids=20,30&from=2026-12-01&to=2026-12-05 | пустой период, по-сербски
-- GET boss /api/reports?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30&owner_ids=2,3 | двое
-- GET anna /api/reports?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30 | только свои сделки
-- GET boss /api/reports?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30&drill=m.all.worked | сделки цифры
-- GET boss /api/reports?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30&drill=m.all.replied | сделки цифры
-- GET boss /api/reports?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30&drill=m.all.abandoned | сделки цифры
-- GET boss /api/reports?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30&drill=m.all.won_period | сделки цифры
-- GET boss /api/reports?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30&drill=ceo.check | сделки цифры
-- GET boss /api/reports?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30&drill=ctl.all.overdue | сделки цифры
-- GET boss /api/reports?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30&drill=src.0.leads | сделки цифры
-- GET boss /api/reports?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30&drill=coh.2026-11-02.touched | сделки цифры
-- GET boss /api/reports?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30&drill=st.21.passed | сделки цифры
-- GET boss /api/reports?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30&drill=st.22.now | сделки цифры
-- GET boss /api/reports?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30&drill=funnel.reached.32 | сделки цифры
-- GET boss /api/reports?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30&drill=funnel.now.31 | сделки цифры
-- GET boss /api/reports?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30&drill=нет | неизвестная цифра
-- GET boss /api/reports/compare?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30 | сравнение
-- GET[en] boss /api/reports/compare?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30&owner_ids=3,4 | двое, по-английски
-- GET boss /api/reports/compare?pipeline_ids=30&from=2026-11-01&to=2026-11-30&abandon_days=40 | свой порог простоя
-- GET boss /api/reports/compare?pipeline_ids=20,30&from=2026-12-01&to=2026-12-31 | данные прошлого периода
-- GET anna /api/reports/compare?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30 | только свои сделки
-- GET boss /api/reports/compare?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30&drill=c.2.first_touches | ячейка
-- GET boss /api/reports/compare?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30&drill=c.2.pings | ячейка
-- GET boss /api/reports/compare?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30&drill=c.2.messages | ячейка
-- GET boss /api/reports/compare?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30&drill=c.2.tasks_done | ячейка
-- GET boss /api/reports/compare?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30&drill=c.2.moves | ячейка
-- GET boss /api/reports/compare?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30&drill=c.2.replied | ячейка
-- GET boss /api/reports/compare?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30&drill=c.2.proposal | ячейка
-- GET boss /api/reports/compare?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30&drill=c.2.meeting | ячейка
-- GET boss /api/reports/compare?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30&drill=c.2.won | ячейка
-- GET boss /api/reports/compare?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30&drill=c.2.revenue | ячейка
-- GET boss /api/reports/compare?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30&drill=c.2.avg_check | ячейка
-- GET boss /api/reports/compare?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30&drill=c.2.replied_pct | ячейка
-- GET boss /api/reports/compare?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30&drill=c.2.proposal_pct | ячейка
-- GET boss /api/reports/compare?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30&drill=c.2.meeting_pct | ячейка
-- GET boss /api/reports/compare?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30&drill=c.2.won_pct | ячейка
-- GET boss /api/reports/compare?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30&drill=c.2.reaction_min | ячейка
-- GET boss /api/reports/compare?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30&drill=c.2.on_time_pct | ячейка
-- GET boss /api/reports/compare?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30&drill=c.2.overdue | ячейка
-- GET boss /api/reports/compare?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30&drill=c.2.no_task | ячейка
-- GET boss /api/reports/compare?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30&drill=c.2.abandoned | ячейка
-- GET boss /api/reports/compare?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30&drill=c.2.open | ячейка
-- GET anna /api/reports/compare?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30&drill=c.2.messages | ячейка — только свои сделки
-- GET anna /api/reports/compare?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30&drill=c.3.messages | чужая ячейка
-- С посчитанной статистикой SQLite выбирает другой план: ответ тот же.
ANALYZE;
-- GET boss /api/reports?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30 | весь отчёт
-- GET boss /api/reports?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30&owner_ids=2 | один менеджер
-- GET boss /api/reports?pipeline_ids=20,30&from=2026-11-01&to=2026-11-30&owner_ids=2,3 | двое
