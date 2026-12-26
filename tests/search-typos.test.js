// Матрица ошибок и контроль точного ответа. Одна и две ошибки в каждом месте слова, пределы чтения и правила сравнения
// слов — rust/crates/crm-core/src/sql/search/tests.rs. Замер вместе с окном ⌘K — scripts/load/search-typos.mjs.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { startServer } from './access-helpers.mjs';
import { planOf, sqlTrace } from './sql-trace.mjs';

const trace = sqlTrace();
const { db, call, owner, newRole, newUser, login } = await startServer('search-typos', trace.env);

const contact = 'Мира Журавлёва',
  company = 'Привет Северстрой Холод',
  deal = 'Аэропорт Сочи Hello';
const stage = db.prepare("SELECT id FROM stages WHERE kind='active' ORDER BY id LIMIT 1").pluck().get();
db.prepare('INSERT INTO contacts(name,phone,email,work_phone) VALUES (?,?,?,?)').run(
  contact,
  '+7 (999) 017-43-91',
  'mira.zhuravleva@inbox.test',
  '8 990 017 43 90',
);
db.prepare('INSERT INTO companies(name,phone,email2) VALUES (?,?,?)').run(
  company,
  '+7 495 123 67 89',
  'office4567@example.test',
);
db.prepare('INSERT INTO deals(name,stage_id) VALUES (?,?)').run(deal, stage);
for (const name of ['Миронов', 'Мирослав', 'Журавлёв Пётр', 'Вера Мирная', 'Зоя Мирная', 'Ива Мирная'])
  db.prepare('INSERT INTO contacts(name) VALUES (?)').run(name);
db.prepare("INSERT INTO deals(name,stage_id) VALUES ('Холодильник 4567',?)").run(stage);

const search = async (q, params = {}, cookie = owner) => {
  const result = await call(cookie, 'GET', '/search?' + new URLSearchParams({ q, ...params }));
  assert.equal(result.status, 200, q);
  return result.body;
};

test('опечатки, раскладка и двойники дают одну нужную запись без посторонних имён', async () => {
  for (const [kind, name, queries] of [
    [
      'contacts',
      contact,
      ['Мыра', 'Мриа', 'Мирра', 'Журавлва Мира', 'Жыравлёфа', 'Мриа Журавлева', 'Журавлева Мриа', 'Жуpaвлёва'],
    ],
    [
      'companies',
      company,
      [
        'Холад',
        'Холд',
        'Холлод',
        'Хлоод',
        'ghbdtn',
        'ghbdtn,',
        '[jkjl',
        'Ceвepcтpoй',
        'Сиверстрай',
        'Превет Северстрой Холод',
        'Привет Северстрой Холад',
      ],
    ],
    ['deals', deal, ['Сачи', 'Соич', 'Соочи', 'Аропорт', 'Аиропарт', 'руддщ', 'Cочи', 'Аэропотр Сочи']],
  ])
    for (const q of queries) {
      const result = await search(q);
      assert.equal(result.fuzzy, true, q);
      assert.deepEqual(
        result[kind].map(row => row.name),
        [name],
        q,
      );
    }
  assert.deepEqual((await search('Вера Журавлёва')).contacts, []);
  assert.deepEqual((await search('бю')).contacts, []);
});

test('полный телефон и почта с одной ошибкой, короткие цифры и права', async () => {
  const role = await newRole({ deal_scope: 'all', rights: ['section.base'] });
  const hidden = await login((await newUser(role.id)).email);
  for (const [kind, name, q, field] of [
    ['contacts', contact, '+7 (999) 017-40-91', 'phone'],
    ['contacts', contact, '89990173491', 'phone'],
    ['contacts', contact, '89900164390', 'work_phone'],
    ['companies', company, '4951236780', 'phone'],
    ['contacts', contact, 'mira.zhuravlena@inbox.test', 'email'],
    ['contacts', contact, 'mira.zhuravleva@inbax.test', 'email'],
    ['companies', company, 'officx4567@example.test', 'email2'],
  ]) {
    const result = await search(q);
    assert.equal(result.fuzzy, true, q);
    assert.deepEqual(
      result[kind].map(row => [row.name, row.found?.field]),
      [[name, field]],
      q,
    );
    assert.deepEqual(result.deals, [], q);
    const denied = await search(q, {}, hidden);
    assert.deepEqual(denied.totals, { contacts: 0, companies: 0, deals: 0 }, q);
    assert.ok(!denied.fuzzy, q);
  }
  for (const q of ['0174091', '9990114091', '99901740']) assert.ok(!(await search(q)).fuzzy, q);
});

test('точный поиск: те же записи в том же порядке и те же счётчики, что у прежнего сервера, без пометки fuzzy', async () => {
  const none = { contacts: [], companies: [], deals: [] };
  const fridge = 'Холодильник 4567';
  for (const [q, expected] of [
    ['Мир', { contacts: ['Вера Мирная', 'Зоя Мирная', 'Ива Мирная', contact, 'Миронов', 'Мирослав'] }],
    ['Мира', { contacts: [contact] }],
    ['Мирная', { contacts: ['Вера Мирная', 'Зоя Мирная', 'Ива Мирная'] }],
    ['Журавлева', { contacts: [contact] }],
    ['Журавлёва Мира', { contacts: [contact] }],
    ['Привет', { companies: [company] }],
    ['Холод', { companies: [company], deals: [fridge] }],
    ['Сочи', { deals: [deal] }],
    ['9990174391', { contacts: [contact] }],
    ['mira.zhuravleva@inbox.test', { contacts: [contact] }],
    ['office4567@example.test', { companies: [company], deals: [fridge] }],
  ])
    for (const [params, from, to] of [
      [{}, 0, undefined],
      [{ limit: '2', offset: '1' }, 1, 3],
    ]) {
      const found = await search(q, params);
      assert.ok(!found.fuzzy, q);
      for (const [kind, names] of Object.entries({ ...none, ...expected })) {
        assert.equal(found.totals[kind], names.length, `${q}: ${kind}`);
        assert.deepEqual(
          found[kind].map(row => row.name),
          names.slice(from, to),
          `${q}: ${kind}`,
        );
      }
    }
});

test('отбор для опечаток идёт по триграммам и первичным ключам без чтения всего словаря', async () => {
  const queries = await trace.during(async () => {
    for (const q of ['Мриа', '9990174091']) assert.equal((await search(q)).fuzzy, true, q);
  });
  for (const sql of queries) assert.doesNotMatch(sql, /FROM search_index\s*$/);
  const plans = queries
    .filter(sql => /FROM search_fts f\s+(CROSS|LEFT) JOIN/.test(sql))
    .map(sql => planOf(db, sql).join(' | '));
  const some = (...steps) =>
    assert.ok(
      plans.some(p => steps.every(step => p.includes(step))),
      plans.join('\n'),
    );
  some('SEARCH si USING PRIMARY KEY');
  some('SEARCH c USING INTEGER PRIMARY KEY', 'SEARCH co USING INTEGER PRIMARY KEY');
  for (const p of plans) {
    assert.match(p, /SCAN f VIRTUAL TABLE INDEX.*M/, p);
    assert.doesNotMatch(p, /SCAN (si|co|c)\b|TEMP B-TREE/, p);
  }
});
