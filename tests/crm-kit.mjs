/* global process, URL, Buffer */
// Общие средства тестов рядом с сервером на Rust: где программа, как открыть базу мимо сервера, роли по прежним
// правам, ключи API и пароли в том виде, в каком их хранит база.
import { spawnSync } from 'node:child_process';
import { createHash, createHmac, randomBytes, scryptSync, timingSafeEqual } from 'node:crypto';
import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import Database from '../scripts/lib/sqlite.mjs';
import { phoneKeys, registerDuplicateFunctions } from '../scripts/lib/duplicate-keys.mjs';

export { Database };

const fixture = name =>
  JSON.parse(readFileSync(new URL(`../rust/crates/crm-core/fixtures/${name}`, import.meta.url), 'utf8'));

// ── программа сервера ──
const BUILT = fileURLToPath(new URL('../rust/target/release/today-crm-server', import.meta.url));
const quote = text => `'${String(text).replaceAll("'", "'\\''")}'`;
// Команда оболочки, которой поднимается сервер тестов. TODAY_CRM_TEST_SERVER — своя программа или команда
export function serverCommand(built = BUILT) {
  if (process.env.TODAY_CRM_TEST_SERVER) return process.env.TODAY_CRM_TEST_SERVER;
  if (!existsSync(built))
    throw new Error(
      `Нет программы сервера CRM: ${built}\nСоберите её: (cd rust && cargo build --release -p crm-server)\n` +
        'или укажите свою в TODAY_CRM_TEST_SERVER',
    );
  return quote(built);
}
// служебный вызов программы: serverRun(['--schema', путь]) → { status, stdout, stderr }
export const serverRun = (args, options = {}) =>
  spawnSync([serverCommand(), ...args.map(quote)].join(' '), { shell: true, encoding: 'utf8', ...options });

// ── база ──
let actor = null;
// от чьего имени триггеры пишут историю при записи мимо сервера: номер сотрудника или null
export const actAs = id => (actor = id ?? null);
// функции SQL, которые зовут триггеры базы: соединению теста нужны свои
export function registerFunctions(db) {
  registerDuplicateFunctions(db);
  db.function('crm_actor', () => actor);
  db.function('crm_quiet', () => 0);
  db.function('ru_lower', { deterministic: true }, raw => String(raw ?? '').toLocaleLowerCase('ru-RU'));
  return db;
}
// файл базы, который исчезнет вместе с процессом теста
function scratchPath() {
  const dir = mkdtempSync(join(tmpdir(), 'today-crm-db-'));
  process.once('exit', () => rmSync(dir, { recursive: true, force: true }));
  return join(dir, 'crm.db');
}
// часть схемы сервера: SQL из rust/crates/crm-core/src/schema. base — таблицы первых версий CRM, старая база начинается
// с них
export const schemaPart = name =>
  readFileSync(new URL(`../rust/crates/crm-core/src/schema/${name}.sql`, import.meta.url), 'utf8');
// Схему создаёт и обновляет сама программа: второй копии схемы в тестах нет. Что она сказала — в db.notes.
// ':memory:' — временный файл: программа базу в памяти теста не увидит
export function createDb(file) {
  const path = file === ':memory:' ? scratchPath() : file;
  const made = serverRun(['--schema', path]);
  if (made.status !== 0) throw new Error(`База не подготовлена: ${path}\n${made.stdout}${made.stderr}`);
  const db = new Database(path, { fileMustExist: true });
  db.pragma('foreign_keys = ON');
  return Object.assign(registerFunctions(db), { notes: made.stdout });
}
// Копия базы после запуска новой версии CRM. change(копия) — что испортить до запуска; сама база не меняется
export function upgradedCopy(db, change) {
  const path = scratchPath();
  db.prepare('VACUUM INTO ?').run(path);
  if (change) {
    const copy = registerFunctions(new Database(path));
    change(copy);
    copy.close();
  }
  return createDb(path);
}

// ── права ──
// каталог прав и заготовки ролей — те же файлы, по которым собран сервер
const catalog = fixture('rights.json');
export const ALL_RIGHTS = catalog.map(([code]) => code);
export const guestAllowed = code => catalog.some(([known, guest]) => known === code && guest);
export const TEMPLATES = fixture('roles.json');

// инструменты MCP с маршрутами и правами — каталог, собранный в сервер: [{ schema, routes, rights, write }]
export const mcpCatalog = () =>
  JSON.parse(readFileSync(new URL('../rust/crates/crm-server/src/mcp/catalog.json', import.meta.url), 'utf8'));

// Объявления прав у маршрутов — снимок tests/access-declarations.json. Что сервер отвечает именно так, проверяет
// tests/access-declarations.test.js. access: { type, codes, personal?, reason? }, у ключа API codes — область,
// keyRights — права, которые нужны личному ключу
export function declaredRoutes() {
  const read = path => JSON.parse(readFileSync(new URL(path, import.meta.url), 'utf8'));
  const keyRights = read('../rust/crates/crm-core/fixtures/key-rules.json');
  return read('./access-declarations.json').map(line => {
    const [route, rule] = line.split(' → ');
    const [method, path] = route.split(' ');
    const [type, ...tail] = rule.split(' ');
    if (type === 'open') return { method, path, access: { type, codes: [], reason: tail.join(' ') } };
    if (type === 'signed') return { method, path, access: { type, codes: [], personal: tail[0] === 'личное' } };
    return { method, path, access: { type, codes: tail }, ...(type === 'key' ? { keyRights: keyRights[route] } : {}) };
  });
}

// вход сотрудника мимо страницы входа: строка сеанса в базе → заголовок Cookie
export function sessionCookie(db, userId) {
  const token = randomBytes(32).toString('hex');
  db.prepare('INSERT INTO sessions (token_hash,user_id,expires_at) VALUES (?,?,?)').run(
    sha256(token),
    userId,
    Date.now() + 6e5,
  );
  return `today_session=${token}`;
}

// прежние столбцы прав сотрудника: новая база их не создаёт, база до ролей их несёт
export const LEGACY_COLUMNS = [
  'role',
  'deal_access',
  'task_access',
  'contact_access',
  'company_access',
  'permissions_json',
];
export function addLegacyColumns(db) {
  db.exec("ALTER TABLE users ADD COLUMN role TEXT NOT NULL DEFAULT 'member' CHECK(role IN ('admin','member'))");
  for (const name of LEGACY_COLUMNS.slice(1, -1))
    db.exec(`ALTER TABLE users ADD COLUMN ${name} TEXT NOT NULL DEFAULT 'all' CHECK(${name} IN ('all','own'))`);
  db.exec("ALTER TABLE users ADD COLUMN permissions_json TEXT NOT NULL DEFAULT '{}'");
}

const nextRoleId = `SELECT 1+max(coalesce((SELECT max(id) FROM roles),0),
  coalesce((SELECT max(target_id) FROM access_activity WHERE target_type='role'),0))`;
// обычная роль с такими правами и охватом сделок: готовая «Сотрудник…» или новая
export function roleForRights(db, rights, dealScope) {
  const ordered = ALL_RIGHTS.filter(code => rights.includes(code));
  const json = JSON.stringify(ordered);
  const found = db
    .prepare(
      `SELECT id FROM roles WHERE kind='staff' AND builtin IS NULL AND deal_scope=? AND pipeline_scope='all'
        AND rights_json=?`,
    )
    .pluck()
    .get(dealScope, json);
  if (found) return found;
  const names = db.prepare('SELECT name FROM roles').pluck().all();
  let name = 'Сотрудник';
  for (let n = 2; names.includes(name); n++) name = `Сотрудник ${n}`;
  return Number(
    db
      .prepare(
        `INSERT INTO roles (id,name,kind,rights_json,deal_scope,pipeline_scope,updated_at)
          VALUES ((${nextRoleId}),?,'staff',?,?,'all',?)`,
      )
      .run(name, json, dealScope, Date.now()).lastInsertRowid,
  );
}
// Права по прежним полям сотрудника (role, *_access, permissions_json): многие тесты описывают людей так. Сам перенос
// старой базы — rust/crates/crm-core/src/schema/roles.rs, его проверяет access-migrate.test.js
export function oldToRights(user) {
  const { deal_access: deals = 'all', contact_access: contacts = 'all', company_access: companies = 'all' } = user;
  if (user.role === 'admin') return { rights: [...ALL_RIGHTS], dealScope: 'all' };
  const denied = JSON.parse(user.permissions_json || '{}');
  const may = (entity, action) => denied[entity]?.[action] !== false;
  const both = action => may('contact', action) && may('company', action);
  const has = code => {
    const [section, action] = code.split('.');
    if (code === 'deals.import') return may('deal', 'create');
    if (code === 'contacts.import') return both('create');
    if (code === 'notes.create' || code === 'files.upload') return may('deal', 'edit');
    if (code === 'section.base') return contacts === 'all' && companies === 'all';
    if (code === 'reports.compare') return deals !== 'own';
    if (section === 'deals') return may('deal', action);
    if (section === 'tasks') return may('task', action);
    if (section === 'contacts') return both(action);
    return ['see', 'section', 'reports'].includes(section);
  };
  return { rights: ALL_RIGHTS.filter(has), dealScope: deals === 'own' ? 'own' : 'all' };
}
export function roleForOld(db, user) {
  if (user.role === 'admin') return db.prepare("SELECT id FROM roles WHERE kind='owner'").pluck().get();
  if (user.role !== 'member') throw new Error('У сотрудника нет прежнего поля role (admin или member)');
  const { rights, dealScope } = oldToRights(user);
  return roleForRights(db, rights, dealScope);
}

// Выгрузка CRM обратно в строки: все ячейки в кавычках, кавычка внутри удвоена, строки через CRLF. Загрузку таблиц
// разбирает сервер (rust/crates/crm-core/src/records/csv.rs)
export const readCsv = text =>
  text
    .replace(/^\uFEFF/, '')
    .split(/\r\n(?=(?:[^"]*"[^"]*")*[^"]*$)/)
    .filter(Boolean)
    .map(line =>
      [...line.matchAll(/(?:^|,)(?:"((?:[^"]|"")*)"|([^",]*))/g)].map(m => (m[1] ?? m[2]).replaceAll('""', '"')),
    );

// ── ключи и пароли ──
export const sha256 = value => createHash('sha256').update(value).digest('hex');
export const newKeyToken = () => 'tcrm_' + randomBytes(32).toString('base64url');
export const keyPrefix = token => token.slice(0, 13);
// личный ключ сотрудника мимо сервера: заголовок входа. Роли нужно право api.personal (kind 'personal') или api.mcp ('mcp')
export function personalKey(db, userId, kind = 'personal') {
  const token = newKeyToken();
  db.prepare("INSERT INTO api_keys (name,prefix,token_hash,scopes_json,user_id,kind) VALUES (?,?,?,'[]',?,?)").run(
    'Личный ключ',
    keyPrefix(token),
    sha256(token),
    userId,
    kind,
  );
  return { Authorization: `Bearer ${token}` };
}
// scrypt с настройками CRM: «соль:хеш»
export const hashPassword = (password, salt = randomBytes(16).toString('hex')) =>
  `${salt}:${scryptSync(password, salt, 64).toString('hex')}`;
export function verifyPassword(password, stored) {
  const [salt, hash] = stored.split(':');
  return !!hash && timingSafeEqual(scryptSync(password, salt, 64), Buffer.from(hash, 'hex'));
}

// ── переписка ──
// Ключ разговора, как в базе (deal_communications.conv_key): HMAC подключения, канала и собеседника на секрете CRM.
// Телефон собеседника берётся цифрами; у Telegram и почты телефон — только явный, с «+»
export const peerPhones = (channel, peer) => {
  const text = String(peer || '').trim();
  if (!text || (['telegram', 'email'].includes(channel) && !text.startsWith('+'))) return [];
  return phoneKeys(text.replace(/@[\w.-]+$/, ''));
};
export function threadKey(db, link, channel, peer) {
  if (link == null || !channel || !peer) return null;
  const secret = db.prepare("SELECT value FROM app_settings WHERE key='comms_thread_secret'").pluck().get();
  const [phone] = peerPhones(channel, peer);
  return createHmac('sha256', secret)
    .update(`${link}\n${channel}\n${phone ? 'phone:' + phone : String(peer).trim()}`)
    .digest('base64url')
    .slice(0, 22);
}
