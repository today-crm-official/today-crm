// Вкладка отчёта получает от сервера ровно то, что читает её компонент в src/Reports.tsx, и ничего с чужих вкладок:
// у вкладок разные права. Без вкладки отчёт приходит целиком.
import { browserSource } from './browser-source.js';
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { cookieClient, openSeeded } from './api-harness.mjs';

const source = readFileSync(browserSource('Reports'), 'utf8');
// тело функции компонента: от объявления до следующего объявления функции
const bodyOf = name => {
  const start = source.indexOf(`\nfunction ${name}(`);
  assert.ok(start >= 0, `в модуле src/Reports нет function ${name}(`);
  const end = source.indexOf('\nfunction ', start + 1);
  return source.slice(start, end < 0 ? undefined : end);
};
const TABS = {
  ceo: { components: ['CeoTab'], keys: ['ceo', 'by_month'] },
  rop: {
    components: ['RopTab', 'SourcesBlock', 'StageTimesBlock', 'CohortBlock', 'Reaction', 'ReasonDeals'],
    keys: [
      'total',
      'managers',
      'funnel',
      'by_month',
      'reaction_by_pipeline',
      'lost_reasons',
      'abandoned',
      'abandoned_total',
      'sources',
      'stage_times',
      'cohort_weeks',
    ],
  },
  control: { components: ['ControlTab'], keys: ['control', 'control_facets', 'control_people', 'control_open'] },
};
// период, настройки, имена воронок, «все / новые», все ли воронки исходящие, номер снимка строк
const COMMON = ['period', 'settings', 'pipeline_names', 'scope', 'outbound', 'rows_token'];

const { db, base } = await openSeeded('report-tabs', { deals: 300, pipelines: 1, users: 3 });
const call = cookieClient(base);
await call('/login', 'POST', { email: 'load01@load.test', password: 'load-test-only' });
const pipeline = db.prepare("SELECT id FROM pipelines WHERE name LIKE 'Демо%'").pluck().get();
const report = more => call(`/reports?pipeline_ids=${pipeline}&from=2000-01-01&to=2026-12-31&${more}`);

for (const [tab, { components, keys }] of Object.entries(TABS))
  test(`вкладка ${tab}: в ответе её ключи и общие, компонент читает только их`, async () => {
    const sent = Object.keys(await report(`parts=1&tab=${tab}`)).sort();
    assert.deepEqual(sent, [...COMMON, ...keys].sort());
    const read = new Set(
      components.flatMap(name => [...bodyOf(name).matchAll(/\bdata\??\.([A-Za-z_]\w*)/g)].map(m => m[1])),
    );
    assert.ok(read.size > 0, `вкладка ${tab}: компонент не читает data`);
    assert.deepEqual(
      [...read].filter(key => !sent.includes(key)),
      [],
      `вкладка ${tab}: компонент читает то, чего сервер не прислал`,
    );
    // без parts нет ни номера снимка, ни счётчиков экрана
    const whole = Object.keys(await report(`tab=${tab}`));
    for (const key of ['rows_token', 'control_facets', 'abandoned_total']) assert.ok(!whole.includes(key), key);
  });

test('без вкладки — отчёт целиком, неизвестная вкладка — 400', async () => {
  const all = Object.keys(await report('parts=1'));
  for (const key of [...COMMON, ...Object.values(TABS).flatMap(tab => tab.keys)]) assert.ok(all.includes(key), key);
  const refused = await call(
    `/reports?pipeline_ids=${pipeline}&from=2026-01-01&to=2026-12-31&tab=nope`,
    'GET',
    null,
    400,
  );
  assert.equal(refused.error, 'Проверьте вкладку отчёта');
});
