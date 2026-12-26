// Доска на большой базе (скорость): колонки считаются по этапам воронки через индекс, без перебора всех
// сделок базы; первые карточки колонки берутся из индекса порядка доски. Ответ тот же: per=3 — первые три карточки
// колонки при per=200, числа и суммы не зависят от per.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { cookieClient, openSeeded } from './api-harness.mjs';
import { planOf, scansOf, sqlTrace } from './sql-trace.mjs';

const trace = sqlTrace();
const { db, base } = await openSeeded('board-plan', { deals: 900, pipelines: 3, users: 12 }, trace.env);

test('доска: план запроса без перебора сделок и тот же ответ при любом per', async () => {
  const pipes = db
    .prepare(
      'SELECT s.pipeline_id FROM deals d JOIN stages s ON s.id=d.stage_id WHERE d.deleted_at IS NULL GROUP BY 1 ORDER BY COUNT(*) DESC',
    )
    .pluck()
    .all();
  for (const email of ['load01@load.test', 'load10@load.test']) {
    const call = cookieClient(base);
    const me = await call('/login', 'POST', { email, password: 'load-test-only' });
    for (const query of [`pipeline_id=${pipes[0]}`, 'pipeline_id=all', `pipeline_id=${pipes[1]}&sort=name&dir=desc`]) {
      const get = per => call(`/deals/board?${query}&per=${per}`);
      const full = await get(200),
        short = await get(3);
      assert.ok(full.count > 0, `${email} ${query}: доска пустая, проверка ничего не значит`);
      assert.equal(short.count, full.count);
      assert.equal(short.amount, full.amount);
      assert.deepEqual(
        short.stages.map(s => [s.id, s.count, s.amount]),
        full.stages.map(s => [s.id, s.count, s.amount]),
      );
      for (const [i, column] of short.stages.entries())
        assert.deepEqual(
          column.items.map(d => d.id),
          full.stages[i].items.slice(0, 3).map(d => d.id),
          `${email} ${query}: колонка ${column.id}`,
        );
      if (me.deal_scope === 'own')
        for (const column of full.stages) for (const deal of column.items) assert.equal(deal.owner_id, me.id);
    }
    // план: этапы — снаружи, сделки — поиском по индексу; в порядке доски — без временного дерева сортировки
    const ran = await trace.during(() => call(`/deals/board?pipeline_id=${pipes[0]}&per=50`));
    const deals = ran.filter(sql => /\bdeals\b/.test(sql));
    assert.ok(deals.length >= 2, `${email}: запросов к сделкам ${deals.length}`);
    assert.deepEqual(scansOf(db, ran), [], email);
    const items = deals.filter(sql => /ORDER BY/i.test(sql) && /\bLIMIT\b/i.test(sql));
    assert.ok(items.length, `${email}: запрос карточек не найден: ${deals.join('\n')}`);
    for (const sql of items)
      assert.doesNotMatch(planOf(db, sql).join(' | '), /TEMP B-TREE/, `${email}: карточки сортируются: ${sql}`);
  }
});
