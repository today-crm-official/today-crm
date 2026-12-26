// Отчёты на большой базе: номера сделок не вставляются в текст SQL, история, переписка, задачи и примечания читаются по
// индексу сделки, без перебора таблиц и без сортировки истории целиком. Отчёт менеджера, который видит только свои
// сделки, не читает чужие. Цифры проверяет crm-server/src/heavy/report/recorded.rs.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { cookieClient, openSeeded } from './api-harness.mjs';
import { planOf, scansOf, sqlTrace } from './sql-trace.mjs';

const trace = sqlTrace();
const { db, base } = await openSeeded('report-speed', { deals: 1500, pipelines: 2, users: 8 }, trace.env);
const pipelines = db.prepare("SELECT id FROM pipelines WHERE name LIKE 'Демо%'").pluck().all();
const [boss, seller] = ['load01', 'load08'].map(name => ({
  id: db.prepare('SELECT id FROM users WHERE email=?').pluck().get(`${name}@load.test`),
  email: `${name}@load.test`,
  call: cookieClient(base),
}));
for (const { email, call } of [boss, seller]) await call('/login', 'POST', { email, password: 'load-test-only' });

const day = ms => new Date(ms).toISOString().slice(0, 10);
const period = `from=${day(Date.now() - 365 * 86400000)}&to=${day(Date.now())}`;
const pipes = `pipeline_ids=${pipelines}`;

test('отчёты: SQL без списков номеров и без перебора таблиц сделок', async () => {
  for (const [who, path] of [
    [boss, `/reports?${pipes}&${period}`],
    [boss, `/reports?${pipes}&${period}&owner_ids=${seller.id}`],
    [boss, `/reports?${pipes}&${period}&tab=control`],
    [boss, `/reports/compare?${pipes}&${period}`],
    [boss, `/reports/team?${pipes}`],
    [boss, `/reports/day?${pipes}&owner_id=${seller.id}`],
    [seller, `/reports/day?${pipes}`],
  ]) {
    const queries = await trace.during(() => who.call(path));
    assert.ok(queries.length > 5, `${path}: запросов ${queries.length}`);
    assert.deepEqual(scansOf(db, queries), [], path);
    for (const sql of queries) {
      // строка в кавычках — параметр: номера одним параметром json_each разрешены
      const text = sql.replace(/'(?:[^']|'')*'/g, "''");
      assert.doesNotMatch(text, /\d+(\s*,\s*\d+){50,}/, `номера сделок в тексте SQL: ${text.slice(0, 200)}`);
      if (/FROM deal_stage_history WHERE deal_id/.test(sql))
        assert.doesNotMatch(planOf(db, sql).join(' | '), /TEMP B-TREE/, 'история сделок сортируется целиком');
    }
  }
});

test('неизвестная цифра отчёта — 400, а не весь отчёт', async () => {
  const refused = await boss.call(`/reports?${pipes}&${period}&drill=no.such.key`, 'GET', null, 400);
  assert.equal(refused.error, 'Неизвестная цифра отчёта');
});
