// Слияние накопленных дублей кнопкой «Объединить»: пары, которые правило не считает дублями, не предлагаются; сделки
// и пустые поля переходят к главной записи; откат возвращает как было
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { startServer } from './access-helpers.mjs';
import { legacyDuplicates } from './dup-legacy.mjs';

const { db, owner, call } = await startServer('merge-dups');
const ok = async (method, path, body, status = 200) => {
  const reply = await call(owner, method, path, body);
  assert.equal(reply.status, status, `${method} ${path}: ${JSON.stringify(reply.body)}`);
  return reply.body;
};
const make = async (path, body) => (await ok('POST', path, body, 201)).id;
// запись, заведённая до защиты от дублей
const old = (path, body) => legacyDuplicates(db, () => make(path, body));
const row = (table, id) => db.prepare(`SELECT * FROM ${table} WHERE id=?`).get(id);
const groups = async kind =>
  (await ok('GET', '/duplicates?kind=' + kind)).map(group => [...group.ids].sort((a, b) => a - b));
const has = (list, ids) => list.some(group => String(group) === String(ids));
const [pipeline] = await ok('GET', '/pipelines');
const [stage] = await ok('GET', '/stages?pipeline_id=' + pipeline.id);

test('дубли компаний и людей: сделки переходят к главной, пустое дописывается, откат возвращает', async () => {
  const ids = {};
  ids.firmA = await old('/companies', { name: 'Фирма', website: 'https://firm.ru' });
  ids.firmB = await old('/companies', { name: 'Фирма-Москва', website: 'http://www.firm.ru/' });
  ids.office = await old('/companies', { name: 'Офис' });
  // один человек дважды: у второго почта и должность, у первого две сделки
  ids.ivan1 = await old('/contacts', { name: 'Иван Петров', company_id: ids.firmA, phone: '+7 (900) 111-22-33' });
  ids.ivan2 = await old('/contacts', {
    name: 'Петров Иван',
    company_id: ids.firmB,
    phone: '89001112233',
    email: 'ivan@firm.ru',
    position: 'Директор',
  });
  // общий номер офиса: одна компания, разные имена — не дубль
  ids.reception1 = await old('/contacts', { name: 'Анна', company_id: ids.office, phone: '+7 495 000-00-01' });
  ids.reception2 = await old('/contacts', { name: 'Мария', company_id: ids.office, phone: '+7 495 000-00-01' });
  ids.twinA = await old('/contacts', { name: 'Олег', phone: '+7 900 555-55-55' });
  ids.twinB = await old('/contacts', { name: 'Олег Б.', phone: '+7 900 555-55-55' });
  const deal = (contact_id, company_id) =>
    make('/deals', { name: 'Сделка', stage_id: stage.id, contact_id, company_id });
  await deal(ids.ivan1, ids.firmA);
  await deal(ids.ivan1, ids.firmA);
  const moved = await deal(ids.ivan2, ids.firmB);

  const twins = [ids.twinA, ids.twinB];
  assert.ok(has(await groups('contact'), twins));
  await ok('POST', '/duplicates/dismiss', { kind: 'contact', ids: twins });
  const contacts = await groups('contact');
  assert.ok(!has(contacts, twins), 'отмеченные «это разные» больше не предлагаются');
  assert.ok(has(contacts, [ids.ivan1, ids.ivan2]));
  assert.ok(has(await groups('company'), [ids.firmA, ids.firmB]), 'компании с одним сайтом');

  const values = (table, id, extra) => {
    const { name, company_id, owner_id, phone, email, website, position, notes, tags } = row(table, id);
    const common = { name, owner_id, phone, email, notes, tags };
    return { ...common, ...(table === 'contacts' ? { company_id, position } : { website }), ...extra };
  };
  const dealsOf = (field, id) =>
    db.prepare(`SELECT COUNT(*) FROM deals WHERE ${field}=? AND deleted_at IS NULL`).pluck().get(id);
  await ok('POST', '/merge', {
    kind: 'company',
    target_id: ids.firmA,
    source_ids: [ids.firmB],
    values: values('companies', ids.firmA),
  });
  assert.equal(dealsOf('company_id', ids.firmA), 3, 'сделки второй компании у главной');
  await ok('POST', '/merge', {
    kind: 'contact',
    target_id: ids.ivan1,
    source_ids: [ids.ivan2],
    values: values('contacts', ids.ivan1, { email: 'ivan@firm.ru', email2: 'second@firm.ru', position: 'Директор' }),
  });
  const ivan = row('contacts', ids.ivan1);
  assert.deepEqual(
    [ivan.name, ivan.email, ivan.email2, ivan.position, ivan.company_id],
    ['Иван Петров', 'ivan@firm.ru', 'second@firm.ru', 'Директор', ids.firmA],
  );
  assert.ok(row('contacts', ids.ivan2).deleted_at);
  assert.equal(dealsOf('contact_id', ids.ivan1), 3, 'сделки второй записи у главной');
  for (const [kind, id] of [
    ['company', ids.firmA],
    ['contact', ids.ivan1],
  ])
    assert.equal(
      db
        .prepare(
          "SELECT COUNT(*) FROM entity_activity WHERE entity_type=? AND entity_id=? AND event LIKE 'Объединено с%' AND user_id IS NOT NULL",
        )
        .pluck()
        .get(kind, id),
      1,
      kind,
    );
  for (const id of [ids.reception1, ids.reception2, ...twins]) assert.equal(row('contacts', id).deleted_at, null);
  assert.ok(!has(await groups('contact'), [ids.ivan1, ids.ivan2]));

  // откат из «Истории объединений» возвращает вторую запись и её сделку
  const merge = db.prepare("SELECT id FROM entity_merges WHERE kind='contact' AND target_id=?").pluck().get(ids.ivan1);
  await ok('POST', `/merges/${merge}/undo`);
  assert.equal(row('contacts', ids.ivan2).deleted_at, null);
  assert.equal(row('deals', moved).contact_id, ids.ivan2);
  assert.equal(dealsOf('contact_id', ids.ivan1), 2);
});
