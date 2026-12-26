// Перенос прежних прав сотрудника (role, *_access, permissions_json) в роли при запуске: rust/crates/crm-core/src/schema/
// roles.rs. Базу «до ролей» собирает тест, переносит её today-crm-server --schema. Что перенос не меняет доступ живых
// сотрудников, проверяет tests/access-migrate-parity.test.js.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { cookieClient, openServer } from './api-harness.mjs';
import { ALL_RIGHTS, LEGACY_COLUMNS, addLegacyColumns, createDb, hashPassword, upgradedCopy } from './crm-kit.mjs';

// база «до ролей»: прежние столбцы есть, отметки переноса нет
function legacyDb() {
  const db = createDb(':memory:');
  addLegacyColumns(db);
  db.prepare("DELETE FROM app_settings WHERE key='roles_migrated'").run();
  return db;
}
const addUser = (db, email, old = {}) =>
  Number(
    db
      .prepare(
        `INSERT INTO users (name,email,password_hash,role,deal_access,task_access,contact_access,company_access,permissions_json)
         VALUES (@email,@email,'x',@role,@deals,@tasks,@contacts,@companies,@denied)`,
      )
      .run({
        email,
        role: 'member',
        deals: 'all',
        tasks: 'all',
        contacts: 'all',
        companies: 'all',
        ...old,
        denied: JSON.stringify(old.denied ?? {}),
      }).lastInsertRowid,
  );
const roleOf = (db, id) => {
  const role = db.prepare('SELECT r.* FROM roles r JOIN users u ON u.role_id=r.id WHERE u.id=?').get(id);
  return role && { ...role, rights: JSON.parse(role.rights_json) };
};
const legacyLeft = db =>
  db
    .prepare('PRAGMA table_info(users)')
    .all()
    .map(c => c.name)
    .filter(name => LEGACY_COLUMNS.includes(name));

const FULL = [
  'deals.create',
  'deals.edit',
  'deals.delete',
  'deals.export',
  'deals.import',
  'contacts.create',
  'contacts.edit',
  'contacts.delete',
  'contacts.export',
  'contacts.import',
  'tasks.create',
  'tasks.edit',
  'tasks.delete',
  'notes.create',
  'files.upload',
  'see.contact_details',
  'see.files',
  'see.notes',
  'section.base',
  'section.inbox',
  'section.files',
  'reports.day',
  'reports.ceo',
  'reports.rop',
  'reports.compare',
  'reports.control',
  'reports.journal',
];

test('перенос: роли повторяют старые права, столбцы удалены, повторный запуск ничего не меняет', () => {
  const old = legacyDb();
  const admin = addUser(old, 'a@x', { role: 'admin' });
  const full = addUser(old, 'f@x');
  const own = addUser(old, 'o@x', { deals: 'own', tasks: 'own', denied: { deal: { delete: false } } });
  const own2 = addUser(old, 'o2@x', { deals: 'own', tasks: 'own', denied: { deal: { delete: false } } });
  const db = upgradedCopy(old);
  assert.equal(roleOf(db, admin).kind, 'owner');
  assert.deepEqual(roleOf(db, admin).rights, [...ALL_RIGHTS]);
  assert.deepEqual([roleOf(db, full).kind, roleOf(db, full).deal_scope], ['staff', 'all']);
  assert.deepEqual(roleOf(db, full).rights, FULL);
  assert.equal(roleOf(db, own).deal_scope, 'own');
  assert.deepEqual(
    roleOf(db, own).rights,
    FULL.filter(code => !['deals.delete', 'reports.compare'].includes(code)),
  );
  assert.equal(roleOf(db, own).id, roleOf(db, own2).id, 'одинаковые права — одна роль');
  assert.deepEqual([roleOf(db, full).name, roleOf(db, own).name], ['Сотрудник', 'Сотрудник 2']);
  assert.equal(db.prepare("SELECT COUNT(*) n FROM roles WHERE kind='owner'").get().n, 1);
  assert.deepEqual(db.prepare('SELECT builtin FROM roles WHERE builtin IS NOT NULL ORDER BY builtin').pluck().all(), [
    'guest',
    'lead',
    'manager',
    'owner',
  ]);
  assert.equal(db.prepare('SELECT COUNT(*) n FROM users WHERE role_id IS NULL').get().n, 0);
  assert.ok(db.prepare("SELECT 1 FROM app_settings WHERE key='roles_migrated'").get());
  assert.deepEqual(legacyLeft(db), []);
  // повторный запуск — то же состояние
  const state = base => ['roles', 'users'].map(table => base.prepare(`SELECT * FROM ${table} ORDER BY id`).all());
  const again = upgradedCopy(db);
  assert.deepEqual(state(again), state(db));
  for (const base of [old, db, again]) base.close();
});

// [прежние поля, каких прав из полного списка нет, видимость сделок]
const CASES = [
  [{}, [], 'all'],
  [{ tasks: 'own' }, [], 'all'],
  [{ deals: 'own' }, ['reports.compare'], 'own'],
  [{ contacts: 'own' }, ['section.base'], 'all'],
  [{ companies: 'own' }, ['section.base'], 'all'],
  [{ denied: { deal: { create: false } } }, ['deals.create', 'deals.import'], 'all'],
  [{ denied: { deal: { edit: false } } }, ['deals.edit', 'notes.create', 'files.upload'], 'all'],
  // у контактов и компаний одно право на двоих: берётся меньшее
  [{ denied: { contact: { delete: false, edit: false } } }, ['contacts.edit', 'contacts.delete'], 'all'],
  [{ denied: { company: { create: false } } }, ['contacts.create', 'contacts.import'], 'all'],
  [
    {
      deals: 'own',
      tasks: 'own',
      contacts: 'own',
      denied: { deal: { create: false, edit: false }, task: { create: false, edit: false, delete: false } },
    },
    [
      'deals.create',
      'deals.edit',
      'deals.import',
      'notes.create',
      'files.upload',
      'tasks.create',
      'tasks.edit',
      'tasks.delete',
      'section.base',
      'reports.compare',
    ],
    'own',
  ],
];
test('перенос: запреты и видимость «свои» дают точные права, настройки и ключи — никогда', () => {
  const old = legacyDb();
  const ids = CASES.map(([fields], i) => addUser(old, `case${i}@x`, fields));
  const db = upgradedCopy(old);
  CASES.forEach(([fields, missing, scope], i) => {
    const role = roleOf(db, ids[i]);
    const name = JSON.stringify(fields);
    assert.deepEqual(
      role.rights,
      FULL.filter(code => !missing.includes(code)),
      name,
    );
    assert.equal(role.deal_scope, scope, name);
  });
  old.close();
  db.close();
});

test('заготовки ролей: точные права, охваты и тип', () => {
  const db = createDb(':memory:');
  const roles = Object.fromEntries(
    db
      .prepare('SELECT * FROM roles WHERE builtin IS NOT NULL')
      .all()
      .map(role => [role.builtin, role]),
  );
  const lead = [
    'deals.create',
    'deals.edit',
    'deals.delete',
    'contacts.create',
    'contacts.edit',
    'tasks.create',
    'tasks.edit',
    'tasks.delete',
    'notes.create',
    'files.upload',
    'see.contact_details',
    'see.files',
    'see.notes',
    'section.base',
    'section.inbox',
    'section.files',
    'reports.day',
    'reports.ceo',
    'reports.rop',
    'reports.compare',
    'reports.control',
    'reports.journal',
    'settings.pipelines',
    'api.mcp',
  ];
  const notManager = [
    'deals.delete',
    'reports.ceo',
    'reports.rop',
    'reports.compare',
    'reports.control',
    'settings.pipelines',
  ];
  const expected = {
    owner: ['Администратор', 'owner', 'all', 'all', ALL_RIGHTS],
    lead: ['Руководитель отдела', 'staff', 'group', 'all', lead],
    manager: ['Менеджер', 'staff', 'own', 'all', lead.filter(code => !notManager.includes(code))],
    guest: ['Гость', 'guest', 'all', 'assigned', []],
  };
  assert.deepEqual(Object.keys(roles).sort(), Object.keys(expected).sort());
  for (const [builtin, [name, kind, deals, pipelines, rights]] of Object.entries(expected)) {
    const role = roles[builtin];
    assert.deepEqual([role.name, role.kind, role.deal_scope, role.pipeline_scope], [name, kind, deals, pipelines]);
    assert.deepEqual(JSON.parse(role.rights_json).sort(), [...rights].sort(), builtin);
  }
  db.close();
});

// «Журнал действий» менеджеру по умолчанию — заведённой базе один раз, снятое не возвращается
test('«Журнал действий» готовой роли «Менеджер» добавляется один раз', () => {
  const rights = db =>
    JSON.parse(db.prepare("SELECT rights_json FROM roles WHERE builtin='manager'").get().rights_json);
  const removeJournal = db =>
    db
      .prepare("UPDATE roles SET rights_json=? WHERE builtin='manager'")
      .run(JSON.stringify(rights(db).filter(code => code !== 'reports.journal')));
  const db = createDb(':memory:');
  // база до правки: у менеджера нет журнала, отметки нет
  const added = upgradedCopy(db, copy => {
    removeJournal(copy);
    copy.prepare("DELETE FROM app_settings WHERE key='manager_journal_granted'").run();
  });
  assert.ok(rights(added).includes('reports.journal'), 'право добавлено');
  const again = upgradedCopy(added, removeJournal);
  assert.ok(!rights(again).includes('reports.journal'), 'снятое администратором не возвращается');
  for (const base of [db, added, again]) base.close();
});

test('база с ролями и прежними столбцами: сервер запускается, столбцы удалены, входы работают', async () => {
  const { db, base, close } = await openServer('roles-old', {}, path => {
    const old = createDb(path);
    addLegacyColumns(old);
    const add = old.prepare(
      'INSERT INTO users (name,email,password_hash,role,role_id) SELECT ?,?,?,?,id FROM roles WHERE builtin=?',
    );
    add.run('A', 'a@example.test', hashPassword('passphrase-for-tests'), 'admin', 'owner');
    add.run('M', 'm@example.test', hashPassword('member-password'), 'member', 'manager');
    old.close();
  });
  try {
    assert.deepEqual(legacyLeft(db), []);
    const kinds = [];
    for (const [email, password] of [
      ['m@example.test', 'member-password'],
      ['a@example.test', 'passphrase-for-tests'],
    ]) {
      const client = cookieClient(base);
      await client('/login', 'POST', { email, password });
      kinds.push((await client('/me')).role_kind);
      if (kinds.at(-1) === 'owner')
        await client(
          '/users',
          'POST',
          { name: 'N', email: 'n@example.test', password: 'member-password', role_id: 1 },
          201,
        );
    }
    assert.deepEqual(kinds, ['staff', 'owner']);
  } finally {
    await close();
  }
});

test('первая настройка и создание сотрудника выдают роль', async () => {
  const { db, base, close } = await openServer('roles');
  const client = cookieClient(base);
  const post = (path, body, status) => client(path, 'POST', body, status);
  try {
    assert.equal(db.prepare('SELECT COUNT(*) n FROM users').get().n, 0);
    // почта с пробелами и заглавными: запись и поиск владельца нормализуют её одинаково
    const setup = await post('/setup', { name: 'A', email: ' A@Example.Test ', password: 'passphrase-for-tests' }, 200);
    // ответ первой настройки — без прежнего поля role, с правами владельца, как у входа: экран сразу
    // показывает все настройки, перезагрузка не нужна
    assert.equal('role' in setup, false);
    assert.equal(setup.id, 1);
    assert.equal(setup.email, 'a@example.test');
    assert.equal('password_hash' in setup, false);
    assert.equal(setup.role_kind, 'owner');
    assert.ok(setup.rights.includes('settings.maintenance'));
    const me = await client('/me');
    assert.deepEqual(setup.rights, me.rights);
    assert.equal(setup.role_id, me.role_id);
    // роль задаётся номером, старые поля прав не принимаются
    const person = { name: 'M', email: 'm@example.test', password: 'passphrase-for-tests' };
    await post('/users', { ...person, deal_access: 'own' }, 400);
    const builtin = kind => db.prepare('SELECT id FROM roles WHERE builtin=?').get(kind).id;
    const m = await post('/users', { ...person, role_id: builtin('manager') }, 201);
    const m2 = await post('/users', { ...person, email: 'm2@example.test', role_id: builtin('manager') }, 201);
    const admin = await post('/users', { ...person, email: 'b@example.test', role_id: builtin('owner') }, 201);
    assert.deepEqual(
      [1, m.id, admin.id].map(id => roleOf(db, id).kind),
      ['owner', 'staff', 'owner'],
    );
    assert.equal(roleOf(db, m.id).id, roleOf(db, m2.id).id);
    assert.equal(db.prepare('SELECT COUNT(*) n FROM users WHERE role_id IS NULL').get().n, 0);
  } finally {
    await close();
  }
});

test('удаление столбцов не прошло — запуск идёт дальше, столбцы на месте, причина в журнале', () => {
  const old = createDb(':memory:');
  const db = upgradedCopy(old, copy => {
    addLegacyColumns(copy);
    // чужой индекс на прежнем столбце: SQLite не удаляет столбец с индексом
    copy.exec('CREATE INDEX idx_users_deal_access ON users(deal_access)');
  });
  assert.deepEqual(legacyLeft(db), LEGACY_COLUMNS, 'удаление откатилось целиком');
  assert.ok(db.prepare("SELECT 1 FROM roles WHERE builtin='owner'").get(), 'запуск дошёл до конца');
  assert.match(db.notes, /прежние столбцы прав не удалены: .*deal_access/i);
  old.close();
  db.close();
});

test('сотрудник без роли — столбцы не удаляются, роль по пустым полям не выдаётся, запуск пишет причину', () => {
  const bare = "INSERT INTO users (name,email,password_hash) VALUES ('Н','bare@x','x')";
  const old = createDb(':memory:');
  // отметка переноса стоит: сотрудник без роли так и остаётся без роли
  const marked = upgradedCopy(old, copy => {
    addLegacyColumns(copy);
    copy.exec(bare);
  });
  assert.deepEqual(legacyLeft(marked), LEGACY_COLUMNS);
  assert.match(marked.notes, /прежние столбцы прав не удалены: у сотрудников нет роли \(1\)/i);
  // отметки нет, но нет и прежних столбцов: права взять неоткуда
  const unmarked = upgradedCopy(old, copy => {
    copy.exec(bare);
    copy.prepare("DELETE FROM app_settings WHERE key='roles_migrated'").run();
  });
  assert.deepEqual(legacyLeft(unmarked), []);
  for (const db of [marked, unmarked]) assert.equal(db.prepare('SELECT role_id FROM users').pluck().get(), null);
  for (const db of [old, marked, unmarked]) db.close();
});
