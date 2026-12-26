// Прежнее имя файла базы (opencrm.db): сервер с DATABASE_PATH …/today-crm.db принимает старый файл вместе с журналом WAL
// и ничего не теряет. Оборванное переименование и чужие имена — rust/crates/crm-core/src/schema/tests.rs.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createDb, Database } from './crm-kit.mjs';

const tmp = t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'db-legacy-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  return dir;
};

test('opencrm.db с несброшенным WAL становится today-crm.db, строки из журнала на месте', t => {
  const old = path.join(tmp(t), 'opencrm.db');
  const writer = createDb(old);
  writer.pragma('journal_mode = WAL');
  writer.pragma('wal_autocheckpoint = 0');
  writer.prepare("INSERT INTO companies (name) VALUES ('из журнала')").run();
  // копия файлов, пока писатель держит WAL: как после сбоя, без сброса журнала в базу
  const crashed = path.join(tmp(t), 'opencrm.db');
  for (const suffix of ['', '-wal', '-shm']) fs.copyFileSync(old + suffix, crashed + suffix);
  writer.close();
  assert.ok(fs.statSync(crashed + '-wal').size > 0, 'журнал не сброшен');

  const target = path.join(path.dirname(crashed), 'today-crm.db');
  const names = () => {
    const db = createDb(target);
    const found = db.prepare('SELECT name FROM companies').pluck().all();
    db.close();
    return [found, db.notes];
  };
  const [first, notes] = names();
  assert.deepEqual(first, ['из журнала']);
  assert.match(notes, /opencrm\.db переименована/);
  assert.equal(fs.existsSync(crashed), false);
  assert.equal(fs.existsSync(crashed + '-wal'), false);
  // второй запуск ничего не трогает
  const [second, quiet] = names();
  assert.deepEqual(second, ['из журнала']);
  assert.doesNotMatch(quiet, /переименована/);
});

test('есть today-crm.db — старый файл не трогается', t => {
  const dir = tmp(t);
  fs.writeFileSync(path.join(dir, 'opencrm.db'), 'старая');
  const target = path.join(dir, 'today-crm.db');
  new Database(target).close();
  createDb(target).close();
  assert.equal(fs.readFileSync(path.join(dir, 'opencrm.db'), 'utf8'), 'старая');
});
