// Ход переезда из ОМА: выгрузка → план → перенос воронок по одной транзакции → сверка → отчёт → уборка. Обрыв
// процесса и сервера, пауза, отмена, сроки, ворота записи и уведомление владельцу.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import {
  FAKE_TOKEN,
  down,
  holdFile,
  openMigration,
  patchExport,
  readJson,
  reopenMigration,
  sleep,
  slowImport,
  waitFor,
  writeJson,
} from './migration-kit.mjs';
import { killWorker, workers } from './workers.mjs';

const FILES_VERSION = 2;
const [P1, P2] = [
  { id: 1, archive: false },
  { id: 2, archive: true },
];
const SETTINGS = { pipelines: [P1, P2], loose: true, files: 'all', users: {} };
const ONLY_DEALS = { ...SETTINGS, loose: false };

const TABLES = [
  'pipelines',
  'stages',
  'deals',
  'contacts',
  'companies',
  'notes',
  'entity_notes',
  'deal_communications',
  'attachments',
  'tasks',
  'deal_stage_history',
  'migration_map',
  'migration_merges',
];
const snapshot = ({ db }) =>
  Object.fromEntries(TABLES.map(t => [t, db.prepare(`SELECT COUNT(*) FROM ${t}`).pluck().get()]));
const tokenOf = ({ job }) => job().token;
const named = ({ db }, name) => db.prepare('SELECT COUNT(*) FROM pipelines WHERE name=?').pluck().get(name);
const asked = ({ source }, pathname) => source.counter.byPath[pathname] ?? 0;

// Подключение без счёта запросов, затем план: options — подделка ОМА, on — ответы раньше неё.
async function planned(crm, settings = SETTINGS, { options, on = null, status } = {}) {
  crm.source.reset();
  await crm.connect();
  crm.source.reset(options);
  crm.source.on = on;
  await crm.plan(settings, status);
}
async function again(crm, route, status = 'planned') {
  await crm.ok('POST', route, route === '/token' ? { token: FAKE_TOKEN } : undefined, route === '/token' ? 200 : 202);
  return crm.until(status);
}
const cancelled = async crm => {
  const before = performance.now();
  await crm.ok('POST', '/cancel');
  const job = await crm.until('cancelled');
  await waitFor(() => !fs.existsSync(crm.jobDir()));
  assert.equal(job.token, null);
  return performance.now() - before;
};
const cleaned = crm => waitFor(() => !fs.existsSync(crm.jobDir()));

// Полный переезд без помех: с ним сверяются все прерванные.
const clean = await openMigration('clean');
await planned(clean);
const wanted = { plan: clean.progress().plan, exportedAt: clean.job().exported_at, token: tokenOf(clean) };
wanted.dirs = [1, 2, 'loose'].map(key => fs.existsSync(clean.exportDir(key)));
wanted.requests = clean.source.requests;
wanted.downloads = clean.source.counter.downloads;
const started = await clean.ok('POST', '/start', undefined, 202);
wanted.tokenAtStart = tokenOf(clean);
await clean.until('done');
await cleaned(clean);
const reference = snapshot(clean);

test('полный проход: выгрузка → план → перенос → сверка → отчёт; токен стёрт, папки нет', async () => {
  assert.equal(wanted.token, FAKE_TOKEN);
  assert.ok(wanted.exportedAt);
  assert.equal(wanted.plan.counts.deals, 6);
  assert.equal(wanted.plan.unmappedUsers.length, 3);
  assert.deepEqual(wanted.dirs, [true, true, true]);
  // ОМА только читается, со скачиванием файлов вместе.
  assert.ok(wanted.downloads > 0);
  assert.ok(wanted.requests.every(r => r.method === 'GET' && r.body === ''));

  assert.equal(started.status, 'loading');
  assert.equal(wanted.tokenAtStart, null, 'токен стёрт при входе в перенос, до первой воронки');
  assert.ok(clean.job().finished_at);
  assert.deepEqual(
    clean.db
      .prepare("SELECT name,archived_at IS NOT NULL AS archived FROM pipelines WHERE name IN ('Продажи','Партнёры')")
      .all(),
    [
      { name: 'Продажи', archived: 0 },
      { name: 'Партнёры', archived: 1 },
    ],
  );

  const { report } = await clean.ok('GET', '/report');
  assert.equal(report.pipelines.length, 2);
  for (const p of [...report.pipelines, report.loose]) {
    assert.equal(p.state, 'done', p.error);
    assert.ok(p.counts);
    assert.ok(Array.isArray(p.skipped));
    assert.equal(typeof p.skippedCount, 'object');
    assert.ok(p.verify.rows.length > 0);
    assert.deepEqual(
      p.verify.rows.filter(row => !row.ok),
      [],
    );
  }
  assert.equal(
    report.pipelines[0].pipelineId,
    clean.db.prepare("SELECT id FROM pipelines WHERE name='Продажи'").pluck().get(),
  );
  assert.deepEqual(
    report.pipelines.map(p => p.counts.deals),
    [4, 2],
  );
  assert.ok(report.pipelines[0].verify.sample.length > 0);
  assert.deepEqual(
    report.unmappedUsers.map(u => u.srcId),
    ['1', '2', '3'],
  );
  assert.equal(report.totals.deals, 6);
  assert.ok(report.totals.contacts > 0);
  assert.equal(report.ok, true);
  assert.match(report.notice, /^Перенесено 6 сделок /);
  // Токена нет ни в строках заданий, ни в освобождённом месте файла базы.
  const disk = ['crm.db', 'crm.db-wal'].map(f => fs.readFileSync(path.join(clean.dir, f), 'latin1')).join('');
  assert.equal(disk.includes(FAKE_TOKEN), false);
});

test('второе задание по перенесённым воронкам — в те же воронки, ничего нового', async () => {
  const pipelines = () => clean.db.prepare('SELECT id,name,archived_at FROM pipelines ORDER BY id').all();
  const before = pipelines();
  await planned(clean);
  assert.deepEqual(clean.progress().plan.nameConflicts, [], 'перенесённая воронка — не конфликт имён');
  await clean.start();
  const now = snapshot(clean);
  for (const t of ['pipelines', 'stages', 'deals', 'contacts', 'companies', 'notes', 'tasks', 'deal_stage_history'])
    assert.equal(now[t], reference[t], t);
  assert.deepEqual(pipelines(), before);
  const report = clean.report();
  assert.equal(report.totals.deals, 0);
  assert.equal(report.totals.dealsReused, 6);
  assert.deepEqual(
    report.pipelines.map(p => [p.state, p.dealsReused]),
    [
      ['done', 4],
      ['done', 2],
    ],
  );
  assert.match(report.notice, /^Перенесено 0 сделок/);
});

test('обрыв посреди второй воронки: перезапущенный сервер продолжает с неё; без перезапуска в отчёте ошибка', async () => {
  const crm = await openMigration('crash');
  await planned(crm);
  const held = holdFile(crm.exportDir(2), 'tasks');
  await crm.ok('POST', '/start', undefined, 202);
  await held.reached();
  const { pipelines } = crm.progress();
  assert.equal(pipelines[1].state, 'done');
  assert.ok(pipelines[1].pipelineId && pipelines[1].counts);
  assert.equal(pipelines[2].state, 'loading');
  assert.deepEqual([named(crm, 'Продажи'), named(crm, 'Партнёры')], [1, 0]);
  // Выгрузка перенесённой воронки стёрта, остальное ждёт.
  assert.deepEqual([fs.existsSync(crm.exportDir(1)), fs.existsSync(crm.exportDir(2))], [false, true]);

  const next = await reopenMigration('crash-next', crm);
  await next.until('done');
  assert.deepEqual(snapshot(next), reference, 'дублей и потерь нет');
  assert.deepEqual(
    next.report().pipelines.map(p => p.state),
    ['done', 'done'],
  );
  await cleaned(next);

  // У прежнего сервера погиб только дочерний процесс.
  await killWorker(crm.pid, '--migrate');
  await crm.until('done');
  const report = crm.report();
  assert.equal(report.pipelines[1].state, 'error');
  assert.match(report.pipelines[1].error, /Из этой воронки ничего не записано/);
  assert.equal(report.loose.state, 'done');
  assert.equal(report.ok, false);
  assert.equal(report.totals.failed, 1);
  assert.equal(named(crm, 'Партнёры'), 0);
  await cleaned(crm);
  held.restore();
});

test('ошибка в транзакции воронки: откат целиком, текст ошибки в отчёте', async () => {
  const crm = await openMigration('rollback');
  await planned(crm);
  crm.db.exec(`CREATE TRIGGER broken AFTER INSERT ON deals
    WHEN (SELECT p.name FROM stages s JOIN pipelines p ON p.id=s.pipeline_id WHERE s.id=NEW.stage_id)='Партнёры'
    BEGIN SELECT RAISE(ABORT,'тестовая ошибка'); END`);
  await crm.start();
  const [first, second] = crm.report().pipelines;
  assert.equal(first.state, 'done');
  assert.equal(second.state, 'error');
  assert.match(second.error, /тестовая ошибка/);
  assert.equal(named(crm, 'Партнёры'), 0);
  const stages = "SELECT COUNT(*) FROM migration_map WHERE kind='stage' AND src_id LIKE '2:%'";
  assert.equal(crm.db.prepare(stages).pluck().get(), 0);
});

// ── выгрузка остановилась и продолжилась ──

for (const [what, stop, status, route] of [
  // Токен отозван перед второй воронкой.
  [
    'отказ токена',
    (url, crm) => url.pathname === '/api/v4/leads/pipelines/2' && !crm.fixed && down(401),
    'paused_auth',
    '/token',
  ],
  // ОМА легла, когда вторая воронка уже начата: её первые шаги на диске.
  [
    'ОМА отвечает 500 без конца',
    (url, crm) =>
      url.pathname === '/api/v4/events' && asked(crm, '/api/v4/leads/pipelines/2') > 0 && !crm.fixed && down(500),
    'failed_export',
    '/retry',
  ],
])
  test(`${what} посреди выгрузки: после продолжения всё готовое берётся с диска, итог тот же`, async () => {
    const crm = await openMigration('stopped');
    await planned(crm, SETTINGS, { on: url => stop(url, crm) || null, status });
    const { error } = crm.job();
    assert.match(error, status === 'paused_auth' ? /токен/ : /ОМА/);
    assert.equal(error.includes(FAKE_TOKEN), false);
    assert.ok(crm.source.counter.downloads > 0, 'файлы первой воронки скачаны до остановки');
    assert.equal(crm.progress().pipelines[1].state, 'exported');
    assert.equal(tokenOf(crm), FAKE_TOKEN);
    assert.ok(fs.existsSync(crm.exportDir(1)) && fs.existsSync(crm.exportDir(2)));
    assert.equal((await crm.api('POST', '/start')).status, 409, 'перенос отсюда не начинается');

    crm.fixed = true;
    assert.equal((await again(crm, route)).error, '');
    assert.equal(crm.source.counter.downloads, wanted.downloads, 'каждый файл скачан один раз');
    assert.equal(asked(crm, '/api/v4/leads/pipelines/1'), 1, 'готовая воронка второй раз не выгружалась');
    await crm.start();
    assert.equal(tokenOf(crm), null);
    assert.deepEqual(snapshot(crm), reference);
    await cleaned(crm);
  });

test('хранилище файлов лежало и ожило: новый план докачивает каждый файл один раз, итог тот же', async () => {
  const crm = await openMigration('storage');
  let dead = true;
  await planned(crm, SETTINGS, { options: { filesDown: () => dead } });
  assert.equal(crm.progress().pipelines[1].summary.files_retry, 2);
  assert.equal(crm.source.counter.downloads, 0);
  dead = false;
  await again(crm, '/plan');
  assert.equal(crm.source.counter.downloads, wanted.downloads);
  assert.equal(asked(crm, '/api/v4/leads/pipelines/1'), 1, 'шаги читаются с диска');
  for (const key of [1, 2, 'loose'])
    for (const list of ['files_failed', 'files_retry']) assert.deepEqual(readJson(crm.exportDir(key), list), []);
  await crm.start();
  assert.deepEqual(snapshot(crm), reference);
});

// Воронка 1 выгружена, воронка 2 ждёт токен. Меняем итог первой: при продолжении она проходит заново.
for (const [what, summary, failed] of [
  [
    'выгруженная по прежним правилам скачивания',
    { files_version: undefined },
    { error: 'ОМА 400 на drive-b.amocrm.ru/v1.0/files/null' },
  ],
  [
    'с мягким сбоем файла',
    { files_failed: 1, files_soft: 1 },
    { error: 'ОМА: ответ 403', v: FILES_VERSION, soft: true },
  ],
])
  test(`воронка, ${what}, проходит заново: спрашивается только файл`, async () => {
    const crm = await openMigration('version');
    const on = url => (url.pathname === '/api/v4/leads/pipelines/2' && !crm.fixed ? down(401) : null);
    await planned(crm, ONLY_DEALS, { on, status: 'paused_auth' });
    const progress = crm.progress();
    Object.assign(progress.pipelines[1].summary, summary);
    crm.db.prepare('UPDATE migration_jobs SET progress_json=?').run(JSON.stringify(progress));
    const dir = crm.exportDir(1);
    fs.rmSync(path.join(dir, 'files', '5'));
    writeJson(dir, 'files_failed', [{ note_id: 5, name: 'contract.pdf', ...failed }]);
    const before = asked(crm, '/v1.0/files/f-103');
    crm.fixed = true;
    await again(crm, '/token');
    const now = crm.progress().pipelines[1].summary;
    assert.deepEqual([now.files_version, now.files_failed, now.files_soft], [FILES_VERSION, 0, 0]);
    assert.equal(asked(crm, '/v1.0/files/f-103'), before + 1);
    assert.equal(asked(crm, '/api/v4/leads/pipelines/1'), 1, 'готовый JSON не запрашивался');
  });

test('мало места на диске: выгрузка встаёт до файлов с понятным текстом, после освобождения продолжается', async () => {
  // Запаса в миллиард мегабайт нет ни на одной машине.
  const crm = await openMigration('disk', { env: { MIGRATION_DISK_RESERVE_MB: '1000000000' } });
  await planned(crm, SETTINGS, { status: 'failed_export' });
  const { error } = crm.job();
  assert.match(error, /^Выгрузка остановилась: на диске CRM мало места \(свободно \S+ [ГМ]Б, /);
  assert.match(error, /Освободите место и повторите выгрузку: она продолжится с того же места$/);
  assert.equal(error.includes(crm.dir), false, 'путь на сервере в текст не попадает');
  assert.equal(crm.source.counter.downloads, 0);
  assert.equal(tokenOf(crm), FAKE_TOKEN);
  assert.equal(crm.progress().pipelines[1].state, 'paused');

  const next = await reopenMigration('disk-next', crm);
  assert.equal((await again(next, '/retry')).error, '');
  assert.equal(next.source.counter.downloads, wanted.downloads);
  assert.equal(asked(next, '/api/v4/leads/pipelines/1'), 1, 'начатая воронка продолжена с диска');
});

test('не скачавшиеся файлы — в отчёте полным списком с причинами; временные помечены', async () => {
  const pass = async options => {
    const crm = await openMigration('files');
    await planned(crm, SETTINGS, { options });
    await crm.start();
    const report = crm.report();
    return { ...report, files: report.pipelines[0].filesFailed, count: report.pipelines[0].filesFailedCount };
  };
  const denied = await pass({ denyFiles: new Set(['f-103']) });
  assert.equal(denied.totals.filesFailed, 1);
  assert.equal(denied.files[0].note_id, 5);
  assert.match(denied.files[0].error, /^нет доступа к файлу/);
  assert.match(denied.notice, /Не скачались файлы: 1/);

  const silent = await pass({ filesDown: () => true });
  assert.equal(silent.totals.filesFailed, 2);
  for (const file of silent.files) {
    assert.equal(file.error, 'ОМА не ответила (503)');
    assert.equal(file.retry, true);
  }

  const gone = new Set(Array.from({ length: 210 }, (_, i) => `f-x${i}`));
  const many = await pass({ extraFiles: 210, failFiles: gone });
  assert.deepEqual([many.count, many.files.length], [210, 210]);
  assert.equal(
    many.files.some(f => f.retry),
    false,
  );
});

// ── отмена и сроки ──

const crm = await openMigration('main', { env: { MIGRATION_PAUSE_MS: '300' } });

test('отмена во время выгрузки обрывает и начатый запрос: папки и токена нет', async () => {
  const on = (_url, ask) => (ask.n === 6 ? 'hang' : null);
  crm.source.reset();
  await crm.connect();
  crm.source.reset();
  crm.source.on = on;
  await crm.ok('PUT', '/settings', SETTINGS);
  await crm.ok('POST', '/plan', undefined, 202);
  await waitFor(() => crm.source.requests.length === 6);
  assert.ok((await cancelled(crm)) < 1000, 'ответа ОМА отмена не ждёт');
  await sleep(100);
  assert.equal(crm.source.requests.length, 6, 'после отмены запросов нет');
});

test('отмена во время расчёта плана останавливает процесс сразу', async () => {
  await planned(crm);
  const held = holdFile(crm.exportDir(1), 'leads');
  await crm.ok('POST', '/plan', undefined, 202);
  await held.reached();
  assert.equal(crm.progress().phase, 'plan');
  assert.ok((await cancelled(crm)) < 1000);
  assert.deepEqual(workers(crm.pid, '--migrate'), []);
  held.restore();
});

test('процесс плана погиб: выгрузка цела, повтор строит план без запросов в ОМА', async () => {
  await planned(crm);
  const held = holdFile(crm.exportDir(1), 'leads');
  await crm.ok('POST', '/plan', undefined, 202);
  await held.reached();
  await killWorker(crm.pid, '--migrate');
  const job = await crm.until('failed_export');
  assert.match(job.error, /План переезда не построился: на сервере не хватило памяти/);
  assert.equal(job.token, FAKE_TOKEN);
  held.restore();
  const seen = crm.source.counter.total;
  await again(crm, '/retry');
  assert.equal(crm.source.counter.total, seen);
  await cancelled(crm);
});

test('сроки: выгрузка, план и перенос останавливаются со своим текстом', async () => {
  const slow = await openMigration('limits', {
    env: { MIGRATION_EXPORT_LIMIT_MS: '700', MIGRATION_PIPELINE_LIMIT_MS: '700' },
  });
  const silent = url => (url.pathname === '/api/v4/events' ? 'hang' : null);
  await planned(slow, ONLY_DEALS, { on: silent, status: 'failed_export' });
  assert.match(slow.job().error, /^Выгрузка воронки «Продажи» не уложилась в срок/);
  assert.equal(tokenOf(slow), FAKE_TOKEN, 'токен и выгрузка остаются до отмены');
  assert.ok(fs.existsSync(slow.exportDir(1)));
  await cancelled(slow);

  await planned(slow, ONLY_DEALS);
  let held = holdFile(slow.exportDir(1), 'leads');
  await slow.ok('POST', '/plan', undefined, 202);
  const { error } = await slow.until('failed_export');
  assert.match(error, /^План переезда не построился: расчёт не уложился/);
  assert.doesNotMatch(error, /воронки/);
  held.restore();

  await again(slow, '/retry');
  held = holdFile(slow.exportDir(1), 'tasks');
  await slow.start();
  const [first, second] = slow.report().pipelines;
  assert.match(first.error, /^Перенос воронки не уложился .+ Ничего из этой воронки не записано$/);
  assert.equal(second.state, 'done');
  assert.equal(named(slow, 'Продажи'), 0);
  held.restore();
});

// ── ворота записи ──

test('отмена посреди транзакции воронки отвечает сразу; начатая воронка дописывается, следующие — нет', async () => {
  await planned(crm);
  const held = holdFile(crm.exportDir(1), 'tasks');
  await crm.ok('POST', '/start', undefined, 202);
  await held.reached();
  // Обычная запись ждёт ворота, чтение — нет.
  let answered = false;
  const seen = crm.api('POST', '/seen').then(reply => {
    answered = true;
    return reply;
  });
  assert.equal((await crm.ok('GET', '')).status, 'loading');
  // Проверка сайта стоит раньше отмены, которую ворота пропускают.
  const foreign = await crm.api('POST', '/cancel', undefined, { headers: { Origin: 'https://evil.example' } });
  assert.equal(foreign.status, 403);
  assert.equal(foreign.body.error, 'Запрос с другого сайта отклонён');
  const before = performance.now();
  const reply = await crm.ok('POST', '/cancel');
  assert.ok(performance.now() - before < 1000);
  assert.equal(reply.cancelling, true);
  assert.deepEqual([crm.job().status, answered], ['loading', false], 'транзакция ещё идёт');
  held.release();
  await crm.until('cancelled');
  assert.equal((await seen).status, 200);
  assert.deepEqual([named(crm, 'Продажи'), named(crm, 'Партнёры')], [1, 0]);
  const report = crm.report();
  assert.equal(report.cancelled, true);
  assert.equal(report.pipelines[0].state, 'done');
  assert.equal(tokenOf(crm), null);
  await cleaned(crm);
  // Строка отмены ждала конца транзакции и легла раньше строки итога.
  const lines = crm.db.prepare('SELECT event FROM access_activity ORDER BY id').pluck().all();
  const asking = lines.findLastIndex(l => /agency\.amocrm\.ru.+: отмена \(статус «loading»\)/.test(l));
  const result = lines.findLastIndex(l => /переезд отменён/.test(l));
  assert.ok(asking >= 0 && asking < result, lines.join('\n'));
});

test('сделка ждёт транзакцию воронки и проходит после; уведомление видит только владелец и до просмотра', async () => {
  const gate = await openMigration('gate');
  const target = await gate.newPipeline('Рабочая');
  const notice = async (cookie = gate.owner) =>
    (await gate.call(cookie, 'GET', '/notifications')).body.find(n => n.id === 'migration');
  await planned(gate, { ...ONLY_DEALS, pipelines: [P1] });
  assert.equal(await notice(), undefined);
  const held = holdFile(gate.exportDir(1), 'tasks');
  await gate.ok('POST', '/start', undefined, 202);
  await held.reached();
  let answered = false;
  const deal = { name: 'Во время переезда', stage_id: target.active };
  const post = gate.call(gate.owner, 'POST', '/deals', deal).then(reply => {
    answered = true;
    return reply;
  });
  await sleep(300);
  assert.equal(answered, false);
  held.release();
  assert.equal((await post).status, 201);
  await gate.until('done');

  const shown = await notice();
  assert.equal(shown.title, 'Переезд из ОМА закончен');
  assert.equal(shown.count, 1);
  assert.match(shown.text, /^Перенесено .+склеено/);
  const role = await gate.newRole({ rights: ['settings.maintenance'], deal_scope: 'all' });
  const other = await gate.newUser(role.id);
  assert.equal(await notice(await gate.login(other.email)), undefined);
  await gate.ok('POST', '/seen');
  assert.equal(await notice(), undefined);
});

test('загрузка таблицы ждёт воронку, а следующая воронка — загрузку; обе ложатся целиком', async () => {
  const both = await openMigration('import', { env: { MIGRATION_PAUSE_MS: '500' } });
  await planned(both, ONLY_DEALS);
  const table = await slowImport(both);
  const held = holdFile(both.exportDir(1), 'tasks');
  await both.ok('POST', '/start', undefined, 202);
  await held.reached();
  const applied = table.apply();
  await sleep(200);
  assert.equal(table.status(), 'ready', 'пока пишет переезд, применение не начинается');
  held.release();
  await waitFor(() => table.status() === 'applying');
  // Пауза между воронками прошла, но вторая не начинается.
  await sleep(700);
  if (table.status() === 'applying') assert.notEqual(both.progress().pipelines[2].state, 'done');
  assert.equal((await applied).body.status, 'applied');
  await both.until('done');
  assert.deepEqual(
    both.report().pipelines.map(p => p.state),
    ['done', 'done'],
  );
  assert.equal(both.db.prepare("SELECT COUNT(*) FROM deals WHERE name='Медленная загрузка'").pluck().get(), 1);
});

test('отмена, пока воронка ждёт загрузку таблицы: воронка не переносится', async () => {
  const both = await openMigration('import-cancel', { env: { MIGRATION_PAUSE_MS: '500' } });
  await planned(both, ONLY_DEALS);
  const table = await slowImport(both);
  const held = holdFile(both.exportDir(1), 'tasks');
  await both.ok('POST', '/start', undefined, 202);
  await held.reached();
  const applied = table.apply();
  await sleep(100);
  held.release();
  await waitFor(() => table.status() === 'applying');
  await sleep(700);
  assert.equal(table.status(), 'applying', 'загрузка кончилась раньше, чем её застали');
  await both.ok('POST', '/cancel');
  assert.equal((await applied).body.status, 'applied');
  await both.until('cancelled');
  assert.equal(named(both, 'Партнёры'), 0);
  assert.notEqual(both.report().pipelines[1].state, 'loading');
});

test('«database is locked» в воронке — один повтор, воронка ложится', async () => {
  const locked = await openMigration('locked');
  await planned(locked, { ...ONLY_DEALS, pipelines: [P1] });
  // Первая попытка приходит раньше этого срока, вторую придерживаем до него.
  const free = new Date(Date.now() + 1500).toISOString();
  locked.db.exec(`CREATE TRIGGER locked BEFORE INSERT ON pipelines WHEN julianday('now')<julianday('${free}')
    BEGIN SELECT RAISE(ABORT,'database is locked'); END`);
  const held = holdFile(locked.exportDir(1), 'pipeline');
  await locked.ok('POST', '/start', undefined, 202);
  await held.reached();
  const second = held.release({ again: true });
  await second.reached();
  await sleep(new Date(free) - Date.now() + 50);
  second.release();
  await locked.until('done');
  assert.equal(locked.report().pipelines[0].state, 'done');
});

// ── план и настройки ──

test('имя занято: своё имя из настроек, без него — подсказка плана', async () => {
  const names = await openMigration('names');
  names.db.prepare("INSERT INTO pipelines (name,sort_order) VALUES ('Продажи',5),('Партнёры',6)").run();
  await planned(names, { ...ONLY_DEALS, pipelines: [P1, { id: 2, targetName: 'Партнёры из ОМА' }] });
  await names.start();
  const now = names.db.prepare('SELECT name FROM pipelines ORDER BY id').pluck().all();
  assert.deepEqual(now.slice(-2), ['Продажи (ОМА)', 'Партнёры из ОМА']);
  const report = names.report();
  assert.equal(report.loose, null);
  assert.deepEqual(
    report.pipelines.map(p => p.targetName),
    ['Продажи (ОМА)', 'Партнёры из ОМА'],
  );
});

test('план считает склейки в порядке настроек [2, 1] — те же, что записал перенос', async () => {
  const merges = await openMigration('merges');
  await planned(merges, { ...ONLY_DEALS, pipelines: [P2, P1] });
  // Контакт 11 (воронка 1) — телефон, 12 (воронка 1) — почта, 14 (воронка 2) — оба. В порядке 1, 2 первые два
  // разные; в порядке 2, 1 к четырнадцатому приходят оба — склейка из трёх записей.
  const field = (code, value) => ({ field_id: 511, field_code: code, values: [{ value, enum_code: 'WORK' }] });
  const phone = field('PHONE', '+7 (911) 555-00-01');
  const email = field('EMAIL', 'triple@example.test');
  const set = (pipeline, id, fields) =>
    patchExport(merges.exportDir(pipeline), 'contacts', list => {
      const contact = list.find(c => c.id === id);
      contact.custom_fields_values = fields;
      contact._embedded = { companies: [] };
    });
  set(1, 11, [phone]);
  set(1, 12, [email]);
  set(2, 14, [phone, email]);
  await again(merges, '/plan');
  const planned2 = merges.progress().plan.merges.map(m => [m.kind, m.srcIds.join()]);
  await merges.start();
  const loaded = merges.db
    .prepare('SELECT kind,src_ids_json FROM migration_merges')
    .all()
    .map(m => [m.kind, JSON.parse(m.src_ids_json).join()]);
  assert.ok(
    loaded.some(([kind, ids]) => kind === 'contact' && ids === '11,12,14'),
    JSON.stringify(loaded),
  );
  assert.deepEqual(planned2.sort(), loaded.sort());
});

test('задание, брошенное на сутки, убирается при запуске вместе с токеном и папкой', async () => {
  await planned(crm, ONLY_DEALS);
  const next = await reopenMigration('stale', crm, {
    before: db =>
      db.prepare("UPDATE migration_jobs SET exported_at=datetime('now','-2 days') WHERE status='planned'").run(),
  });
  const job = await next.until('cancelled');
  assert.equal(job.token, null);
  await cleaned(next);
  // У задания моложе суток всё на месте.
  assert.equal(crm.job().status, 'planned');
  await cancelled(crm);
});
