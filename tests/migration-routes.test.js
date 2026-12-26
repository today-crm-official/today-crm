// Переезд из ОМА: маршруты /api/migration и права. Только владелец CRM и только из браузера, проверки повторяются на
// каждом шаге, ответ для опроса короткий. Токена нет ни в одном ответе (это проверяет journey) и ни в журнале.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import { FAKE_BASE, FAKE_TOKEN, down, openMigration, sleep, slowImport, waitFor } from './migration-kit.mjs';
import { killWorker } from './workers.mjs';

const crm = await openMigration('routes');
const { api, call, db, job, ok, owner, source } = crm;
const WRONG_TOKEN = 'wrong-token-never-shown';
const DENIED = 'Переезд доступен только владельцу CRM из браузера';
const ACCOUNT = { url: FAKE_BASE, token: FAKE_TOKEN };
const ownerId = db.prepare("SELECT id FROM users WHERE email='admin@example.test'").pluck().get();

const journal = () =>
  db.prepare("SELECT event FROM access_activity WHERE event LIKE '%переезд из ОМА%' ORDER BY id").pluck().all();
const jobs = () => db.prepare('SELECT COUNT(*) FROM migration_jobs').pluck().get();
const refuse = async (method, route, body, status, text) => {
  const reply = await api(method, route, body);
  assert.equal(reply.status, status, `${JSON.stringify(body)}: ${JSON.stringify(reply.body)}`);
  if (text instanceof RegExp) assert.match(reply.body.error, text);
  else if (text) assert.equal(reply.body.error, text);
};
const pass = pathname => url => (url.pathname === pathname ? down(500) : null);

const SETTINGS = {
  pipelines: [
    { id: 2, archive: true },
    { id: 1, archive: false, targetName: 'Продажи из ОМА' },
  ],
  loose: false,
  files: 'open',
  users: { 1: { mode: 'me' }, 2: { mode: 'user', userId: ownerId }, 3: { mode: 'me' } },
};
async function connected() {
  if (['connected', 'planned', 'paused_auth', 'failed_export'].includes(job()?.status)) await ok('POST', '/cancel');
  source.reset();
  await crm.connect();
  source.reset();
}
async function planned({ settings = SETTINGS, on = null, status } = {}) {
  await connected();
  source.on = on;
  await crm.plan(settings, status);
  source.on = null;
}

const ROUTES = [
  ['GET', ''],
  ['GET', '/report'],
  ['GET', '/plan'],
  ['GET', '/pipelines/1/count'],
  ['POST', '/connect', ACCOUNT],
  ['PUT', '/settings', { pipelines: [{ id: 1 }] }],
  ['POST', '/plan'],
  ['POST', '/start'],
  ['POST', '/token', { token: FAKE_TOKEN }],
  ['POST', '/cancel'],
  ['POST', '/retry'],
  ['POST', '/seen'],
  ['POST', '/csv'],
];

test('не владельцу, гостю, отключённому и любому ключу закрыт каждый маршрут; к ОМА не ходим', async () => {
  const role = await crm.newRole({ rights: ['settings.maintenance', 'api.personal'], deal_scope: 'all' });
  const admin = await crm.login((await crm.newUser(role.id)).email);
  const guestUser = await crm.newUser(role.id);
  db.prepare("UPDATE users SET role_id=(SELECT id FROM roles WHERE kind='guest' LIMIT 1) WHERE id=?").run(guestUser.id);
  const guest = await crm.login(guestUser.email);
  // Второй владелец, отключённый после входа.
  const ownerRole = db.prepare("SELECT id FROM roles WHERE kind='owner' LIMIT 1").pluck().get();
  const former = await crm.newUser(ownerRole);
  const formerCookie = await crm.login(former.email);
  crm.disable(former.id);
  const bearer = async kind => {
    const key = await call(owner, 'POST', '/me/keys', { kind, name: 'Ключ' });
    assert.equal(key.status, 201, JSON.stringify(key.body));
    return { Authorization: `Bearer ${key.body.token}` };
  };
  const [personal, mcp] = [await bearer('personal'), await bearer('mcp')];

  source.reset();
  for (const [method, route, body] of ROUTES) {
    const what = `${method} ${route}`;
    const by = async (cookie, headers) => api(method, route, body, { cookie, headers });
    const refused = await by(admin);
    assert.deepEqual([refused.status, refused.body.error], [403, DENIED], what);
    assert.equal((await by('', personal)).status, 403, what);
    assert.ok([401, 403].includes((await by('', mcp)).status), what);
    assert.equal((await by(guest)).status, 403, what);
    assert.equal((await by(formerCookie)).status, 401, what);
  }
  assert.equal(source.requests.length, 0);
  assert.equal(jobs(), 0);
});

test('подключение: негодные адрес и токен — 400 без запроса наружу, отказ токена — 401, сбой ОМА — 502', async () => {
  source.reset();
  for (const url of ['https://evil.ru', 'http://agency.amocrm.ru', 'https://agency.amocrm.ru.evil.ru', '', 42])
    await refuse('POST', '/connect', { url, token: FAKE_TOKEN }, 400);
  for (const token of ['', '   ', 42])
    await refuse('POST', '/connect', { ...ACCOUNT, token }, 400, 'Вставьте токен ОМА');
  for (const token of ['a\nb', 'токен-ОМА', 'abc def', `${FAKE_TOKEN}\u00a0x`, 'x'.repeat(5000)])
    await refuse('POST', '/connect', { ...ACCOUNT, token }, 400, /^В токене есть лишние символы/);
  assert.equal(source.requests.length, 0);

  const denied = await api('POST', '/connect', { ...ACCOUNT, token: WRONG_TOKEN });
  assert.deepEqual([denied.status, denied.body.error], [401, 'ОМА не принимает токен']);
  source.on = pass('/api/v4/account');
  await refuse('POST', '/connect', ACCOUNT, 502, /^ОМА не отвечает/);
  source.on = null;
  assert.equal(jobs(), 0, 'задание не заведено');
});

test('подключение → обзор, второе — 409; число сделок воронки; настройки проверяются', async () => {
  await connected();
  assert.equal(job().account_url, FAKE_BASE);
  assert.equal(job().token, FAKE_TOKEN);
  const shown = await ok('GET', '');
  assert.equal(shown.id, job().id);
  assert.equal(shown.status, 'connected');
  assert.equal(shown.accountName, 'Тестовое агентство');
  assert.deepEqual(
    shown.overview.pipelines.map(p => p.id),
    [1, 2],
  );
  assert.equal(shown.overview.users.length, 3);

  await refuse('POST', '/connect', ACCOUNT, 409);
  assert.equal((await ok('GET', '/pipelines/1/count')).count, 4);
  await refuse('GET', '/pipelines/99/count', undefined, 404);

  const pipelines = list => ({ ...SETTINGS, pipelines: list });
  const user = (id, choice) => ({ ...SETTINGS, users: { [id]: choice } });
  const ownerRole = db.prepare("SELECT id FROM roles WHERE kind='owner'").pluck().get();
  for (const body of [
    pipelines([{ id: 99 }]),
    pipelines([{ id: 1 }, { id: 1 }]),
    pipelines([]),
    pipelines('все'),
    ...['', '   ', 'я'.repeat(101), 'Про\nдажи', 'Про\u0007дажи'].map(targetName => pipelines([{ id: 1, targetName }])),
    pipelines([
      { id: 1, targetName: 'Одна' },
      { id: 2, targetName: ' одна ' },
    ]),
    { ...SETTINGS, files: 'некоторые' },
    user(1, { mode: 'user', userId: 999999 }),
    user(1, { mode: 'create', roleId: 999999 }),
    user(1, { mode: 'кто-то' }),
    user(77, { mode: 'me' }),
    user(3, { mode: 'create', roleId: ownerRole }),
  ])
    await refuse('PUT', '/settings', body, 400);
  await ok('PUT', '/settings', { ...SETTINGS, users: { ...SETTINGS.users, 3: { mode: 'create' } } });
  const saved = JSON.parse(job().settings_json);
  // Порядок массива — порядок переноса, названия — из обзора ОМА.
  assert.deepEqual(
    saved.pipelines.map(p => [p.id, p.name, p.archive, p.targetName]),
    [
      [2, 'Партнёры', true, undefined],
      [1, 'Продажи', false, 'Продажи из ОМА'],
    ],
  );
  assert.deepEqual(saved.users['3'], { mode: 'create' });
  // Перенос — только после плана, повтор — после остановки, токен — на паузе.
  await refuse('POST', '/start', undefined, 409);
  await refuse('POST', '/retry', undefined, 409);
  await refuse('POST', '/token', { token: FAKE_TOKEN }, 409);
});

test('план → короткий ответ с числами плана; нехватка места — 409; перенос → отчёт; журнал без токена', async () => {
  await planned();
  const { id } = job();
  const shown = await ok('GET', '');
  assert.equal(shown.status, 'planned');
  assert.equal(shown.progress_json, undefined);
  assert.equal(shown.report_json, undefined);
  assert.equal(shown.plan.merges, undefined);
  for (const key of ['mergeCount', 'diskNeeded', 'diskFree']) assert.equal(typeof shown.plan[key], 'number', key);
  assert.equal(shown.plan.counts.deals, 6);
  for (const key of ['nameConflicts', 'unmappedUsers']) assert.ok(Array.isArray(shown.plan[key]), key);
  assert.deepEqual(
    shown.pipelines.map(p => [p.id, p.state]),
    [
      [2, 'exported'],
      [1, 'exported'],
    ],
  );
  const full = await ok('GET', '/plan');
  assert.equal(full.merges.length, shown.plan.mergeCount);

  const write = progress =>
    db.prepare('UPDATE migration_jobs SET progress_json=? WHERE id=?').run(JSON.stringify(progress), id);
  const progress = crm.progress();
  write({ ...progress, plan: { ...progress.plan, diskNeeded: 1e15 } });
  await refuse('POST', '/start', undefined, 409, /^Не хватает места на диске: нужно .+, свободно .+$/);
  // Имя, заданное вручную, занято: перенос этой воронки упал бы.
  const taken = { id: 1, name: 'Продажи', suggest: 'Продажи из ОМА (ОМА)', explicit: true };
  write({ ...progress, plan: { ...progress.plan, nameConflicts: [taken] } });
  await refuse(
    'POST',
    '/start',
    undefined,
    409,
    'Имя «Продажи из ОМА» для воронки «Продажи» уже занято: дайте другое имя и пересчитайте план',
  );
  assert.equal(job().status, 'planned');
  assert.equal(job().token, FAKE_TOKEN);
  write(progress);

  await crm.start();
  const done = await ok('GET', '');
  assert.equal(done.id, id, 'законченное задание видно, пока нет живого');
  assert.equal(done.status, 'done');
  assert.equal(done.hasReport, true);
  const report = await ok('GET', '/report');
  assert.equal(report.id, id);
  assert.equal(report.report.totals.deals, 6);
  await ok('POST', '/seen');
  assert.ok(job().seen_at);

  const lines = journal();
  for (const line of [
    /agency\.amocrm\.ru.+подключён аккаунт «Тестовое агентство»/,
    /план.+Партнёры.+Продажи/i,
    /план готов.+сделок \d+/,
    /agency\.amocrm\.ru.+запуск переноса.+Партнёры.+сделок \d+/,
    /перенос закончен.+сделок \d+/,
  ])
    assert.ok(
      lines.some(l => line.test(l)),
      `${line}\n${lines.join('\n')}`,
    );
});

test('остановленная выгрузка: видна, место занимает, повтор продолжает; отмена стирает папку и токен', async () => {
  await planned({ on: pass('/api/v4/events'), status: 'failed_export' });
  const shown = await ok('GET', '');
  assert.equal(shown.status, 'failed_export');
  assert.ok(shown.error && shown.error.length <= 300);
  await refuse('POST', '/start', undefined, 409);
  await refuse('POST', '/plan', undefined, 409);
  await refuse('POST', '/connect', ACCOUNT, 409, /^Есть остановленная выгрузка/);
  await ok('POST', '/retry', undefined, 202);
  await crm.until('planned');
  assert.ok(journal().some(l => /повтор выгрузки/.test(l)));

  await planned({ settings: { ...SETTINGS, files: 'all' }, on: pass('/api/v4/events'), status: 'failed_export' });
  assert.ok(fs.existsSync(crm.jobDir()));
  const reply = await ok('POST', '/cancel');
  assert.equal(reply.cancelling, false);
  assert.equal(job().status, 'cancelled');
  assert.equal(job().token, null);
  assert.equal(fs.existsSync(crm.jobDir()), false);
  await refuse('POST', '/cancel', undefined, 409);
});

test('пауза из-за токена: новый проверяется в ОМА, из двух разом проходит один; потом план и новые настройки', async () => {
  const on = url => (url.pathname === '/api/v4/events' ? down(401) : null);
  await planned({ on, status: 'paused_auth' });
  source.reset();
  for (const token of ['', 'a\nb', 42, 'новый токен']) await refuse('POST', '/token', { token }, 400);
  assert.equal(source.requests.length, 0);
  await refuse('POST', '/token', { token: WRONG_TOKEN }, 401, 'ОМА не принимает токен');
  assert.equal(job().status, 'paused_auth');
  assert.equal(job().token, FAKE_TOKEN);

  const renewed = () => journal().filter(l => /новый токен/.test(l)).length;
  const before = renewed();
  const both = await Promise.all([1, 2].map(() => api('POST', '/token', { token: FAKE_TOKEN })));
  assert.deepEqual(both.map(r => r.status).sort(), [200, 409], JSON.stringify(both.map(r => r.body)));
  await crm.until('planned');
  assert.equal(renewed(), before + 1);
  // Настройки после плана: он устарел, задание возвращается к подключённому.
  await ok('PUT', '/settings', { ...SETTINGS, loose: true });
  assert.equal(job().status, 'connected');
  assert.equal(crm.progress().plan, undefined);
});

test('ответ для опроса короткий: меньше 20 КБ у задания с большим планом и обзором', async () => {
  await connected();
  const merges = Array.from({ length: 3000 }, (_, i) => ({
    kind: 'contact',
    srcIds: [String(i), String(i + 100000)],
    crmId: i + 1,
    names: [`Контакт номер ${i}`, `Дубль контакта ${i}`],
    reason: 'phone',
  }));
  const entry = {
    state: 'done',
    counts: { deals: 10, contacts: 20 },
    merges: merges.slice(0, 1000),
    filesFailed: Array.from({ length: 500 }, (_, i) => ({ name: `файл-${i}.pdf`, reason: 'нет' })),
    verify: { rows: Array.from({ length: 50 }, () => ({ ok: true, what: 'сделки' })) },
    opened: [{ user: 1, pipeline: 2 }],
  };
  const overview = {
    account: { name: 'Большой' },
    users: Array.from({ length: 400 }, (_, i) => ({
      id: i + 1,
      name: `Сотрудник ОМА номер ${i}`,
      email: `employee-${i}@agency.example`,
    })),
    pipelines: Array.from({ length: 80 }, (_, i) => ({ id: i + 1, name: `Воронка ${i}`, archived: false })),
  };
  const plan = { counts: { deals: 10 }, merges, nameConflicts: [], unmappedUsers: [], diskNeeded: 1, diskFree: 2 };
  // Опрос во время переноса: обзор не нужен.
  db.prepare(
    "UPDATE migration_jobs SET status='loading', settings_json=?, progress_json=?, report_json=? WHERE id=?",
  ).run(
    JSON.stringify({ pipelines: [{ id: 1, name: 'Продажи' }], loose: false, files: 'open', users: {} }),
    JSON.stringify({ overview, pipelines: { 1: entry }, plan }),
    JSON.stringify({ plan: { merges }, pipelines: [entry] }),
    job().id,
  );
  const shown = await ok('GET', '');
  const size = Buffer.byteLength(JSON.stringify(shown));
  assert.ok(size < 20 * 1024, `ответ ${size} байт`);
  assert.equal(shown.overview, null);
  assert.equal(shown.plan.mergeCount, 3000);
  assert.equal(shown.plan.merges, undefined);
  assert.equal(shown.pipelines[0].merges, undefined);
  assert.equal(shown.pipelines[0].filesFailed, undefined);
  await ok('POST', '/cancel');
});

test('гость и отключённый сотрудник не получат сделок: отказ на настройках, плане и переносе', async () => {
  const staff = await crm.newRole({ rights: ['deals.create'], deal_scope: 'all' });
  const guest = await crm.newUser(staff.id);
  const guestMail = email => db.prepare('UPDATE users SET email=? WHERE id=?').run(email, guest.id);
  db.prepare("UPDATE users SET role_id=(SELECT id FROM roles WHERE kind='guest' LIMIT 1) WHERE id=?").run(guest.id);
  guestMail('anna@example.test');
  const gone = await crm.newUser(staff.id);
  db.prepare("UPDATE users SET email='boris@example.test' WHERE id=?").run(gone.id);
  crm.disable(gone.id);
  await connected();
  const me = { 1: { mode: 'me' }, 2: { mode: 'me' }, 3: { mode: 'me' } };
  const settings = users => ({ ...SETTINGS, users: { ...me, ...users } });
  await refuse('PUT', '/settings', settings({ 1: { mode: 'create' } }), 400, /«Сотрудник CRM»/);
  await refuse('PUT', '/settings', settings({ 2: { mode: 'create' } }), 400);
  await refuse('PUT', '/settings', settings({ 1: { mode: 'user', userId: guest.id } }), 400);
  await refuse('PUT', '/settings', settings({ 2: { mode: 'user', userId: gone.id } }), 400);

  // Почта становится занятой между шагами: проверка повторяется на плане и на переносе.
  guestMail('guest-away@example.test');
  await ok('PUT', '/settings', settings({ 1: { mode: 'create' } }));
  guestMail('anna@example.test');
  await refuse('POST', '/plan', undefined, 409);
  assert.equal(job().status, 'connected');
  guestMail('guest-away@example.test');
  await crm.plan();
  guestMail('anna@example.test');
  await refuse('POST', '/start', undefined, 409, /«Сотрудник CRM»/);
  assert.equal(job().status, 'planned');
  const count = sql => db.prepare(sql).pluck().get(guest.id);
  assert.equal(count('SELECT COUNT(*) FROM deals WHERE owner_id=?'), 0);
  assert.equal(count('SELECT COUNT(*) FROM user_pipelines WHERE user_id=?'), 0);
});

test('ОМА молчит: подключение и число сделок отвечают 502 в свой срок', async () => {
  const env = { MIGRATION_ROUTE_REQUEST_MS: '200', MIGRATION_ROUTE_TOTAL_MS: '600' };
  const silent = await openMigration('silent', { env });
  await silent.connect();
  silent.source.on = () => 'hang';
  const quick = async (method, route, body) => {
    const before = performance.now();
    const reply = await silent.api(method, route, body);
    assert.equal(reply.status, 502, JSON.stringify(reply.body));
    assert.match(reply.body.error, /^ОМА не отвечает/);
    assert.ok(performance.now() - before < 1500);
  };
  await quick('GET', '/pipelines/2/count');
  await silent.ok('POST', '/cancel');
  await quick('POST', '/connect', ACCOUNT);
  assert.equal(silent.db.prepare('SELECT COUNT(*) FROM migration_jobs').pluck().get(), 1, 'задание не заведено');
});

test('десять вопросов о числе сделок разом — один обход на воронку, ответ помнится до выгрузки', async () => {
  await connected();
  source.on = () => sleep(30);
  // Счёт ходит без with=contacts, выгрузка — с ним.
  const walks = id =>
    source.requests.filter(({ url: { pathname, searchParams: q } }) => {
      const first = pathname === '/api/v4/leads' && !q.has('with') && q.get('page') === '1';
      return first && q.get('filter[pipeline_id]') === String(id);
    }).length;
  const count = id => ok('GET', `/pipelines/${id}/count`).then(r => r.count);
  const answers = await Promise.all(Array.from({ length: 10 }, (_, i) => count(1 + (i % 2))));
  assert.deepEqual(answers, [4, 2, 4, 2, 4, 2, 4, 2, 4, 2]);
  assert.equal(await count(1), 4);
  assert.deepEqual([walks(1), walks(2)], [1, 1]);
  // На паузе память о счёте стирается: вместе с ним в ней лежит токен.
  source.on = url => (url.pathname === '/api/v4/events' ? down(401) : null);
  await crm.plan(SETTINGS, 'paused_auth');
  source.on = null;
  await ok('POST', '/token', { token: FAKE_TOKEN });
  await crm.until('planned');
  assert.equal(await count(1), 4);
  assert.equal(walks(1), 2);
});

test('пока ждали ОМА, началась загрузка таблицы: подключение ждёт её конца, как любая запись', async () => {
  if (job().status !== 'cancelled') await ok('POST', '/cancel');
  const table = await slowImport(crm);
  const before = jobs();
  let applied = null;
  source.reset();
  source.on = async () => {
    applied ??= table.apply();
    await waitFor(() => table.status() === 'applying');
  };
  let answered = false;
  const connecting = api('POST', '/connect', ACCOUNT).then(reply => {
    answered = true;
    return reply;
  });
  await waitFor(() => source.requests.length === 3);
  await sleep(200);
  assert.deepEqual([table.status(), answered, jobs()], ['applying', false, before]);
  await killWorker(crm.pid, '--import');
  await applied;
  assert.equal((await connecting).status, 201);
  assert.equal(jobs(), before + 1);
});

test('токена нет ни в одной строке журнала', () => {
  const lines = db.prepare('SELECT event FROM access_activity').pluck().all();
  assert.ok(lines.length > 20);
  for (const line of lines) assert.ok(!line.includes(FAKE_TOKEN) && !line.includes(WRONG_TOKEN), line);
});
