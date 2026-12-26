// Подписи «Отменить» на языке сотрудника (заголовок X-Lang). Русский текст и формы слов сервер собирает сам
// (records/bulk.rs, records/mass.rs, records/deal/batch.rs), переводы лежат в словарях браузера: подпись обязана
// совпасть с переводом той же русской фразы. Чисел несколько: у русского и сербского три формы, у английского две.
import { browserSource } from './browser-source.js';
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import en from '../src/i18n/en.ts';
import sr from '../src/i18n/sr.ts';
import '../src/i18n-dicts.ts';
import { pluralFor, translate } from '../src/i18n.ts';
import { startServer } from './access-helpers.mjs';

const { db, call, owner, newPipeline } = await startServer('undo-labels', {
  RATE_LIMIT_BURST: '10000',
  RATE_LIMIT_RPS: '10000',
});
const pipe = await newPipeline('Подписи');
const next = await newPipeline('Продажи');
db.prepare("UPDATE stages SET name='Переговоры' WHERE id=?").run(next.active);
const person = Number(
  db
    .prepare(
      "INSERT INTO users (name,email,password_hash,role_id) VALUES ('Новый','new@example.test','x',(SELECT role_id FROM users LIMIT 1))",
    )
    .run().lastInsertRowid,
);
const field = {};
for (const kind of ['deal', 'contact', 'company'])
  field[kind] = Number(
    db.prepare("INSERT INTO custom_fields (entity_type,name,field_type) VALUES (?,'Город','text')").run(kind)
      .lastInsertRowid,
  );

const NOUN = {
  deal: ['сделка', 'сделки', 'сделок'],
  task: ['задача', 'задачи', 'задач'],
  contact: ['контакт', 'контакта', 'контактов'],
  company: ['компания', 'компании', 'компаний'],
};
// «Удалена {0} сделка»: глагол согласован со словом, поэтому формы — целыми фразами
const DONE = {
  deleted: { m: ['Удалён', 'Удалены', 'Удалено'], f: ['Удалена', 'Удалены', 'Удалено'] },
  moved: { f: ['Перенесена', 'Перенесены', 'Перенесено'] },
  completed: { f: ['Выполнена', 'Выполнены', 'Выполнено'] },
  created: { f: ['Поставлена', 'Поставлены', 'Поставлено'] },
};
const countedForms = (kind, verb) => {
  const verbs = DONE[verb][kind === 'contact' ? 'm' : 'f'];
  return NOUN[kind].map((noun, i) => `${verbs[i]} {0} ${noun}`);
};
// «у {0} сделки / сделок»
const ofForms = kind => {
  const [, one, many] = NOUN[kind];
  return [`у {0} ${one}`, `у {0} ${many}`, `у {0} ${many}`];
};
const plural = (lang, n, forms) => pluralFor(lang, n, ...forms).replace('{0}', n);
const counted = (lang, n, kind, verb) => plural(lang, n, countedForms(kind, verb));
const of = (lang, n, kind) => plural(lang, n, ofForms(kind));

const add = {
  deal: () => db.prepare("INSERT INTO deals (name,stage_id,owner_id) VALUES ('Сделка',?,1)").run(pipe.active),
  task: () => db.prepare("INSERT INTO tasks (title,owner_id,task_type) VALUES ('Задача',1,'Звонок')").run(),
  contact: () => db.prepare("INSERT INTO contacts (name,owner_id) VALUES ('Контакт',1)").run(),
  company: () => db.prepare("INSERT INTO companies (name,owner_id) VALUES ('Компания',1)").run(),
};
const records = (kind, n) => Array.from({ length: n }, () => Number(add[kind]().lastInsertRowid));
const label = async (lang, method, path, body) => {
  const { status, body: answer } = await call(owner, method, path, body, { 'X-Lang': lang });
  assert.ok(status < 300, `${path} ${JSON.stringify(body)}: ${status} ${JSON.stringify(answer)}`);
  assert.ok(answer.undo?.label, `${path}: нечего отменять ${JSON.stringify(answer)}`);
  return answer.undo.label;
};

const LANGS = ['ru', 'en', 'sr'];
const COUNTS = [1, 3, 5, 11, 21];
// действие → [путь, тело для записей ids, подпись (язык, число)]
const changed = (kind, phrase, params) => (lang, n) => translate(lang, phrase, [of(lang, n, kind), ...(params ?? [])]);
const ACTIONS = [
  ['deal', '/deals/bulk', { action: 'delete', loss_reason: 'Дубль' }, (l, n) => counted(l, n, 'deal', 'deleted')],
  ['deal', '/deals/bulk', { action: 'owner', owner_id: person }, changed('deal', 'Ответственный изменён {0}')],
  ['deal', '/deals/bulk', { action: 'tags', mode: 'add', tags: 'Новый' }, changed('deal', 'Теги изменены {0}')],
  [
    'deal',
    '/deals/bulk',
    { action: 'stage', stage_id: next.active },
    (l, n) => translate(l, '{0} в «{1}»', [counted(l, n, 'deal', 'moved'), 'Переговоры']),
  ],
  [
    'deal',
    '/deals/bulk',
    { action: 'field', field_id: field.deal, value: 'Тверь' },
    changed('deal', 'Поле «{1}» изменено {0}', ['Город']),
  ],
  ['task', '/tasks/bulk', { action: 'delete' }, (l, n) => counted(l, n, 'task', 'deleted')],
  ['task', '/tasks/bulk', { action: 'complete' }, (l, n) => counted(l, n, 'task', 'completed')],
  ['task', '/tasks/bulk', { action: 'owner', owner_id: person }, changed('task', 'Исполнитель изменён {0}')],
  ['task', '/tasks/bulk', { action: 'type', task_type: 'Письмо' }, changed('task', 'Тип изменён {0}')],
  ['task', '/tasks/bulk', { action: 'important', important: true }, changed('task', 'Важность изменена {0}')],
  ['task', '/tasks/bulk', { action: 'date', due_at: '2030-01-10T09:00:00.000Z' }, changed('task', 'Срок изменён {0}')],
  ...['contact', 'company'].flatMap(kind => [
    [kind, '/entities/bulk-delete', { kind }, (l, n) => counted(l, n, kind, 'deleted')],
    [kind, '/entities/bulk', { kind, action: 'owner', owner_id: person }, changed(kind, 'Ответственный изменён {0}')],
    [kind, '/entities/bulk', { kind, action: 'tags', mode: 'add', tags: 'Новый' }, changed(kind, 'Теги изменены {0}')],
    [
      kind,
      '/entities/bulk-field',
      { kind, field_id: field[kind], value: 'Тверь' },
      changed(kind, 'Поле «{1}» изменено {0}', ['Город']),
    ],
    [kind, '/entities/bulk-task', { kind, title: 'Позвонить' }, (l, n) => counted(l, n, 'task', 'created')],
  ]),
];

test('массовые действия: подпись отмены — перевод русской фразы с верной формой слова', async () => {
  const bad = [];
  for (const [kind, path, body, want] of ACTIONS)
    for (const lang of LANGS)
      for (const n of COUNTS) {
        const got = await label(lang, 'POST', path, { ...body, ids: records(kind, n) });
        if (got !== want(lang, n)) bad.push(`${path} ${body.action ?? ''} ${lang} ${0}: «${got}» ≠ «${want(lang, n)}»`);
      }
  assert.deepEqual(bad, []);
});

test('одна запись: корзина и перенос сделки', async () => {
  for (const lang of LANGS) {
    for (const [kind, path] of [
      ['deal', '/deals'],
      ['contact', '/contacts'],
      ['company', '/companies'],
      ['task', '/tasks'],
    ]) {
      const [id] = records(kind, 1);
      const body = kind === 'deal' ? { reason: 'Дубль' } : undefined;
      assert.equal(await label(lang, 'DELETE', `${path}/${id}`, body), counted(lang, 1, kind, 'deleted'), kind);
    }
    const [deal] = records('deal', 1);
    assert.equal(
      await label(lang, 'PATCH', `/deals/${deal}`, { stage_id: next.active }),
      translate(lang, 'Сделка перенесена в «{0}»', ['Переговоры']),
    );
  }
});

test('у фраз сервера и окна «Дубли» есть перевод в обоих словарях', () => {
  const keys = [
    'Сделка перенесена',
    'Контакты объединены: {0}',
    'Компании объединены: {0}',
    'Дубли контактов',
    'Дубли компаний',
    'похожее название',
    'то же имя в той же компании',
    'Барби',
    'Новогодний',
  ];
  for (const dict of [en, sr]) for (const key of keys) assert.ok(dict[key], key);
});

test('счётчик «N контактов» ищет падеж в словаре по формам, а не по номерам', () => {
  assert.match(readFileSync(browserSource('entity-noun'), 'utf8'), /tn\(count, \.\.\.labels\[kind\]\)/);
});
