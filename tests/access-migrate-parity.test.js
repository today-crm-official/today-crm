// Сторож 5: после переноса нынешние сотрудники видят и умеют то же, что до него.
// База в прежнем состоянии: сотрудники только со старыми столбцами (role, *_access, permissions_json), отметки переноса
// нет. Ожидание «как раньше» считают прежние правила коммита 1273c7e (ownDeals, ownTasks, ownContacts, ownCompanies,
// allowed), перенесённые сюда. Потом — перенос, как при запуске (today-crm-server --schema), и ответы по HTTP: номера
// видимых сделок, задач, контактов и компаний в списках и 403 или нет на создание, правку, удаление и выгрузку.
// Все отличия перечислены в тесте: любое другое — незамеченная потеря или расширение доступа.
import { test, after } from 'node:test';
import assert from 'node:assert/strict';
import { join } from 'node:path';
import { openServer } from './api-harness.mjs';
import { addLegacyColumns, createDb, sessionCookie } from './crm-kit.mjs';

const { db, base, dir, close } = await openServer('parity');
after(close);

// --- прежние правила (1273c7e) ---
const admin = u => u.role === 'admin';
const perms = u => JSON.parse(u.permissions_json || '{}');
const oldAllowed = (u, entity, action) => admin(u) || perms(u)?.[entity]?.[action] !== false;
const oldDeal = (u, d) => admin(u) || u.deal_access !== 'own' || d.owner_id === u.id;
const oldContact = (u, c) => admin(u) || u.contact_access !== 'own' || c.owner_id === u.id;
const oldCompany = (u, c) => admin(u) || u.company_access !== 'own' || c.owner_id === u.id;
// список задач: ownTasks — только свои; ownDeals — без сделки или на своей сделке; контакт и компания задачи видны
const oldTask = (u, t, rows) =>
  (admin(u) || u.task_access !== 'own' || t.owner_id === u.id) &&
  (!t.deal_id || admin(u) || u.deal_access !== 'own' || rows.deals.get(t.deal_id).owner_id === u.id) &&
  (!t.contact_id || oldContact(u, rows.contacts.get(t.contact_id))) &&
  (!t.company_id || oldCompany(u, rows.companies.get(t.company_id)));

// --- база «до переноса» ---
const stage = db.prepare("SELECT id,pipeline_id FROM stages WHERE kind='active' ORDER BY sort_order,id LIMIT 1").get();
const OLD_USERS = [
  { name: 'Администратор', role: 'admin', deal: 'all', task: 'all', contact: 'all', company: 'all', perms: {} },
  { name: 'Всё', role: 'member', deal: 'all', task: 'all', contact: 'all', company: 'all', perms: {} },
  {
    name: 'Свои',
    role: 'member',
    deal: 'own',
    task: 'own',
    contact: 'all',
    company: 'all',
    perms: { deal: { delete: false }, task: { edit: false }, contact: { export: false } },
  },
  // расхождения со сухим прогоном: задачи уже, компании — только свои, права контакта и компании различаются
  {
    name: 'Смешанный',
    role: 'member',
    deal: 'own',
    task: 'all',
    contact: 'own',
    company: 'all',
    perms: { contact: { edit: false } },
  },
  // задачи шире: свои задачи при всех сделках → видны все задачи
  { name: 'Задачи свои', role: 'member', deal: 'all', task: 'own', contact: 'all', company: 'all', perms: {} },
];
// прежние столбцы прав: новая база их не создаёт, база прошлой версии их несёт
addLegacyColumns(db);
const addUser = db.prepare(
  'INSERT INTO users (name,email,password_hash,role,deal_access,task_access,contact_access,company_access,permissions_json) VALUES (?,?,?,?,?,?,?,?,?)',
);
const users = OLD_USERS.map((u, i) => {
  const id = Number(
    addUser.run(
      u.name,
      `parity${i}@example.test`,
      'x',
      u.role,
      u.deal,
      u.task,
      u.contact,
      u.company,
      JSON.stringify(u.perms),
    ).lastInsertRowid,
  );
  return db.prepare('SELECT * FROM users WHERE id=?').get(id);
});
// у каждого — сделка, контакт, компания и задачи: на своей сделке, без связей, на своём контакте, на своей компании;
// плюс задачи на чужих сделках и контактах (так бывает после смены ответственного)
const ids = { deals: {}, contacts: {}, companies: {}, tasks: {} };
const due = new Date(Date.now() + 86400000).toISOString();
const task = db.prepare(
  'INSERT INTO tasks (title,owner_id,created_by,due_at,deal_id,contact_id,company_id) VALUES (?,?,?,?,?,?,?)',
);
for (const u of users) {
  ids.deals[u.id] = Number(
    db.prepare('INSERT INTO deals (name,stage_id,owner_id) VALUES (?,?,?)').run(`Сделка ${u.name}`, stage.id, u.id)
      .lastInsertRowid,
  );
  ids.contacts[u.id] = Number(
    db.prepare('INSERT INTO contacts (name,owner_id) VALUES (?,?)').run(`Контакт ${u.name}`, u.id).lastInsertRowid,
  );
  ids.companies[u.id] = Number(
    db.prepare('INSERT INTO companies (name,owner_id) VALUES (?,?)').run(`Компания ${u.name}`, u.id).lastInsertRowid,
  );
  ids.tasks[u.id] = Number(task.run('на своей сделке', u.id, u.id, due, ids.deals[u.id], null, null).lastInsertRowid);
  task.run('без связей', u.id, u.id, due, null, null, null);
  task.run('на своём контакте', u.id, u.id, due, null, ids.contacts[u.id], null);
  task.run('на своей компании', u.id, u.id, due, null, null, ids.companies[u.id]);
}
for (const u of users)
  for (const v of users)
    if (u.id !== v.id) {
      task.run('на чужой сделке', u.id, v.id, due, ids.deals[v.id], null, null);
      task.run('на чужом контакте', u.id, v.id, due, null, ids.contacts[v.id], null);
    }
// отметки переноса нет, ролей у сотрудников нет — как в базе прошлой версии
db.prepare("DELETE FROM app_settings WHERE key='roles_migrated'").run();
assert.equal(db.prepare('SELECT COUNT(*) n FROM users WHERE role_id IS NOT NULL').get().n, 0);

const rows = {
  deals: new Map(
    db
      .prepare('SELECT id,owner_id FROM deals')
      .all()
      .map(r => [r.id, r]),
  ),
  contacts: new Map(
    db
      .prepare('SELECT id,owner_id FROM contacts')
      .all()
      .map(r => [r.id, r]),
  ),
  companies: new Map(
    db
      .prepare('SELECT id,owner_id FROM companies')
      .all()
      .map(r => [r.id, r]),
  ),
  tasks: db.prepare('SELECT id,owner_id,deal_id,contact_id,company_id FROM tasks').all(),
};
const sorted = list => [...list].sort((a, b) => a - b);
// ожидание по прежним правилам: видимые номера и «можно» на каждое действие
const ACTIONS = [
  ['deal', 'create'],
  ['deal', 'edit'],
  ['deal', 'delete'],
  ['deal', 'export'],
  ['contact', 'create'],
  ['contact', 'edit'],
  ['contact', 'delete'],
  ['contact', 'export'],
  ['company', 'create'],
  ['company', 'edit'],
  ['company', 'delete'],
  ['company', 'export'],
  ['task', 'create'],
  ['task', 'edit'],
  ['task', 'delete'],
];
const expected = u => ({
  deals: sorted([...rows.deals.values()].filter(d => oldDeal(u, d)).map(d => d.id)),
  tasks: sorted(rows.tasks.filter(t => oldTask(u, t, rows)).map(t => t.id)),
  contacts: sorted([...rows.contacts.values()].filter(c => oldContact(u, c)).map(c => c.id)),
  companies: sorted([...rows.companies.values()].filter(c => oldCompany(u, c)).map(c => c.id)),
  can: Object.fromEntries(ACTIONS.map(([e, a]) => [`${e}.${a}`, oldAllowed(u, e, a)])),
});
const before = new Map(users.map(u => [u.id, expected(u)]));

// --- перенос, как при запуске новой версии; после него запуск удаляет прежние столбцы ---
createDb(join(dir, 'crm.db')).close();
assert.ok(
  !db
    .prepare('PRAGMA table_info(users)')
    .all()
    .some(c => c.name === 'role'),
);

const call = async (cookie, method, path, body) => {
  const response = await fetch(base + path, {
    method,
    headers: { 'Content-Type': 'application/json', Cookie: cookie },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const text = await response.text();
  let json = null;
  try {
    json = JSON.parse(text);
  } catch {
    // выгрузка — CSV
  }
  return { status: response.status, json, text };
};
const listIds = async (cookie, path) => {
  const r = await call(cookie, 'GET', path);
  assert.equal(r.status, 200, `${path}: ${r.status} ${r.text.slice(0, 200)}`);
  return sorted(r.json.map(item => item.id));
};
// действие запрошено так, чтобы ничего не изменить: с правом — 400 или 404 от проверки данных, без права — 403
const probe = (u, key) => {
  const [entity, action] = key.split('.');
  const own = {
    deal: ids.deals[u.id],
    contact: ids.contacts[u.id],
    company: ids.companies[u.id],
    task: ids.tasks[u.id],
  };
  const plural = { deal: 'deals', contact: 'contacts', company: 'companies', task: 'tasks' }[entity];
  if (action === 'create') return ['POST', `/${plural}`, entity === 'company' ? { name: '' } : { owner_id: 999999 }];
  if (action === 'edit')
    return ['PATCH', `/${plural}/${own[entity]}`, entity === 'deal' ? { stage_id: 999999 } : { owner_id: 999999 }];
  if (action === 'delete')
    return entity === 'deal' ? ['DELETE', `/deals/${own.deal}`, {}] : ['DELETE', `/${plural}/999999`, undefined];
  return ['GET', `/export/${plural}.csv`, undefined];
};
const actual = async u => {
  const cookie = sessionCookie(db, u.id);
  const can = {};
  for (const [entity, action] of ACTIONS) {
    const [method, path, body] = probe(u, `${entity}.${action}`);
    const r = await call(cookie, method, path, body);
    assert.ok(![401, 500].includes(r.status), `${u.name}: ${method} ${path} → ${r.status} ${r.text.slice(0, 200)}`);
    if (r.status === 200 || r.status === 201)
      assert.equal(method, 'GET', `${u.name}: ${method} ${path} что-то изменил`);
    can[`${entity}.${action}`] = r.status !== 403;
  }
  return {
    deals: await listIds(cookie, `/deals?pipeline_id=${stage.pipeline_id}&limit=3000`),
    tasks: await listIds(cookie, '/tasks?limit=3000'),
    contacts: await listIds(cookie, '/contacts?limit=500'),
    companies: await listIds(cookie, '/companies?limit=500'),
    can,
  };
};

test('перенос прав: каждый сотрудник видит и умеет то же, что до переноса, кроме известных отличий', async () => {
  const changed = [];
  for (const u of users) {
    const was = before.get(u.id);
    const now = await actual(u);
    for (const key of ['deals', 'tasks', 'contacts', 'companies'])
      if (JSON.stringify(was[key]) !== JSON.stringify(now[key])) changed.push(`${u.name}: ${key}`);
    for (const key of Object.keys(was.can)) if (was.can[key] !== now.can[key]) changed.push(`${u.name}: ${key}`);
  }
  // Задачи теперь видны по сделкам, а не отдельной настройкой. Без раздела «База» компании видны свои и связанные с
  // видимыми сделками. У контактов и компаний одно право на двоих: берётся меньшее. Других отличий нет
  assert.deepEqual(changed.sort(), [
    'Задачи свои: tasks',
    'Свои: company.export',
    'Свои: tasks',
    'Смешанный: companies',
    'Смешанный: company.edit',
    'Смешанный: tasks',
  ]);
});

test('перенос прав: администратор видит всё, что засеяно', async () => {
  const now = await actual(users[0]);
  assert.equal(now.deals.length, users.length);
  assert.equal(now.contacts.length, users.length);
  assert.equal(now.companies.length, users.length);
  assert.equal(now.tasks.length, rows.tasks.length);
  assert.ok(Object.values(now.can).every(Boolean));
});
