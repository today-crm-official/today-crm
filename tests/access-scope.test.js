// Видимость роли по ответам сервера: отдел, назначенные воронки (user_pipelines), задачи, контакты, компании, заявки
// и кого можно назначить ответственным. Условия SQL сервера сверяет и compare_access (rust/crates/crm-core/tests).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { startServer } from './access-helpers.mjs';
import { sessionCookie } from './crm-kit.mjs';

const { db, call, owner } = await startServer('access-scope');
const nowSec = () => Math.floor(Date.now() / 1000);
const insert = (sql, ...values) => Number(db.prepare(sql).run(...values).lastInsertRowid);
const group = name => insert('INSERT INTO user_groups (name) VALUES (?)', name);
const G1 = group('Отдел 1'),
  G2 = group('Отдел 2');
const user = (email, groupId, disabled = false) =>
  insert(
    'INSERT INTO users (name,email,password_hash,group_id,disabled_at) VALUES (?,?,?,?,?)',
    email,
    email,
    'x',
    groupId,
    disabled ? nowSec() : null,
  );
// K отключён, C — его живой сосед по отделу, V — без отдела
const A = user('a@scope.test', G1),
  K = user('k@scope.test', G1, true),
  C = user('c@scope.test', G1),
  B = user('b@scope.test', G2),
  V = user('v@scope.test', null);
const pipeline = name => {
  const id = insert('INSERT INTO pipelines (name) VALUES (?)', name);
  insert("INSERT INTO stages (pipeline_id,name,kind) VALUES (?,'Новые','active')", id);
  return id;
};
const P1 = pipeline('P1'),
  P2 = pipeline('P2');
const stageOf = p => db.prepare('SELECT id FROM stages WHERE pipeline_id=? ORDER BY id LIMIT 1').pluck().get(p);
const deal = (owner, p) =>
  insert('INSERT INTO deals (name,stage_id,owner_id) VALUES (?,?,?)', 'Сделка', stageOf(p), owner);
const dealA = deal(A, P1),
  dealK = deal(K, P1),
  dealB = deal(B, P1),
  dealV = deal(V, P1),
  dealB2 = deal(B, P2);
const DEALS = [dealA, dealK, dealB, dealV, dealB2];

let roleSeq = 0;
const cookies = new Map();
// Запросы сотрудника id с ролью из over. Ролей у одного человека в тесте несколько, поэтому роль ставится прямо
// перед запросом
function as(id, over = {}) {
  const { kind = 'staff', deal_scope = 'own', pipeline_scope = 'all', rights = [] } = over;
  const role =
    kind === 'owner'
      ? db.prepare("SELECT id FROM roles WHERE kind='owner'").pluck().get()
      : insert(
          `INSERT INTO roles (name,kind,rights_json,deal_scope,pipeline_scope,updated_at) VALUES (?,?,?,?,?,?)`,
          `Роль ${++roleSeq}`,
          kind,
          JSON.stringify(rights),
          deal_scope,
          pipeline_scope,
          nowSec(),
        );
  if (!cookies.has(id)) cookies.set(id, sessionCookie(db, id));
  return (method, path, body) => {
    db.prepare('UPDATE users SET role_id=? WHERE id=?').run(role, id);
    return call(cookies.get(id), method, path, body);
  };
}
const assign = (id, pipelines) => {
  db.prepare('DELETE FROM user_pipelines WHERE user_id=?').run(id);
  for (const p of pipelines) db.prepare('INSERT INTO user_pipelines (user_id,pipeline_id) VALUES (?,?)').run(id, p);
};
const rows = async (who, path) => {
  const answer = await who('GET', path);
  assert.equal(answer.status, 200, `${path}: ${JSON.stringify(answer.body)}`);
  return Array.isArray(answer.body) ? answer.body : answer.body.rows;
};
const sorted = ids => [...ids].sort((a, b) => a - b);
// видимые из набора ids — списком и по одной: ответы обязаны совпасть
async function seen(who, ids, list, one) {
  const listed = (await rows(who, list)).map(row => row.id).filter(id => ids.includes(id));
  const single = [];
  for (const id of ids) {
    const { status } = await who('GET', one(id));
    assert.ok([200, 404].includes(status), `${one(id)}: ${status}`);
    if (status === 200) single.push(id);
  }
  assert.deepEqual(sorted(listed), sorted(single), `${list}: список и записи расходятся`);
  return sorted(listed);
}
const dealIds = async (who, ids = DEALS) => {
  const listed = [];
  for (const p of [P1, P2]) {
    const { status, body } = await who('GET', `/deals?pipeline_id=${p}`);
    // невидимая воронка сделок не отдаёт
    if (status === 200) listed.push(...body.map(row => row.id).filter(id => ids.includes(id)));
    else assert.equal(status, 404);
  }
  const single = [];
  for (const id of ids) if ((await who('GET', `/deals/${id}`)).status === 200) single.push(id);
  assert.deepEqual(sorted(listed), sorted(single), 'сделки: список и карточки расходятся');
  return sorted(listed);
};

test('охват сделок: свои, отдел (отключённые и вышедшие по сроку тоже), все; отдел без отдела — свои', async () => {
  assert.deepEqual(await dealIds(as(A)), [dealA]);
  assert.deepEqual(await dealIds(as(A, { deal_scope: 'group' })), [dealA, dealK]);
  assert.deepEqual(await dealIds(as(V, { deal_scope: 'group' })), [dealV]);
  db.prepare('UPDATE users SET access_until=? WHERE id=?').run(nowSec() - 10, A);
  assert.deepEqual(await dealIds(as(C, { deal_scope: 'group' })), [dealA, dealK]);
  db.prepare('UPDATE users SET access_until=NULL WHERE id=?').run(A);
  assert.deepEqual(await dealIds(as(B)), [dealB, dealB2]);
  assert.deepEqual(await dealIds(as(B, { deal_scope: 'all' })), DEALS);
});

test('назначенные воронки: только их сделки; ничего не назначено — ни одной; с отделом — пересечение', async () => {
  assign(A, [P2]);
  assert.deepEqual(await dealIds(as(A, { deal_scope: 'all', pipeline_scope: 'assigned' })), [dealB2]);
  assert.deepEqual(await dealIds(as(A, { deal_scope: 'group', pipeline_scope: 'assigned' })), []);
  assert.deepEqual(await dealIds(as(V, { deal_scope: 'all', pipeline_scope: 'assigned' })), []);
  assert.deepEqual(await dealIds(as(A, { deal_scope: 'own', pipeline_scope: 'assigned' })), []);
  // гость: воронки всегда назначенные, что бы ни лежало в роли. Вход гостя включается настройкой сервера
  // (TODAY_CRM_GUESTS), здесь она выключена, поэтому гостя проверяют access-stage4 и access.rs (corrupted_roles)
});

test('воронка и этапы: невидимые и несуществующие неразличимы; владелец видит всё', async () => {
  assign(A, [P2]);
  const mine = as(A, { deal_scope: 'all', pipeline_scope: 'assigned' }),
    all = as(A, { kind: 'owner' });
  const seenPipes = async who => (await rows(who, '/pipelines')).map(p => p.id).filter(id => [P1, P2].includes(id));
  assert.deepEqual(await seenPipes(mine), [P2]);
  assert.deepEqual(sorted(await seenPipes(all)), [P1, P2]);
  const stages = (who, p) => who('GET', `/stages?pipeline_id=${p}`);
  const [hidden, missing] = [await stages(mine, P1), await stages(mine, 999999)];
  assert.deepEqual([hidden.status, hidden.body], [missing.status, missing.body]);
  assert.deepEqual(
    (await stages(mine, P2)).body.map(s => s.id),
    [stageOf(P2)],
  );
  assert.deepEqual(
    (await stages(all, P1)).body.map(s => s.id),
    [stageOf(P1)],
  );
  assign(A, []);
  assert.deepEqual(await seenPipes(mine), []);
});

test('user_pipelines: удаление воронки или сотрудника убирает назначение', () => {
  const P3 = pipeline('P3');
  const T = user('t@scope.test', null);
  assign(T, [P3, P2]);
  const left = () => db.prepare('SELECT pipeline_id FROM user_pipelines WHERE user_id=?').pluck().all(T);
  db.prepare('DELETE FROM pipelines WHERE id=?').run(P3);
  assert.deepEqual(left(), [P2]);
  db.prepare('DELETE FROM users WHERE id=?').run(T);
  assert.deepEqual(left(), []);
});

// ── задачи ──
const NOTES = ['see.notes'];
const task = (owner, dealId = null) =>
  insert('INSERT INTO tasks (title,deal_id,owner_id) VALUES (?,?,?)', 'Задача', dealId, owner);
const taskIds = (who, ids) => seen(who, ids, '/tasks?state=all&limit=500', id => `/tasks/${id}/checklist`);

test('задачи «свои»: назначенные мне (и на невидимой сделке) и задачи видимых сделок', async () => {
  const dA = deal(A, P1),
    dB = deal(B, P1),
    dTrash = deal(A, P1);
  const mineOnB = task(A, dB),
    otherOnA = task(B, dA),
    otherOnB = task(B, dB),
    otherLoose = task(B),
    mineLoose = task(A),
    otherOnTrash = task(B, dTrash);
  const all = [mineOnB, otherOnA, otherOnB, otherLoose, mineLoose];
  db.prepare('UPDATE deals SET deleted_at=CURRENT_TIMESTAMP WHERE id=?').run(dTrash);
  const own = as(A, { rights: NOTES });
  assert.deepEqual(await taskIds(own, all), [mineOnB, otherOnA, mineLoose]);
  // задача на сделке в корзине видна только назначенному
  assert.equal((await own('GET', `/tasks/${otherOnTrash}/checklist`)).status, 404);
  assert.equal((await own('GET', '/tasks/999999/checklist')).status, 404);
  assert.deepEqual(await taskIds(as(A, { kind: 'owner' }), all), all);
  assert.deepEqual(await taskIds(as(A, { deal_scope: 'all', rights: NOTES }), all), all);
  // «все» при назначенных воронках: свои и задачи сделок этих воронок
  assign(A, [P2]);
  const otherOnP2 = task(B, deal(B, P2));
  assert.deepEqual(
    await taskIds(as(A, { deal_scope: 'all', pipeline_scope: 'assigned', rights: NOTES }), [...all, otherOnP2]),
    [mineOnB, mineLoose, otherOnP2],
  );
  // без see.notes — только назначенные мне, даже при «все»
  assert.deepEqual(await taskIds(as(A), all), [mineOnB, mineLoose]);
  assert.deepEqual(await taskIds(as(A, { deal_scope: 'all' }), all), [mineOnB, mineLoose]);
  // задача в корзине закрыта и назначенному
  db.prepare('UPDATE tasks SET deleted_at=CURRENT_TIMESTAMP WHERE id=?').run(mineLoose);
  assert.equal((await own('GET', `/tasks/${mineLoose}/checklist`)).status, 404);
});

test('задачи «отдел»: назначенные отделу и задачи видимых сделок; без see.notes — только назначенные мне', async () => {
  const dK = deal(K, P1),
    dB = deal(B, P1);
  const goneOnB = task(K, dB),
    otherOnK = task(B, dK),
    otherOnB = task(B, dB),
    loneLoose = task(V),
    mineOnB = task(A, dB);
  const all = [goneOnB, otherOnK, otherOnB, loneLoose, mineOnB];
  assert.deepEqual(await taskIds(as(A, { deal_scope: 'group', rights: NOTES }), all), [goneOnB, otherOnK, mineOnB]);
  assert.deepEqual(await taskIds(as(A, { deal_scope: 'group' }), all), [mineOnB]);
  // «отдел» без отдела — «свои»
  assert.deepEqual(await taskIds(as(V, { deal_scope: 'group', rights: NOTES }), all), [loneLoose]);
});

// ── контакты и компании ──
test('контакты без «Базы»: свои и связанные с видимыми сделками; сделка в корзине связи не даёт', async () => {
  const contact = owner => insert('INSERT INTO contacts (name,owner_id) VALUES (?,?)', 'Контакт', owner);
  const company = owner => insert('INSERT INTO companies (name,owner_id) VALUES (?,?)', 'Компания', owner);
  const mine = contact(A),
    main = contact(B),
    linked = contact(B),
    foreign = contact(B),
    viaDept = contact(B);
  const coMine = company(A),
    coDeal = company(B),
    coForeign = company(B);
  const dA = deal(A, P1),
    dB = deal(B, P1),
    dK = deal(K, P1);
  db.prepare('UPDATE deals SET contact_id=?,company_id=? WHERE id=?').run(main, coDeal, dA);
  db.prepare('UPDATE deals SET contact_id=?,company_id=? WHERE id=?').run(foreign, coForeign, dB);
  for (const [d, c] of [
    [dA, linked],
    [dB, foreign],
    [dK, viaDept],
  ])
    db.prepare('INSERT INTO deal_contacts (deal_id,contact_id) VALUES (?,?)').run(d, c);
  const contacts = [mine, main, linked, foreign, viaDept],
    companies = [coMine, coDeal, coForeign];
  const own = as(A),
    dept = as(A, { deal_scope: 'group' }),
    base = as(A, { rights: ['section.base'] });
  const check = async (who, kind, ids, expected, what) =>
    assert.deepEqual(await seen(who, ids, `/${kind}?limit=500`, id => `/${kind}/${id}`), expected, what);
  await check(own, 'contacts', contacts, [mine, main, linked], 'свои, контакты');
  await check(own, 'companies', companies, [coMine, coDeal], 'свои, компании');
  await check(dept, 'contacts', contacts, [mine, main, linked, viaDept], 'отдел, контакты');
  await check(base, 'contacts', contacts, contacts, 'База, контакты');
  await check(base, 'companies', companies, companies, 'База, компании');
  // сделка в корзине связи не даёт
  db.prepare('UPDATE deals SET deleted_at=CURRENT_TIMESTAMP WHERE id IN (?,?)').run(dA, dK);
  await check(own, 'contacts', contacts, [mine], 'свои, сделка в корзине');
  await check(own, 'companies', companies, [coMine], 'свои компании, сделка в корзине');
  await check(dept, 'contacts', contacts, [mine], 'отдел, сделка в корзине');
  // контакт в корзине — не найден, но в списке корзины владельцу записи виден
  db.prepare('UPDATE contacts SET deleted_at=CURRENT_TIMESTAMP WHERE id=?').run(mine);
  assert.equal((await own('GET', `/contacts/${mine}`)).status, 404);
  const trash = await as(A, { rights: ['contacts.create', 'contacts.delete'] })('GET', '/trash/entities?kind=contact');
  assert.equal(trash.status, 200);
  assert.ok(JSON.stringify(trash.body).includes(`"id":${mine}`), JSON.stringify(trash.body).slice(0, 300));
});

// ── заявки ──
test('заявки: при назначенных воронках — только их; разобранные — разобравшим из отдела', async () => {
  const lead = (p, status = 'pending', by = null) =>
    insert('INSERT INTO inbox_leads (pipeline_id,title,status,resolved_by) VALUES (?,?,?,?)', p, 'Заявка', status, by);
  const all = [lead(P1), lead(P2), lead(P1, 'rejected', K), lead(P1, 'rejected', B), lead(P2, 'accepted', A)];
  const [new1, new2, byGone, , mine2] = all;
  const check = async (over, expected, what) => {
    const who = as(A, { rights: ['section.inbox'], ...over });
    const found = [];
    for (const p of [P1, P2]) {
      const answer = await who('GET', `/inbox?pipeline_id=${p}&state=all`);
      if (answer.status === 200) found.push(...answer.body.map(l => l.id));
      else assert.equal(answer.status, 400); // невидимая воронка — как несуществующая
    }
    assert.deepEqual(sorted(new Set(found.filter(id => all.includes(id)))), expected, what);
    for (const id of all)
      assert.equal(
        (await who('GET', `/inbox/${id}/communications`)).status,
        expected.includes(id) ? 200 : 404,
        `${what}: заявка ${id}`,
      );
  };
  await check({}, [new1, new2, mine2], 'свои');
  await check({ deal_scope: 'group' }, [new1, new2, byGone, mine2], 'отдел');
  await check({ deal_scope: 'all' }, all, 'все');
  assign(A, [P2]);
  await check({ deal_scope: 'all', pipeline_scope: 'assigned' }, [new2, mine2], 'все, назначенные воронки');
  assign(A, []);
  await check({ deal_scope: 'all', pipeline_scope: 'assigned' }, [], 'ничего не назначено');
});

// ── кого назначать ──
test('ответственный сделки: свои — себя; отдел — включённых своего отдела; все — любого включённого', async () => {
  const edit = { rights: ['deals.edit'] };
  const own = as(A, edit),
    lead = as(A, { ...edit, deal_scope: 'group' }),
    every = as(A, { ...edit, deal_scope: 'all' }),
    lone = as(V, { ...edit, deal_scope: 'group' });
  const SELF = 'Можно назначать только себе',
    DEPT = 'Можно назначать только сотрудникам своего отдела';
  const give = async (who, me, target) => {
    const { status, body } = await who('PATCH', `/deals/${deal(me, P1)}`, { owner_id: target });
    return status === 200 ? 200 : [status, body.error];
  };
  assert.equal(await give(own, A, A), 200);
  assert.deepEqual(await give(own, A, B), [403, SELF]);
  assert.equal(await give(lead, A, C), 200);
  assert.deepEqual(await give(lead, A, B), [403, DEPT]);
  assert.equal(await give(every, A, B), 200);
  assert.equal(await give(every, A, V), 200);
  // отключённый, с вышедшим сроком и несуществующий — отказ при любом охвате
  for (const target of [K, 999999]) {
    assert.notEqual(await give(every, A, target), 200, `все: ${target}`);
    assert.notEqual(await give(lead, A, target), 200, `отдел: ${target}`);
  }
  db.prepare('UPDATE users SET access_until=? WHERE id=?').run(nowSec() - 10, B);
  assert.notEqual(await give(every, A, B), 200);
  db.prepare('UPDATE users SET access_until=NULL WHERE id=?').run(B);
  // «отдел» без отдела — себя
  assert.equal(await give(lone, V, V), 200);
  assert.deepEqual(await give(lone, V, A), [403, SELF]);
});

test('ответственный контакта: с «Базой» — любой включённый, без неё — только я', async () => {
  const give = async (over, target) => {
    const who = as(A, { ...over, rights: ['contacts.create', ...(over.rights ?? [])] });
    const { status } = await who('POST', '/contacts', { name: 'Новый', owner_id: target });
    return status;
  };
  const base = { rights: ['section.base'] };
  assert.equal(await give(base, B), 201);
  assert.ok((await give(base, K)) >= 400);
  assert.equal(await give({}, A), 201);
  assert.equal(await give({ deal_scope: 'all' }, B), 403);
});

test('владелец CRM видит всё, что завели тесты', async () => {
  assert.equal((await call(owner, 'GET', `/deals/${dealB2}`)).status, 200);
});
