// Необязательный замер на копии базы scripts/seed-scale.mjs:
// node --test tests/comms-autoreply.speed.js с AUTOREPLY_SCALE=/tmp/scale.db
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { copyFileSync } from 'node:fs';
import { openServer } from './api-harness.mjs';
import { bridgeKey, waitFor } from './comms-kit.mjs';

test('приём входящего сообщения на большой базе', { skip: !process.env.AUTOREPLY_SCALE }, async t => {
  const { db, base } = await openServer('autoreply-speed', {}, file => copyFileSync(process.env.AUTOREPLY_SCALE, file));
  const { id: key, token } = bridgeKey(db);
  const hook = db
    .prepare(
      "INSERT INTO webhook_endpoints(name,url,secret,events_json) VALUES ('Тест','https://example.test/','test',?)",
    )
    .run('["message.send"]').lastInsertRowid;
  const link = db
    .prepare(
      "INSERT INTO integration_links(name,kind,channels_json,api_key_id,webhook_endpoint_id) VALUES ('Тест','messaging',?,?,?)",
    )
    .run('["telegram"]', key, hook).lastInsertRowid;
  const url = base + '/v1/messages';
  const deal_id = db.prepare('SELECT min(id) FROM deals').pluck().get();
  const headers = { 'Content-Type': 'application/json', Authorization: 'Bearer ' + token };
  let seq = 0;
  async function measure(n) {
    const times = [];
    for (let i = 0; i < n; i++) {
      const body = JSON.stringify({
        channel: 'telegram',
        text: 'Сколько стоит?',
        external_id: String(++seq),
        direction: 'incoming',
        deal_id,
        peer: 'peer' + seq,
      });
      const start = performance.now();
      const response = await fetch(url, { headers, method: 'POST', body });
      await response.text();
      times.push(performance.now() - start);
      assert.equal(response.status, 201);
    }
    return times;
  }
  await measure(50);
  const median = times => times.sort((a, b) => a - b)[Math.floor(times.length / 2)].toFixed(3);
  const before = await measure(200);
  t.diagnostic('Без правил, 200 POST, медиана мс ' + median(before));
  db.prepare(
    "INSERT INTO autoreply_rules (integration_id,kind,keywords_json,text,enabled) VALUES (?,'keywords',?,'Ответ',1)",
  ).run(link, '["сколько стоит"]');
  // По 20 разных собеседников в каждой серии, не упираясь в минутный предел.
  const times = [];
  for (let i = 0; i < 10; i++) {
    db.prepare('DELETE FROM autoreply_state WHERE integration_id=?').run(link);
    times.push(...(await measure(20)));
    const answers = db.prepare('SELECT count(*) FROM autoreply_state WHERE integration_id=?').pluck();
    assert.ok(await waitFor(() => answers.get(link) === 20));
  }
  t.diagnostic('Со срабатыванием, 200 POST, медиана мс ' + median(times));
});
