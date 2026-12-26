// Память отчёта: отчёт и «Сравнение» по 25 воронкам за всю историю считаются в отдельном процессе с пределом памяти
// (rust/crates/crm-server/src/budget.rs). На боевом сервере предел 112 МБ, здесь 48: не поместилось — процесс выходит,
// и человек видит 503 «Отчёт не построился». Цифры проверяет crm-server/src/heavy/report/recorded.rs.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { cookieClient, openSeeded } from './api-harness.mjs';

const { db, base } = await openSeeded(
  'report-memory',
  { deals: 20000, pipelines: 25, users: 10 },
  { CRM_JOB_MB: '48' },
);

test('отчёт и «Сравнение» по всем воронкам на 20 000 сделок помещаются в 48 МБ', async () => {
  const call = cookieClient(base);
  await call('/login', 'POST', { email: 'load01@load.test', password: 'load-test-only' });
  const pipelines = db.prepare("SELECT id FROM pipelines WHERE name LIKE 'Демо%'").pluck().all();
  assert.equal(pipelines.length, 25);
  const query = `pipeline_ids=${pipelines}&from=2000-01-01&to=2026-12-31`;
  const report = await call(`/reports?${query}`);
  assert.ok(JSON.stringify(report).length > 100000, 'отчёт должен быть непустым');
  assert.ok(report.funnel.length > 25, 'в воронке отчёта — этапы всех 25 воронок');
  const compared = await call(`/reports/compare?${query}`);
  assert.equal(compared.managers.length, 10);
});
