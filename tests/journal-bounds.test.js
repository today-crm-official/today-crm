// Дни фильтров — московские, а сервер живёт по UTC: день D идёт с D-1 21:00 до D 20:59:59 UTC. Проверка на краях суток
// в «Журнале действий», в истории API, в фильтре сделок и в поиске.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { startServer } from './access-helpers.mjs';
import { newKeyToken, sha256 } from './crm-kit.mjs';

const { db, call, owner, newPipeline } = await startServer('journal-bounds');
const pipe = await newPipeline('Воронка');
const times = [];
for (const day of ['2026-11-22', '2026-11-23', '2026-11-24', '2026-11-25'])
  for (const time of ['00:00:00', '20:59:59', '21:00:00', '21:01:00', '23:59:59']) times.push(`${day} ${time}`);
const deal = db
  .prepare("INSERT INTO deals (name,stage_id,owner_id) VALUES ('Журнальная',?,1)")
  .run(pipe.active).lastInsertRowid;
const contact = db.prepare("INSERT INTO contacts (name) VALUES ('Контакт')").run().lastInsertRowid;
db.prepare('DELETE FROM activity').run();
db.prepare('DELETE FROM entity_activity').run();
for (const at of times) {
  db.prepare('INSERT INTO activity (deal_id,user_id,event,created_at) VALUES (?,1,?,?)').run(deal, at, at);
  db.prepare(
    "INSERT INTO entity_activity (entity_type,entity_id,user_id,event,created_at) VALUES ('contact',?,1,?,?)",
  ).run(contact, at, at);
  db.prepare('INSERT INTO deals (name,stage_id,owner_id,created_at,updated_at) VALUES (?,?,1,?,?)').run(
    `Сутки ${at}`,
    pipe.active,
    at,
    at,
  );
}
// московские день и время отметки
const moscow = at => new Date(Date.parse(at.replace(' ', 'T') + 'Z') + 3 * 3600000).toISOString();
const inDays = (from, to) =>
  times.filter(at => (!from || moscow(at).slice(0, 10) >= from) && (!to || moscow(at).slice(0, 10) <= to));
const get = async (path, headers) => {
  const { status, body } = await call(headers ? '' : owner, 'GET', path, undefined, headers);
  assert.equal(status, 200, `${path}: ${JSON.stringify(body)}`);
  return body;
};
const RANGES = [
  ['2026-11-24', '2026-11-24'],
  ['2026-11-23', '2026-11-24'],
  ['2026-11-24', ''],
  ['', '2026-11-23'],
];

test('московский день 24.11 — от 23.11 21:00 до 24.11 20:59:59 UTC', () => {
  assert.deepEqual(inDays('2026-11-24', '2026-11-24'), [
    '2026-11-23 21:00:00',
    '2026-11-23 21:01:00',
    '2026-11-23 23:59:59',
    '2026-11-24 00:00:00',
    '2026-11-24 20:59:59',
  ]);
});

test('журнал действий: дни и время суток — московские', async () => {
  const events = async query =>
    (await get(`/reports/journal?limit=500${query}`)).map(item => item.event).filter(event => times.includes(event));
  for (const [from, to] of RANGES) {
    const want = inDays(from, to);
    // и сделка, и контакт
    assert.deepEqual((await events(`&from=${from}&to=${to}`)).sort(), [...want, ...want].sort(), `${from}…${to}`);
  }
  const night = await events('&from=2026-11-24&to=2026-11-24&time_from=00:00&time_to=00:30');
  assert.deepEqual([...new Set(night)].sort(), ['2026-11-23 21:00:00', '2026-11-23 21:01:00']);
});

test('история API: границы — секунды, края входят', async () => {
  const token = newKeyToken();
  db.prepare('INSERT INTO api_keys (name,prefix,token_hash,scopes_json) VALUES (?,?,?,?)').run(
    'История',
    token.slice(0, 13),
    sha256(token),
    '["crm:read"]',
  );
  const unix = at => Date.parse(at.replace(' ', 'T') + 'Z') / 1000;
  const [from, to] = ['2026-11-23 21:00:00', '2026-11-24 20:59:59'];
  const body = await get(
    `/v4/today/history?limit=250&filter[entity_type]=leads&filter[entity_id][]=${deal}` +
      `&filter[created_at][from]=${unix(from)}&filter[created_at][to]=${unix(to)}`,
    { Authorization: `Bearer ${token}` },
  );
  const events = body._embedded.history.map(item => item.text);
  assert.deepEqual(events.sort(), inDays('2026-11-24', '2026-11-24'));
});

test('фильтр сделок и поиск: дни — московские', async () => {
  const names = list => list.map(row => row.name.replace('Сутки ', '')).filter(name => times.includes(name));
  for (const [from, to] of RANGES) {
    const filter = encodeURIComponent(JSON.stringify({ createdFrom: from, createdTo: to }));
    const deals = await get(`/deals?pipeline_id=${pipe.id}&filter=${filter}&limit=500`);
    assert.deepEqual(names(deals).sort(), inDays(from, to), `фильтр ${from}…${to}`);
    const found = await get(`/search?q=${encodeURIComponent('Сутки')}&from=${from}&to=${to}&limit=100`);
    assert.deepEqual(names(found.deals).sort(), inDays(from, to), `поиск ${from}…${to}`);
  }
});
