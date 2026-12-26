// Медленный получатель файла и места в очереди поиска: у сотрудника свой предел, ключи считаются вместе с ним
import assert from 'node:assert/strict';
import { request } from 'node:http';
import { randomBytes } from 'node:crypto';
import { writeFileSync, unlinkSync } from 'node:fs';
import { test } from 'node:test';
import { setTimeout as sleep } from 'node:timers/promises';
import { ADMIN_LOGIN, cookieClient, openServer } from './api-harness.mjs';

const launch = env => openServer('slow-client', { RATE_LIMIT: 'on', RATE_LIMIT_BURST: '5000', ...env });
test('Приостановка на 30 секунд не портит отдачу файла', async t => {
  const name = '/delivery-' + randomBytes(10).toString('hex') + '.bin';
  const data = randomBytes(16 * 1024 * 1024);
  writeFileSync('dist' + name, data, { flag: 'wx' });
  t.after(() => unlinkSync('dist' + name));
  const { base } = await launch({});
  const read = path =>
    new Promise((resolve, reject) => {
      const req = request(base.slice(0, -4) + path, res => {
        const parts = [];
        res.once('data', () => {
          res.pause();
          sleep(30000).then(() => res.resume());
        });
        res.on('data', chunk => parts.push(chunk));
        res.on('error', reject);
        res.on('end', () => resolve([res.statusCode, Buffer.concat(parts).equals(data)]));
      });
      req.on('error', reject);
      req.end();
    });
  assert.deepEqual(await read(name), [200, true]);
});

test('Кодирование q сохраняет место клиента, ожидание процесса ограничено', async () => {
  const { base } = await launch({ SEARCH_PER_CLIENT: '1', CRM_SEARCH_WAIT_MS: '100' });
  const user = cookieClient(base);
  await user('/setup', 'POST', { name: 'Сотрудник', ...ADMIN_LOGIN });
  const clients = [user];
  for (let i = 0; i < 2; i++) {
    const client = cookieClient(base);
    await client('/login', 'POST', ADMIN_LOGIN);
    clients.push(client);
  }
  async function get(i, query) {
    const res = await fetch(base + '/contacts?' + query, { headers: { cookie: clients[i].cookie } });
    await res.text();
    return [res.status, res.headers.get('retry-after')];
  }
  const first = get(0, '%71=__sleep__1300');
  await sleep(140);
  const second = get(1, 'q=__sleep__1300');
  await sleep(140);
  const start = performance.now();
  const result = await Promise.all([get(0, '%71=abc'), get(1, '%71=abc'), get(2, 'q=abc')]);
  const elapsed = performance.now() - start;
  assert.deepEqual(await Promise.all([first, second]), [
    [200, null],
    [200, null],
  ]);
  assert.deepEqual(result, [
    [429, '2'],
    [429, '2'],
    [503, '2'],
  ]);
  assert.ok(elapsed < 900, elapsed);
  assert.deepEqual(await get(2, 'q=abc'), [200, null]);
});

test('Поиск MCP использует процессы и общий лимит ключей владельца', async () => {
  const { base } = await launch({ SEARCH_PER_CLIENT: '1' });
  const user = cookieClient(base);
  await user('/setup', 'POST', { name: 'Сотрудник', ...ADMIN_LOGIN });
  const key = kind => user('/me/keys', 'POST', { kind, name: 'Поиск ' + kind }, 201);
  const a = await key('personal'),
    b = await key('mcp');
  const tool = async (name, query) => {
    const res = await fetch(base + '/mcp', {
      method: 'POST',
      headers: {
        Authorization: 'Bearer ' + b.token,
        'Content-Type': 'application/json',
        Accept: 'application/json, text/event-stream',
        'MCP-Protocol-Version': '2025-11-25',
      },
      body: JSON.stringify({
        jsonrpc: '2.0',
        id: 19,
        method: 'tools/call',
        params: { name, arguments: { query, ...(name === 'list_tags' ? { entity: 'contacts' } : {}) } },
      }),
    });
    assert.equal(res.status, 200);
    return (await res.json()).result;
  };
  const page = async () => {
    const r = await fetch(base + '/v4/contacts?%71uery=test', {
      headers: { Authorization: 'Bearer ' + a.token },
    });
    await r.text();
    return r.status;
  };
  const held = tool('list_leads', '__sleep__1100');
  await sleep(220);
  const busy = await page();
  assert.equal((await held).isError, false);
  assert.equal(busy, 429);
  assert.equal(await page(), 204);
  for (const name of ['list_leads', 'list_tasks', 'list_contacts', 'list_companies', 'list_tags', 'search']) {
    const failed = await tool(name, '__crash__');
    assert.equal(failed.isError, true, name);
    assert.match(JSON.stringify(failed), /Поиск не выполнился, повторите/, name);
    assert.equal((await tool(name, 'Кипарис')).isError, false, name);
  }
});
