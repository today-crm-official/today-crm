// Расчёт загрузки идёт отдельным процессом сервера: откат плана, применение одной транзакцией, сбои, срок, очередь.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { cookieClient, openServer } from './api-harness.mjs';
import { createDb, personalKey } from './crm-kit.mjs';
import { killWorker, waitFor } from './workers.mjs';

const SETTINGS = {
  pipeline: 'Пул',
  deal_name: '{Название}',
  stage: { column: 'Этап', map: { плохо: 'Нет такого' }, default: 'База' },
};
const TABLES = [
  'deals',
  'contacts',
  'companies',
  'activity',
  'entity_activity',
  'notes',
  'custom_field_values',
  'stages',
  'pipelines',
  'deal_stage_history',
  'webhook_events',
];

// Настройки одного сервера остаются в окружении теста, поэтому следующий получает их все заново.
const LIMITS = {
  IMPORT_POOL_PAUSE_MS: '1',
  IMPORT_POOL_WAITING: '',
  IMPORT_PLAN_LIMIT_MS: '',
  IMPORT_APPLY_LIMIT_MS: '',
  IMPORT_TEST_SLEEP_MS: '',
};

async function open(name, env) {
  const server = await openServer('import-pool-' + name, { ...LIMITS, ...env }, path => {
    const db = createDb(path);
    const pid = db.prepare("INSERT INTO pipelines (name,sort_order) VALUES ('Пул',0)").run().lastInsertRowid;
    db.prepare("INSERT INTO stages (pipeline_id,name,color,sort_order,kind) VALUES (?,'База','#aaa',0,'active')").run(
      pid,
    );
    db.close();
  });
  const { db, base } = server;
  const role = db.prepare("SELECT id FROM roles WHERE kind='owner'").pluck().get();
  let users = 0;
  // Свой сотрудник на каждый план: больше трёх живых планов и двух расчётов разом у одного не бывает.
  const member = () => {
    const { lastInsertRowid: id } = db
      .prepare("INSERT INTO users (name,email,password_hash,role_id) VALUES (?,?,'x',?)")
      .run('Загрузчик', `m${++users}@example.test`, role);
    const headers = personalKey(db, Number(id), 'mcp');
    return async (method, path, body, status = 200) => {
      const reply = await cookieClient(base).full(path, method, body, null, headers);
      assert.equal(reply.status, status, JSON.stringify(reply.data));
      return reply.data;
    };
  };
  // План с n строками, ещё не посчитан. У последней строки может быть плохой этап.
  const plan = async (n, prefix, { badLast = false, send = member() } = {}) => {
    const rows = Array.from({ length: n }, (_, i) => ({
      Название: prefix + i,
      Этап: badLast && i === n - 1 ? 'плохо' : '',
    }));
    const first = { kind: 'new_deals', settings: SETTINGS, rows: rows.slice(0, 500) };
    const { plan_id: id } = await send('POST', '/import/plans', first, 201);
    for (let from = 500; from < n; from += 500)
      await send('POST', `/import/plans/${id}/rows`, { rows: rows.slice(from, from + 500) }, 201);
    return {
      id,
      send,
      compute: status => send('POST', `/import/plans/${id}/compute`, {}, status),
      apply: status => send('POST', `/import/plans/${id}/apply`, {}, status),
      status: () => db.prepare('SELECT status FROM import_plans WHERE id=?').pluck().get(id),
      rows: () => db.prepare('SELECT COUNT(*) FROM import_plan_rows WHERE plan_id=?').pluck().get(id),
    };
  };
  const count = table => db.prepare(`SELECT COUNT(*) FROM ${table}`).pluck().get();
  const deals = () => count('deals');
  // Запись сотрудника мимо загрузки: сколько миллисекунд она ждала.
  const other = member();
  const write = async () => {
    const start = performance.now();
    await other('POST', '/import/plans', { kind: 'new_deals', settings: SETTINGS, rows: [] }, 201).then(p =>
      other('POST', `/import/plans/${p.plan_id}/cancel`, {}),
    );
    return performance.now() - start;
  };
  return { ...server, plan, count, deals, write };
}

// Вставка такой сделки считает до миллиарда: применение заведомо застаётся в работе.
const SLOW = `CREATE TRIGGER slow_deal AFTER INSERT ON deals WHEN NEW.name LIKE 'Медленно%' BEGIN
  SELECT RAISE(ABORT,'досчитали') WHERE (WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<1000000000)
    SELECT max(i) FROM n) > 0;
END`;

const crm = await open('main');
const { db, plan, deals, write } = crm;

test('план 2000 строк ничего не пишет, применение пишет всё одной транзакцией и один раз', async () => {
  const p = await plan(2000, 'С');
  const counts = () => TABLES.map(crm.count);
  const before = counts();
  const ready = await p.compute();
  assert.equal(ready.status, 'ready');
  assert.equal(ready.summary.сделок, 2000);
  assert.deepEqual(counts(), before, 'план ничего не пишет');
  assert.equal(p.rows(), 2000, 'строки живут до применения');
  // Два применения сразу: второе ждёт первое, а не запускает своё.
  const [a, b] = await Promise.all([p.apply(), p.apply()]);
  assert.equal(a.status, 'applied');
  assert.deepEqual(a.result, b.result);
  assert.deepEqual(a.summary, ready.summary);
  assert.equal(deals(), before[0] + 2000);
  assert.equal(p.rows(), 0, 'строки удалены после применения');
  assert.deepEqual((await p.apply()).result, a.result, 'повтор отдаёт прежний результат');
  assert.equal(deals(), before[0] + 2000);
});

test('база изменилась после плана: откат и «постройте план заново»', async () => {
  const p = await plan(5, 'Р');
  assert.equal((await p.compute()).status, 'ready');
  db.prepare(
    "INSERT INTO deals (name,stage_id,owner_id) VALUES ('Р0',(SELECT id FROM stages WHERE name='База'),1)",
  ).run();
  const before = deals();
  const refusal = await p.apply(409);
  assert.match(refusal.problems[0].text, /База изменилась после плана, постройте план заново/);
  assert.equal(deals(), before);
  assert.equal(p.status(), 'blocked');
});

test('ошибка на последней строке: план с ней не готов, сбой применения откатывает всё', async () => {
  const bad = await plan(400, 'Л', { badLast: true });
  const blocked = await bad.compute();
  assert.equal(blocked.status, 'blocked');
  assert.equal(blocked.problems[0].row, 400);
  await bad.apply(409);

  const p = await plan(400, 'Т');
  await p.compute();
  const before = deals();
  db.exec("CREATE TRIGGER last_deal BEFORE INSERT ON deals WHEN NEW.name='Т399' BEGIN SELECT RAISE(ABORT,'сбой'); END");
  try {
    assert.match((await p.apply(409)).error, /Расчёт не удался/);
  } finally {
    db.exec('DROP TRIGGER last_deal');
  }
  assert.equal(p.status(), 'failed');
  assert.equal(deals(), before);
  assert.ok((await write()) < 1000, 'ворота записи открыты');
});

test('процесс погиб посреди применения: ничего не записано, следующий расчёт работает', async () => {
  const p = await plan(50, 'Медленно');
  await p.compute();
  const before = deals();
  db.exec(SLOW);
  const applying = p.apply(409);
  await killWorker(crm.pid, '--import');
  assert.match((await applying).error, /Расчёт не удался/);
  db.exec('DROP TRIGGER slow_deal');
  assert.equal(p.status(), 'failed');
  assert.equal(deals(), before);
  assert.ok((await write()) < 1000);
  assert.equal((await (await plan(10, 'После')).compute()).summary.сделок, 10);
});

test('применение не уложилось в срок: откат, план не удался, следующий расчёт работает', async () => {
  const slow = await open('apply-limit', { IMPORT_APPLY_LIMIT_MS: '400' });
  const p = await slow.plan(20, 'Медленно');
  await p.compute();
  slow.db.exec(SLOW);
  assert.match((await p.apply(409)).error, /Расчёт не удался/);
  slow.db.exec('DROP TRIGGER slow_deal');
  assert.equal(p.status(), 'failed');
  assert.equal(slow.deals(), 0);
  assert.ok((await slow.write()) < 1000);
  const next = await slow.plan(5, 'Срок');
  await next.compute();
  assert.equal((await next.apply()).status, 'applied');
  await slow.close();
});

test('план не уложился в срок: не удался, место в очереди свободно', async () => {
  const slow = await open('plan-limit', { IMPORT_PLAN_LIMIT_MS: '300', IMPORT_TEST_SLEEP_MS: '60000' });
  for (const prefix of ['А', 'Б']) {
    const p = await slow.plan(3, prefix);
    const view = await p.compute();
    assert.equal(view.status, 'failed');
    assert.match(view.next, /Расчёт не удался/);
  }
  await slow.close();
});

test('очередь: одна задача в работе и две ждут, четвёртой отказ; у сотрудника один расчёт', async () => {
  const slow = await open('queue', { IMPORT_TEST_SLEEP_MS: '700', IMPORT_POOL_WAITING: '2' });
  const plans = [];
  for (const prefix of ['О1', 'О2', 'О3', 'О4']) plans.push(await slow.plan(3, prefix));
  const second = await slow.plan(1, 'Второй', { send: plans[0].send });
  const running = plans.slice(0, 3).map(p => p.compute());
  await waitFor(() => plans.slice(0, 3).every(p => p.status() === 'computing'));
  assert.match((await second.compute(409)).error, /уже идёт расчёт или применение/);
  await plans[3].compute(503);
  assert.ok((await slow.write()) < 500, 'запись не ждёт плана');
  assert.equal(plans[0].status(), 'computing');
  const done = await Promise.all(running);
  assert.ok(done.every(r => r.summary.сделок === 3));
  assert.equal((await plans[3].compute()).summary.сделок, 3, 'место освободилось');
  await slow.close();
});

test('между двумя применениями из очереди запись открыта', async () => {
  const slow = await open('pause', { IMPORT_POOL_PAUSE_MS: '1500', IMPORT_TEST_SLEEP_MS: '300' });
  const [a, b, c] = [await slow.plan(2, 'Па'), await slow.plan(2, 'Пб'), await slow.plan(1, 'Пв')];
  await a.compute();
  await b.compute();
  // Оба применения встают в очередь, пока идёт чужой расчёт: у применения запись уже закрыта.
  const plan = c.compute();
  await waitFor(() => c.status() === 'computing');
  const first = a.apply();
  await waitFor(() => a.status() === 'applying');
  const second = b.apply();
  await waitFor(() => b.status() === 'applying');
  await Promise.all([plan, first]);
  assert.ok((await slow.write()) < 1000, 'запись прошла в паузе');
  assert.equal(slow.deals(), 2, 'вторая задача ещё не началась');
  await second;
  assert.equal(slow.deals(), 4);
  await slow.close();
});
