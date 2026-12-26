// Те же пределы, что у migration-speed.speed.js. Данные идут весь путь: запросы к порталу, преобразование Битрикс24, план
// и процесс записи. Время сети и лимит в два запроса в секунду здесь не измеряем: паузы пропускаются.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { URLSearchParams } from 'node:url';
import { openMigration } from './migration-kit.mjs';
import { peakMemory } from './workers.mjs';

const N = 10_000;
const LIMIT_MS = 60_000;
const LIMIT_MB = 200;
const base = 'https://speed-fixture.bitrix24.ru';

const deal = ID => ({
  ID,
  TITLE: 'Договор ' + ID,
  OPPORTUNITY: '150.75',
  CURRENCY_ID: 'EUR',
  STAGE_ID: 'NEW',
  CONTACT_ID: ID,
});
const contact = ID => ({ ID, NAME: 'Контакт ' + ID, EMAIL: [{ VALUE: 'person' + ID + '@example.test' }] });

function answer(method, p) {
  switch (method) {
    case 'crm.category.list':
      return { categories: [{ id: 0, name: 'Продажи', sort: 1 }] };
    case 'crm.status.list':
      return p.filter.ENTITY_ID === 'DEAL_STAGE' ? [{ STATUS_ID: 'NEW', NAME: 'Новая' }] : [];
    case 'crm.deal.list': {
      // Страница — 50 сделок после последнего полученного номера; о лидах сделок спрашивают отдельно.
      if ('>LEAD_ID' in p.filter) return [];
      const last = Number(p.filter['>ID'] ?? 0);
      return Array.from({ length: Math.min(50, N - last) }, (_, i) => deal(last + i + 1));
    }
    case 'crm.contact.list':
      return p.filter['@ID'].filter(id => Number(id) > Number(p.filter['>ID'] ?? 0)).map(contact);
    case 'crm.deal.contact.items.get':
    case 'crm.activity.list':
      return [];
    case 'tasks.task.list':
      return { tasks: [] };
    case 'crm.timeline.comment.list':
      return [{ ID: p['filter[ENTITY_ID]'], COMMENT: 'Комментарий' }];
    default:
      // Описания полей и сотрудники
      return /\.fields$/.test(method) ? {} : [];
  }
}

test('Битрикс24, 10 000 сделок — пакеты до 50 команд, запись со сверкой до 60 с и 200 МБ', async () => {
  const crm = await openMigration('b24-speed');
  let batches = 0;
  crm.source.on = (url, { body }) => {
    const method = url.pathname
      .split('/')
      .pop()
      .replace(/\.json$/, '');
    const params = JSON.parse(body);
    if (method !== 'batch') return Response.json({ result: answer(method, params) });
    batches++;
    const commands = Object.entries(params.cmd);
    assert.ok(commands.length <= 50);
    const result = Object.fromEntries(
      commands.map(([key, command]) => {
        const [name, query] = command.split('?');
        return [key, answer(name, Object.fromEntries(new URLSearchParams(query)))];
      }),
    );
    return Response.json({ result: { result, result_next: {}, result_error: [] } });
  };
  await crm.connect({ source: 'bitrix24', webhook: base + '/rest/1/test-only/' });
  const memory = peakMemory(crm.pid, '--migrate');
  await crm.plan({ pipelines: [{ id: 2 }], files: 'none', loose: false, users: {} }, 'planned', LIMIT_MS * 2);
  assert.equal(batches, (5 * N) / 50);

  const started = performance.now();
  await crm.start('done', LIMIT_MS * 2);
  const ms = Math.round(performance.now() - started);
  const peak = await memory.stop();
  const report = crm.report();
  assert.equal(report.ok, true, report.pipelines[0].error);
  assert.equal(report.totals.deals, N);
  assert.equal(report.totals.contacts, N);
  assert.equal(report.pipelines[0].counts.notes, 2 * N);
  console.log(`Битрикс24: пакетов ${batches}, перенос ${ms} мс, пик памяти процесса ${peak} МБ`);
  assert.ok(ms <= LIMIT_MS, `перенос ${ms} мс`);
  assert.ok(peak > 0 && peak <= LIMIT_MB, `память ${peak} МБ`);
});
