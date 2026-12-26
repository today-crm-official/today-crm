import { test } from 'node:test';
import assert from 'node:assert/strict';
import { openSeeded } from './api-harness.mjs';
import { runLoad } from '../scripts/load/run.mjs';

test('нагрузка: виртуальные менеджеры входят и работают без ошибок', async () => {
  const { base } = await openSeeded('load-run', { deals: 300, pipelines: 2, users: 6 });
  const result = await runLoad({
    base: base.replace(/\/api$/, ''),
    users: 3,
    heavy: 1,
    minutes: 0.1,
    warmup: 0,
    think: [50, 150],
  });
  for (const action of ['board', 'search', 'deal', 'tasks']) {
    assert.ok(result.summary[action]?.ok > 0, `действие ${action} не выполнялось`);
  }
  assert.ok(result.summary.heavy_report?.ok > 0, 'тяжёлый отчёт не строился');
  for (const [action, s] of Object.entries(result.summary)) {
    assert.equal(s.s5xx, 0, `${action}: ошибки сервера`);
    assert.equal(s.s4xx, 0, `${action}: ошибки запроса`);
  }
});
