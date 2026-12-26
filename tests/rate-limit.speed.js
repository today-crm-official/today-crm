// Предел частоты и очередь тяжёлых запросов (rust/crates/crm-core/src/rate.rs, crm-server/src/{queue,heavy,search}.rs):
// лавина лёгких получает 429 с Retry-After и не задевает соседей; у одного клиента один тяжёлый (отчёт, выгрузка),
// чужой ждёт место недолго и получает 503; лёгкие запросы и поиск тяжёлых не ждут; у сеанса не больше трёх поисков
// разом; расчёт в отдельном процессе видит свежие правки, а его гибель не роняет сервер.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { setTimeout as sleep } from 'node:timers/promises';
import { openSeeded } from './api-harness.mjs';

const day = ms => new Date(ms).toISOString().slice(0, 10);
let people = 0;

const crm = await openSeeded(
  'rate-limit',
  { deals: 800, pipelines: 1, users: 12 },
  { RATE_LIMIT: 'on', HEAVY_CONCURRENCY: '1', HEAVY_WAIT_MS: '250', TRUST_PROXY: '1' },
);
const word = crm.db
  .prepare('SELECT name FROM companies LIMIT 1')
  .pluck()
  .get()
  .match(/«([^-]+)-/)[1];
const pipeline = crm.db.prepare("SELECT id FROM pipelines WHERE name LIKE 'Демо%'").pluck().get();
const report = `/reports?pipeline_ids=${pipeline}&from=${day(Date.now() - 180 * 864e5)}&to=${day(Date.now())}`;
// предел одинаков для всех, а права здесь ни при чём: у каждого видно всё
crm.db.exec("UPDATE users SET role_id=(SELECT id FROM roles WHERE kind='owner')");
// длинные причины отказа: выгрузка больше любых буферов сокета, непрочитанная она держит место в очереди
crm.db.prepare('UPDATE deals SET loss_reason=? WHERE id%2=0').run('я'.repeat(30000));

// новый сотрудник со своего адреса: вёдра частоты у каждого теста свои
async function person() {
  const n = ++people;
  const headers = { 'X-Forwarded-For': `10.0.0.${n}` };
  const login = await fetch(crm.base + '/login', {
    method: 'POST',
    headers: { ...headers, 'Content-Type': 'application/json' },
    body: JSON.stringify({ email: `load${String(n).padStart(2, '0')}@load.test`, password: 'load-test-only' }),
  });
  assert.equal(login.status, 200);
  headers.Cookie = login.headers.get('set-cookie').split(';')[0];
  const open = path => fetch(crm.base + path, { headers });
  const get = async path => {
    const t = performance.now();
    const r = await open(path);
    const text = await r.text();
    return {
      status: r.status,
      retry: r.headers.get('retry-after'),
      queue: r.headers.get('x-queue'),
      ms: performance.now() - t,
      text,
    };
  };
  return { open, get };
}
const search = text => `/search?q=${encodeURIComponent(text)}`;

// массовая правка выше пересчитывает индекс поиска: до конца пересчёта поиск честно отвечает 503
for (const one = await person(), until = Date.now() + 10000; (await one.get(search(word))).status !== 200;) {
  assert.ok(Date.now() < until, 'индекс поиска не пересчитан за 10 с');
  await sleep(200);
}

test('лёгкие запросы: 30 разом проходят, дальше 429 с Retry-After, у соседа своё ведро', async () => {
  const [one, two] = [await person(), await person()];
  const all = await Promise.all(Array.from({ length: 40 }, () => one.get('/me')));
  const ok = all.filter(r => r.status === 200).length;
  // 10 запросов в секунду капают обратно, пока идёт пачка
  assert.ok(ok >= 30 && ok <= 33, `прошло ${ok}`);
  const limited = all.filter(r => r.status === 429);
  assert.equal(limited.length, 40 - ok);
  assert.ok(limited.every(r => Number(r.retry) >= 1));
  assert.equal((await two.get('/me')).status, 200);
});

test('выгрузка занимает место: свой отчёт — 429, чужой — 503, лёгкие и поиск проходят', async () => {
  const [one, two] = [await person(), await person()];
  const held = await one.open('/export/deals.csv');
  assert.equal(held.status, 200);
  try {
    const mine = await one.get(report);
    assert.deepEqual([mine.status, mine.retry, mine.queue], [429, '2', '1'], mine.text);
    const other = await two.get(report);
    assert.deepEqual([other.status, other.retry, other.queue], [503, '2', '1'], other.text);
    assert.ok(other.ms >= 240, `чужой отчёт подождал место: ${Math.round(other.ms)} мс`);

    // карточка не ждёт расчёт; поиск — свой счётчик, на доске и в /api/search
    const deal = crm.db.prepare('SELECT min(id) FROM deals').pluck().get();
    await two.get(`/deals/${deal}`);
    const card = await two.get(`/deals/${deal}`);
    assert.equal(card.status, 200);
    assert.ok(card.ms < 100, `карточка ждала выгрузку: ${Math.round(card.ms)} мс`);
    const found = await Promise.all([
      one.get(search(word)),
      one.get(`/deals/board?pipeline_id=${pipeline}&per=5&q=${encodeURIComponent(word)}`),
    ]);
    assert.deepEqual(
      found.map(r => r.status),
      [200, 200],
    );
  } finally {
    await held.body.cancel();
  }
  // клиент ушёл — место свободно
  await sleep(100);
  assert.equal((await two.get(report)).status, 200);
});

test('поиск: не больше трёх разом у сеанса, чужой поиск в это время проходит', async () => {
  const [one, two] = [await person(), await person()];
  const burst = Array.from({ length: 10 }, (_, i) => one.get(search(`${word} ${i}`)));
  const other = await two.get(search(word));
  const statuses = (await Promise.all(burst)).map(r => r.status);
  const done = statuses.filter(s => s === 200).length;
  // прежние поиски той же вкладки заменены новым (409) или не допущены (429)
  assert.ok(done >= 1 && done <= 3, `выполнено от одного до трёх: ${statuses}`);
  assert.ok(
    statuses.every(s => [200, 409, 429].includes(s)),
    `только ответ, замена или 429: ${statuses}`,
  );
  assert.equal(other.status, 200, 'чужая сессия ищет без отказа');
});

test('правка видна следующему отчёту', async () => {
  const one = await person();
  const first = await one.get(report);
  assert.equal(first.status, 200);
  const deal = crm.db
    .prepare("SELECT d.id FROM deals d JOIN stages s ON s.id=d.stage_id WHERE s.kind='active' AND s.pipeline_id=?")
    .pluck()
    .get(pipeline);
  const won = crm.db.prepare("SELECT id FROM stages WHERE pipeline_id=? AND kind='won'").pluck().get(pipeline);
  crm.db.prepare('UPDATE deals SET stage_id=? WHERE id=?').run(won, deal);
  assert.notDeepEqual(JSON.parse((await one.get(report)).text), JSON.parse(first.text));
});

test('расчёт погиб: выгрузка обрывается ошибкой, а не выдаёт часть за целое; следующий отчёт строится', async () => {
  const one = await person();
  const held = await one.open('/export/deals.csv');
  const jobs = execFileSync('ps', ['-axo', 'pid=,pgid=,command='], { encoding: 'utf8' })
    .split('\n')
    .map(line => line.trim().split(/\s+/))
    .filter(([, group, ...command]) => Number(group) === crm.pid && command.includes('--heavy'));
  assert.equal(jobs.length, 1, 'расчёт идёт в своём процессе');
  process.kill(Number(jobs[0][0]), 'SIGKILL');
  await assert.rejects(held.text());
  assert.equal((await one.get(report)).status, 200);
});
