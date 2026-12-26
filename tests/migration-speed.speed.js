// Скорость и память переноса воронки (переезд из ОМА): поддельная выгрузка на 10 000 сделок, 15 000 контактов,
// 3 000 компаний, 30 000 примечаний, 5 000 задач и 20 000 событий этапов ложится одной транзакцией в дочернем процессе.
// Пороги: весь перенос ≤ 60 с, память процесса ≤ 200 МБ.
// Цифры замера — docs/dev/performance.md, «Переезд из ОМА». Идёт в выпуск через npm run test:speed.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { openMigration, writeJson as write } from './migration-kit.mjs';
import { peakMemory } from './workers.mjs';

const N = { deals: 10_000, contacts: 15_000, companies: 3_000, notes: 30_000, tasks: 5_000 };
const LIMIT_MS = 60_000;
const LIMIT_MB = Number(process.env.MIGRATION_SPEED_MEMORY_MB) || 200;

const T0 = 1_700_000_000;
const text = i =>
  `Созвонились, обсудили условия по договору №${i}. Клиент просит прислать коммерческое предложение до пятницы, ` +
  `перезвонить после обеда. Контакт бухгалтерии уточнить.`;

function fakeExport(dir) {
  const users = Array.from({ length: 10 }, (_, i) => ({
    id: i + 1,
    name: `Сотрудник ${i + 1}`,
    email: `u${i + 1}@amo.test`,
  }));
  const statuses = [
    { id: 2001, name: 'Новая', sort: 10, type: 0 },
    { id: 2002, name: 'Квалификация', sort: 20, type: 0 },
    { id: 2003, name: 'Предложение', sort: 30, type: 0 },
    { id: 142, name: 'Успешно', sort: 10000, type: 0 },
    { id: 143, name: 'Закрыто', sort: 11000, type: 0 },
  ];
  write(dir, 'account', { task_types: [{ id: 1, name: 'Связаться' }], drive_url: 'https://drive-b.amocrm.ru' });
  write(dir, 'users', users);
  write(dir, 'pipeline', { id: 1, name: 'Большая воронка', _embedded: { statuses } });
  write(dir, 'custom_fields', {
    leads: [
      { id: 801, name: 'Источник', type: 'text' },
      { id: 802, name: 'Бюджет', type: 'numeric' },
    ],
    contacts: [
      { id: 811, name: 'Телефон', type: 'multitext', code: 'PHONE' },
      { id: 812, name: 'Email', type: 'multitext', code: 'EMAIL' },
      { id: 813, name: 'Должность', type: 'text' },
    ],
    companies: [{ id: 821, name: 'ИНН', type: 'text' }],
  });
  const companies = Array.from({ length: N.companies }, (_, i) => ({
    id: 300_000 + i,
    name: `ООО Компания ${i}`,
    responsible_user_id: (i % 10) + 1,
    created_at: T0 + i,
    custom_fields_values: [{ field_id: 821, field_name: 'ИНН', values: [{ value: String(7_700_000_000 + i) }] }],
  }));
  const contacts = Array.from({ length: N.contacts }, (_, i) => ({
    id: 100_000 + i,
    name: `Контакт ${i} Фамилия`,
    responsible_user_id: (i % 10) + 1,
    created_at: T0 + i,
    custom_fields_values: [
      // у трети нет телефона: номер ищется в примечаниях
      ...(i % 3
        ? [
            {
              field_id: 811,
              field_code: 'PHONE',
              field_name: 'Телефон',
              values: [
                {
                  value: `+7 (9${String(i).padStart(2, '0').slice(-2)}) ${String(1_000_000 + i).slice(-7)}`,
                  enum_code: 'MOB',
                },
              ],
            },
          ]
        : []),
      {
        field_id: 812,
        field_code: 'EMAIL',
        field_name: 'Email',
        values: [{ value: `c${i}@mail.test`, enum_code: 'WORK' }],
      },
      { field_id: 813, field_name: 'Должность', values: [{ value: 'Директор' }] },
    ],
    _embedded: { companies: i % 5 === 0 ? [{ id: 300_000 + (i % N.companies) }] : [] },
  }));
  const leads = Array.from({ length: N.deals }, (_, i) => ({
    id: 500_000 + i,
    name: `Сделка ${i}`,
    price: 10_000 + i,
    pipeline_id: 1,
    status_id: statuses[i % statuses.length].id,
    responsible_user_id: (i % 10) + 1,
    created_at: T0 + i * 60,
    updated_at: T0 + i * 60 + 3600,
    closed_at: null,
    custom_fields_values: [
      { field_id: 801, field_name: 'Источник', values: [{ value: 'Сайт' }] },
      { field_id: 802, field_name: 'Бюджет', values: [{ value: 50_000 + i }] },
    ],
    _embedded: {
      contacts: [
        { id: 100_000 + ((i * 3) % N.contacts), is_main: true },
        ...(i % 2 ? [{ id: 100_000 + ((i * 3 + 1) % N.contacts), is_main: false }] : []),
      ],
      companies: i % 4 === 0 ? [{ id: 300_000 + (i % N.companies) }] : [],
    },
  }));
  const notes = { leads: [], contacts: [], companies: [] };
  for (let i = 0; i < N.notes; i++) {
    const onLead = i < 20_000;
    const call = onLead && i % 10 === 0;
    const note = {
      id: 900_000 + i,
      entity_id: onLead ? 500_000 + (i % N.deals) : 100_000 + (i % N.contacts),
      entity_type: onLead ? 'leads' : 'contacts',
      note_type: call ? 'call_in' : 'common',
      created_by: (i % 10) + 1,
      created_at: T0 + i * 30,
      params: call ? { duration: 60 + (i % 300), phone: '+79001234567' } : { text: text(i) },
    };
    (onLead ? notes.leads : notes.contacts).push(note);
  }
  const tasks = Array.from({ length: N.tasks }, (_, i) => ({
    id: 700_000 + i,
    entity_id: 500_000 + ((i * 2) % N.deals),
    entity_type: 'leads',
    text: `Перезвонить по сделке ${i}`,
    responsible_user_id: (i % 10) + 1,
    task_type_id: 1,
    complete_till: T0 + 86_400 * 30 + i,
    is_completed: i % 3 === 0,
    created_at: T0 + i,
  }));
  const events = [];
  for (const l of leads) {
    events.push({
      id: `a${l.id}`,
      type: 'lead_added',
      entity_id: l.id,
      entity_type: 'lead',
      created_at: l.created_at,
      created_by: l.responsible_user_id,
      value_after: [{ lead_status: { id: 2001, pipeline_id: 1 } }],
    });
    if (l.status_id !== 2001)
      events.push({
        id: `s${l.id}`,
        type: 'lead_status_changed',
        entity_id: l.id,
        entity_type: 'lead',
        created_at: l.created_at + 600,
        created_by: l.responsible_user_id,
        value_before: [{ lead_status: { id: 2001, pipeline_id: 1 } }],
        value_after: [{ lead_status: { id: l.status_id, pipeline_id: 1 } }],
      });
  }
  write(dir, 'companies', companies);
  write(dir, 'contacts', contacts);
  write(dir, 'leads', leads);
  write(dir, 'notes', notes);
  write(dir, 'tasks', tasks);
  write(dir, 'events', events);
  write(dir, 'files_failed', []);
  return { events: events.length };
}

test('перенос воронки 10 000 сделок одной транзакцией: ≤ 60 с, память процесса ≤ 200 МБ', async () => {
  const crm = await openMigration('speed', { env: { MIGRATION_PIPELINE_LIMIT_MS: String(LIMIT_MS * 2) } });
  await crm.connect();
  await crm.plan({ pipelines: [{ id: 1 }], loose: false, files: 'none', users: {} });
  // План — по маленькой воронке поддельной ОМА, а переносится большая: процесс читает папку выгрузки заново.
  const dir = crm.exportDir(1);
  const made = fakeExport(dir);
  const bytes = fs
    .readdirSync(dir)
    .filter(f => f.endsWith('.json'))
    .reduce((sum, f) => sum + fs.statSync(path.join(dir, f)).size, 0);

  const memory = peakMemory(crm.pid, '--migrate');
  const started = performance.now();
  await crm.start('done', LIMIT_MS * 2);
  const wall = Math.round(performance.now() - started);
  const peak = await memory.stop();

  const p = crm.report().pipelines[0];
  assert.equal(p.state, 'done', p.error);
  console.log(
    `перенос воронки: выгрузка ${Math.round(bytes / 1048576)} МБ JSON, событий ${made.events}; ` +
      `всего ${wall} мс; пик памяти процесса ${peak} МБ, предел ${LIMIT_MB} МБ; counts ${JSON.stringify(p.counts)}`,
  );
  assert.equal(p.counts.deals, N.deals);
  assert.equal(p.counts.notes + p.counts.calls, N.notes);
  assert.equal(p.counts.tasks, N.tasks);
  assert.deepEqual(
    p.verify.rows.filter(row => !row.ok),
    [],
  );
  assert.ok(wall <= LIMIT_MS, `перенос ${wall} мс > ${LIMIT_MS}`);
  assert.ok(peak > 0 && peak <= LIMIT_MB, `память ${peak} МБ > ${LIMIT_MB}`);
});
