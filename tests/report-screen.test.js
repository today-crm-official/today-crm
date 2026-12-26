// Отчёт для экрана частями: в ответе — первые строки брошенных, «Контроля» и сделок каждой причины отказа, общее число
// и счётчики фильтров «Контроля»; остальное — страницами /api/report-rows по номеру ответа. Любая страница с любым
// фильтром — ровно то, что получилось бы из полного отчёта.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { cookieClient, openSeeded } from './api-harness.mjs';

const PAGE = 200; // первая порция длинного списка
const { db, base } = await openSeeded('report-screen', { deals: 6000, pipelines: 2, users: 6 });

const person = async email => {
  const client = cookieClient(base);
  await client('/login', 'POST', { email, password: 'load-test-only' });
  return client;
};

test('отчёт экрану: первая порция, счётчики фильтров, страницы с фильтрами как из полного списка', async () => {
  const [admin, other] = [await person('load01@load.test'), await person('load02@load.test')];
  const pipelines = db.prepare("SELECT id FROM pipelines WHERE name LIKE 'Демо%'").pluck().all();
  const query = `/reports?pipeline_ids=${pipelines}&from=2000-01-01&to=2026-12-31&abandon_days=3`;
  // Простой считается в днях от «сейчас»: если между запросами у какой-то сделки сменился день, спрашиваем заново
  let full, screen, after;
  do {
    full = await admin(query);
    screen = await admin(query + '&parts=1');
    after = await admin(query);
  } while (JSON.stringify(full) !== JSON.stringify(after));
  const big = full.lost_reasons.items.find(x => x.deals.length > PAGE);
  assert.ok(full.abandoned.length > PAGE, `брошенных должно быть больше порции: ${full.abandoned.length}`);
  assert.ok(full.control.length > PAGE, `на контроле должно быть больше порции: ${full.control.length}`);
  assert.ok(big, 'у одной из причин отказа сделок больше порции');

  assert.ok(screen.rows_token);
  assert.deepEqual(screen.abandoned, full.abandoned.slice(0, PAGE));
  assert.equal(screen.abandoned_total, full.abandoned.length);
  assert.equal(screen.lost_reasons.total, full.lost_reasons.total);
  for (const [i, x] of full.lost_reasons.items.entries())
    assert.deepEqual(screen.lost_reasons.items[i], {
      ...x,
      deals: x.deals.slice(0, PAGE),
      deals_total: x.deals.length,
    });
  for (const [key, value] of Object.entries(full))
    if (!['abandoned', 'control', 'lost_reasons'].includes(key)) assert.deepEqual(screen[key], value, key);

  const rows = params => admin(`/report-rows?${new URLSearchParams({ token: screen.rows_token, ...params })}`);
  const modes = {
    no_task: c => c.no_task,
    overdue: c => c.overdue_count > 0,
    both: c => c.no_task || c.overdue_count > 0,
  };
  assert.deepEqual(screen.control, full.control.slice(0, PAGE));
  for (const [mode, keep] of Object.entries(modes)) {
    const list = full.control.filter(keep);
    const stages = [
      ...new Map(
        list.map(c => [c.stage_id, { id: c.stage_id, name: c.stage, order: c.stage_order, count: 0 }]),
      ).values(),
    ].sort((a, b) => a.order - b.order);
    for (const st of stages) st.count = list.filter(c => c.stage_id === st.id).length;
    assert.equal(screen.control_facets[mode].total, list.length, mode);
    assert.deepEqual(screen.control_facets[mode].stages, stages, mode);

    assert.deepEqual(await rows({ list: 'control', mode, offset: 10, limit: 300 }), {
      items: list.slice(10, 310),
      total: list.length,
    });
    const stage = list[0].stage_id;
    const inStage = list.filter(c => c.stage_id === stage);
    assert.deepEqual(await rows({ list: 'control', mode, stage, offset: 0, limit: 50 }), {
      items: inStage.slice(0, 50),
      total: inStage.length,
    });
  }
  assert.deepEqual(await rows({ list: 'abandoned', offset: PAGE, limit: PAGE }), {
    items: full.abandoned.slice(PAGE, PAGE * 2),
    total: full.abandoned.length,
  });
  assert.deepEqual(await rows({ list: 'reason', reason: big.reason, offset: 50, limit: 120 }), {
    items: big.deals.slice(50, 170),
    total: big.deals.length,
  });

  // чужой номер ответа и чужой сотрудник — страницы нет
  const status = async (client, token) => (await client.send(`/report-rows?token=${token}&list=abandoned`)).status;
  assert.equal(await status(admin, screen.rows_token), 200);
  assert.equal(await status(other, screen.rows_token), 410);
  assert.equal(await status(admin, 'none'), 410);
});
