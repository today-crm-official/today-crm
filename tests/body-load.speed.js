// Крупные, медленные и недосланные тела запросов: сервер держит память в пределах, а вход, заявки с сайта и записи
// сотрудников проходят, пока кто-то занимает соединения. Сроки зависят от нагрузки машины, поэтому это тест скорости.
// Каждый сценарий начинает с пустыми очередями. Расчёт долей — rust/crates/crm-server/src/body.rs
import assert from 'node:assert/strict';
import { request } from 'node:http';
import { connect } from 'node:net';
import { once } from 'node:events';
import { test } from 'node:test';
import { setTimeout as sleep } from 'node:timers/promises';
import { ADMIN_LOGIN, MEMBER_PASSWORD, cookieClient, openServer } from './api-harness.mjs';

const launch = env => openServer('body', { TODAY_CRM_GUESTS: '1', RATE_LIMIT: 'on', RATE_LIMIT_BURST: '5000', ...env });
const mb = 1 << 20;
const expensive = JSON.stringify({ state: {}, ignored: Array(113500).fill(0) }).padEnd(mb);
const theme = '{"theme":"auto"}';
const prefs = JSON.stringify({ state: {}, ignored: Array(2500).fill(0) }).padEnd(12000);
const skin = Buffer.from(
  JSON.stringify({
    skin: { format: 1, name: 'Ветер', tokens: { '--accent': '#123456', '--text': '#222222' } },
    files: [],
  }),
);
const size = Buffer.alloc(4);
size.writeUInt32BE(skin.length);

async function fixture(t, env = {}) {
  const s = await launch({ IMPORT_TEST_SLEEP_MS: '0', ...env });
  const owner = cookieClient(s.base, { lenient: true });
  await owner('/setup', 'POST', { name: 'Иван', ...ADMIN_LOGIN });
  const sockets = [];
  t.after(async () => {
    for (const socket of sockets) socket.destroy();
    await s.close();
  });
  const open = async (
    path,
    n,
    { headers = '', initial = '', method = 'PUT', cookie = '', close = true, type = 'application/json' } = {},
  ) => {
    const socket = connect(Number(new URL(s.base).port), '127.0.0.1');
    socket.on('error', () => {});
    // Ответ копим с первого байта: отказ может прийти раньше, чем тест
    // успеет подписаться.
    socket.reply = '';
    socket.on('data', chunk => (socket.reply += chunk.toString('latin1')));
    sockets.push(socket);
    await once(socket, 'connect');
    socket.write(
      Buffer.from(
        method +
          ' /api/' +
          path +
          ' HTTP/1.1\r\nHost: localhost' +
          (close ? '\r\nConnection: close' : '') +
          '\r\nCookie: ' +
          cookie +
          '\r\nContent-Type: ' +
          type +
          headers +
          '\r\nContent-Length: ' +
          n +
          '\r\n\r\n' +
          initial,
        'latin1',
      ),
    );
    socket.resume();
    return socket;
  };
  return { ...s, owner, open };
}

// Отдельное соединение на каждое измерение, чтобы старый keep-alive не обходил accept.
async function hit(s, path, body, options = {}) {
  const start = performance.now();
  const result = await new Promise(resolve => {
    const req = request(
      s.base + '/' + path,
      {
        agent: false,
        method: options.method || (body ? 'PUT' : 'GET'),
        signal: AbortSignal.timeout(4600),
        headers: { cookie: options.cookie ?? s.owner.cookie, 'content-type': 'application/json', ...options.headers },
      },
      res => {
        res.resume();
        res.on('end', () => resolve(res.statusCode));
        res.on('error', () => resolve(0));
      },
    );
    req.on('error', () => resolve(0));
    req.end(body);
  });
  return [result, Math.round((performance.now() - start) * 10) / 10];
}
async function probes(s, label) {
  const rows = await Promise.all([
    hit(s, 'login', JSON.stringify(ADMIN_LOGIN), { method: 'POST', cookie: '' }),
    hit(s, 'me/theme', theme),
    hit(s, 'me/report-prefs', prefs),
    hit(s, 'me/custom-skin', Buffer.concat([size, skin]), { headers: { 'content-type': 'application/octet-stream' } }),
    hit(s, 'me'),
    hit(s, 'me/theme', theme.padEnd(9000), { headers: { 'content-encoding': 'identity' } }),
    hit(s, 'me/theme', theme, { headers: { 'content-encoding': 'identity' } }),
  ]);
  console.log(label, JSON.stringify(rows));
  assert.ok(
    rows.every(([status]) => status >= 200 && status < 300),
    label,
  );
}

// alive — сколько соединений остаются открытыми. Тело без входа, которое не
// идёт по короткой полосе (до 1 КиБ одним кадром), занимает очередь адреса:
// один держит её, ждут не больше 32, остальным 503 сразу.
for (const [label, count, path, n, opts, alive = count] of [
  ['idle128', 128, 'me/theme', 100, {}],
  ['trickle', 24, 'me/theme', mb, { initial: '{' }],
  ['idle512', 512, 'me/theme', 100, {}],
  ['identity', 1, 'me/theme', 9000, { headers: '\r\nContent-Encoding: identity' }],
  ['over', 16, 'me/theme', 2 * mb, { headers: '\r\nContent-Encoding: identity', initial: '{' }],
  ['latin1', 16, 'me/theme', 9000, { headers: '; a="\xff"', initial: '{' }],
]) {
  test(label, async t => {
    const s = await fixture(t);
    const held = [];
    for (let i = 0; i < count; i += 32)
      held.push(...(await Promise.all(Array.from({ length: Math.min(count - i, 32) }, () => s.open(path, n, opts)))));
    await sleep(120);
    if (opts.initial) for (const socket of held) socket.write(' ');
    const refused = held.filter(x => x.reply.startsWith('HTTP/1.1 503 ')).length;
    assert.equal(held.filter(x => !x.destroyed).length, alive);
    assert.equal(refused, count - alive);
    await probes(s, label);
  });
}

test('heavy', async t => {
  const s = await fixture(t, { HEAVY_WAIT_MS: '5000' });
  for (const name of ['one', 'two'])
    await s.open('import/deals.csv', 2, { initial: '{', method: 'POST', cookie: 'today_session=' + name });
  await sleep(100);
  const waiting = hit(s, 'reports/settings', expensive);
  await sleep(200);
  try {
    await probes(s, 'heavy');
  } finally {
    await waiting;
  }
});

test('share', async t => {
  const s = await fixture(t, { RATE_LIMIT_BURST: '30', RATE_LIMIT_RPS: '10' });
  const [pipe] = await s.owner('/pipelines');
  const roles = await s.owner('/roles');
  const invite = await s.owner('/invites', 'POST', {
    role_id: roles.find(r => r.builtin === 'guest').id,
    pipeline_ids: [pipe.id],
    access: { days: 14 },
  });
  const guest = cookieClient(s.base, { lenient: true });
  await guest('/invite/' + invite.token, 'POST', {
    name: 'Гость',
    email: 'guest@example.test',
    password: MEMBER_PASSWORD,
  });
  const clients = [];
  for (let i = 0; i < 8; i++) {
    const creds = { email: 'member' + i + '@example.test', password: MEMBER_PASSWORD };
    await s.owner('/users', 'POST', {
      name: 'Сотрудник ' + i,
      role_id: roles.find(r => r.kind === 'staff' && r.builtin !== 'owner').id,
      ...creds,
    });
    const client = cookieClient(s.base);
    await client('/login', 'POST', creds);
    clients.push(client.cookie);
  }
  const attack = () => hit(s, 'me/report-prefs', expensive, { cookie: guest.cookie });
  const others = () => Promise.all(clients.map(cookie => hit(s, 'me/report-prefs', prefs, { cookie })));
  // Держим писателя отдельным соединением дольше срока ожидания дерева.
  // Все восемь подготовленных запросов должны дождаться именно писателя.
  s.db.exec('BEGIN IMMEDIATE');
  const first = attack();
  await sleep(150);
  const queued = others();
  await sleep(3100);
  s.db.exec('ROLLBACK');
  const results = await queued;
  console.log('blocked', await first, JSON.stringify(results));
  const times = [];
  const attacker = [];
  for (let i = 0; i < 6; i++) {
    const began = performance.now();
    const jobs = Array.from({ length: 10 }, attack);
    await sleep(3);
    times.push(...(await others()));
    attacker.push(...(await Promise.all(jobs)));
    await sleep(Math.max(0, 1000 - (performance.now() - began)));
  }
  times.sort((a, b) => a[1] - b[1]);
  console.log('share', attacker.map(a => a[0]).join(','), times.length, times[24], times[45], times.at(-1));
  await probes(s, 'share');
  assert.ok(attacker.every(([status]) => status === 200));
  assert.ok(results.every(([status]) => status === 200));
  assert.ok(times.every(([status, ms]) => status === 200 && ms < 1000));
});

test('reload', async t => {
  const s = await fixture(t, { IMPORT_TEST_SLEEP_MS: '1800', IMPORT_WAIT_APPLY_MS: '5000' });
  const [pipe] = await s.owner('/pipelines');
  const plan = await s.owner('/import/plans', 'POST', {
    kind: 'new_deals',
    settings: { pipeline: pipe.name, deal_name: '{Название}' },
    rows: [{ Название: 'Первая' }],
    done: true,
  });
  assert.equal(plan.status, 'ready');
  const applying = s.owner('/import/plans/' + plan.plan_id + '/apply', 'POST', {});
  for (let i = 0; i < 300 && s.db.prepare('SELECT status FROM import_plans').pluck().get() !== 'applying'; i++)
    await sleep(10);
  assert.equal(s.db.prepare('SELECT status FROM import_plans').pluck().get(), 'applying');
  const task = JSON.stringify({ title: 'Повторить' });
  const sent = await s.open('tasks', Buffer.byteLength(task), {
    cookie: s.owner.cookie,
    method: 'POST',
    headers: '\r\nContent-Encoding: identity',
    initial: Buffer.from(task).toString('latin1'),
  });
  await sleep(150);
  sent.destroy();
  const retry = hit(s, 'tasks', task, { method: 'POST', headers: { 'content-encoding': 'identity' } });
  await probes(s, 'reload');
  await applying;
  assert.equal((await retry)[0], 201);
  const count = s.db.prepare("SELECT count(*) FROM tasks WHERE title='Повторить'").pluck().get();
  console.log('reload rows', count);
  assert.equal(count, 1);
});

test('escaped', async t => {
  const s = await fixture(t);
  const key = await s.owner('/integrations/keys', 'POST', { name: 'Запись', scopes: ['fields:write'] });
  const stage_id = s.db.prepare("SELECT id FROM stages WHERE kind='active' LIMIT 1").pluck().get();
  const { id } = await s.owner('/deals', 'POST', { stage_id, name: 'Заказ' });
  const { id: field_id } = await s.owner('/custom-fields', 'POST', {
    name: 'Источник',
    field_type: 'text',
    entity_type: 'deal',
  });
  for (const [text, space] of [
    ['Сайт', ''],
    ['Почта', ' '],
  ]) {
    const value = JSON.stringify([
      { id, custom_fields_values: [{ field_id, values: [{ value: text }] }], number: 1e-10 },
    ])
      .replace(/[а-яё]/gi, c => '\\u' + c.charCodeAt(0).toString(16).padStart(4, '0'))
      .replace(/[:,]/g, c => c + space);
    const r = await s.owner.send('/v4/leads', {
      method: 'PATCH',
      body: Buffer.from(value),
      headers: { authorization: 'Bearer ' + key.token },
    });
    await r.text();
    assert.equal(r.status, 200);
  }
});

test('incomplete bytes', async t => {
  const s = await fixture(t);
  const partial = '{' + ' '.repeat(96 * 1024 - 1);
  const first = await s.open('me/theme', mb, { initial: partial });
  await sleep(50);
  const held = [];
  for (let i = 0; i < 30; i++) {
    held.push(...(await Promise.all(Array.from({ length: 10 }, () => s.open('me/theme', mb, { initial: partial })))));
  }
  await sleep(300);
  const now = await counters(s);
  const status = socket => socket.reply.split('\r\n')[0];
  const refused = held.filter(socket => status(socket) === 'HTTP/1.1 503 Service Unavailable').length;
  console.log('pending', refused, status(first), JSON.stringify(now));
  // У адреса без входа одно тело за раз и не больше 32 ждущих очереди:
  // остальные 268 получают 503 сразу. Память держит одна передача.
  assert.ok(refused >= 300 - 32 - 2 && refused <= 300 - 32, String(refused));
  assert.ok(now.transfers <= 1);
  assert.ok(now.held <= 128 * 1024);
  await probes(s, 'pending');
  // Первый замолчал, а очередь ждут: не позже чем через 2,25 с он получает
  // 408 и отдаёт очередь, а не держит адрес до срока приёма 300 с.
  for (let i = 0; i < 80 && !first.reply; i++) await sleep(50);
  assert.match(first.reply, /^HTTP\/1.1 408 /);
});

// Замечание 3 ревью третьего круга. Соединение с длиной 2000 без тела не
// задерживает заявку посетителя с того же адреса на 300 с.
test('stalled stranger yields the address to a lead', async t => {
  const s = await fixture(t);
  const [pipe] = await s.owner('/pipelines');
  const form = await s.owner('/pipelines/' + pipe.id + '/forms', 'POST', { title: 'Сайт' });
  const path = 'public/forms/' + form.token;
  const before = await counters(s);
  const { stamp } = JSON.parse((await raw(s, path, { method: 'GET' })).text);
  const stalled = await s.open(path, 2000, { method: 'POST' });
  await sleep(100);
  const started = performance.now();
  const lead = await raw(s, path, {
    chunks: [JSON.stringify({ stamp, contact_name: 'Анна', phone: '+7 900 000 00 01', message: 'ж'.repeat(3000) })],
  });
  const ms = Math.round(performance.now() - started);
  for (let i = 0; i < 40 && !stalled.reply; i++) await sleep(50);
  console.log('stalled lead', lead.status, ms, stalled.reply.split('\r\n')[0]);
  assert.equal(lead.status, 201);
  assert.ok(ms < 3000, String(ms));
  assert.match(stalled.reply, /^HTTP\/1.1 408 /);
  await settled(s, before);
});

test('gate', async t => {
  const s = await fixture(t, { IMPORT_TEST_SLEEP_MS: '3550', IMPORT_WAIT_APPLY_MS: '6000' });
  const [pipe] = await s.owner('/pipelines');
  const plan = await s.owner('/import/plans', 'POST', {
    kind: 'new_deals',
    settings: { pipeline: pipe.name, deal_name: '{Название}' },
    rows: [{ Название: 'Длинная загрузка' }],
    done: true,
  });
  assert.equal(plan.status, 'ready');
  const applying = s.owner('/import/plans/' + plan.plan_id + '/apply', 'POST', {});
  for (let i = 0; i < 400 && s.db.prepare('SELECT status FROM import_plans').pluck().get() !== 'applying'; i++)
    await sleep(10);
  assert.equal(s.db.prepare('SELECT status FROM import_plans').pluck().get(), 'applying');
  const start = performance.now();
  const results = await Promise.all(
    Array.from({ length: 5 }, async () => {
      const r = await s.owner.send('/me/theme', {
        method: 'PUT',
        body: Buffer.from(theme.padEnd(9000)),
        headers: { 'content-encoding': 'identity' },
      });
      await r.text();
      return [r.status, r.headers.get('x-writing'), Math.round(performance.now() - start)];
    }),
  );
  await applying;
  console.log('gate', JSON.stringify(results));
  assert.ok(results.every(([status, mark, ms]) => status === 200 && mark === '1' && ms >= 3000));
});

// По Content-Length ответ 413 известен сразу, но тело дочитывается. Это время не должно держать место отчёта
// и замок записей с паролем.
test('oversized before admission', async t => {
  const s = await fixture(t);
  const replies = [];
  const held = [];
  for (const [i, [path, headers]] of [
    ['login', '\r\nContent-Encoding: identity'],
    ['companies', ''],
    ['deals?q=a', '\r\nContent-Encoding: identity'],
    ['import/deals.csv', '; a="\xff"'],
    ['tasks', '\r\nAuthorization: Bearer tcrm_unknown'],
    ['companies', '; charset=utf-16'],
  ].entries()) {
    const socket = await s.open(path, 2 * mb, {
      method: 'POST',
      headers,
      cookie: 'today_session=large-' + i,
      close: false,
    });
    replies.push('');
    socket.on('data', data => (replies[i] += data.toString('latin1')));
    held.push(socket);
  }
  await sleep(150);
  const login = s.owner.send('/login', { method: 'POST', body: ADMIN_LOGIN });
  const report = hit(s, 'reports/day');
  const r = await login;
  await r.text();
  const status = await report;
  console.log('silent', JSON.stringify(replies.map(x => x.split('\r\n')[0])), status, r.status);
  // Чужой вход не ждёт, отчёт не ждёт места за молчащими соединениями.
  assert.equal(r.status, 200);
  assert.equal(status[0], 400);
  assert.ok(status[1] < 1500);
  // Отказы по ключу и по кодировке уходят сразу. Ответ 413 ждёт конца тела:
  // молчащий отправитель держит только свой сокет.
  assert.match(replies[4], /^HTTP\/1.1 401 /);
  assert.match(replies[5], /^HTTP\/1.1 415 /);
  assert.ok(replies.slice(0, 4).every(text => text === ''));
  assert.ok(held.every(socket => !socket.destroyed));
  const piece = Buffer.alloc(mb, 0x20);
  for (const socket of held) (socket.write(piece), socket.write(piece));
  for (let i = 0; i < 100 && replies.slice(0, 4).some(text => !text.includes('}')); i++) await sleep(20);
  const texts = replies.map(text => Buffer.from(text.split('\r\n\r\n')[1] || '', 'latin1').toString());
  console.log('complete', JSON.stringify(replies.map(x => x.split('\r\n')[0])), texts[3]);
  assert.ok(replies.slice(0, 4).every(text => text.startsWith('HTTP/1.1 413 ')));
  assert.ok(texts.slice(0, 3).every(text => text.includes('Запрос больше 1 МБ')));
  assert.match(texts[3], /Файл больше 900 КБ/);
  // Соединение после дочитанного тела остаётся рабочим.
  for (const [i, socket] of held.entries()) {
    replies[i] = '';
    socket.write('GET /api/status HTTP/1.1\r\nHost: localhost\r\n\r\n');
  }
  for (let i = 0; i < 100 && replies.some(text => !text.includes('\r\n\r\n')); i++) await sleep(20);
  assert.ok(replies.every(text => text.startsWith('HTTP/1.1 200 ')));
  // Обычный клиент с полным телом получает текст отказа, а не обрыв.
  const plans = await s.owner.send('/import/plans', { method: 'POST', body: Buffer.alloc(3 * mb, 0x20) });
  assert.equal(plans.status, 413);
  assert.match((await plans.json()).error, /^Тело запроса больше 1 МБ/);
  await probes(s, 'oversized');
});

// Тело у GET ничего не значит: место поиска запрос занимает сразу, и недосланное тело
// соседям не мешает.
test('search does not wait for the body', async t => {
  const s = await fixture(t);
  const held = [];
  const list = 'deals?pipeline_id=all&q=abc';
  // У сеанса три поиска разом, а соединения сервер принимает в любом порядке: четвёртый запрос приходил раньше третьего
  // и получал его место. Поэтому следующие открываем, когда первым трём уже ответили
  for (const n of [10, 10, 10, 2 * mb, 2 * mb, 2 * mb]) {
    if (n === 2 * mb)
      for (let i = 0; i < 100 && held.slice(0, 3).some(socket => !socket.reply.includes('\r\n\r\n')); i++)
        await sleep(20);
    held.push(
      await s.open(list, n, { method: 'GET', cookie: s.owner.cookie, initial: n === 10 ? '{' : '', close: false }),
    );
  }
  for (const name of ['one', 'two'])
    held.push(await s.open(list, 10, { method: 'GET', cookie: 'today_session=' + name, initial: '{', close: false }));
  await sleep(150);
  const rows = [await hit(s, list), await hit(s, 'search?q=abc'), await hit(s, 'contacts?q=abc')];
  const report = await hit(s, 'reports/day');
  console.log('search', JSON.stringify(rows), report);
  assert.ok(rows.every(([status]) => status === 200));
  assert.equal(report[0], 400);
  assert.ok(report[1] < 1500);
  assert.ok(held.every(socket => !socket.destroyed));
  for (const socket of held.slice(0, 3)) assert.match(socket.reply, /^HTTP\/1.1 200 /);
});

// Целый ответ: статус, заголовки и текст. Тело можно отдать кусками без длины.
function raw(s, path, { method = 'POST', headers = {}, chunks = [], cookie = '' } = {}) {
  return new Promise(resolve => {
    const req = request(
      s.base + '/' + path,
      { agent: false, method, headers: { cookie, 'content-type': 'application/json', ...headers } },
      res => {
        const parts = [];
        res.on('data', part => parts.push(part));
        res.on('end', () =>
          resolve({ status: res.statusCode, headers: res.headers, text: Buffer.concat(parts).toString() }),
        );
        res.on('error', () => resolve({ status: 0, headers: {}, text: '' }));
      },
    );
    req.on('error', () => resolve({ status: 0, headers: {}, text: '' }));
    for (const chunk of chunks) req.write(chunk);
    req.end();
  });
}

// Замечание 4 третьего круга. Сообщение формы на сайте — до 10 000 знаков,
// кириллицей это 20 КБ. Тело принимаем до 1 МБ, длинное поле обрезаем.
test('public form takes a long message', async t => {
  const message = 'Нужен расчёт поставки на склад. '.repeat(400).slice(0, 10000);
  {
    const s = await fixture(t);
    const [pipe] = await s.owner('/pipelines');
    const form = await s.owner('/pipelines/' + pipe.id + '/forms', 'POST', { title: 'Сайт' });
    const path = 'public/forms/' + form.token;
    const { stamp } = JSON.parse((await raw(s, path, { method: 'GET' })).text);
    const send = fields => raw(s, path, { chunks: [JSON.stringify({ stamp, ...fields })] });
    const full = await send({ contact_name: 'Анна', phone: '+7 900 000 00 01', message });
    const cut = await send({ contact_name: 'Борис', phone: '+7 900 000 00 02', message: message.repeat(3) });
    const huge = await send({ contact_name: 'Вера', phone: '+7 900 000 00 03', message: 'я'.repeat(600000) });
    console.log('form', full.status, cut.status, huge.status, huge.text);
    assert.equal(full.status, 201);
    assert.equal(cut.status, 201);
    assert.equal(huge.status, 413);
    assert.match(JSON.parse(huge.text).error, /^Запрос больше 1 МБ/);
    const leads = s.db.prepare('SELECT contact_name,message FROM inbox_leads ORDER BY id').all();
    assert.deepEqual(
      leads.map(lead => [lead.contact_name, lead.message.length]),
      [
        ['Анна', 10000],
        ['Борис', 10000],
      ],
    );
    assert.equal(leads[0].message, message);
  }
});

// Замечание 9. На открытом адресе личный ключ не действует. Отказ приходит и для тела больше 8 КБ.
test('open route refuses a personal key', async t => {
  const s = await fixture(t);
  const key = await s.owner('/me/keys', 'POST', { kind: 'personal', name: 'Ноутбук' });
  const body = JSON.stringify({ ...ADMIN_LOGIN, note: 'x'.repeat(9000) });
  const r = await raw(s, 'login', { headers: { authorization: 'Bearer ' + key.token }, chunks: [body] });
  assert.deepEqual([r.status, JSON.parse(r.text)], [401, { error: 'Этот адрес открывается без ключа' }]);
});

// Замечание 9. Корзина адреса пуста: поток длиннее 1 МБ получает 429, а не общий отказ 413.
test('oversized chunked MCP is limited by rate first', async t => {
  {
    const s = await launch({ RATE_LIMIT_BURST: '2', RATE_LIMIT_RPS: '0.01' });
    t.after(s.close);
    const headers = { authorization: 'Bearer tcrm_unknown' };
    let spent = 0;
    while ((await raw(s, 'mcp', { headers, chunks: ['{}'] })).status !== 429) assert.ok(++spent < 20);
    const piece = Buffer.alloc(64 * 1024, 0x20);
    const r = await raw(s, 'mcp', { headers, chunks: Array(18).fill(piece) });
    assert.equal(r.status, 429, r.text);
    assert.match(JSON.parse(r.text).error, /Слишком много запросов/);
  }
});

// Замечание 7. Вход с негодным Authorization отвергается до пароля. Пока его
// тело тянется, соседние входы с того же адреса проходят.
test('stalled login with a key does not divert sign-in', async t => {
  const s = await fixture(t);
  const slow = await s.open('login', 200, { method: 'POST', headers: '\r\nAuthorization: Bearer', initial: '{' });
  await sleep(150);
  const r = await s.owner.send('/login', { method: 'POST', body: ADMIN_LOGIN });
  await r.text();
  assert.equal(slow.destroyed, false);
  assert.equal(r.status, 200);
});

// Третий круг. Доли по классам: счётчики бюджета входа и общий стенд.
async function counters(s) {
  const r = await raw(s, '_load/bodies', { method: 'GET' });
  assert.equal(r.status, 200, 'счётчики бюджета тел');
  return JSON.parse(r.text);
}
// Все доли и очереди вернулись к исходному состоянию.
async function settled(s, before) {
  let now;
  for (let i = 0; i < 200; i++) {
    now = await counters(s);
    if (JSON.stringify(now) === JSON.stringify(before)) return;
    await sleep(50);
  }
  assert.deepEqual(now, before);
}
async function staff(s, n, rights = []) {
  const roles = await s.owner('/roles');
  const role = rights.length
    ? await s.owner('/roles', 'POST', {
        name: 'Настройщик',
        kind: 'staff',
        deal_scope: 'all',
        pipeline_scope: 'all',
        rights,
      })
    : roles.find(r => r.kind === 'staff' && r.builtin && r.builtin !== 'owner');
  const cookies = [];
  for (let i = 0; i < n; i++) {
    const creds = { email: 'staff' + i + '-' + rights.length + '@example.test', password: MEMBER_PASSWORD };
    await s.owner('/users', 'POST', { name: 'Сотрудник ' + i, role_id: role.id, ...creds });
    const client = cookieClient(s.base);
    await client('/login', 'POST', creds);
    cookies.push(client.cookie);
  }
  return cookies;
}
async function guestOf(s) {
  const [pipe] = await s.owner('/pipelines');
  const roles = await s.owner('/roles');
  const invite = await s.owner('/invites', 'POST', {
    role_id: roles.find(r => r.builtin === 'guest').id,
    pipeline_ids: [pipe.id],
    access: { days: 14 },
  });
  const guest = cookieClient(s.base, { lenient: true });
  await guest('/invite/' + invite.token, 'POST', {
    name: 'Гость',
    email: 'guest@example.test',
    password: MEMBER_PASSWORD,
  });
  return guest.cookie;
}
// Держим n одновременных запросов, пока не вышло время: место, которое
// освобождается, сразу занимает следующий запрос того же нападающего.
async function flood(n, ms, send) {
  const end = performance.now() + ms;
  const statuses = [];
  await Promise.all(
    Array.from({ length: n }, async (_, i) => {
      while (performance.now() < end) statuses.push((await send(i)).status);
    }),
  );
  return statuses;
}
// Писатель занят ms миллисекунд: записи с принятым телом ждут его вместе со своим резервом.
function hold(s, ms) {
  s.db.exec('BEGIN IMMEDIATE');
  return sleep(ms).then(() => s.db.exec('ROLLBACK'));
}
const rename = 'deal-tags/rename';
const twelve = (extra = {}) => JSON.stringify({ from: 'Нет такой', to: 'Другая', ...extra, pad: 'x'.repeat(12000) });

// Замечание 1. 320 соединений без входа не дослали тело по 8 КБ. Вход и короткие
// записи сотрудников отвечают сразу.
test('strangers with short bodies do not reach sign-in or staff writes', async t => {
  const s = await fixture(t);
  const [member] = await staff(s, 1);
  const before = await counters(s);
  const body = JSON.stringify({ from: 'x'.repeat(8000), to: 'y' });
  const held = [];
  for (let i = 0; i < 320; i += 32)
    held.push(
      ...(await Promise.all(
        Array.from({ length: Math.min(32, 320 - i) }, (_, j) =>
          s.open(rename, Buffer.byteLength(body) + 1, {
            method: 'POST',
            cookie: 'today_session=made-up-' + (i + j),
            initial: body,
          }),
        ),
      )),
    );
  await sleep(300);
  const rows = await Promise.all([
    hit(s, 'login', JSON.stringify(ADMIN_LOGIN), { method: 'POST', cookie: '' }),
    hit(s, 'me/theme', theme),
    hit(s, 'me/theme', theme, { cookie: member }),
    hit(s, rename, JSON.stringify({ from: 'Нет такой', to: 'Другая' }), { method: 'POST' }),
  ]);
  console.log('strangers', JSON.stringify(rows));
  assert.deepEqual(
    rows.map(r => r[0]),
    [200, 200, 200, 200],
  );
  assert.ok(rows.every(([, ms]) => ms < 1500));
  for (const socket of held) socket.destroy();
  await settled(s, before);
});

// Замечание 2, четыре варианта. Пока нападающий держит целые тела по 1 МБ,
// записи других сотрудников больше 8 КБ проходят.
for (const variant of ['stranger', 'guest', 'anonymous sign-in', 'anonymous invalid UTF-8']) {
  test('large bodies, ' + variant, async t => {
    const s = await fixture(t);
    const members = await staff(s, 4);
    const guest = variant === 'guest' ? await guestOf(s) : '';
    const before = await counters(s);
    const junk = Buffer.from(JSON.stringify({ email: 'a@b.c', password: 'x', junk: Array(150000).fill(0) }).padEnd(mb));
    const broken = Buffer.concat([Buffer.from('{"theme":"'), Buffer.alloc(mb - 12, 0xff), Buffer.from('"}')]);
    const attack = {
      stranger: i =>
        raw(s, rename, {
          cookie: 'today_session=made-up-' + i,
          chunks: [Buffer.from(twelve().padEnd(mb - 1024))],
        }),
      guest: () => raw(s, 'me/report-prefs', { method: 'PUT', cookie: guest, chunks: [Buffer.from(expensive)] }),
      'anonymous sign-in': i => raw(s, 'login', { cookie: 'today_session=made-up-' + i, chunks: [junk] }),
      // Первый поток — вход, который держит очередь адреса, пока занят писатель.
      // Остальные тела ждут ту же очередь с некорректным UTF-8.
      'anonymous invalid UTF-8': i =>
        i === 0
          ? raw(s, 'login', { chunks: [junk] })
          : raw(s, 'me/theme', { method: 'PUT', cookie: 'today_session=made-up-' + i, chunks: [broken] }),
    }[variant];
    const release = hold(s, 1500);
    const flooding = flood(30, 2500, attack);
    await sleep(300);
    const own = [];
    for (let round = 0; round < 4; round++) {
      own.push(
        ...(await Promise.all([
          ...members.map(cookie => raw(s, 'me/report-prefs', { method: 'PUT', cookie, chunks: [Buffer.from(prefs)] })),
          raw(s, rename, { cookie: s.owner.cookie, chunks: [twelve()] }),
        ])),
      );
      await sleep(100);
    }
    const attacker = await flooding;
    await release;
    const kinds = {};
    for (const status of attacker) kinds[status] = (kinds[status] || 0) + 1;
    console.log(variant, own.map(r => r.status).join(','), 'нападающий', JSON.stringify(kinds));
    for (const r of own.filter(r => r.status !== 200)) console.log('отказ', JSON.stringify(r.headers), r.text);
    assert.ok(own.every(r => r.status === 200));
    await settled(s, before);
  });
}

// Замечание 3. Новые соединения без входа присылают больше половины тела
// и молчат. Честные медленные передачи, сотрудника и посетителя формы, доходят.
test('churn of stalled strangers does not close a steady upload', async t => {
  const s = await fixture(t, { TRUST_PROXY: '1' });
  const [pipe] = await s.owner('/pipelines');
  const form = await s.owner('/pipelines/' + pipe.id + '/forms', 'POST', { title: 'Сайт' });
  const before = await counters(s);
  const state = Buffer.from(JSON.stringify({ state: {}, ignored: 'x'.repeat(600 * 1024) }));
  const lead = Buffer.from(JSON.stringify({ contact_name: 'Анна', phone: '+7 900', message: 'я'.repeat(300 * 1024) }));
  const slowly = (path, body, headers, method = 'POST') =>
    new Promise(resolve => {
      const req = request(
        s.base + '/' + path,
        { agent: false, method, headers: { 'content-type': 'application/json', ...headers } },
        res => {
          res.resume();
          res.on('end', () => resolve(res.statusCode));
        },
      );
      req.on('error', () => resolve(0));
      let at = 0;
      const step = () => {
        if (at >= body.length) return req.end();
        req.write(body.subarray(at, (at += 10 * 1024)));
        setTimeout(step, 100);
      };
      step();
    });
  const honest = [
    slowly('me/report-prefs', state, { cookie: s.owner.cookie, 'x-forwarded-for': '10.0.0.1' }, 'PUT'),
    slowly('public/forms/' + form.token, lead, { 'x-forwarded-for': '10.0.0.2' }),
  ];
  const attackers = [];
  let done = false;
  Promise.all(honest).then(() => (done = true));
  for (let i = 0; !done && i < 600; i++) {
    const n = 520 * 1024;
    const socket = await s.open('me/theme', mb, {
      headers: '\r\nX-Forwarded-For: 10.1.' + (i >> 8) + '.' + (i & 255),
      initial: '{"theme":"' + 'x'.repeat(n),
    });
    attackers.push(socket);
    await sleep(25);
  }
  const results = await Promise.all(honest);
  console.log('churn', results, 'соединений нападающего', attackers.length);
  assert.deepEqual(results, [200, 201]);
  for (const socket of attackers) socket.destroy();
  await settled(s, before);
});

// Замечание 4 ревью третьего круга. Пока большие записи сотрудников
// ждут занятого писателя, заявка с сайта в 10 000 знаков кириллицы (20 КБ)
// ждёт своего места и сохраняется, а не теряется с 503.
test('public form lead is not lost under staff load', async t => {
  const s = await fixture(t);
  const [pipe] = await s.owner('/pipelines');
  const form = await s.owner('/pipelines/' + pipe.id + '/forms', 'POST', { title: 'Сайт' });
  const path = 'public/forms/' + form.token;
  const { stamp } = JSON.parse((await raw(s, path, { method: 'GET' })).text);
  const cookies = [s.owner.cookie, ...(await staff(s, 2, ['settings.pipelines']))];
  const before = await counters(s);
  const release = hold(s, 2500);
  const writes = cookies.map(cookie => raw(s, rename, { cookie, chunks: [twelve()] }));
  await sleep(300);
  const message = 'Нужен расчёт поставки на склад. '.repeat(400).slice(0, 10000);
  const lead = await raw(s, path, {
    chunks: [JSON.stringify({ stamp, contact_name: 'Анна', phone: '+7 900', message })],
  });
  const results = await Promise.all(writes);
  await release;
  console.log('lead under load', lead.status, results.map(r => r.status).join(','));
  assert.equal(lead.status, 201);
  assert.ok(results.every(r => r.status === 200));
  assert.equal(s.db.prepare('SELECT message FROM inbox_leads').pluck().get(), message);
  await settled(s, before);
});

// Замечание 1 ревью третьего круга. События мостика по ключу подключения
// (comms:write) идут в долю и очереди ключа. Посторонние с того же адреса,
// занявшие места коротких тел без входа, не отнимают их у мостика.
test('bridge webhooks are keyed by their connection key', async t => {
  const s = await fixture(t);
  const [pipe] = await s.owner('/pipelines');
  const link = await s.owner('/integrations/links', 'POST', {
    kind: 'telephony',
    name: 'Звонки',
    url: 'https://bridge.example.com/hook',
    pipeline_id: pipe.id,
  });
  const before = await counters(s);
  const body = JSON.stringify({ from: 'x'.repeat(2000), to: 'y' });
  const strangers = await Promise.all(
    Array.from({ length: 16 }, (_, i) =>
      s.open(rename, Buffer.byteLength(body) + 1, {
        method: 'POST',
        cookie: 'today_session=made-up-' + i,
        initial: body,
      }),
    ),
  );
  await sleep(500);
  const calls = await Promise.all(
    Array.from({ length: 12 }, (_, i) =>
      raw(s, 'v1/calls', {
        headers: { authorization: 'Bearer ' + link.token },
        chunks: [
          JSON.stringify({ external_id: 'call-' + i, direction: 'incoming', from: '+7 900 000 00 ' + (10 + i) }),
        ],
      }),
    ),
  );
  console.log('bridge', calls.map(r => r.status).join(','));
  for (const socket of strangers) socket.destroy();
  assert.ok(
    calls.every(r => r.status === 201),
    calls.map(r => r.status + ' ' + r.text).join('; '),
  );
  await settled(s, before);
});

// Замечание 6. Писатель занят, в пути три большие записи разных сотрудников:
// третья ждёт места и проходит, а не получает 503.
test('third large write waits for its turn', async t => {
  const s = await fixture(t);
  const cookies = [s.owner.cookie, ...(await staff(s, 2, ['settings.pipelines']))];
  const before = await counters(s);
  const release = hold(s, 2500);
  const results = await Promise.all(cookies.map(cookie => raw(s, rename, { cookie, chunks: [twelve()] })));
  await release;
  console.log('three large', results.map(r => r.status).join(','));
  assert.ok(results.every(r => r.status === 200));
  await settled(s, before);
});

// Замечание 5. Медленный инструмент MCP держит большой аргумент. Большие
// записи того же сотрудника и других проходят, пока идёт вызов.
test('slow MCP tool does not hold the employee turn', async t => {
  const s = await fixture(t, { IMPORT_TEST_SLEEP_MS: '3500' });
  const [pipe] = await s.owner('/pipelines');
  const [member] = await staff(s, 1);
  const key = await s.owner('/me/keys', 'POST', { kind: 'mcp', name: 'Агент' });
  const before = await counters(s);
  const rows = Array.from({ length: 450 }, (_, i) => ({ Название: 'Сделка ' + i + ' ' + 'ж'.repeat(700) }));
  const call = JSON.stringify({
    jsonrpc: '2.0',
    id: 1,
    method: 'tools/call',
    params: {
      name: 'import_preview',
      arguments: { kind: 'new_deals', settings: { pipeline: pipe.name, deal_name: '{Название}' }, rows, done: true },
    },
  });
  const started = performance.now();
  const tool = raw(s, 'mcp', { headers: { authorization: 'Bearer ' + key.token }, chunks: [call] });
  await sleep(700);
  const writes = await Promise.all([
    raw(s, 'me/report-prefs', { method: 'PUT', cookie: s.owner.cookie, chunks: [Buffer.from(prefs)] }),
    raw(s, 'me/report-prefs', { method: 'PUT', cookie: member, chunks: [Buffer.from(prefs)] }),
  ]);
  const elapsed = Math.round(performance.now() - started);
  const answer = await tool;
  assert.ok(performance.now() - started > 3500, 'вызов закончился раньше записей, проверять нечего');
  console.log('mcp slow', writes.map(r => r.status).join(','), elapsed, answer.status, answer.text.slice(0, 160));
  assert.equal(answer.status, 200);
  assert.doesNotMatch(JSON.parse(answer.text).result.content[0].text, /^Ошибка/);
  assert.ok(writes.every(r => r.status === 200));
  // Записи ответили, пока вызов ещё шёл.
  assert.ok(elapsed < 3500);
  await settled(s, before);
});
