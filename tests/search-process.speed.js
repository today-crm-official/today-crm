// Постоянный процесс поиска: авария, срок и нехватка памяти относятся только к начатому запросу, следующие проходят.
// Запросы __crash__ и __sleep__<мс> понимает только сервер с NODE_ENV=test
import assert from 'node:assert/strict';
import { request } from 'node:http';
import { test } from 'node:test';
import { setTimeout as sleep } from 'node:timers/promises';
import { ADMIN_LOGIN, cookieClient, openServer } from './api-harness.mjs';

async function setup() {
  const { base, db } = await openServer('search-process', {
    RATE_LIMIT: 'on',
    RATE_LIMIT_BURST: '5000',
    CRM_JOB_MS: '700',
    SEARCH_PER_CLIENT: '8',
    RATE_LIMIT_RPS: '2000',
  });
  const client = cookieClient(base, { lenient: true });
  await client('/setup', 'POST', { name: 'Поиск', ...ADMIN_LOGIN });
  const search = async (q, tab) => {
    const r = await client.send('/search?q=' + encodeURIComponent(q), { headers: { 'X-Tab': tab } });
    return { status: r.status, body: await r.json() };
  };
  // Тело у GET ничего не меняет: та же очередь, тот же ответ.
  const withBody = () =>
    new Promise((resolve, reject) => {
      const req = request(
        base + '/search?q=test',
        {
          headers: {
            cookie: client.cookie,
            'x-tab': 'E',
            'content-type': 'application/json',
            'content-length': '2',
          },
        },
        res => {
          res.on('error', reject);
          res.on('end', () => resolve(res.statusCode));
          res.resume();
        },
      );
      req.on('error', reject);
      req.end('{}');
    });
  return { search, db, client, withBody };
}

const failed = { status: 503, body: { error: 'Поиск не выполнился, повторите' } };

test('После аварии и тайм-аута поиска очередь продолжает работу', async () => {
  const { search, client, withBody } = await setup();
  for (const q of ['__crash__', '__sleep__2000']) {
    const first = search('__sleep__350', 'A');
    await sleep(50);
    const broken = search(q, 'B');
    await sleep(30);
    const next = search('Кипарис', 'C');
    const last = search('Дуб', 'D');
    const odd = withBody();
    await client('/tasks?q=План');
    assert.equal((await first).status, 200);
    assert.deepEqual(await broken, failed);
    assert.equal((await next).status, 200);
    assert.equal((await last).status, 200);
    assert.equal(await odd, 200);
  }
});

test('Превышение лимита SQLite при чтении выдачи не мешает следующему поиску', async () => {
  const { search, db, client } = await setup();
  const c = await client('/contacts', 'POST', { name: 'Берёза' });
  await search('Берёза', 'A');
  // Оставляем в индексе короткое имя. Только выдача одной записи
  // читает поле, которое не помещается в 32 МиБ SQLite.
  db.prepare("UPDATE contacts SET position=printf('%*s', 35000000, 'x') WHERE id=?").run(c.id);
  db.prepare("DELETE FROM search_dirty WHERE entity_id=? AND entity_type LIKE 'contact%'").run(c.id);
  const first = search('__sleep__200', 'A');
  await sleep(30);
  const big = search('Берёза', 'B');
  await sleep(30);
  const next = search('Апельсин', 'C');
  assert.equal((await first).status, 200);
  assert.deepEqual(await big, failed);
  assert.equal((await next).status, 200);
});

test('Повторные аварии поиска', async () => {
  const { search } = await setup();
  for (let i = 0; i < 10; i++) assert.deepEqual(await search('__crash__', 'X'), failed);
  assert.equal((await search('Снова', 'X')).status, 200);
});
