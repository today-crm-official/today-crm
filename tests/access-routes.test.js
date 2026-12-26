// Право и видимость у маршрутов настроек и данных по HTTP. Объявление права у каждого маршрута —
// access-declarations.test.js; маршрут без объявления не соберётся (rust/crates/crm-core/src/access/route.rs).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { openServer } from './api-harness.mjs';
import { declaredRoutes, roleForOld } from './crm-kit.mjs';

const { db, base } = await openServer('routes');
const call = async (cookie, method, path, body) => {
  const response = await fetch(base + path, {
    method,
    headers: { 'Content-Type': 'application/json', ...(cookie ? { Cookie: cookie } : {}) },
    body: body ? JSON.stringify(body) : undefined,
  });
  const text = await response.text();
  let parsed = text;
  try {
    parsed = JSON.parse(text);
  } catch {
    // CSV и прочий текст — как есть
  }
  return { status: response.status, cookie: response.headers.get('set-cookie')?.split(';')[0], body: parsed };
};
const ADMIN = { email: 'admin@example.test', password: 'passphrase-for-tests' };
const ownerCookie = (await call('', 'POST', '/setup', { name: 'Admin', ...ADMIN })).cookie;

test('настройки: право проверяется по HTTP', async () => {
  assert.equal((await call('', 'GET', '/status')).status, 200);
  const made = await call(ownerCookie, 'POST', '/users', {
    name: 'Н',
    email: 'n5@example.test',
    password: 'member-password',
    role_id: roleForOld(db, { role: 'member' }),
  });
  const roleId = db.prepare('SELECT role_id FROM users WHERE id=?').get(made.body.id).role_id;
  db.prepare('UPDATE roles SET rights_json=? WHERE id=?').run('["deals.edit"]', roleId);
  const memberCookie = (await call('', 'POST', '/login', { email: 'n5@example.test', password: 'member-password' }))
    .cookie;

  assert.equal((await call(memberCookie, 'GET', '/pipelines')).status, 200);
  const denied = await call(memberCookie, 'POST', '/pipelines', { name: 'Тест' });
  assert.deepEqual([denied.status, denied.body], [403, { error: 'Нет прав на это действие' }]);
  assert.equal((await call(memberCookie, 'GET', '/integrations/keys')).status, 403);
  assert.equal((await call(ownerCookie, 'GET', '/integrations/keys')).status, 200);
  assert.equal((await call('', 'GET', '/pipelines')).status, 401);
});

// маршруты данных: невидимая сделка = несуществующая, право по виду массового действия,
// выгрузка по праву, отмена перепроверяет права и видимость
test('данные: чужая сделка — 404, массовые действия, выгрузка и отмена — по праву', async () => {
  let roleNo = 0;
  // своя роль сотрудника: права и охват сделок задаются тестом
  const role = (rights, scope = 'all') =>
    db
      .prepare('INSERT INTO roles (name,kind,rights_json,deal_scope,pipeline_scope,updated_at) VALUES (?,?,?,?,?,?)')
      .run(`Тест 6.${++roleNo}`, 'staff', JSON.stringify(rights), scope, 'all', Math.floor(Date.now() / 1000))
      .lastInsertRowid;
  const setRole = (roleId, rights, scope) =>
    db
      .prepare('UPDATE roles SET rights_json=?,deal_scope=?,updated_at=updated_at+1 WHERE id=?')
      .run(JSON.stringify(rights), scope, roleId);
  const owner = ownerCookie;
  const member = async (email, roleId) => {
    const made = await call(owner, 'POST', '/users', {
      name: email,
      email,
      password: 'member-password',
      role_id: roleForOld(db, { role: 'member' }),
    });
    assert.equal(made.status, 201);
    db.prepare('UPDATE users SET role_id=? WHERE id=?').run(roleId, made.body.id);
    return (await call('', 'POST', '/login', { email, password: 'member-password' })).cookie;
  };
  const pipeline = (await call(owner, 'POST', '/pipelines', { name: 'Задача 6' })).body;
  const [stage] = (await call(owner, 'GET', `/stages?pipeline_id=${pipeline.id}`)).body;
  const newDeal = async name => (await call(owner, 'POST', '/deals', { name, stage_id: stage.id })).body.id;

  // менеджер «только свои»: чужая и несуществующая сделка неразличимы
  const foreign = await newDeal('Чужая');
  const own = await member(
    'own6@example.test',
    role(['deals.create', 'deals.edit', 'deals.delete', 'notes.create'], 'own'),
  );
  const hidden = await call(own, 'GET', `/deals/${foreign}`);
  const missing = await call(own, 'GET', '/deals/999999');
  assert.deepEqual([hidden.status, hidden.body], [404, { error: 'Сделка не найдена' }]);
  assert.deepEqual([missing.status, missing.body], [hidden.status, hidden.body]);
  assert.equal((await call(own, 'PATCH', `/deals/${foreign}`, { name: 'Нельзя' })).status, 404);
  assert.equal((await call(own, 'POST', `/deals/${foreign}/notes`, { body: 'Нельзя' })).status, 404);

  // массовое действие: правка есть, удаления нет
  const editor = await member('edit6@example.test', role(['deals.edit']));
  const [a, b] = [await newDeal('Массовая 1'), await newDeal('Массовая 2')];
  const removeAll = await call(editor, 'POST', '/deals/bulk', {
    ids: [a, b],
    action: 'delete',
    loss_reason: 'Дубль',
  });
  assert.deepEqual([removeAll.status, removeAll.body], [403, { error: 'Нет прав на это действие' }]);
  assert.equal(db.prepare('SELECT COUNT(*) n FROM deals WHERE id IN (?,?) AND deleted_at IS NULL').get(a, b).n, 2);
  const tagged = await call(editor, 'POST', '/deals/bulk', {
    ids: [a, b],
    action: 'tags',
    mode: 'add',
    tags: 'Шесть',
  });
  assert.equal(tagged.status, 200);

  // выгрузка контактов — только с contacts.export
  const noExport = await member('noexp6@example.test', role(['contacts.create', 'contacts.edit']));
  const exported = await call(noExport, 'GET', '/export/contacts.csv');
  assert.deepEqual([exported.status, exported.body], [403, { error: 'Нет прав на это действие' }]);
  const exportRoute = declaredRoutes().find(r => r.method === 'GET' && r.path === '/api/export/:kind.csv');
  assert.deepEqual(exportRoute.access, { type: 'need', codes: ['contacts.export'] });

  // отмена удаления: роль потеряла право создавать сделки — 403, сделка остаётся удалённой
  const undoRole = role(['deals.create', 'deals.delete']);
  const deleter = await member('undo6@example.test', undoRole);
  const doomed = await newDeal('Удалится');
  const removed = await call(deleter, 'DELETE', `/deals/${doomed}`, { reason: 'Дубль' });
  assert.equal(removed.status, 200);
  setRole(undoRole, ['deals.delete'], 'all');
  const denied = await call(deleter, 'POST', `/undo/${removed.body.undo.token}`);
  assert.deepEqual([denied.status, denied.body], [403, { error: 'Нет прав на это действие' }]);
  assert.ok(db.prepare('SELECT deleted_at FROM deals WHERE id=?').get(doomed).deleted_at);
  // сделка стала невидимой (охват «свои», ответственный — владелец CRM) — тоже 403
  setRole(undoRole, ['deals.create', 'deals.delete'], 'own');
  assert.equal((await call(deleter, 'POST', `/undo/${removed.body.undo.token}`)).status, 403);
  assert.ok(db.prepare('SELECT deleted_at FROM deals WHERE id=?').get(doomed).deleted_at);
  // право и видимость вернулись — отмена срабатывает: отказ не тратил отметку
  setRole(undoRole, ['deals.create', 'deals.delete'], 'all');
  assert.equal((await call(deleter, 'POST', `/undo/${removed.body.undo.token}`)).status, 200);
  assert.equal(db.prepare('SELECT deleted_at FROM deals WHERE id=?').get(doomed).deleted_at, null);

  // запись в теле запроса: чужая, удалённая в корзину и несуществующая отвечают одинаково
  const tasker = await member(
    'task6@example.test',
    role(['tasks.create', 'deals.create', 'deals.delete', 'contacts.create'], 'own'),
  );
  const mine = (await call(tasker, 'POST', '/deals', { name: 'Своя в корзину', stage_id: stage.id })).body.id;
  assert.equal((await call(tasker, 'DELETE', `/deals/${mine}`, { reason: 'Дубль' })).status, 200);
  const taskFor = async dealId => {
    const answer = await call(tasker, 'POST', '/tasks', { title: 'Позвонить', deal_id: dealId });
    return [answer.status, answer.body];
  };
  const missingDeal = await taskFor(999999);
  assert.equal(missingDeal[0], 400);
  assert.deepEqual(await taskFor(foreign), missingDeal);
  assert.deepEqual(await taskFor(mine), missingDeal);
  // компания без «Базы»: чужая — как несуществующая
  const company = (await call(owner, 'POST', '/companies', { name: 'Чужая компания 6' })).body.id;
  const contactWith = async companyId => {
    const answer = await call(tasker, 'POST', '/contacts', { name: 'Иван', company_id: companyId });
    return [answer.status, answer.body];
  };
  const missingCompany = await contactWith(999999);
  assert.equal(missingCompany[0], 400);
  assert.deepEqual(await contactWith(company), missingCompany);
  const dealWith = async body => {
    const answer = await call(tasker, 'POST', '/deals', { name: 'С чужой', stage_id: stage.id, ...body });
    return [answer.status, answer.body];
  };
  assert.deepEqual(await dealWith({ company_id: company }), await dealWith({ company_id: 999999 }));
});
