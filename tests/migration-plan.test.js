// Переезд из ОМА: план до переноса и сверка, которую перенос делает в той же транзакции.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import {
  addUser,
  allUsers,
  freshDb,
  load,
  openExporter,
  patchExport,
  plan as computePlan,
  readJson,
  tmp,
} from './migration-kit.mjs';

const exporter = await openExporter();
// Папки обеих воронок по порядку переноса и «без сделок».
async function exportAll() {
  const root = await exporter.exported({ pipelines: [1, 2], loose: true, files: 'all' });
  return { dirs: [1, 2].map(id => [id, path.join(root, 'p' + id)]), loose: path.join(root, 'loose') };
}
const loadAll = (db, { ownerId, dirs, loose, settings, job = 1 }) => {
  for (const [id, exportDir] of dirs) load(db, { ownerId, exportDir, settings, job, pipeline: { id } });
  load(db, { ownerId, exportDir: loose, settings, job });
};
const tables = [
  'contacts',
  'companies',
  'deals',
  'pipelines',
  'custom_fields',
  'users',
  'migration_map',
  'migration_merges',
];
const snapshot = db => ({
  version: db.pragma('data_version', { simple: true }),
  counts: tables.map(t => db.prepare(`SELECT COUNT(*) FROM ${t}`).pluck().get()),
});

test('план совпадает с переносом: те же склейки, ничего не пишет', async () => {
  const { db, ownerId } = freshDb();
  const users = allUsers(db);
  const { dirs, loose } = await exportAll();
  const settings = { users };
  const before = snapshot(db);
  const plan = computePlan(db, { dirs, loose, settings });
  assert.deepEqual(snapshot(db), before);
  assert.equal(plan.merges.length, 1);
  assert.equal(plan.merges[0].kind, 'contact');
  assert.equal(plan.merges[0].crmId, null);
  assert.deepEqual(plan.merges[0].srcIds, ['11', '12']);
  assert.deepEqual(plan.merges[0].names, ['Иван Петров', 'Иван Петров']);
  assert.ok(plan.counts.deals >= 4);
  assert.ok(plan.counts.contacts >= 6 && plan.counts.companies >= 1);

  loadAll(db, { ownerId, dirs, loose, settings });
  assert.equal(db.prepare('SELECT COUNT(*) FROM migration_merges WHERE job_id=1').pluck().get(), plan.merges.length);
});

test('склейка с записью, уже лежащей в CRM: crmId указан, второй план видит записи первой воронки', async () => {
  const { db, ownerId } = freshDb();
  const users = allUsers(db);
  const { dirs, loose } = await exportAll();
  const first = computePlan(db, { dirs, loose, settings: { users } });
  // прежний план: контакт 14 «Мария Лукина» заводим в CRM с её телефоном из выгрузки
  const contacts = dirs.flatMap(([, dir]) => readJson(dir, 'contacts'));
  const maria = contacts.find(c => c.id === 14);
  const phone = maria.custom_fields_values.find(f => f.field_code === 'PHONE').values[0].value;
  const crmId = Number(
    db.prepare('INSERT INTO contacts (name,phone,owner_id) VALUES (?,?,?)').run('Мария (было)', phone, ownerId)
      .lastInsertRowid,
  );
  const plan = computePlan(db, { dirs, loose, settings: { users } });
  const hit = plan.merges.find(m => m.crmId === crmId);
  assert.ok(hit, 'склейка с живой записью CRM');
  assert.deepEqual(hit.srcIds, ['14']);
  assert.equal(plan.merges.length, first.merges.length + 1);
  loadAll(db, { ownerId, dirs, loose, settings: { users }, job: 2 });
  assert.equal(db.prepare('SELECT COUNT(*) FROM migration_merges WHERE job_id=2').pluck().get(), plan.merges.length);
});

test('конфликт имени воронки: подсказка «(ОМА)», «(ОМА 2)» и так далее, без учёта регистра и пробелов', async () => {
  const { db } = freshDb();
  const { dirs } = await exportAll();
  db.prepare('INSERT INTO pipelines (name,sort_order) VALUES (?,5)').run('  продажи ');
  let plan = computePlan(db, { dirs });
  assert.deepEqual(plan.nameConflicts, [{ id: 1, name: 'Продажи', suggest: 'Продажи (ОМА)' }]);
  db.prepare('INSERT INTO pipelines (name,sort_order) VALUES (?,6)').run('Продажи (ОМА)');
  db.prepare('INSERT INTO pipelines (name,sort_order) VALUES (?,7)').run('Продажи (ОМА 2)');
  plan = computePlan(db, { dirs });
  assert.equal(plan.nameConflicts[0].suggest, 'Продажи (ОМА 3)');
});

test('место: файлы ×1.1 плюс запас 50 МБ; не хватает — обе цифры в плане', async () => {
  const { db } = freshDb();
  const { dirs } = await exportAll();
  const plan = computePlan(db, { dirs, disk: path.join(tmp('nowhere'), 'a', 'b') });
  assert.ok(plan.counts.files > 0 && plan.counts.fileBytes > 0);
  assert.equal(plan.diskNeeded, Math.ceil(plan.counts.fileBytes * 1.1) + 50 * 1024 * 1024);
  // Папки вложений ещё нет: место считается на её диске.
  assert.ok(plan.diskFree > 0);
});

test('сотрудники ОМА без выбора: список с именами', async () => {
  const { db } = freshDb();
  const { dirs } = await exportAll();
  const anna = addUser(db, 'Анна');
  const plan = computePlan(db, { dirs, settings: { users: { 1: { mode: 'user', userId: anna } } } });
  const ids = plan.unmappedUsers.map(u => u.srcId);
  assert.ok(!ids.includes('1'));
  assert.ok(ids.includes('3'));
  assert.equal(plan.unmappedUsers.find(u => u.srcId === '3').name, 'Вера Ким');
});

test('сверка после переноса: все строки сошлись, выборка поле в поле', async () => {
  const { db, ownerId } = freshDb();
  const users = allUsers(db);
  const { dirs } = await exportAll();
  const verified = dirs.map(
    ([id, exportDir]) => load(db, { ownerId, exportDir, settings: { users }, pipeline: { id } }).verify,
  );
  for (const v of verified) {
    assert.ok(v.rows.length >= 5);
    assert.deepEqual(
      v.rows.filter(r => !r.ok),
      [],
    );
    assert.ok(v.sample.length > 0);
    assert.deepEqual(
      v.sample.filter(s => s.ok !== true),
      [],
    );
  }
  const fields = new Set(verified[0].sample.map(s => s.field));
  for (const f of ['name', 'price', 'stage', 'responsible', 'Источник']) assert.ok(fields.has(f), f);
});

test('сверка видит потерю: записи портит триггер посреди той же транзакции', async () => {
  const { db, ownerId } = freshDb();
  const users = allUsers(db);
  const { dirs } = await exportAll();
  // Задачи ложатся последними: к этому времени сделки, поля и карта примечаний уже записаны.
  db.exec(`CREATE TRIGGER damage AFTER INSERT ON tasks BEGIN
    UPDATE deals SET price=1 WHERE name='Сделка 101';
    UPDATE custom_field_values SET value='Другое' WHERE value='Сайт';
    UPDATE deals SET deleted_at=datetime('now') WHERE name='Сделка 102';
    DELETE FROM migration_map WHERE kind='note';
  END`);
  const { verify } = load(db, { ownerId, exportDir: dirs[0][1], settings: { users }, pipeline: { id: 1 } });
  assert.ok(verify.sample.some(s => !s.ok && s.field === 'price' && s.dealSrcId === '101'));
  assert.ok(verify.sample.some(s => !s.ok && s.field === 'Источник'));
  for (const what of ['Сделки', 'Примечания и звонки', 'Вложения'])
    assert.equal(verify.rows.find(r => r.what === what).ok, false, what);
});

test('сверка: вложение, пропущенное переносом, не считается расхождением', async () => {
  const { db, ownerId } = freshDb();
  const users = allUsers(db);
  const { dirs } = await exportAll();
  const [, exportDir] = dirs[0];
  const file = Object.values(readJson(exportDir, 'notes'))
    .flat()
    .find(n => n.note_type === 'attachment');
  fs.rmSync(path.join(exportDir, 'files', String(file.id)));
  const r = load(db, { ownerId, exportDir, settings: { users }, pipeline: { id: 1 } });
  assert.equal(r.skippedCount.file, 1);
  const row = r.verify.rows.find(x => x.what === 'Вложения');
  assert.equal(row.ok, true);
  assert.equal(row.skipped, 1);
});

// --- имена воронок внутри одного переезда ---

const renamePipeline = (dir, name) => patchExport(dir, 'pipeline', p => (p.name = name));

test('M1: две воронки ОМА с одним именем — вторая получает подсказку, хотя в CRM имени нет', async () => {
  const { db } = freshDb();
  const { dirs } = await exportAll();
  renamePipeline(dirs[1][1], 'продажи ');
  const plan = computePlan(db, { dirs });
  assert.deepEqual(plan.nameConflicts, [{ id: 2, name: 'продажи', suggest: 'продажи (ОМА)' }]);
});

test('M1: имя, заданное первой воронке, совпало с именем второй из ОМА — вторая получает подсказку', async () => {
  const { db } = freshDb();
  const { dirs } = await exportAll();
  const settings = { pipelines: [{ id: 1, targetName: 'ПАРТНЁРЫ' }, { id: 2 }] };
  const plan = computePlan(db, { dirs, settings });
  assert.deepEqual(plan.nameConflicts, [{ id: 2, name: 'Партнёры', suggest: 'Партнёры (ОМА)' }]);
});

test('M1: имя, заданное вручную, уже занято в CRM — конфликт с explicit, подсказки следующих его учитывают', async () => {
  const { db } = freshDb();
  const { dirs } = await exportAll();
  db.prepare("INSERT INTO pipelines (name,sort_order) VALUES ('Склад',5)").run();
  db.prepare("INSERT INTO pipelines (name,sort_order) VALUES ('Партнёры',6)").run();
  const settings = { pipelines: [{ id: 1, targetName: 'склад' }, { id: 2 }] };
  const plan = computePlan(db, { dirs, settings });
  assert.deepEqual(plan.nameConflicts, [
    { id: 1, name: 'Продажи', suggest: 'склад (ОМА)', explicit: true },
    { id: 2, name: 'Партнёры', suggest: 'Партнёры (ОМА)' },
  ]);
});

test('M1: перенос сравнивает имена как план — без учёта регистра и пробелов по краям', async () => {
  const { db, ownerId } = freshDb();
  const { dirs } = await exportAll();
  db.prepare("INSERT INTO pipelines (name,sort_order) VALUES ('  продажи ',5)").run();
  const go = pipeline => load(db, { ownerId, exportDir: dirs[0][1], pipeline: { id: 1, ...pipeline } });
  assert.throws(() => go(), /Воронка «Продажи» уже есть в CRM/);
  assert.ok(go({ name: 'Продажи (ОМА)' }).pipelineId > 0);
});
