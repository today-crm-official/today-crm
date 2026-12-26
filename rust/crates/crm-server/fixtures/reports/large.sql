-- 2305 сделок: точные пороги времени первого касания, кавычки, перевод строки и знаки вне BMP в названиях, длинные списки.
INSERT INTO users (id,name,email,password_hash) VALUES (2,'Саша','owner@example.test','x');
INSERT INTO pipelines (id,name,sort_order) VALUES (20,'Входящие',10);
INSERT INTO stages (id,pipeline_id,name,sort_order,kind) VALUES (21,20,'КП',1,'active'),(22,20,'Отказ',2,'lost');
CREATE TEMP TABLE n AS WITH RECURSIVE n(i) AS (VALUES(0) UNION ALL SELECT i+1 FROM n WHERE i<2304)
  SELECT i,strftime('%Y-%m-%dT%H:%M:%fZ','2026-11-02 08:00:00','+'||(i%9)||' hours') at,
    -- 0, на миллисекунду меньше 15 минут, 15 минут, час, час и миллисекунда, 4 часа, сутки, неделя
    CASE i%8 WHEN 0 THEN 0 WHEN 1 THEN 899.999 WHEN 2 THEN 900 WHEN 3 THEN 3600 WHEN 4 THEN 3600.001 WHEN 5 THEN 14400
      WHEN 6 THEN 86400 ELSE 604800 END wait FROM n;
INSERT INTO deals (id,name,stage_id,owner_id,price,loss_reason,created_at,updated_at)
  SELECT i+1,'Тест "🚀"'||char(10)||i,CASE WHEN i%3 THEN 21 ELSE 22 END,2,i/100.0,'Дорого "или нет"',at,at FROM n;
INSERT INTO notes (deal_id,user_id,body,created_at)
  SELECT i+1,2,'тест',strftime('%Y-%m-%dT%H:%M:%fZ',at,'+'||wait||' seconds') FROM n;
-- NOW 2026-12-15T12:00:00Z
-- GET boss /api/reports?pipeline_ids=20&from=2026-11-01&to=2026-11-30 | больше 1024 строк «Контроля» и брошенных, 512 сделок причины, пять самых давних сделок этапа
-- GET boss /api/reports?pipeline_ids=20&from=2026-11-01&to=2026-11-30&tab=ceo | вкладка
-- GET boss /api/reports?pipeline_ids=20&from=2026-11-01&to=2026-11-30&tab=rop | вкладка
-- GET boss /api/reports?pipeline_ids=20&from=2026-11-01&to=2026-11-30&tab=control | вкладка
