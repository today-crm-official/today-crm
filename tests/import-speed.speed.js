// Скорость загрузки таблиц: план 3000 строк и применение на базе с тысячами сделок — время и память процесса расчёта
// ниже порога, чтение во время применения отвечает быстро. Пороги на машине разработчика (она быстрее боевого ядра
// примерно в 13 раз): применение 10 000 строк на ней ≤ 5 с, значит 3000 строк ≤ 1,5 с; в тесте запас вдвое. Полный замер
// на 200 000 сделок — scripts/load/import-times.mjs. Идёт в выпуск через npm run test:speed.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { setTimeout as sleep } from 'node:timers/promises';
import { cookieClient, openSeeded } from './api-harness.mjs';
import { personalKey } from './crm-kit.mjs';
import { peakMemory } from './workers.mjs';

// Предел процесса расчёта — 128 МБ (crm-server/src/budget.rs).
const MEMORY_MB = 128;

test('загрузка 3000 строк: план и применение быстрее порога, чтение не ждёт', async () => {
  const size = { deals: 3000, pipelines: 2, users: 8 };
  const { db, base, pid } = await openSeeded('import-speed', size, { IMPORT_POOL_PAUSE_MS: '1' });
  const admin = db.prepare("SELECT id FROM users WHERE email='load01@load.test'").pluck().get();
  const key = personalKey(db, admin, 'mcp');
  const send = (path, body, status) => cookieClient(base)('/import/plans' + path, 'POST', body, status, key);
  const browser = cookieClient(base);
  await browser('/login', 'POST', { email: 'load01@load.test', password: 'load-test-only' });

  const pipeline = db.prepare("SELECT id,name FROM pipelines WHERE name LIKE 'Демо%' ORDER BY id").get();
  const companies = db.prepare('SELECT name FROM companies ORDER BY id LIMIT 500').pluck().all();
  const rows = Array.from({ length: 3000 }, (_, i) => ({
    Название: `Скорость ${i}`,
    Компания: i % 4 === 0 ? companies[i % companies.length] : `Компания скорости ${i}`,
    Имя: `Имя ${i}`,
    Телефон: `8903${String(1000000 + i)}`,
  }));
  const settings = {
    pipeline: pipeline.name,
    deal_name: '{Название}',
    stage: 'Новые',
    company: { name: 'Компания' },
    contact: { name: 'Имя', phone: 'Телефон' },
  };
  const { plan_id: id } = await send('', { kind: 'new_deals', settings, rows: rows.slice(0, 500) }, 201);
  for (let i = 500; i < rows.length; i += 500) await send(`/${id}/rows`, { rows: rows.slice(i, i + 500) }, 201);

  const memory = peakMemory(pid, '--import');
  const planAt = performance.now();
  const plan = await send(`/${id}/compute`, {});
  const planMs = performance.now() - planAt;
  assert.equal(plan.status, 'ready', JSON.stringify(plan.problems));
  assert.equal(plan.summary.сделок, 3000);
  assert.ok(planMs < 3000, `план: ${Math.round(planMs)} мс`);

  const applyAt = performance.now();
  let done = false;
  const running = send(`/${id}/apply`, {}).finally(() => (done = true));
  const reads = [];
  while (!done) {
    const at = performance.now();
    await browser(`/deals?pipeline_id=${pipeline.id}&limit=100`);
    reads.push(performance.now() - at);
    await sleep(50);
  }
  const applied = await running;
  const applyMs = performance.now() - applyAt;
  assert.equal(applied.status, 'applied');
  assert.equal(applied.summary.сделок, 3000);
  assert.ok(applyMs < 3000, `применение: ${Math.round(applyMs)} мс`);
  assert.ok(Math.max(...reads) < 1000, `чтение во время применения: ${Math.round(Math.max(...reads))} мс`);
  const peak = await memory.stop();
  assert.ok(peak > 0 && peak <= MEMORY_MB, `память расчёта ${peak} МБ при пределе ${MEMORY_MB}`);
});
