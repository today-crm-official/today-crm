// Необязательный замер на копии базы scripts/seed-scale.mjs с перепиской и сотрудниками (--comms, --users):
// MAILING_SCALE=/tmp/scale.db node --test tests/comms-mailings.speed.js
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { copyFileSync } from 'node:fs';
import { cookieClient, openServer } from './api-harness.mjs';
import { waitFor } from './comms-kit.mjs';

test('отбор 2 000 адресатов и такт рассылки', { skip: !process.env.MAILING_SCALE }, async t => {
  const { db, base } = await openServer('mailing-scale', { TODAY_CRM_MAILING_TICK_MS: '5' }, file =>
    copyFileSync(process.env.MAILING_SCALE, file),
  );
  // рассылки ведёт тот, кто управляет подключениями: отбор у владельца идёт по всем сделкам
  db.prepare("UPDATE users SET role_id=(SELECT id FROM roles WHERE kind='owner') WHERE email='load01@load.test'").run();
  const client = cookieClient(base);
  await client('/login', 'POST', {
    email: 'load01@load.test',
    password: process.env.LOAD_PASSWORD || 'load-test-only',
  });
  const link = db.prepare("SELECT id FROM integration_links WHERE kind='messaging'").pluck().get();
  const hook = db
    .prepare(
      `INSERT INTO webhook_endpoints(name,url,secret,events_json)
    VALUES ('Тест','https://example.test/','test','["message.send"]')`,
    )
    .run().lastInsertRowid;
  db.prepare(`UPDATE integration_links SET webhook_endpoint_id=?,channels_json='["telegram"]' WHERE id=?`).run(
    hook,
    link,
  );
  const show = (title, times) => {
    times.sort((a, b) => a - b);
    t.diagnostic(`${title} (мс) p50 ${times[14].toFixed(3)}, p95 ${times[28].toFixed(3)}`);
  };
  const { mailing } = await client(
    '/mailings',
    'POST',
    { integration_id: link, channel: 'telegram', name: 'Проверка', text: 'Добрый день, {имя}!', pause_sec: 20 },
    201,
  );
  const preview = [];
  for (let i = 0; i < 32; i++) {
    const start = performance.now();
    const { count } = await client(`/mailings/${mailing.id}/preview`, 'POST', {});
    if (i >= 2) preview.push(performance.now() - start);
    assert.equal(count, 2000);
  }
  show('отбор 2 000 с исключением дублей', preview);
  await client(`/mailings/${mailing.id}/start`, 'POST', {});
  const last = db.prepare('SELECT max(message_id) FROM mailing_recipients WHERE mailing_id=?').pluck();
  const open = db.prepare("UPDATE mailings SET start_time='00:00',end_time='00:00',next_ms=0 WHERE id=?");
  const sent = db.prepare("UPDATE deal_communications SET status='sent' WHERE id=?");
  const ticks = [];
  for (let i = 0; i < 32; i++) {
    const before = last.get(mailing.id);
    if (before) sent.run(before);
    const start = performance.now();
    open.run(mailing.id);
    assert.ok(await waitFor(() => last.get(mailing.id) !== before));
    if (i >= 2) ticks.push(performance.now() - start);
  }
  // сюда входит ожидание такта (до 5 мс) и опроса теста (до 10 мс)
  show('сообщение после готовности очереди', ticks);
});
