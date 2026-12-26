// Движок «новые сделки»: пример из README, повтор, права, видимость, поля, откат, регистр.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { setupImport } from './import-helpers.mjs';
import { scansOf, sqlTrace } from './sql-trace.mjs';

const trace = sqlTrace();
const t = await setupImport('import-new-deals', trace.env);
trace.take();
const { db, run, count, field, pipeline, adminId, newRole, newUser } = t;
field('contact', 'tg'); // поле нужно в базе, номер не нужен
const inn = field('company', 'ИНН');
const group = field('deal', 'Группа', 'select');
const apiOnly = field('deal', 'Из API', 'text', 1);
const sample = pipeline('Продажи', [['База'], ['Написали в холод'], ['Тёплые']]);
const IMPORT = [
  'api.mcp',
  'deals.import',
  'contacts.import',
  'deals.edit',
  'contacts.edit',
  'contacts.create',
  'see.contact_details',
];

const TABLE = [
  {
    Ресторан: 'Ромашка Бар',
    Юрлицо: 'ООО Ромашка',
    ИНН: '7701234567',
    Директор: 'Анна Петрова',
    Телефон: '89161234567',
    Telegram: '@anna_p',
    Статус: 'написали',
    Группа: 'Север',
    Заметка: 'просила перезвонить',
  },
  {
    Ресторан: 'Ромашка Кафе',
    Юрлицо: 'ООО Ромашка',
    ИНН: '7701234567',
    Директор: 'Иван Сидоров',
    Телефон: '',
    Telegram: 'не нашли',
    Статус: 'отказ',
    Группа: 'Север',
    Заметка: '',
  },
  {
    Ресторан: 'Лютик',
    Юрлицо: 'ИП Лютик',
    ИНН: '-',
    Директор: 'Анна Петрова',
    Телефон: '',
    Telegram: 'https://t.me/ anna_p',
    Статус: 'интересно',
    Группа: 'Юг',
    Заметка: '',
  },
];
const SETTINGS = {
  pipeline: 'Рестораны',
  stages_from: 'Продажи',
  deal_name: '{Ресторан}',
  stage: {
    column: 'Статус',
    map: { написали: 'Написали в холод', интересно: 'Тёплые', отказ: 'Закрыто и не реализовано' },
    default: 'База',
  },
  tags: ['рестораны'],
  company: { name: 'Юрлицо', inn: 'ИНН', inn_field: 'ИНН' },
  contact: { name: 'Директор', phone: 'Телефон', 'field:tg': 'Telegram', match_field: 'tg' },
  deal_fields: { Группа: 'Группа' },
  note: ['Статус', 'Заметка'],
  skip_values: ['не нашли', 'уточнить'],
};
const noProblems = r => assert.deepEqual(r.problems, [], JSON.stringify(r.problems));

test('пример из README: воронка Рестораны, этапы по map, компании по ИНН, контакты по tg', async () => {
  const plan = await run('new_deals', SETTINGS, TABLE);
  noProblems(plan);
  assert.equal(plan.committed, false);
  assert.equal(
    db.prepare("SELECT COUNT(*) FROM pipelines WHERE name='Рестораны'").pluck().get(),
    0,
    'план ничего не пишет',
  );
  const r = await run('new_deals', SETTINGS, TABLE, { apply: true });
  noProblems(r);
  assert.deepEqual(r.summary, plan.summary, 'числа плана и применения совпадают');
  assert.equal(r.summary.сделок, 3);
  assert.equal(r.summary['воронка создана'], true);
  assert.equal(r.summary['компаний новых'], 2);
  assert.equal(r.summary['компаний найдено'], 1);
  assert.equal(r.summary['контактов новых'], 2, 'Анна из Лютика — тот же человек по Telegram');
  assert.equal(r.summary['контактов найдено'], 1);
  assert.deepEqual(r.summary['по этапам'], { 'Написали в холод': 1, 'Закрыто и не реализовано': 1, Тёплые: 1 });
  const deals = db
    .prepare(
      'SELECT d.name,s.name stage,d.tags,d.owner_id,d.loss_reason FROM deals d JOIN stages s ON s.id=d.stage_id ORDER BY d.id',
    )
    .all();
  assert.deepEqual(
    deals.map(d => d.stage),
    ['Написали в холод', 'Закрыто и не реализовано', 'Тёплые'],
  );
  assert.ok(deals.every(d => d.tags === 'рестораны' && d.owner_id === adminId));
  assert.ok(deals[1].loss_reason, 'причина отказа из справочника');
  assert.equal(db.prepare('SELECT phone FROM contacts ORDER BY id').pluck().get(), '+7 (916) 123-45-67');
  assert.equal(
    db.prepare('SELECT COUNT(*) FROM custom_field_values WHERE field_id=?').pluck().get(inn),
    1,
    'ИНН только у Ромашки',
  );
  assert.deepEqual(JSON.parse(db.prepare('SELECT options_json FROM custom_fields WHERE id=?').pluck().get(group)), [
    'Север',
    'Юг',
  ]);
  assert.equal(
    db.prepare('SELECT COUNT(*) FROM notes').pluck().get(),
    3,
    'примечание у строк, где есть текст колонок «Статус» и «Заметка»',
  );
  const feed = db
    .prepare('SELECT event,via,user_id FROM activity WHERE deal_id=?')
    .all(db.prepare('SELECT id FROM deals ORDER BY id').pluck().get());
  assert.ok(feed[0].event.includes(`загрузка из таблицы через агента (план ${r.planId})`), feed[0].event);
  assert.equal(feed[0].via, 'mcp');
  assert.equal(feed[0].user_id, adminId);
  assert.equal(
    db.prepare('SELECT COUNT(*) FROM deal_field_history').pluck().get(),
    0,
    'загрузка — не правка: история полей не пишется',
  );
  assert.ok(db.prepare('SELECT COUNT(*) FROM deal_stage_history').pluck().get() >= 3, 'история этапов — триггером');
});

test('повтор того же плана ничего не меняет (все строки «пропущено»)', async () => {
  const before = ['deals', 'contacts', 'companies', 'notes', 'activity', 'entity_activity', 'custom_field_values'].map(
    count,
  );
  const r = await run('new_deals', SETTINGS, TABLE, { apply: true });
  noProblems(r);
  assert.equal(r.summary.сделок, 0);
  assert.equal(r.summary['пропущено (уже есть)'], 3);
  assert.equal(r.summary['воронка создана'], false);
  assert.deepEqual(
    ['deals', 'contacts', 'companies', 'notes', 'activity', 'entity_activity', 'custom_field_values'].map(count),
    before,
  );
});

test('менеджер: нет contacts.import — ошибка плана с номерами строк, база не тронута', async () => {
  const role = await newRole({ rights: ['api.mcp', 'deals.import', 'deals.edit'] });
  const m = await newUser(role.id);
  const settings = {
    pipeline: 'Продажи',
    deal_name: '{Ресторан}',
    company: { name: 'Юрлицо' },
    contact: { name: 'Директор' },
  };
  const before = ['deals', 'contacts', 'companies'].map(count);
  const rows = [
    { Ресторан: 'Новый Один', Юрлицо: 'Новая Фирма', Директор: 'Пётр' },
    { Ресторан: 'Новый Два', Юрлицо: '', Директор: '' },
  ];
  const r = await run('new_deals', settings, rows, { user: m.id, apply: true });
  assert.equal(r.blocked, true);
  assert.equal(r.committed, false);
  assert.equal(r.problems[0].row, 1);
  assert.match(r.problems[0].text, /Нет права загружать контакты и компании/);
  assert.deepEqual(['deals', 'contacts', 'companies'].map(count), before);
});

// Защита от дублей: второй контакт с тем же телефоном база не запишет — сделка привязывается к
// найденному чужому контакту, сам он не дописывается, в ответе его данных нет
test('менеджер «только свои»: совпадение телефона с чужим контактом — сделка с ним, чужой не тронут', async () => {
  const role = await newRole({ rights: IMPORT });
  const m = await newUser(role.id);
  const foreign = Number(
    db
      .prepare("INSERT INTO contacts (name,phone,owner_id) VALUES ('Чужой Человек','+7 (903) 555-00-11',?)")
      .run(adminId).lastInsertRowid,
  );
  const mine = Number(
    db.prepare("INSERT INTO contacts (name,phone,owner_id) VALUES ('Свой Человек','+7 (903) 555-00-22',?)").run(m.id)
      .lastInsertRowid,
  );
  const settings = {
    pipeline: 'Продажи',
    deal_name: '{Название}',
    contact: { name: 'Имя', phone: 'Телефон', position: 'Должность' },
    tags: ['т'],
  };
  const rows = [
    { Название: 'Сделка чужого', Имя: 'Вася', Телефон: '9035550011', Должность: 'Директор' },
    { Название: 'Сделка своего', Имя: 'Петя', Телефон: '9035550022', Должность: 'Повар' },
  ];
  const before = count('contacts');
  const r = await run('new_deals', settings, rows, { user: m.id, apply: true });
  noProblems(r);
  assert.equal(r.summary['контактов новых'], 0);
  assert.equal(r.summary['контактов найдено'], 2);
  assert.equal(count('contacts'), before);
  const f = db.prepare('SELECT name,position,phone FROM contacts WHERE id=?').get(foreign);
  assert.deepEqual(f, { name: 'Чужой Человек', position: '', phone: '+7 (903) 555-00-11' }, 'чужой контакт не дописан');
  assert.equal(db.prepare('SELECT position FROM contacts WHERE id=?').pluck().get(mine), 'Повар');
  const d = db.prepare("SELECT contact_id FROM deals WHERE name='Сделка чужого'").pluck().get();
  assert.equal(d, foreign, 'сделка привязана к найденному контакту');
  assert.ok(!JSON.stringify(r).includes('Чужой'), 'в ответе ни следа чужой записи');
});

test('воронка не видна менеджеру — та же ошибка, что у несуществующей', async () => {
  const hidden = pipeline('Секретная', [['Старт']]);
  const role = await newRole({ pipeline_scope: 'assigned', rights: IMPORT });
  const m = await newUser(role.id);
  await t.setPipelines(m.id, [sample]);
  const rows = [{ Название: 'X' }];
  const settings = name => ({ pipeline: name, deal_name: '{Название}' });
  const a = await run('new_deals', settings('Секретная'), rows, { user: m.id });
  const b = await run('new_deals', settings('Несуществующая'), rows, { user: m.id });
  assert.equal(a.blocked && b.blocked, true);
  assert.equal(a.problems[0].text.replace('Секретная', '#'), b.problems[0].text.replace('Несуществующая', '#'));
  assert.ok(
    !a.problems[0].text.includes('Старт') && !a.problems[0].text.split('Есть:')[1].includes('Секретная'),
    'имя чужой воронки не названо',
  );
  assert.equal(
    db.prepare('SELECT COUNT(*) FROM stages WHERE pipeline_id=? AND name=?').pluck().get(hidden, 'Старт'),
    1,
  );
});

test('api_only и скрытое поле — ошибка плана с названием поля', async () => {
  const role = await newRole({ rights: IMPORT.filter(c => c !== 'see.contact_details') });
  const m = await newUser(role.id);
  const tgField = db.prepare("SELECT id FROM custom_fields WHERE name='tg'").pluck().get();
  assert.ok(tgField);
  const a = await run(
    'new_deals',
    { pipeline: 'Продажи', deal_name: '{Н}', deal_fields: { 'Из API': 'К' } },
    [{ Н: 'a', К: 'v' }],
    { user: m.id },
  );
  assert.match(a.problems[0].text, /Поле «Из API».*только общим ключом интеграции/);
  const b = await run(
    'new_deals',
    { pipeline: 'Продажи', deal_name: '{Н}', contact: { name: 'Н', 'field:tg': 'К' } },
    [{ Н: 'a', К: '@v' }],
    { user: m.id },
  );
  assert.match(b.problems[0].text, /Своего поля «tg» у контакта нет/, 'скрытое поле отвечает как несуществующее');
  assert.ok(!/Есть:.*tg/.test(b.problems[0].text), 'скрытое поле в перечне не названо');
  const c = await run(
    'new_deals',
    { pipeline: 'Продажи', deal_name: '{Н}', contact: { name: 'Н', phone: 'К' } },
    [{ Н: 'a', К: '9001112233' }],
    { user: m.id },
  );
  assert.match(c.problems[0].text, /не видит телефоны и почты/);
  assert.ok(apiOnly);
});

test('ошибка на 300-й строке — ничего не записано (откат)', async () => {
  const rows = Array.from({ length: 500 }, (_, i) => ({ Название: `Откат ${i}`, Статус: i === 299 ? 'бред' : 'ок' }));
  const settings = {
    pipeline: 'Продажи',
    deal_name: '{Название}',
    stage: { column: 'Статус', map: { бред: 'Этап которого нет', ок: 'База' } },
  };
  const before = ['deals', 'activity', 'deal_stage_history'].map(count);
  const r = await run('new_deals', settings, rows, { apply: true });
  assert.equal(r.blocked, true);
  assert.equal(r.problems[0].row, 300);
  assert.match(r.problems[0].text, /нет этапа/);
  assert.equal(r.committed, false);
  assert.deepEqual(['deals', 'activity', 'deal_stage_history'].map(count), before);
  assert.equal(db.inTransaction, false);
});

test('регистр: «ЗАО Ромашка» и «зао ромашка» — одна компания', async () => {
  const settings = { pipeline: 'Продажи', deal_name: '{Н}', company: { name: 'К' } };
  const r = await run(
    'new_deals',
    settings,
    [
      { Н: 'р1', К: 'ЗАО Ромашка' },
      { Н: 'р2', К: 'зао ромашка' },
    ],
    { apply: true },
  );
  noProblems(r);
  assert.equal(r.summary['компаний новых'], 1);
  assert.equal(r.summary['компаний найдено'], 1);
  assert.equal(db.prepare("SELECT COUNT(*) FROM companies WHERE ru_lower(name)='зао ромашка'").pluck().get(), 1);
});

test('нет колонки в таблице — остановка плана с перечнем колонок', async () => {
  const r = await run('new_deals', { pipeline: 'Продажи', deal_name: '{Нет такой}' }, [{ А: '1' }]);
  assert.equal(r.blocked, true);
  assert.match(r.problems[0].text, /нет колонки «Нет такой».*А/);
});

test('бюджет как в браузерной загрузке: «1 500,50» → 1501, плохое значение — проблема строки (правка 14)', async () => {
  const settings = { pipeline: 'Продажи', deal_name: '{Н}', price: 'Б' };
  const ok = await run(
    'new_deals',
    settings,
    [
      { Н: 'Бюджет-1', Б: '1 500,50' },
      { Н: 'Бюджет-2', Б: '12 000 ₽' },
      { Н: 'Бюджет-3', Б: '' },
    ],
    { apply: true },
  );
  noProblems(ok);
  const prices = db.prepare("SELECT price FROM deals WHERE name LIKE 'Бюджет-%' ORDER BY name").pluck().all();
  assert.deepEqual(prices, [1501, 12000, 0]);
  const bad = await run('new_deals', settings, [
    { Н: 'Минус', Б: '-5' },
    { Н: 'Слово', Б: 'много' },
    { Н: 'Огромный', Б: '1234567890123' },
  ]);
  assert.deepEqual(
    bad.problems.map(p => p.row),
    [1, 2, 3],
  );
  assert.match(bad.problems[0].text, /Бюджет должен быть числом/);
});

test('компания: следующая строка с тем же названием без ИНН находит созданную с ИНН; длинные названия режутся по кодовым точкам (правка 15)', async () => {
  const settings = { pipeline: 'Продажи', deal_name: '{Н}', company: { name: 'К', inn: 'И', inn_field: 'ИНН' } };
  const r = await run(
    'new_deals',
    settings,
    [
      { Н: 'д1', К: 'Одна Фирма', И: '7707083893' },
      { Н: 'д2', К: 'одна фирма', И: '' },
    ],
    { apply: true },
  );
  noProblems(r);
  assert.equal(r.summary['компаний новых'], 1);
  assert.equal(r.summary['компаний найдено'], 1);
  // название длиннее 255 знаков из эмодзи: ровно 255 символов, без оборванной пары
  const long = '😀'.repeat(300);
  const x = await run(
    'new_deals',
    { pipeline: 'Продажи', deal_name: '{Н}', company: { name: 'К' } },
    [
      { Н: long, К: long },
      { Н: long + 'x', К: long + 'y' },
    ],
    { apply: true },
  );
  noProblems(x);
  assert.equal(x.summary['компаний новых'], 1, 'названия совпали после обрезки до 255');
  const stored = db.prepare("SELECT name FROM companies WHERE name LIKE '😀%'").pluck().get();
  assert.equal(Array.from(stored).length, 255);
  assert.ok(!/[\ud800-\udbff]$/.test(stored), 'пара не оборвана');
  // ё и е — одно и то же, невидимые символы не мешают
  const y = await run(
    'new_deals',
    { pipeline: 'Продажи', deal_name: '{Н}', company: { name: 'К' } },
    [
      { Н: 'ё1', К: 'Ёлка​ Плюс' },
      { Н: 'ё2', К: 'елка плюс' },
    ],
    { apply: true },
  );
  assert.equal(y.summary['компаний новых'], 1);
  assert.equal(y.summary['компаний найдено'], 1);
});

test('свои поля по типу: дата, число, список без повторов регистра; не прошло — проблема строки с названием поля (правка 16)', async () => {
  const dateF = field('deal', 'Дата визита', 'date'),
    numF = field('deal', 'Гостей', 'number'),
    kind = field('deal', 'Вид', 'select');
  assert.ok(dateF && numF && kind);
  const settings = {
    pipeline: 'Продажи',
    deal_name: '{Н}',
    deal_fields: { 'Дата визита': 'Д', Гостей: 'Ч', Вид: 'В' },
  };
  const r = await run('new_deals', settings, [
    { Н: 'тип-1', Д: '05.03.2026', Ч: '12', В: 'Бар' },
    { Н: 'тип-2', Д: '30.02.2026', Ч: '12', В: 'бар' },
    { Н: 'тип-3', Д: 'вчера', Ч: '12', В: 'БАР' },
    { Н: 'тип-4', Д: '', Ч: 'много', В: 'Кафе' },
  ]);
  assert.deepEqual(
    r.problems.map(p => p.row),
    [2, 3, 4],
  );
  assert.match(r.problems[0].text, /Поле «Дата визита»/);
  assert.match(r.problems[2].text, /Поле «Гостей»: Введите число/);
  const ok = await run(
    'new_deals',
    settings,
    [
      { Н: 'тип-5', Д: '05.03.2026', Ч: '12', В: 'Бар' },
      { Н: 'тип-6', Д: '', Ч: '', В: 'бар' },
      { Н: 'тип-7', Д: '', Ч: '', В: 'Кафе' },
    ],
    { apply: true },
  );
  noProblems(ok);
  assert.deepEqual(
    JSON.parse(db.prepare('SELECT options_json FROM custom_fields WHERE id=?').pluck().get(kind)),
    ['Бар', 'Кафе'],
    'бар и Бар — один вариант',
  );
  assert.equal(
    db
      .prepare(
        "SELECT value FROM custom_field_values WHERE field_id=? AND entity_id=(SELECT id FROM deals WHERE name='тип-6')",
      )
      .pluck()
      .get(kind),
    'Бар',
  );
  assert.equal(
    db
      .prepare(
        "SELECT value FROM custom_field_values WHERE field_id=? AND entity_id=(SELECT id FROM deals WHERE name='тип-5')",
      )
      .pluck()
      .get(dateF),
    '2026-03-05',
  );
});

test('имя контакта раскладывается на имя и фамилию, как в браузерной загрузке (правка 19)', async () => {
  await run(
    'new_deals',
    { pipeline: 'Продажи', deal_name: '{Н}', contact: { name: 'Имя' } },
    [{ Н: 'имя-1', Имя: 'Иван Петров' }],
    { apply: true },
  );
  const c = db.prepare("SELECT name,first_name,last_name FROM contacts WHERE name='Иван Петров'").get();
  assert.deepEqual(c, { name: 'Иван Петров', first_name: 'Иван', last_name: 'Петров' });
});

test('теги: пустые убираются, переполнение 1000 знаков — остановка плана (правка 19)', async () => {
  const big = Array.from({ length: 50 }, (_, i) => 'тег' + 'я'.repeat(30) + i);
  const r = await run('new_deals', { pipeline: 'Продажи', deal_name: '{Н}', tags: big }, [{ Н: 'т1' }]);
  assert.equal(r.blocked, true);
  assert.match(r.problems[0].text, /1000 знаков/);
});

// последним: в журнале запросов уже все пути движка — поиск по телефону, почте, полю и внешнему номеру, запись, повтор
test('запросы загрузки идут по индексам: растущие таблицы не перебираются', async () => {
  await run('new_deals', { pipeline: 'Продажи', deal_name: '{Н}', external_id: 'Номер' }, [
    { Н: 'по номеру', Номер: '77' },
  ]);
  const queries = trace.queries();
  trace.close();
  for (const table of ['contacts', 'companies', 'deals', 'custom_field_values', 'migration_map'])
    assert.ok(
      queries.some(sql => /^\s*(SELECT|WITH)/i.test(sql) && sql.includes(table)),
      'в журнале нет запроса к ' + table,
    );
  // компании по названию без ИНН: один перебор на план, индекса по названию без учёта регистра в базе нет
  assert.deepEqual(
    scansOf(db, queries).filter(line => !/^SCAN co .*ru_lower\(co\.name\) IN/.test(line)),
    [],
  );
});
