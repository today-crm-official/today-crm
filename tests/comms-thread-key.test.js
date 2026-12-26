// Ключ разговора мессенджера: секрет comms_thread_secret создаёт подготовка базы, запись и чтение его только читают
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { cookieClient, openServer } from './api-harness.mjs';
import { bridge, bridgeKey, enter, withServer } from './comms-kit.mjs';
import { createDb, threadKey } from './crm-kit.mjs';

const SECRET_SQL = "SELECT value FROM app_settings WHERE key='comms_thread_secret'";

test('свежая база после подготовки уже держит секрет ключа разговора, повторная подготовка его не меняет', () => {
  const dir = mkdtempSync(join(tmpdir(), 'today-thread-key-'));
  try {
    const path = join(dir, 'fresh.db');
    const db = createDb(path);
    const secret = db.prepare(SECRET_SQL).pluck().get();
    db.close();
    assert.match(secret, /^[0-9a-f]{64}$/);
    const again = createDb(path);
    assert.equal(again.prepare(SECRET_SQL).pluck().get(), secret);
    again.close();
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('написание номера не важно, ник и другой канал — другой разговор; после перезапуска ключ тот же', async () => {
  const { db, base } = await openServer('thread-key');
  const account = { email: 'admin@example.test', password: 'passphrase-for-tests' };
  const admin = cookieClient(base);
  await admin('/setup', 'POST', { name: 'Админ', ...account });
  const [pipeline] = await admin('/pipelines');
  const [stage] = await admin('/stages?pipeline_id=' + pipeline.id);
  const deal = (await admin('/deals', 'POST', { name: 'Сделка', stage_id: stage.id }, 201)).id;
  const { id: keyId, token } = bridgeKey(db);
  const link = Number(
    db
      .prepare(
        `INSERT INTO integration_links (name,kind,channels_json,pipeline_id,api_key_id)
          VALUES ('Мостик','messaging','["whatsapp","telegram"]',?,?)`,
      )
      .run(pipeline.id, keyId).lastInsertRowid,
  );
  let number = 0;
  const write = async (channel, peer, at = base) => {
    const { status, data } = await bridge(at, token, 'messages', {
      external_id: 'm-' + ++number,
      direction: 'incoming',
      channel,
      peer,
      text: 'Привет',
      deal_id: deal,
    });
    assert.equal(status, 201, JSON.stringify(data));
    return db.prepare('SELECT conv_key FROM deal_communications WHERE id=?').pluck().get(data.id);
  };
  const key = await write('whatsapp', '+7 916 123-45-67');
  assert.match(key, /^[\w-]{22}$/);
  assert.equal(key, threadKey(db, link, 'whatsapp', '+7 916 123-45-67'));
  assert.equal(await write('whatsapp', '+79161234567'), key);
  const nick = await write('telegram', '@oleg');
  assert.notEqual(nick, key);
  assert.equal(nick, threadKey(db, link, 'telegram', '@oleg'));

  await withServer({}, async second => {
    assert.equal(await write('whatsapp', '89161234567', second), key);
    const client = await enter(second, account);
    const { conversations } = await client(`/deals/${deal}/conversations`);
    assert.deepEqual(conversations.map(item => item.thread).sort(), [key, nick].sort());
  });
});
