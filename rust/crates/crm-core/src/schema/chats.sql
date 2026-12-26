-- Список разговоров «Диалогов». place — номер сделки, минус номер заявки или 0 у диалога без заявки. Строку ведут
-- триггеры ленты и сделок: места записи сообщений о списке не знают.
CREATE TABLE IF NOT EXISTS comms_chats (
  place INTEGER NOT NULL,
  conv_key TEXT NOT NULL,
  integration_id INTEGER NOT NULL,
  channel TEXT NOT NULL,
  last_id INTEGER NOT NULL,
  waiting INTEGER NOT NULL CHECK(waiting IN (0,1)),
  unseen INTEGER NOT NULL DEFAULT 0,
  owner_id INTEGER,
  PRIMARY KEY (place, conv_key)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS idx_comms_chats_last ON comms_chats(last_id);
CREATE INDEX IF NOT EXISTS idx_comms_chats_conv ON comms_chats(conv_key);
CREATE INDEX IF NOT EXISTS idx_comms_chats_waiting ON comms_chats(last_id) WHERE waiting=1;
CREATE INDEX IF NOT EXISTS idx_comms_chats_channel ON comms_chats(channel, last_id);
CREATE INDEX IF NOT EXISTS idx_comms_chats_channel_waiting ON comms_chats(channel, last_id) WHERE waiting=1;
CREATE INDEX IF NOT EXISTS idx_comms_chats_owner ON comms_chats(owner_id, last_id);
CREATE INDEX IF NOT EXISTS idx_comms_chats_leads ON comms_chats(last_id) WHERE place<=0;
CREATE TRIGGER IF NOT EXISTS comms_chats_owner AFTER UPDATE OF owner_id ON deals
    WHEN OLD.owner_id IS NOT NEW.owner_id BEGIN
      UPDATE comms_chats SET owner_id=NEW.owner_id WHERE place=NEW.id;
    END;
CREATE TRIGGER IF NOT EXISTS comms_chats_insert AFTER INSERT ON deal_communications
    WHEN NEW.kind='message' AND NEW.source='integration' AND NEW.integration_id IS NOT NULL
  AND NEW.conv_key IS NOT NULL AND NEW.channel IS NOT NULL AND NEW.peer IS NOT NULL AND NEW.peer<>'' BEGIN
  INSERT INTO comms_chats (place,conv_key,integration_id,channel,last_id,waiting,unseen,owner_id)
  VALUES (COALESCE(NEW.deal_id, -NEW.inbox_lead_id, 0),NEW.conv_key,NEW.integration_id,NEW.channel,NEW.id,NEW.direction='incoming',
    (NEW.direction='incoming' AND NEW.seen_at IS NULL),(SELECT d.owner_id FROM deals d WHERE d.id=NEW.deal_id))
  ON CONFLICT(place,conv_key) DO UPDATE SET
    owner_id=excluded.owner_id,
    integration_id=CASE WHEN excluded.last_id>=last_id THEN excluded.integration_id ELSE integration_id END,
    channel=CASE WHEN excluded.last_id>=last_id THEN excluded.channel ELSE channel END,
    waiting=CASE WHEN excluded.last_id>=last_id THEN excluded.waiting ELSE waiting END,
    unseen=unseen+excluded.unseen,
    last_id=MAX(last_id,excluded.last_id); END;
CREATE TRIGGER IF NOT EXISTS comms_chats_seen AFTER UPDATE OF seen_at ON deal_communications
    WHEN NEW.kind='message' AND NEW.source='integration' AND NEW.integration_id IS NOT NULL
  AND NEW.conv_key IS NOT NULL AND NEW.channel IS NOT NULL AND NEW.peer IS NOT NULL AND NEW.peer<>'' AND NEW.direction='incoming' AND (OLD.seen_at IS NULL)<>(NEW.seen_at IS NULL) BEGIN
      UPDATE comms_chats SET unseen=MAX(unseen+(NEW.seen_at IS NULL)-(OLD.seen_at IS NULL),0)
        WHERE place=COALESCE(NEW.deal_id, -NEW.inbox_lead_id, 0) AND conv_key=NEW.conv_key;
    END;
CREATE TRIGGER IF NOT EXISTS comms_chats_move_out
    AFTER UPDATE OF deal_id,inbox_lead_id,chat_id,conv_key,integration_id ON deal_communications
    WHEN (OLD.deal_id IS NOT NEW.deal_id OR OLD.chat_id IS NOT NEW.chat_id OR OLD.inbox_lead_id IS NOT NEW.inbox_lead_id
  OR OLD.conv_key IS NOT NEW.conv_key OR OLD.integration_id IS NOT NEW.integration_id) AND OLD.kind='message' AND OLD.source='integration' AND OLD.integration_id IS NOT NULL
  AND OLD.conv_key IS NOT NULL AND OLD.channel IS NOT NULL AND OLD.peer IS NOT NULL AND OLD.peer<>'' BEGIN
  UPDATE comms_chats SET unseen=MAX(unseen-(OLD.direction='incoming' AND OLD.seen_at IS NULL),0) WHERE place=COALESCE(OLD.deal_id, -OLD.inbox_lead_id, 0) AND conv_key=OLD.conv_key;
  DELETE FROM comms_chats WHERE place=COALESCE(OLD.deal_id, -OLD.inbox_lead_id, 0) AND conv_key=OLD.conv_key AND last_id=OLD.id
    AND (SELECT MAX(c.id) FROM deal_communications c
  WHERE ((OLD.deal_id IS NOT NULL AND c.deal_id=OLD.deal_id)
      OR (OLD.chat_id IS NOT NULL AND c.chat_id=OLD.chat_id) OR (OLD.inbox_lead_id IS NOT NULL AND c.inbox_lead_id=OLD.inbox_lead_id))
    AND c.conv_key=OLD.conv_key AND c.kind='message' AND c.source='integration' AND c.integration_id IS NOT NULL
  AND c.conv_key IS NOT NULL AND c.channel IS NOT NULL AND c.peer IS NOT NULL AND c.peer<>'') IS NULL;
  UPDATE comms_chats SET (last_id,waiting)=(SELECT c.id,c.direction='incoming' FROM deal_communications c
      WHERE c.id=(SELECT MAX(c.id) FROM deal_communications c
  WHERE ((OLD.deal_id IS NOT NULL AND c.deal_id=OLD.deal_id)
      OR (OLD.chat_id IS NOT NULL AND c.chat_id=OLD.chat_id) OR (OLD.inbox_lead_id IS NOT NULL AND c.inbox_lead_id=OLD.inbox_lead_id))
    AND c.conv_key=OLD.conv_key AND c.kind='message' AND c.source='integration' AND c.integration_id IS NOT NULL
  AND c.conv_key IS NOT NULL AND c.channel IS NOT NULL AND c.peer IS NOT NULL AND c.peer<>''))
    WHERE place=COALESCE(OLD.deal_id, -OLD.inbox_lead_id, 0) AND conv_key=OLD.conv_key AND last_id=OLD.id; END;
CREATE TRIGGER IF NOT EXISTS comms_chats_move_in
    AFTER UPDATE OF deal_id,inbox_lead_id,chat_id,conv_key,integration_id ON deal_communications
    WHEN (OLD.deal_id IS NOT NEW.deal_id OR OLD.chat_id IS NOT NEW.chat_id OR OLD.inbox_lead_id IS NOT NEW.inbox_lead_id
  OR OLD.conv_key IS NOT NEW.conv_key OR OLD.integration_id IS NOT NEW.integration_id) AND NEW.kind='message' AND NEW.source='integration' AND NEW.integration_id IS NOT NULL
  AND NEW.conv_key IS NOT NULL AND NEW.channel IS NOT NULL AND NEW.peer IS NOT NULL AND NEW.peer<>'' BEGIN
  INSERT INTO comms_chats (place,conv_key,integration_id,channel,last_id,waiting,unseen,owner_id)
  VALUES (COALESCE(NEW.deal_id, -NEW.inbox_lead_id, 0),NEW.conv_key,NEW.integration_id,NEW.channel,NEW.id,NEW.direction='incoming',
    (NEW.direction='incoming' AND NEW.seen_at IS NULL),(SELECT d.owner_id FROM deals d WHERE d.id=NEW.deal_id))
  ON CONFLICT(place,conv_key) DO UPDATE SET
    owner_id=excluded.owner_id,
    integration_id=CASE WHEN excluded.last_id>=last_id THEN excluded.integration_id ELSE integration_id END,
    channel=CASE WHEN excluded.last_id>=last_id THEN excluded.channel ELSE channel END,
    waiting=CASE WHEN excluded.last_id>=last_id THEN excluded.waiting ELSE waiting END,
    unseen=unseen+excluded.unseen,
    last_id=MAX(last_id,excluded.last_id); END;
CREATE TRIGGER IF NOT EXISTS comms_chats_delete AFTER DELETE ON deal_communications
    WHEN OLD.kind='message' AND OLD.source='integration' AND OLD.integration_id IS NOT NULL
  AND OLD.conv_key IS NOT NULL AND OLD.channel IS NOT NULL AND OLD.peer IS NOT NULL AND OLD.peer<>'' BEGIN
  UPDATE comms_chats SET unseen=MAX(unseen-(OLD.direction='incoming' AND OLD.seen_at IS NULL),0) WHERE place=COALESCE(OLD.deal_id, -OLD.inbox_lead_id, 0) AND conv_key=OLD.conv_key;
  DELETE FROM comms_chats WHERE place=COALESCE(OLD.deal_id, -OLD.inbox_lead_id, 0) AND conv_key=OLD.conv_key AND last_id=OLD.id
    AND (SELECT MAX(c.id) FROM deal_communications c
  WHERE ((OLD.deal_id IS NOT NULL AND c.deal_id=OLD.deal_id)
      OR (OLD.chat_id IS NOT NULL AND c.chat_id=OLD.chat_id) OR (OLD.inbox_lead_id IS NOT NULL AND c.inbox_lead_id=OLD.inbox_lead_id))
    AND c.conv_key=OLD.conv_key AND c.kind='message' AND c.source='integration' AND c.integration_id IS NOT NULL
  AND c.conv_key IS NOT NULL AND c.channel IS NOT NULL AND c.peer IS NOT NULL AND c.peer<>'') IS NULL;
  UPDATE comms_chats SET (last_id,waiting)=(SELECT c.id,c.direction='incoming' FROM deal_communications c
      WHERE c.id=(SELECT MAX(c.id) FROM deal_communications c
  WHERE ((OLD.deal_id IS NOT NULL AND c.deal_id=OLD.deal_id)
      OR (OLD.chat_id IS NOT NULL AND c.chat_id=OLD.chat_id) OR (OLD.inbox_lead_id IS NOT NULL AND c.inbox_lead_id=OLD.inbox_lead_id))
    AND c.conv_key=OLD.conv_key AND c.kind='message' AND c.source='integration' AND c.integration_id IS NOT NULL
  AND c.conv_key IS NOT NULL AND c.channel IS NOT NULL AND c.peer IS NOT NULL AND c.peer<>''))
    WHERE place=COALESCE(OLD.deal_id, -OLD.inbox_lead_id, 0) AND conv_key=OLD.conv_key AND last_id=OLD.id; END;
