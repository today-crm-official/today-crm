// Вход под нагрузкой: клиент обрывает соединение, шлёт тело по кускам или входит во время загрузки таблицы. Каждая
// проверка пароля должна быть учтена, даже если ответа никто не ждёт. Правки базы между проверкой и записью —
// rust/crates/crm-core/src/auth/manage/password/races.rs
import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { request } from 'node:http';
import { join } from 'node:path';
import { test } from 'node:test';
import { setTimeout as sleep } from 'node:timers/promises';
import { ADMIN_LOGIN, cookieClient, openServer } from './api-harness.mjs';

const wrong = { ...ADMIN_LOGIN, password: 'x' };
const guess = { current: 'x', next: 'new-password-only' };

async function until(done, what) {
  for (let i = 0; i < 400; i++) {
    if (await done()) return;
    await sleep(25);
  }
  assert.fail(what);
}

async function open(name, setup = true, env = {}) {
  let log;
  const server = await openServer('login-' + name, { TODAY_CRM_GUESTS: '1', RATE_LIMIT: 'off', ...env }, (_, dir) => {
    log = join(dir, 'auth.log');
    process.env.AUTH_LOG_FILE = log;
  });
  const client = cookieClient(server.base, { lenient: true });
  if (setup) await client('/setup', 'POST', { ...ADMIN_LOGIN, name: 'Владелец' });
  const post = (path, body) => client.send(path, { method: 'POST', body });
  const failures = where =>
    existsSync(log)
      ? readFileSync(log, 'utf8')
          .split('\n')
          .filter(l => l.endsWith(' where=' + where)).length
      : 0;
  return { ...server, client, post, failures };
}

function start(s, path, body, held = 0) {
  const raw = Buffer.from(JSON.stringify(body));
  const req = request(s.base + path, {
    method: 'POST',
    agent: false,
    headers: { cookie: s.client.cookie, 'content-type': 'application/json', 'content-length': raw.length },
  });
  const status = new Promise((resolve, reject) => {
    req.on('response', reply => {
      reply.resume();
      resolve(reply.statusCode);
    });
    req.on('error', reject);
  });
  status.catch(() => {}); // обрыв — часть проверки
  const sent = new Promise(resolve => req.write(raw.subarray(0, raw.length - held), resolve));
  return { req, status, sent, finish: () => req.end(raw.subarray(raw.length - held)) };
}
// Тело ушло целиком, а клиент закрыл соединение, пока сервер считает пароль
async function abandon(s, path, body) {
  const { req, sent } = start(s, path, body);
  await sent;
  await sleep(8);
  req.destroy();
}

test('обрывы входа: неудачи учтены, после двадцати — 429', async () => {
  const s = await open('abort');
  for (let i = 0; i < 20; i++) await abandon(s, '/login', wrong);
  await until(() => s.failures('login') === 20, 'не все проверки учтены');
  for (let i = 0; i < 10; i++) await abandon(s, '/login', wrong);
  const next = await s.post('/login', wrong);
  assert.equal(next.status, 429);
  assert.match((await next.json()).error, /Слишком много попыток входа/);
  assert.equal(s.failures('login'), 20, 'после предела пароль не сравнивают');
});

test('обрывы смены пароля тратят те же попытки, что и вход', async () => {
  const s = await open('change');
  for (let i = 0; i < 20; i++)
    if (i % 4 < 2) await abandon(s, '/me/password', guess);
    else assert.equal((await s.post('/me/password', guess)).status, 400);
  assert.equal((await s.post('/me/password', guess)).status, 429);
  assert.equal((await s.post('/login', ADMIN_LOGIN)).status, 429);
  assert.equal(s.failures('login'), 0, 'сотрудник уже вошёл: в журнал для fail2ban это не идёт');
});

test('обрыв первой настройки не отменяет создание владельца', async () => {
  const s = await open('setup', false);
  await abandon(s, '/setup', { ...ADMIN_LOGIN, name: 'Владелец' });
  await until(() => s.db.prepare('SELECT count(*) FROM users').pluck().get() === 1, 'владелец не создан');
  assert.equal((await s.post('/login', ADMIN_LOGIN)).status, 200);
});

test('обрыв приглашения с занятой почтой остаётся в журнале', async () => {
  const s = await open('invite');
  const [{ id }] = await s.client('/pipelines');
  const guest = (await s.client('/roles')).find(r => r.kind === 'guest');
  const link = await s.client('/invites', 'POST', { role_id: guest.id, pipeline_ids: [id], access: { days: 7 } });
  await abandon(s, '/invite/' + link.token, { name: 'Гость', ...ADMIN_LOGIN });
  await until(() => s.failures('invite') === 1, 'нет строки в журнале');
});

test('медленное тело входа не задерживает других', async () => {
  const s = await open('slow');
  const slow = start(s, '/login', wrong, 1);
  await slow.sent;
  await sleep(100);
  const started = Date.now();
  assert.equal((await s.post('/login', ADMIN_LOGIN)).status, 200);
  assert.ok(Date.now() - started < 2000);
  assert.equal(s.failures('login'), 0);
  slow.finish();
  assert.equal(await slow.status, 401);
});

// Пока таблица пишется, вход ждёт её конца: сессия — тоже запись в базу. Чтение не ждёт. Выход тоже не ждёт: сеанс
// закрывается сразу во всех процессах сервера, а строка в базе удаляется после загрузки
test('во время загрузки таблицы вход ждёт ворота, выход и приглашение — нет', async () => {
  const s = await open('import', true, { IMPORT_TEST_SLEEP_MS: '2000' });
  const { client } = s;
  const other = cookieClient(s.base, { lenient: true });
  await other('/login', 'POST', ADMIN_LOGIN);
  const [pipe] = await client('/pipelines');
  const guest = (await client('/roles')).find(r => r.kind === 'guest');
  const link = await client('/invites', 'POST', { role_id: guest.id, pipeline_ids: [pipe.id], access: { days: 7 } });
  const plan = await client('/import/plans', 'POST', {
    kind: 'new_deals',
    settings: { pipeline: pipe.name, deal_name: '{Н}' },
    rows: [{ Н: 'Из загрузки' }],
    done: true,
  });
  const applying = client(`/import/plans/${plan.plan_id}/apply`, 'POST', {});
  const writing = async () => (await client.send('/status')).headers.get('x-writing') === '1';
  await until(writing, 'загрузка не началась');

  const done = [];
  const track = (name, answer) =>
    answer.then(r => {
      done.push(name);
      return r;
    });
  const right = track('верный', s.post('/login', ADMIN_LOGIN));
  const bad = track('неверный', s.post('/login', wrong));
  const visit = track('приглашение', client.send('/invite/' + link.token));
  assert.equal((await visit).status, 200);
  const ended = other.cookie;
  const rows = s.db.prepare('SELECT count(*) FROM sessions').pluck();
  const before = rows.get();
  const send = (path, cookie, method = 'GET') =>
    fetch(s.base + path, { method, headers: { cookie, 'content-type': 'application/json' } });
  assert.equal((await send('/reports/journal', ended)).status, 200);
  const out = await send('/logout', ended, 'POST');
  assert.equal(out.status, 200);
  assert.deepEqual(await out.json(), { ok: true });
  assert.equal(out.headers.get('x-writing'), '1');
  assert.match(out.headers.get('set-cookie'), /today_session=; .*Max-Age=0/);
  // обычное чтение, отдельные процессы отчётов и поиска, ожидание переписки
  for (const path of ['/me', '/deals?pipeline_id=all', '/reports/journal', '/search?q=загрузки', '/comms/wait?after=0'])
    assert.equal((await send(path, ended)).status, 401, path);
  assert.equal((await client.send('/me')).status, 200, 'другой сеанс того же сотрудника открыт');
  await sleep(300);
  assert.ok(await writing(), 'загрузка кончилась раньше проверок');
  assert.equal(rows.get(), before, 'строка ждёт конца загрузки');
  assert.deepEqual(done, ['приглашение']);

  assert.equal((await applying).status, 'applied');
  const replies = await Promise.all([right, bad]);
  assert.deepEqual(
    replies.map(r => [r.status, r.headers.get('x-writing'), r.headers.has('set-cookie')]),
    [
      [200, '1', true],
      [401, '1', false],
    ],
  );
  assert.equal(s.failures('login'), 1, 'одна неудача — одна строка');
  // верный вход добавил строку, выход убрал свою
  await until(() => rows.get() === before, 'строка закрытого сеанса осталась в базе');
  assert.equal((await send('/me', ended)).status, 401);
});
