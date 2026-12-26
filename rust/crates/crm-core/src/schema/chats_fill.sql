-- Список разговоров с нуля. У строки с MAX(id) SQLite берёт и остальные столбцы без агрегата — из последнего сообщения.
INSERT INTO comms_chats (place,conv_key,integration_id,channel,last_id,waiting,unseen,owner_id) SELECT COALESCE(c.deal_id, -c.inbox_lead_id, 0) place,c.conv_key,c.integration_id,c.channel,MAX(c.id) last_id,
  c.direction='incoming' waiting,SUM((c.direction='incoming' AND c.seen_at IS NULL)) unseen,
  (SELECT d.owner_id FROM deals d WHERE d.id=c.deal_id) owner_id
FROM deal_communications c WHERE c.kind='message' AND c.source='integration' AND c.integration_id IS NOT NULL
AND c.conv_key IS NOT NULL AND c.channel IS NOT NULL AND c.peer IS NOT NULL AND c.peer<>'' GROUP BY 1,2;
