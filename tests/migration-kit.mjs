/* global process, Response */
// Общее для тестов переезда. Источник — поддельный сервер на этой машине (fakeAmoFetch), CRM — программа сервера.
// Целый переезд идёт через /api/migration (openMigration), план и перенос одной воронки по готовой папке выгрузки —
// тем же дочерним процессом, что запускает сервер (plan, load).
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import http from 'node:http';
import https from 'node:https';
import os from 'node:os';
import path from 'node:path';
import { Readable } from 'node:stream';
import { after } from 'node:test';
import { setTimeout as sleep } from 'node:timers/promises';
import { URL, fileURLToPath } from 'node:url';
import { startServer } from './access-helpers.mjs';
import { cookieClient, openServer } from './api-harness.mjs';
import { createDb, personalKey, serverRun } from './crm-kit.mjs';
import { FAKE_BASE, FAKE_TOKEN, fakeAmoFetch } from './fixtures/amo/fake-amo.mjs';
import { BITRIX_KEY } from './fixtures/bitrix/fake-bitrix.mjs';
import { waitFor } from './workers.mjs';

const FIX = fileURLToPath(new URL('./fixtures/amo/', import.meta.url));
const scratch = fs.mkdtempSync(path.join(os.tmpdir(), 'today-crm-migration-'));
process.once('exit', () => fs.rmSync(scratch, { recursive: true, force: true }));
export const tmp = name => fs.mkdtempSync(path.join(scratch, name + '-'));

// Источник: reset(настройки fakeAmoFetch) начинает заново. on(url, запрос) может ответить раньше подделки: Response,
// 'hang' — молчать, 'drop' — оборвать связь, ничего — ответит подделка. requests — всё, о чём спросили.
export async function fakeSource() {
  const source = { requests: [], counter: {}, on: null };
  let amo;
  source.reset = (options = {}) => {
    source.requests = [];
    source.on = null;
    source.counter = options.counter ?? {};
    amo = fakeAmoFetch(FIX, { ...options, counter: source.counter });
  };
  source.reset();
  const answer = async (req, res) => {
    const url = new URL(`https://${req.headers.host}${req.url}`);
    let body = '';
    for await (const part of req) body += part;
    const { authorization } = req.headers;
    const ask = { url, method: req.method, authorization, body, n: source.requests.length + 1 };
    source.requests.push(ask);
    const early = await source.on?.(url, ask);
    if (early === 'hang') return;
    if (early === 'drop') return res.destroy();
    const reply = early ?? (await amo(url, { headers: authorization ? { Authorization: authorization } : {} }));
    res.writeHead(reply.status, Object.fromEntries(reply.headers));
    if (!reply.body) return res.end();
    Readable.fromWeb(reply.body)
      .on('error', () => res.destroy())
      .pipe(res);
  };
  source.serve = (req, res) => answer(req, res).catch(() => res.destroy());
  const server = http.createServer(source.serve);
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  source.origin = `127.0.0.1:${server.address().port}`;
  source.close = () => {
    server.closeAllConnections();
    server.close();
  };
  after(source.close);
  return source;
}
export const down = (status = 500) => new Response('down', { status });

// Прокси облака перед источником: CONNECT на 443 и сертификат, выданный только на имена hosts. targets — куда просили
// соединить, deny(узел) — код отказа прокси или ничего. env и ca — для migrationEnv.
export async function egressProxy(source, hosts) {
  const dir = tmp('proxy');
  const [key, ca] = ['key', 'crt'].map(name => path.join(dir, 'proxy.' + name));
  const ask = ['req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '1', '-subj', '/CN=proxy.test'];
  // Корневой сертификат (CA:TRUE) вместо сертификата узла сервер не примет.
  const names = ['subjectAltName=' + hosts.map(h => 'DNS:' + h).join(','), 'basicConstraints=critical,CA:FALSE'];
  const extra = names.flatMap(name => ['-addext', name]);
  execFileSync('openssl', [...ask, ...extra, '-keyout', key, '-out', ca], { stdio: 'ignore' });
  const endpoint = https.createServer({ key: fs.readFileSync(key), cert: fs.readFileSync(ca) }, source.serve);
  const proxy = { ca, targets: [], deny: null };
  const server = http.createServer((req, res) => res.writeHead(405).end());
  server.on('connect', (req, socket) => {
    socket.on('error', () => {});
    proxy.targets.push(req.url);
    const status = proxy.deny?.(req.url);
    if (status) return socket.end(`HTTP/1.1 ${status} Denied\r\n\r\n`);
    socket.write('HTTP/1.1 200 Connection Established\r\n\r\n');
    endpoint.emit('connection', socket);
  });
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  proxy.env = { TODAY_CRM_EGRESS_PROXY: 'http://127.0.0.1:' + server.address().port };
  after(() => {
    server.closeAllConnections();
    server.close();
    endpoint.close();
  });
  return proxy;
}

// Настройки одного сервера остаются в окружении теста, поэтому следующий получает их все заново.
const ENV = {
  MIGRATION_DISK_RESERVE_MB: '0',
  MIGRATION_PAUSE_MS: '1',
  MIGRATION_PIPELINE_LIMIT_MS: '',
  MIGRATION_EXPORT_LIMIT_MS: '',
  MIGRATION_ROUTE_REQUEST_MS: '',
  MIGRATION_ROUTE_TOTAL_MS: '',
  TODAY_CRM_EGRESS_PROXY: '',
};
// Окружение сервера, который вместо источника ходит на эту машину. net — остальные поля MIGRATION_TEST_NET.
export const migrationEnv = (source, env = {}, net = {}) => ({
  ...ENV,
  MIGRATION_TEST_NET: JSON.stringify({ origin: source?.origin, skip_pauses: true, ...net }),
  ...env,
});

// Сервер CRM с владельцем и поддельным источником.
export async function openMigration(name, { env, net, source } = {}) {
  source ??= await fakeSource();
  const crm = await startServer('migration-' + name, migrationEnv(source, env, net));
  return { ...crm, ...journey(crm), source };
}

// Сервер, поднятый после обрыва: папка data — такая, какой её застал бы перезапуск прямо сейчас. Прежний сервер не
// трогаем. fifo (holdFile) в копии — обычный файл. before — правка базы до запуска.
export async function reopenMigration(name, old, { env, before } = {}) {
  const server = await openServer('migration-' + name, migrationEnv(old.source, env), (file, dir) => {
    const held = [];
    fs.cpSync(old.dir, dir, {
      recursive: true,
      filter(from, to) {
        if (from.endsWith('-shm')) return false;
        if (!fs.lstatSync(from).isFIFO()) return true;
        held.push([from, to]);
        return false;
      },
    });
    for (const [from, to] of held) fs.writeFileSync(to, heldFiles.get(from));
    if (!before) return;
    const db = createDb(file);
    before(db);
    db.close();
  });
  const call = async (cookie, method, route, body, headers = {}) => {
    const sent = { ...(cookie ? { Cookie: cookie } : {}), ...headers };
    const { status, data } = await cookieClient(server.base).full(route, method, body, null, sent);
    return { status, body: data };
  };
  const crm = { ...server, call, owner: old.owner };
  return { ...crm, ...journey(crm), source: old.source };
}

// Дочерний процесс встаёт на чтении файла выгрузки, пока тест его не отпустит: воронка застаётся посреди транзакции
// (она начинается до чтения файлов), а план — посреди расчёта. reached — процесс дошёл до файла; release — отдать
// содержимое; restore — вернуть обычный файл, если процесса больше нет.
const heldFiles = new Map();
export function holdFile(dir, name) {
  const file = path.join(dir, `${name}.json`);
  const data = heldFiles.get(file) ?? fs.readFileSync(file);
  assert.ok(data.length < 8192, 'содержимое должно уместиться в канал целиком');
  heldFiles.set(file, data);
  fs.rmSync(file);
  execFileSync('mkfifo', [file]);
  let pipe = null;
  const reached = () =>
    waitFor(() => {
      try {
        // Без читателя такое открытие отвечает ENXIO.
        pipe ??= fs.openSync(file, fs.constants.O_WRONLY | fs.constants.O_NONBLOCK);
        return true;
      } catch (error) {
        if (error.code === 'ENXIO') return false;
        throw error;
      }
    });
  const restore = () => {
    if (pipe !== null) fs.closeSync(pipe);
    pipe = null;
    heldFiles.delete(file);
    if (!fs.existsSync(dir)) return;
    fs.rmSync(file, { force: true });
    fs.writeFileSync(file, data);
  };
  return {
    reached,
    restore,
    // again — следующее чтение снова встанет: вернётся новая задержка.
    release({ again = false } = {}) {
      const open = pipe;
      pipe = null;
      let next = null;
      if (again) next = holdFile(dir, name);
      else restore();
      fs.writeSync(open, data);
      fs.closeSync(open);
      return next;
    },
  };
}

// Загрузка таблицы рядом с переездом: план готов, применение держит ворота записи около двух секунд.
export async function slowImport({ db, call }) {
  const ownerId = db.prepare("SELECT id FROM users WHERE email='admin@example.test'").pluck().get();
  const key = personalKey(db, ownerId, 'mcp');
  const send = (route, body = {}) => call('', 'POST', '/import/plans' + route, body, key);
  const name = 'Загрузка ' + Math.random();
  const pipelineId = db.prepare('INSERT INTO pipelines (name,sort_order) VALUES (?,9)').run(name).lastInsertRowid;
  db.prepare("INSERT INTO stages (pipeline_id,name,color,sort_order,kind) VALUES (?,'База','#aaa',0,'active')").run(
    pipelineId,
  );
  const settings = { pipeline: name, deal_name: '{Название}', stage: { column: 'Этап', map: {}, default: 'База' } };
  const rows = [{ Название: 'Медленная загрузка', Этап: '' }];
  const plan = await send('', { kind: 'new_deals', settings, rows, done: true });
  assert.equal(plan.body.status, 'ready', JSON.stringify(plan.body));
  db.exec(`CREATE TRIGGER IF NOT EXISTS slow_import AFTER INSERT ON deals WHEN NEW.name='Медленная загрузка' BEGIN
    SELECT RAISE(ABORT,'не бывает') WHERE (WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<30000000)
      SELECT max(i) FROM n) = 0;
  END`);
  const id = plan.body.plan_id;
  return {
    apply: () => send(`/${id}/apply`),
    status: () => db.prepare('SELECT status FROM import_plans WHERE id=?').pluck().get(id),
  };
}

// Шаги переезда владельца. Ни в одном ответе не должно быть токена или ключа вебхука.
export function journey({ db, dir, call, owner }) {
  const api = async (method, route, body, { cookie = owner, headers } = {}) => {
    const reply = await call(cookie, method, '/migration' + route, body, headers);
    for (const secret of [FAKE_TOKEN, BITRIX_KEY])
      assert.ok(!JSON.stringify(reply.body).includes(secret), `токен в ответе ${method} ${route}`);
    return reply;
  };
  const ok = async (method, route, body, status = 200) => {
    const reply = await api(method, route, body);
    assert.equal(reply.status, status, JSON.stringify(reply.body));
    return reply.body;
  };
  const job = () => db.prepare('SELECT * FROM migration_jobs ORDER BY id DESC LIMIT 1').get();
  const steps = {
    api,
    ok,
    job,
    progress: () => JSON.parse(job().progress_json),
    report: () => JSON.parse(job().report_json),
    connect: (body = { url: FAKE_BASE, token: FAKE_TOKEN }) => ok('POST', '/connect', body, 201),
    // status — строка или список: чем закончилась работа
    async until(status, limitMs) {
      const wanted = [status].flat();
      await waitFor(
        () => wanted.includes(job().status) || /^(failed|failed_export|done|cancelled)$/.test(job().status),
        limitMs,
      );
      const now = job();
      assert.ok(wanted.includes(now.status), `${now.status}: ${now.error}`);
      return now;
    },
    async plan(settings, status = 'planned', limitMs) {
      if (settings) await ok('PUT', '/settings', settings);
      await ok('POST', '/plan', undefined, 202);
      return steps.until(status, limitMs);
    },
    async start(status = 'done', limitMs) {
      await ok('POST', '/start', undefined, 202);
      return steps.until(status, limitMs);
    },
    jobDir: (id = job().id) => path.join(dir, 'migrations', String(id)),
    exportDir: key => path.join(steps.jobDir(), key === 'loose' ? key : `p${key}`),
  };
  return steps;
}

// ── выгрузка ──

export const readJson = (dir, name) => JSON.parse(fs.readFileSync(path.join(dir, `${name}.json`), 'utf8'));
export const writeJson = (dir, name, data) => fs.writeFileSync(path.join(dir, `${name}.json`), JSON.stringify(data));
// правка выгрузки: edit меняет записи файла на месте
export function patchExport(dir, name, edit) {
  const data = readJson(dir, name);
  edit(data);
  writeJson(dir, name, data);
}

// Выгрузки, которые сделал сам сервер: папка с p1, p2, loose. Одинаковую выгружаем один раз, тест получает копию.
// Зовётся вне тестов файла: сервер, поднятый внутри теста, закрылся бы вместе с ним.
export async function openExporter() {
  const crm = await openMigration('export');
  const ready = new Map();
  const exported = async ({ pipelines = [], loose = false, files = 'none' }) => {
    const what = JSON.stringify([pipelines, loose, files]);
    if (!ready.has(what)) {
      await crm.connect();
      const users = { 1: { mode: 'me' }, 2: { mode: 'me' }, 3: { mode: 'me' } };
      await crm.plan({ pipelines: pipelines.map(id => ({ id })), loose, files, users });
      const kept = tmp('export');
      fs.cpSync(crm.jobDir(), kept, { recursive: true });
      await crm.ok('POST', '/cancel');
      ready.set(what, kept);
    }
    const copy = path.join(tmp('export'), 'job');
    fs.cpSync(ready.get(what), copy, { recursive: true });
    return copy;
  };
  return {
    exported,
    exportedPipeline: async (id, files) => path.join(await exported({ pipelines: [id], files }), 'p' + id),
  };
}

// ── план и перенос ──

// База с одним владельцем: { db, ownerId }.
export function freshDb() {
  const db = createDb(path.join(tmp('migration-db'), 'crm.db'));
  const ownerId = addUser(db, 'Владелец', 1, 'owner@example.test');
  return { db, ownerId };
}
export const addUser = (db, name, roleId = 1, email = `${name.toLowerCase()}@crm.test`) =>
  Number(
    db.prepare("INSERT INTO users (name,email,password_hash,role_id) VALUES (?,?,'x:y',?)").run(name, email, roleId)
      .lastInsertRowid,
  );
// Все три сотрудника источника → сотрудники CRM.
export const allUsers = db =>
  Object.fromEntries(['Анна', 'Борис', 'Вера'].map((name, i) => [i + 1, { mode: 'user', userId: addUser(db, name) }]));
export const mapped = (db, kind, src) =>
  db.prepare('SELECT crm_id FROM migration_map WHERE kind=? AND src_id=?').pluck().get(kind, String(src));

function migrate(file, task) {
  const done = serverRun(['--migrate'], {
    input: JSON.stringify(task),
    env: { ...process.env, DATABASE_PATH: file, NODE_ENV: 'test', TODAY_CRM_SQL_TRACE: '' },
    maxBuffer: 64 * 1024 * 1024,
  });
  assert.equal(done.status, 0, done.stderr);
  const answer = JSON.parse(done.stdout);
  if (!answer.Done) throw new Error(answer.Human ?? answer.Failed);
  return answer.Done;
}
// dirs — папки воронок по порядку переноса: [[1, папка], …]
export const plan = (db, { dirs, loose = null, settings = {}, disk = path.dirname(db.name) }) =>
  migrate(db.name, { Plan: { pipelines: dirs.map(([id, dir]) => ({ id, dir })), loose, settings, disk } });

// Перенос одной воронки (или «без сделок», если pipeline нет) одной транзакцией. Ответ — запись о ней в ходе задания.
export function load(db, { ownerId, exportDir, settings = {}, pipeline = null, job = 1, uploads = tmp('uploads') }) {
  db.prepare("INSERT OR IGNORE INTO migration_jobs (id,owner_id,status) VALUES (?,?,'loading')").run(job, ownerId);
  const key = pipeline ? String(pipeline.id) : 'loose';
  const target = pipeline && { archive: false, name: null, ...pipeline };
  migrate(db.name, { Load: { job, owner: ownerId, key, export: exportDir, uploads, settings, target } });
  const progress = JSON.parse(db.prepare('SELECT progress_json FROM migration_jobs WHERE id=?').pluck().get(job));
  return pipeline ? progress.pipelines[key] : progress.loose;
}
// Разбор файла выгрузки ОМА: { overview, summaries } и папки воронок pipelines — [[1, папка], …].
export function splitCsv(bytes, pipelines = [], name = 'deals.csv') {
  const file = path.join(tmp('csv'), name);
  fs.writeFileSync(file, bytes);
  return migrate('', { Csv: { file, name, pipelines: pipelines.map(([id, dir]) => ({ id, dir })) } });
}
export { FAKE_BASE, FAKE_TOKEN, sleep, waitFor };
