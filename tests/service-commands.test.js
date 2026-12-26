// Служебные команды today-crm-server: contact-phones, split-contact-names, cloud-account, healthcheck и cloud-start.
// Копии — tests/backup.test.js, переписка Telegram — tests/clear-telegram-dialogs.test.js
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { once } from 'node:events';
import fs from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { after, test } from 'node:test';
import { createDb, Database, hashPassword, serverCommand, serverRun, verifyPassword } from './crm-kit.mjs';

const scratch = fs.realpathSync(fs.mkdtempSync(join(tmpdir(), 'today-crm-service-')));
after(() => fs.rmSync(scratch, { recursive: true, force: true }));
let serial = 0;

const { DATABASE_PATH: _, UPLOAD_DIR: __, ...clean } = process.env;
function call(args, env = {}, options = {}) {
  const { status, stdout, stderr } = serverRun(args, { env: { ...clean, ...env }, ...options });
  return { code: status, out: stdout, err: stderr };
}
// Команда на своей копии базы: ответ и таблицы, которые она могла поменять
function run(source, ...args) {
  const file = join(scratch, `${++serial}.db`);
  fs.copyFileSync(source, file);
  const result = call(args, { DATABASE_PATH: file, UPLOAD_DIR: scratch });
  const db = new Database(file, { readonly: true });
  const rows = table => db.prepare(`SELECT * FROM ${table} ORDER BY rowid`).all();
  const tables = { contacts: rows('contacts'), users: rows('users'), sessions: rows('sessions') };
  db.close();
  return { ...result, ...tables, file };
}
function base(fill) {
  const file = join(scratch, `${++serial}-base.db`);
  const db = createDb(file);
  fill(db);
  db.pragma('wal_checkpoint(TRUNCATE)');
  db.pragma('journal_mode = DELETE');
  db.close();
  return file;
}
const NAMES = [
  'Енютина Анна',
  'Анна Енютина',
  'Иванов Пётр Сергеевич',
  'Дмитрий Прохоревич',
  'Алёна\tЁлкина ',
  "O'Neil John",
  'Анна Иван',
  'Т-Мобайл — Анна Белова',
  'ООО Анна',
  'Анна (бухгалтерия)',
  'Анна',
  'ник777 Анна',
  'Анна Мария Луиза Белова',
  'Неизвестно Кто',
  'Салтыкова-Щедрина Ольга',
  'Ольга Петровна',
  '  Света   Ким  ',
];

test('телефоны контактов по маске', () => {
  const phones = [
    ['89161234567', ''],
    ['+7 (916) 123-45-68', ''],
    ['84951234567 доб 12', ''],
    ['8 916 123 45 69, 8 495 765-43-21', ''],
    ['8 916 123 45 70; 8 903 765-43-21', ''],
    ['', '89161234571'],
    ['89161234572', '89161234572'],
    ['89161234573', '89030000000'],
    ['84951234574', '84957650000'],
    ['84951234575', '8 495 123-45-75'],
    ['+380 44 123 45 67', ''],
    ['спросить Анну', 'и Петра'],
    ['Анна 89161234576, 84951112233', ''],
    ['89161234577\n89161234577', 'нет'],
    ['  8-916-123-45-78  ', ' 8(495)1234578 вн. 5'],
    ['', ''],
  ];
  const source = base(db => {
    const add = db.prepare('INSERT INTO contacts (name,phone,work_phone) VALUES (?,?,?)');
    phones.forEach(([phone, work], i) => add.run('Контакт ' + i, phone, work));
    for (let i = 0; i < 20; i++) add.run('Лишний ' + i, 'номер у Анны ' + i, 'или ' + i);
  });
  const before = run(source, 'contact-phones');
  assert.equal(before.code, 0, before.err);
  assert.match(before.out, /база не менялась/);
  assert.deepEqual(
    before.contacts.slice(0, phones.length).map(c => [c.phone, c.work_phone]),
    phones,
  );
  const done = run(source, 'contact-phones', '--apply');
  assert.deepEqual(
    done.contacts.slice(0, phones.length).map(c => [c.phone, c.work_phone]),
    [
      ['+7 (916) 123-45-67', ''],
      ['+7 (916) 123-45-68', ''],
      ['', '+7 (495) 123-45-67 доб. 12'],
      ['+7 (916) 123-45-69', '+7 (495) 765-43-21'],
      ['8 916 123 45 70; 8 903 765-43-21', ''],
      ['+7 (916) 123-45-71', ''],
      ['+7 (916) 123-45-72', ''],
      ['89161234573', '89030000000'],
      ['84951234574', '84957650000'],
      ['', '+7 (495) 123-45-75'],
      ['+380 44 123 45 67', ''],
      ['спросить Анну', 'и Петра'],
      ['Анна 89161234576, 84951112233', ''],
      ['+7 (916) 123-45-77', 'нет'],
      ['+7 (916) 123-45-78', '+7 (495) 123-45-78 доб. 5'],
      ['', ''],
    ],
  );
  assert.match(done.out, /телефоном: 35\n.*: 23\nПриведены к маске: 6\n.*«Рабочий»: 2\n.*как есть: 4\n/);
  assert.match(done.out, /#8: 89161234573 \| 89030000000\n/);
  assert.match(done.out, /Записано: 8/);
  const again = run(done.file, 'contact-phones', '--apply');
  assert.match(again.out, /Записано: 0/);
  assert.deepEqual(again.contacts, done.contacts);
});

test('имена контактов по словарю', () => {
  const source = base(db => {
    const add = db.prepare("INSERT INTO contacts (name,first_name,last_name) VALUES (?,?,'')");
    for (const name of NAMES) add.run(name, name);
    for (let i = 0; i < 20; i++)
      add.run('Анна Фамилия' + 'абвгдежзиклмнопрстуф'[i], 'Анна Фамилия' + 'абвгдежзиклмнопрстуф'[i]);
    add.run('Анна Уже', 'Анна');
  });
  const before = run(source, 'split-contact-names');
  assert.match(before.out, /и ещё [1-9]/);
  const done = run(source, 'split-contact-names', '--apply');
  const split = {
    'Енютина Анна': ['Анна', 'Енютина'],
    'Анна Енютина': ['Анна', 'Енютина'],
    'Иванов Пётр Сергеевич': ['Пётр Сергеевич', 'Иванов'],
    'Дмитрий Прохоревич': ['Дмитрий', 'Прохоревич'],
    'Алёна Ёлкина': ['Алёна', 'Ёлкина'],
    "O'Neil John": ['John', "O'Neil"],
    'Салтыкова-Щедрина Ольга': ['Ольга', 'Салтыкова-Щедрина'],
    'Ольга Петровна': ['Ольга', 'Петровна'],
    'Света Ким': ['Света', 'Ким'],
  };
  // Спорное остаётся целиком в «Имени», лишние пробелы у разложенного имени убираем
  assert.deepEqual(
    done.contacts.slice(0, NAMES.length).map(c => [c.name, c.first_name, c.last_name]),
    NAMES.map(raw => {
      const name = raw.trim().replace(/\s+/g, ' ');
      return split[name] ? [name, ...split[name]] : [raw, raw, ''];
    }),
  );
  assert.ok(done.contacts.slice(NAMES.length).every(c => c.first_name === 'Анна' && c.last_name));
  assert.match(done.out, /целиком: 38; раскладываем: 30; спорных: 7\n/);
  assert.match(done.out, /#8 Т-Мобайл — Анна Белова\n/);
  assert.match(done.out, /Записано: 30/);
  assert.match(run(done.file, 'split-contact-names', '--apply').out, /Записано: 0/);
  // базу можно назвать и первым аргументом
  const named = join(scratch, 'имена.db');
  fs.copyFileSync(source, named);
  assert.equal(call(['split-contact-names', named, '--apply']).out, done.out);
  for (const name of ['split-contact-names', 'contact-phones']) {
    const missing = join(scratch, 'нет.db');
    assert.equal(call([name], { DATABASE_PATH: missing }).code, 1);
    assert.ok(!fs.existsSync(missing), 'пустую базу не создаёт');
  }
});

test('вход владельца облака', () => {
  const token = 'старая';
  const source = base(db => {
    const role = kind => db.prepare('SELECT id FROM roles WHERE kind=? ORDER BY id').pluck().get(kind);
    const add = db.prepare('INSERT INTO users (name,email,password_hash,role_id) VALUES (?,?,?,?)');
    add.run('Владелец', 'owner@example.test', hashPassword('прежний-пароль'), role('owner'));
    add.run('Сотрудник', 'staff@example.test', hashPassword('его-пароль'), role('staff'));
    for (const user of [1, 2])
      db.prepare('INSERT INTO sessions(token_hash,user_id,expires_at) VALUES(?,?,?)').run(
        token + user,
        user,
        Date.now() + 1e9,
      );
  });
  const ended = run(source, 'cloud-account', 'sessions-end');
  assert.deepEqual([ended.code, ended.out, ended.sessions], [0, '{}\n', []]);
  const owner = run(source, 'cloud-account', 'owner-password');
  assert.deepEqual([owner.code, owner.err], [0, '']);
  const answer = JSON.parse(owner.out);
  assert.equal(owner.out, JSON.stringify(answer) + '\n');
  assert.deepEqual(Object.keys(answer), ['email', 'password']);
  assert.match(answer.password, /^[A-HJ-NP-Za-km-z2-9]{22}$/);
  assert.ok(verifyPassword(answer.password, owner.users[0].password_hash));
  assert.ok(verifyPassword('его-пароль', owner.users[1].password_hash));
  assert.deepEqual(
    owner.sessions.map(s => s.user_id),
    [2],
  );
  const setup = run(source, 'cloud-account', 'setup-session');
  const { email, token: fresh } = JSON.parse(setup.out);
  assert.equal(email, 'owner@example.test');
  assert.match(fresh, /^[0-9a-f]{64}$/);
  assert.equal(setup.sessions.length, 1);
  assert.equal(setup.sessions[0].token_hash, createHash('sha256').update(fresh).digest('hex'));
  assert.ok(Math.abs(setup.sessions[0].expires_at - Date.now() - 180_000) < 30_000);
  assert.ok(verifyPassword('прежний-пароль', setup.users[0].password_hash));

  // причину отказа команда не называет: в ней могли бы оказаться данные компании
  const refused = { code: 1, out: '', err: '' };
  const refusal = ({ code, out, err }) => ({ code, out, err });
  assert.deepEqual(refusal(run(source, 'cloud-account', 'другое')), refused);
  assert.deepEqual(refusal(run(source, 'cloud-account')), refused);
  const disabled = join(scratch, 'выключен.db');
  fs.copyFileSync(source, disabled);
  const db = new Database(disabled);
  db.exec("UPDATE users SET disabled_at='2026-01-01' WHERE id=1");
  db.close();
  for (const action of ['owner-password', 'setup-session'])
    assert.deepEqual(refusal(run(disabled, 'cloud-account', action)), refused);
  // Без путей из контейнера компании команда не ищет базу в текущем каталоге.
  assert.deepEqual(call(['cloud-account', 'sessions-end']), refused);
});

test('healthcheck: код 0 только на успешный ответ', async t => {
  let status = 200;
  const fake = createServer((req, res) => {
    assert.equal(req.url, '/api/status');
    res.writeHead(status).end('{}');
  }).listen(0, '127.0.0.1');
  await once(fake, 'listening');
  t.after(() => fake.close());
  const port = String(fake.address().port);
  const check = async env => {
    const child = spawn(serverCommand() + ' healthcheck', { shell: true, env: { ...clean, ...env }, stdio: 'ignore' });
    return (await once(child, 'close'))[0];
  };
  for (status of [200, 204, 404, 500, 503])
    assert.equal(await check({ PORT: port }), status < 300 ? 0 : 1, String(status));
  fake.close();
  assert.equal(await check({ PORT: port }), 1);
});

test('cloud-start не поднимает CRM без диска', () => {
  const dir = join(scratch, 'диск');
  fs.mkdirSync(dir);
  const env = { DATABASE_PATH: join(dir, 'today-crm.db'), UPLOAD_DIR: dir, TRUST_PROXY: 'стоп' };
  const start = () => {
    const { code: status, err: stderr } = call(['cloud-start'], env);
    assert.equal(status, 1);
    return stderr;
  };
  assert.match(start(), /Нет базы CRM/);
  fs.writeFileSync(env.DATABASE_PATH, 'мало');
  assert.match(start(), /Нет базы CRM/);
  fs.rmSync(env.DATABASE_PATH);
  // С меткой запуск идёт дальше: до непонятного TRUST_PROXY, на пустой новой базе.
  fs.writeFileSync(join(dir, '.first-start'), '');
  assert.match(start(), /TRUST_PROXY/);
  assert.deepEqual([fs.existsSync(join(dir, '.first-start')), fs.existsSync(env.DATABASE_PATH)], [false, true]);
  assert.match(start(), /TRUST_PROXY/);
});

test('опечатка в команде не запускает CRM', () => {
  const typo = call(['bakup'], {}, { timeout: 5000 });
  assert.equal(typo.code, 1);
  assert.match(typo.err, /Нет команды bakup/);
  const help = call(['help']);
  assert.equal(help.code, 0);
  assert.match(help.out, /backup create/);
});
