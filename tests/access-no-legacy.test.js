// Прежние поля прав (users.role, *_access, permissions_json) сервер не читает и не пишет: они есть только в старой базе,
// и знает о них один перенос при запуске (rust/crates/crm-core/src/schema/roles.rs)
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { startServer } from './access-helpers.mjs';
import { newKeyToken, sha256, keyPrefix } from './crm-kit.mjs';

test('прежние столбцы прав знает только подготовка базы', () => {
  // сотрудники: запрос с прежним полем получает отказ «Права задаёт роль»
  const REFUSES = 'auth/manage/users.rs';
  const found = [];
  for (const crate of ['crm-core', 'crm-server']) {
    const root = fileURLToPath(new URL(`../rust/crates/${crate}/src/`, import.meta.url));
    for (const name of readdirSync(root, { recursive: true })) {
      if (!name.endsWith('.rs') || name.startsWith('schema') || name === REFUSES) continue;
      const text = readFileSync(root + name, 'utf8');
      for (const [word] of text.matchAll(/\b(?:(?:deal|task|contact|company)_access|permissions_json)\b/g))
        found.push(`${crate}/src/${name}: ${word}`);
    }
  }
  assert.deepEqual(found, []);
});

const F = await startServer('no-legacy');
const LEGACY_KEYS = ['role', 'deal_access', 'task_access', 'contact_access', 'company_access', 'permissions'];
const ME_KEYS = [
  'id',
  'name',
  'email',
  'rights',
  'role_id',
  'role_name',
  'role_kind',
  'group_id',
  'deal_scope',
  'pipeline_scope',
  'pipeline_ids',
  'access_until',
  'lang',
  'theme',
  'skin',
  'ping_days',
  // кнопки звонков и переписки
  'comms',
  // раздел «Диалоги»: подключён мессенджер и переписка видна (rust/crates/crm-core/src/comms)
  'chats',
].sort();

test('/api/me без прежних полей', async () => {
  const role = await F.newRole({ name: 'Без прежних полей', rights: ['deals.create'], deal_scope: 'own' });
  const staff = await F.newUser(role.id);
  const login = await F.call('', 'POST', '/login', { email: staff.email, password: 'member-password' });
  assert.equal(login.status, 200);
  const adminLogin = await F.call('', 'POST', '/login', {
    email: 'admin@example.test',
    password: 'passphrase-for-tests',
  });
  assert.equal(adminLogin.status, 200);
  for (const [who, cookie, entry] of [
    ['администратор', F.owner, adminLogin.body],
    ['сотрудник', login.cookie, login.body],
  ]) {
    const me = (await F.call(cookie, 'GET', '/me')).body;
    for (const [where, body] of [
      ['/api/me', me],
      ['вход', entry],
    ]) {
      for (const key of LEGACY_KEYS) assert.ok(!Object.hasOwn(body, key), `${who}, ${where}: поле ${key}`);
      assert.deepEqual(Object.keys(body).sort(), ME_KEYS, `${who}, ${where}`);
    }
  }
  const me = (await F.call(login.cookie, 'GET', '/me')).body;
  assert.deepEqual([me.role_kind, me.deal_scope, me.rights], ['staff', 'own', ['deals.create']]);
  assert.equal((await F.call(F.owner, 'GET', '/me')).body.role_kind, 'owner');
  // список сотрудников: роль — номером, названием и видом, без прежнего role
  const users = (await F.call(F.owner, 'GET', '/users')).body;
  assert.ok(users.length >= 2);
  for (const user of users) for (const key of LEGACY_KEYS) assert.ok(!Object.hasOwn(user, key), `/api/users: ${key}`);
  assert.equal(users.find(u => u.id === staff.id).role_kind, 'staff');
});

test('прежних столбцов прав у users нет', () => {
  // ответ /api/setup без role проверяет tests/access-migrate.test.js; здесь — сама таблица после первой настройки
  const columns = F.db
    .prepare('PRAGMA table_info(users)')
    .all()
    .map(c => c.name);
  for (const column of ['role', 'deal_access', 'task_access', 'contact_access', 'company_access', 'permissions_json'])
    assert.ok(!columns.includes(column), column);
});

test('API v4: is_admin по роли', async () => {
  const token = newKeyToken();
  F.db
    .prepare('INSERT INTO api_keys (name,token_hash,prefix,scopes_json,user_id) VALUES (?,?,?,?,?)')
    .run('отчёты', sha256(token), keyPrefix(token), '["crm:read"]', null);
  const v4 = async path => {
    const r = await fetch(F.base + path, { headers: { Authorization: `Bearer ${token}` } });
    assert.equal(r.status, 200, path);
    return r.json();
  };
  const staff = await F.newUser((await F.newRole({ name: 'Для v4', rights: ['deals.create'] })).id);
  const ownerId = F.db.prepare("SELECT id FROM users WHERE email='admin@example.test'").get().id;
  const isAdmin = async id => (await v4(`/v4/users/${id}`)).rights.is_admin;
  const listed = async id => (await v4('/v4/users?limit=250'))._embedded.users.find(u => u.id === id).rights.is_admin;
  assert.equal(await isAdmin(ownerId), true);
  assert.equal(await listed(ownerId), true);
  assert.equal(await isAdmin(staff.id), false);
  assert.equal(await listed(staff.id), false);
});

test('напоминание «Поддержать проект» и цифра «Обновлений» — по роли, без прежнего role', async () => {
  const staff = await F.newUser((await F.newRole({ name: 'Без настроек', rights: ['deals.create'] })).id);
  const cookie = await F.login(staff.email);
  // установка — неделю с лишним назад: у администратора срок напоминания наступил
  F.db.prepare("UPDATE users SET created_at=datetime('now','-8 days')").run();
  assert.equal((await F.call(F.owner, 'GET', '/me/donate-reminder')).body.due, true);
  assert.deepEqual((await F.call(cookie, 'GET', '/me/donate-reminder')).body, { due: false });
  assert.deepEqual((await F.call(cookie, 'GET', '/updates/badge')).body, { due: false });
});
