// Снимок двух загрузок на чистой базе с вымышленными данными. Для всех ролей строки свои,
// поэтому сводки и содержимое 13 таблиц должны совпасть с результатом прежних загрузчиков.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { cookieClient, openServer } from './api-harness.mjs';
import { createDb } from './crm-kit.mjs';
import { importRuns } from './import-helpers.mjs';

const golden = JSON.parse(readFileSync(new URL('./import-parity-golden.json', import.meta.url), 'utf8'));
const ACTOR = 'import@example.test';

// Сервер на базе, где сотрудник-загрузчик, свои поля, воронка «Образец» с этапами, пара контактов и сделок.
// Все строки заводятся до запуска: номера записей входят в снимок.
async function baseDb(name, { empty = false, role } = {}) {
  let ids;
  const { base, db, close } = await openServer('import-parity-' + name, { IMPORT_POOL_PAUSE_MS: '1' }, path => {
    ids = fill(createDb(path), empty);
  });
  if (role) limit(db, role);
  const call = async (_, method, path, body, headers) => {
    const { status, data } = await cookieClient(base).full(path, method, body, null, headers);
    return { status, body: data };
  };
  const actor = db.prepare('SELECT id FROM users WHERE email=?').pluck().get(ACTOR);
  const send = importRuns(db, call, actor);
  const run = (kind, conf, rows, { apply = true } = {}) => send(kind, conf, rows, { apply });
  return { db, ids, run, close };
}

function fill(db, empty) {
  const role = db.prepare("SELECT id FROM roles WHERE kind='owner'").pluck().get();
  db.prepare("INSERT INTO users (name,email,password_hash,role_id) VALUES ('Импорт',?,'h',?)").run(ACTOR, role);
  for (const [e, n, t] of [
    ['contact', 'tg', 'text'],
    ['contact', 'день рождения', 'date'],
    ['company', 'ИНН', 'text'],
    ['deal', 'Группа', 'select'],
  ])
    db.prepare("INSERT INTO custom_fields (entity_type,name,field_type,options_json) VALUES (?,?,?,'[]')").run(e, n, t);
  const mk = (pname, stages) => {
    const pid = Number(
      db.prepare('INSERT INTO pipelines (name,sort_order) VALUES (?,?)').run(pname, 5).lastInsertRowid,
    );
    stages.forEach(([n, kind], i) =>
      db
        .prepare('INSERT INTO stages (pipeline_id,name,color,sort_order,kind) VALUES (?,?,?,?,?)')
        .run(pid, n, '#abcdef', i, kind),
    );
    return pid;
  };
  const p1 = mk('Образец', [
    ['База', 'active'],
    ['найти тг', 'active'],
    ['Пишем', 'active'],
    ['Успешно реализовано', 'won'],
    ['Закрыто и не реализовано', 'lost'],
  ]);
  if (empty) {
    db.close();
    return [];
  }
  const p2 = mk('Мероприятие', [
    ['найти тг', 'active'],
    ['Пишем', 'active'],
  ]);
  const actor = db.prepare('SELECT id FROM users WHERE email=?').pluck().get(ACTOR);
  const contact = Number(
    db.prepare("INSERT INTO contacts (name,phone,owner_id) VALUES ('Анна Старая','+7 (916) 111-22-33',?)").run(actor)
      .lastInsertRowid,
  );
  const st = (pid, n) => db.prepare('SELECT id FROM stages WHERE pipeline_id=? AND name=?').pluck().get(pid, n);
  const deal = (n, pid, s, c = null) => {
    const id = Number(
      db.prepare('INSERT INTO deals (name,stage_id,contact_id,owner_id) VALUES (?,?,?,?)').run(n, st(pid, s), c, actor)
        .lastInsertRowid,
    );
    if (c) db.prepare('INSERT INTO deal_contacts (deal_id,contact_id) VALUES (?,?)').run(id, c);
    return id;
  };
  const ids = [
    deal('Ромашка — Анна Старая', p1, 'найти тг', contact),
    deal('Мероприятие — Анна Старая', p2, 'найти тг', contact),
    deal('Лютик — Иван', p1, 'найти тг'),
    deal('Закрытая — Пётр', p1, 'Успешно реализовано'),
  ];
  db.close();
  return ids;
}

// выгрузка таблиц без времён и источника
const TABLES = [
  'pipelines',
  'stages',
  'custom_fields',
  'custom_field_values',
  'companies',
  'contacts',
  'deals',
  'deal_contacts',
  'notes',
  'activity',
  'entity_activity',
  'deal_stage_history',
  'deal_field_history',
];
// first_name и last_name: сервер раскладывает имя, как браузерная загрузка CSV (nameParts), Python кладёт всё в имя (правка 19)
const SKIP = new Set(['created_at', 'updated_at', 'via', 'first_name', 'last_name']);
function dump(db) {
  const out = {};
  for (const table of TABLES) {
    const cols = db
      .prepare(`PRAGMA table_info(${table})`)
      .all()
      .map(c => c.name)
      .filter(c => !SKIP.has(c));
    const rows = db.prepare(`SELECT ${cols.join(',')} FROM ${table} ORDER BY ${cols.join(',')}`).all();
    // метка слияния появилась в схеме после снимка: у загруженных записей она всегда пуста
    for (const r of rows) if (r.merged_into === null) delete r.merged_into;
    // варианты списка: Python пишет JSON с пробелами после запятых, сервер — компактно (разница только в записи)
    if (table === 'custom_fields') for (const r of rows) r.options_json = JSON.stringify(JSON.parse(r.options_json));
    // текст ленты: у Python «(<файл>)», у сервера «через агента (план N)»
    out[table] =
      table === 'activity'
        ? rows.map(r => ({ ...r, event: r.event.replace(/^(Сделка создана: загрузка из таблицы).*$/, '$1') }))
        : rows;
  }
  return out;
}
// Роль сотрудника: «own» — «Менеджер» (только свои сделки) с правами загрузки. Данные базы его собственные,
// поэтому результат тот же, что у прежнего загрузчика, который ролей не знает.
function limit(db, role) {
  const scope = db
    .prepare('SELECT id FROM roles WHERE name=?')
    .pluck()
    .get(role === 'own' ? 'Менеджер' : 'Руководитель отдела');
  db.prepare('UPDATE roles SET rights_json=? WHERE id=?').run(
    JSON.stringify([
      'deals.import',
      'contacts.import',
      'deals.edit',
      'contacts.edit',
      'contacts.create',
      'see.contact_details',
      'settings.pipelines',
      'api.mcp',
    ]),
    scope,
  );
  db.prepare('UPDATE users SET role_id=? WHERE email=?').run(scope, ACTOR);
}

function compareSummary(r, reference, db, rows) {
  assert.deepEqual(r.problems, []);
  const { записано, строки, ...summary } = reference;
  assert.equal(r.committed, записано);
  if (строки) {
    // В отчёте сервера этапы названы, в прежней сводке у них номера. В образцах остались номера сделок.
    summary['этапы созданы'] = summary['этапы созданы'].map(({ воронка, этап }) => ({
      воронка: db.pipelines.find(p => p.id === воронка).name,
      этап: db.stages.find(s => s.id === этап).name,
    }));
    summary['строк без сделок'] = summary['строки без сделок'].length;
    summary['строки без сделок'] = summary['строки без сделок'].map(
      label => rows.findIndex(row => row.Имя === label) + 1,
    );
    assert.deepEqual(
      r.samples.строки,
      строки.map(({ строка, сделки }) => ({ строка, сделки: сделки.map(d => d.сделка) })),
    );
  }
  assert.deepEqual(r.summary, summary);
}

// Сверяем и повтор. По нему видно, что пустые поля дописались один раз, а теги и связи не задвоились.
async function compare(kind, conf, rows, { db, run, close }, expected) {
  for (const reference of [expected.summary, expected.repeat]) {
    const r = await run(kind, conf, rows);
    assert.deepEqual(dump(db), expected.db);
    compareSummary(r, reference, expected.db, rows);
  }
  await close();
}

function newScenario() {
  const rows = [
    {
      Компания: 'Ромашка',
      ИНН: '7701234567',
      Имя: 'Анна Петрова',
      ТГ: '@anna_p',
      Телефон: '89161234567',
      Статус: '',
      Группа: 'Север',
      Заметка: 'просила перезвонить',
      Бюджет: '1 500',
    },
    {
      Компания: 'Ромашка',
      ИНН: '7701234567',
      Имя: 'Иван Сидоров',
      ТГ: 'не нашла',
      Телефон: '',
      Статус: 'отказ',
      Группа: 'Север',
      Заметка: '',
      Бюджет: '',
    },
    {
      Компания: 'Лютик',
      ИНН: '-',
      Имя: 'Анна Петрова',
      ТГ: 'https://t.me/ anna_p',
      Телефон: '',
      Статус: 'теплые',
      Группа: 'Юг',
      Заметка: '',
      Бюджет: '70000',
    },
    {
      Компания: 'Одуванчик',
      ИНН: '',
      Имя: 'Старая Анна',
      ТГ: '',
      Телефон: '+7 916 111-22-33',
      Статус: 'теплые',
      Группа: '',
      Заметка: 'Город',
      Бюджет: '',
    },
    { Компания: '', ИНН: '', Имя: '', ТГ: '', Телефон: '', Статус: '', Группа: '', Заметка: '', Бюджет: '' },
    {
      Компания: 'Ромашка',
      ИНН: '7701234567',
      Имя: 'Анна Петрова',
      ТГ: '@anna_p',
      Телефон: '8 495 123-45-67 доб. 12',
      Статус: 'теплые',
      Группа: 'Север',
      Заметка: '',
      Бюджет: '',
    },
  ];
  const conf = {
    pipeline: 'Новая воронка',
    stages_from: 'Образец',
    deal_name: '{Компания} — {Имя}',
    stage: { column: 'Статус', map: { отказ: 'Закрыто и не реализовано', теплые: 'Пишем' }, default: 'База' },
    tags: ['таблица', 'Тест'],
    price: 'Бюджет',
    company: { name: 'Компания', inn: 'ИНН', inn_field: 'ИНН' },
    contact: { name: 'Имя', phone: 'Телефон', 'field:tg': 'ТГ', match_field: 'tg' },
    deal_fields: { Группа: 'Группа' },
    note: ['Заметка'],
    skip_values: ['не нашла'],
  };
  return { rows, conf };
}

const newDeals = role => async () => {
  const { rows, conf } = newScenario();
  await compare('new_deals', conf, rows, await baseDb('new', { role }), golden.new);
};

const updateDeals = role => async () => {
  const crm = await baseDb('update', { role });
  const { ids } = crm;
  const rows = [
    {
      Имя: 'Анна',
      'Сделка 1': String(ids[0]),
      'Сделка 2': String(ids[1]),
      WhatsApp: '89161112233',
      Почта: 'Anna@Example.TEST',
      Telegram: '@anna',
      ДР: '12.03.1990',
    },
    {
      Имя: 'Иван',
      'Сделка 1': String(ids[2]),
      'Сделка 2': '',
      WhatsApp: '8 495 123-45-67',
      Почта: '',
      Telegram: '',
      ДР: '',
    },
    { Имя: 'Пётр', 'Сделка 1': String(ids[3]), 'Сделка 2': '', WhatsApp: '', Почта: '', Telegram: '', ДР: '' },
  ];
  const conf = {
    find: { deal_id: ['Сделка 1', 'Сделка 2'], pipelines: ['Образец', 'Мероприятие'] },
    check_name: 'Имя',
    stage: 'нашли тг',
    create_stage_after: 'найти тг',
    add_tags: ['обновлено_3дек'],
    contact: {
      fill: { phone: 'WhatsApp', email: 'Почта', 'field:tg': 'Telegram', 'field:день рождения': 'ДР' },
      create_name: 'Имя',
    },
  };
  await compare('update_deals', conf, rows, crm, golden.update);
};
for (const role of [null, 'own', 'group']) {
  test(`новые сделки: сводка и база совпадают со снимком (роль ${role ?? 'владелец'})`, newDeals(role));
  test(`обновление: сводка и база совпадают со снимком (роль ${role ?? 'владелец'})`, updateDeals(role));
}

test('расхождение: компания с другим регистром кириллицы — у Python две, у сервера одна', async () => {
  const { run, close } = await baseDb('case');
  const rows = [
    { Н: 'р1', К: 'ЗАО Ромашка' },
    { Н: 'р2', К: 'зао ромашка' },
  ];
  const conf = { pipeline: 'Образец', deal_name: '{Н}', company: { name: 'К' } };
  const r = await run('new_deals', conf, rows);
  await close();
  assert.equal(golden.caseCompanies, 2, 'Python: SQL lower() только латиница');
  assert.equal(r.summary['компаний новых'], 1, 'сервер: регистр как в браузере');
});

test('бюджет, дата, отказ и пустое имя: сервер строже прежнего загрузчика', async () => {
  const { db, ids, run, close } = await baseDb('strict');
  const ref = golden.strict;
  // 14 бюджет: «1 500,50» — Python склеивает цифры (150050), сервер округляет как браузерная загрузка CSV (1501)
  const price = [{ Н: 'Бюджет', Б: '1 500,50' }];
  const pc = { pipeline: 'Образец', deal_name: '{Н}', price: 'Б' };
  const budget = await run('new_deals', pc, price);
  assert.equal(budget.committed, true);
  assert.equal(ref.price, 150050);
  assert.equal(dump(db).deals.find(d => d.name === 'Бюджет').price, 1501);
  // 16 дата «30.02.2026»: Python пишет значение как есть мимо правил поля, сервер отвечает проблемой строки с названием поля
  const bday = [{ Н: 'Дата', Т: '@x', ДР: '30.02.2026' }];
  const dc = { pipeline: 'Образец', deal_name: '{Н}', contact: { name: 'Н', 'field:день рождения': 'ДР' } };
  assert.equal(ref.date, '2026-02-30');
  const r = await run('new_deals', dc, bday);
  assert.equal(r.blocked, true);
  assert.match(r.problems[0].text, /Поле «день рождения»/);
  // 17 этап отказа как цель: Python переводит без причины, сервер требует lost_reason
  const lost = [{ Н: 'Имя', Д: String(ids[2]) }];
  const lc = { find: { deal_id: 'Д', pipelines: ['Образец'] }, stage: 'Закрыто и не реализовано' };
  assert.equal(ref.loss, '');
  const l = await run('update_deals', lc, lost);
  assert.equal(l.blocked, true);
  assert.match(l.problems[0].text, /lost_reason/);
  // 18 create_name «-»: Python создаёт контакт с именем «-», сервер контакт не создаёт
  const dash = [{ Н: '-', Д: String(ids[3]) }];
  const cc = { find: { deal_id: 'Д', pipelines: ['Образец'] }, skip_closed: false, contact: { create_name: 'Н' } };
  assert.equal(ref.dash, 1);
  const dashRun = await run('update_deals', cc, dash);
  assert.equal(dump(db).contacts.filter(c => c.name === '-').length, 0);
  assert.ok(dashRun.warnings.some(w => /имя пустое/.test(w)));
  await close();
});

test('по нику находит две созданные сделки, сохраняет телефон и откатывает ошибку имени', async () => {
  const { db: crm, run, close } = await baseDb('telegram', { empty: true });
  const { conf, rows } = newScenario();
  const ref = golden.telegram;
  const create = apply => run('new_deals', { ...conf, tags: ['таблица'] }, rows.slice(0, 3), { apply });
  const before = dump(crm);
  compareSummary(await create(false), ref.preview);
  assert.deepEqual(dump(crm), before);
  compareSummary(await create(true), ref.create);
  compareSummary(await create(true), ref.duplicate);
  const update = {
    find: { 'contact_field:tg': 'ТГ', pipelines: [conf.pipeline] },
    check_name: 'Имя',
    stage: 'нашла тг',
    create_stage_after: 'найти тг',
    add_tags: ['up'],
    contact: { fill: { phone: 'Телефон', email: 'Почта', 'field:день рождения': 'ДР' } },
  };
  const anna = {
    Имя: 'Анна Петрова',
    ТГ: '@ANNA_P',
    Почта: ' Anna@Example.TEST ',
    Телефон: '+7 916 000-00-00',
    ДР: '05.03.1990',
  };
  const data = [anna, { Имя: 'Кто-то другой', ТГ: '@nobody' }];
  const result = await run('update_deals', update, data);
  const db = dump(crm);
  compareSummary(result, ref.update, db, data);
  const pid = db.pipelines.find(p => p.name === conf.pipeline).id;
  assert.deepEqual(
    db.stages
      .filter(s => s.pipeline_id === pid)
      .sort((a, b) => a.sort_order - b.sort_order)
      .map(s => s.name),
    ['База', 'найти тг', 'нашла тг', 'Пишем', 'Успешно реализовано', 'Закрыто и не реализовано'],
  );
  const contact = db.contacts.find(c => c.name === anna.Имя);
  assert.equal(contact.phone, '+7 (916) 123-45-67');
  assert.equal(contact.email, 'anna@example.test');
  const birthday = db.custom_fields.find(f => f.name === 'день рождения');
  assert.equal(
    db.custom_field_values.find(v => v.field_id === birthday.id && v.entity_id === contact.id).value,
    '1990-03-05',
  );
  assert.deepEqual(
    db.deals.filter(d => d.contact_id === contact.id).map(d => d.tags),
    ['таблица, up', 'таблица, up'],
  );
  assert.deepEqual(
    db.deal_stage_history.filter(h => h.to_stage_name === update.stage).map(h => h.user_id),
    [contact.owner_id, contact.owner_id],
  );
  assert.equal(db.deal_field_history.filter(h => h.field === 'tags').length, 2);
  assert.deepEqual(
    db.notes.map(n => n.body),
    ['Заметка: просила перезвонить'],
  );
  const again = await run('update_deals', update, data);
  compareSummary(again, ref.repeat, db, data);
  const bad = await run('update_deals', { ...update, add_tags: ['лишний'] }, [anna, { ...anna, Имя: 'Совсем Чужой' }]);
  assert.equal(bad.committed, false);
  assert.match(bad.problems[0].text, /не похожа/);
  assert.deepEqual(dump(crm), db);
  await close();
});
