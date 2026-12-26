// Лента истории и события v4 читаются в отдельном процессе. Невидимое остаётся невидимым: сотрудник «только свои» не
// получает строк чужих сделок ни в ленте, ни в событиях. Полнота ответа: страницы по порядку складываются в целый
// список, у администратора — каждая строка базы.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { startServer } from './access-helpers.mjs';

const { db, call, login, owner, newRole, newUser, newPipeline, newDeal } = await startServer('heavy-rows');
const pipe = await newPipeline('Воронка хвостов');
const role = await newRole({ name: 'Свои с примечаниями', rights: ['deals.create', 'see.notes', 'api.mcp'] });
const person = await newUser(role.id);
const mine = await login(person.email);
// v4 — только по ключу сотрудника (Bearer): выпуск сессией, как в браузере
const keyOf = async cookie => {
  const made = await call(cookie, 'POST', '/me/keys', { kind: 'mcp', name: 'Хвосты' });
  assert.equal(made.status, 201, JSON.stringify(made.body));
  return { Authorization: `Bearer ${made.body.token}` };
};
const ownerKey = await keyOf(owner),
  mineKey = await keyOf(mine);
const stages = db.prepare('SELECT id FROM stages WHERE pipeline_id=? ORDER BY sort_order,id').all(pipe.id);

const own = [],
  foreign = [];
for (let i = 0; i < 4; i++) {
  own.push(newDeal(`Моя ${i}`, stages[0].id, person.id));
  foreign.push(newDeal(`Чужая ${i}`, stages[0].id, 1));
}
for (const id of [...own, ...foreign]) {
  await call(owner, 'PATCH', `/deals/${id}`, { stage_id: stages[1].id });
  await call(owner, 'PATCH', `/deals/${id}`, { name: `Сделка ${id} +7 999 123-45-67`, stage_id: stages[0].id });
}
const contact = await call(owner, 'POST', '/contacts', { name: 'Контакт хвостов', email: 'tails@example.test' });
await call(owner, 'PATCH', `/deals/${foreign[0]}`, { contact_id: contact.body.id });

const items = body => Object.values(body._embedded ?? {})[0] ?? [];
const get = async (key, url) => {
  const { status, body } = await call('', 'GET', url, undefined, key);
  assert.ok([200, 204].includes(status), `${url}: ${status}`);
  return status === 204 ? [] : items(body);
};
for (const [who, key] of [
  ['администратор', ownerKey],
  ['только свои', mineKey],
]) {
  test(`${who}: отборы и страницы — части одного списка`, async () => {
    for (const path of ['/v4/today/history', '/v4/events']) {
      const all = await get(key, path + '?limit=250');
      assert.ok(all.length >= 8, `${path}: ${all.length}`);
      const paged = [];
      for (let page = 1; paged.length < all.length; page++) {
        const part = await get(key, `${path}?limit=3&page=${page}`);
        assert.ok(part.length, `${path}: страница ${page} пуста`);
        paged.push(...part);
      }
      assert.deepEqual(paged, all, path);
      // отбор по записи — те же строки, что в целом списке
      const one = await get(key, `${path}?limit=250&filter[entity_type]=leads&filter[entity_id][]=${own[0]}`);
      assert.ok(one.length);
      assert.deepEqual(
        one,
        all.filter(item => item.entity_id === own[0] && ['lead', 'leads'].includes(item.entity_type)),
        path,
      );
    }
    const events = await get(key, '/v4/events?limit=250');
    for (const type of ['lead_status_changed', 'lead_added'])
      assert.deepEqual(
        await get(key, `/v4/events?limit=250&filter[type][]=${type}`),
        events.filter(item => item.type === type),
        type,
      );
  });
}

test('администратор: в ленте — каждая строка истории базы', async () => {
  const total = db
    .prepare('SELECT (SELECT count(*) FROM activity)+(SELECT count(*) FROM entity_activity)')
    .pluck()
    .get();
  assert.equal((await get(ownerKey, '/v4/today/history?limit=250')).length, total);
  const contacts = await get(ownerKey, '/v4/today/history?limit=250&filter[entity_type]=contacts');
  assert.ok(contacts.length && contacts.every(item => item.entity_type === 'contact'));
});

test('только свои: чужих сделок в ленте и событиях нет', async () => {
  for (const url of ['/v4/today/history?limit=250', '/v4/events?limit=250']) {
    const r = await call('', 'GET', url, undefined, mineKey);
    assert.equal(r.status, 200, url);
    const text = JSON.stringify(r.body);
    for (const id of foreign) {
      assert.ok(!text.includes(`"entity_id":${id},`) && !text.includes(`"entity_id":${id}}`), `${url}: чужая ${id}`);
      assert.ok(!text.includes(`Сделка ${id} `), `${url}: имя чужой ${id}`);
    }
    assert.ok(text.includes(`"entity_id":${own[0]}`), `${url}: своя видна`);
  }
  const hidden = await call('', 'GET', `/v4/events?filter[entity_id][]=${foreign[0]}`, undefined, mineKey);
  const none = await call('', 'GET', '/v4/events?filter[entity_id][]=99999999', undefined, mineKey);
  assert.equal(hidden.status, none.status);
  assert.deepEqual(hidden.body, none.body);
});
