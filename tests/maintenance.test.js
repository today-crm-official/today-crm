// Самообслуживание (rust/crates/crm-core/src/maintenance.rs): корзина удаляется навсегда через 100 дней со всеми
// хвостами, за 10 дней — уведомление администраторам; удалить сразу — только с подтверждением и только из корзины;
// файлы-сироты — в карантин, оттуда через 30 дней.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { existsSync, utimesSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { openServer } from './api-harness.mjs';
import { roleForOld, sessionCookie } from './crm-kit.mjs';

test('корзина: 100 дней, уведомление за 10, удаление со всеми хвостами; файлы-сироты', async () => {
  const { db, base, dir } = await openServer('maintenance');
  const uploads = join(dir, 'uploads');
  const sessionFor = userId => sessionCookie(db, userId);
  const call = async (cookie, path, method = 'GET', body) => {
    const r = await fetch(base + path, {
      method,
      headers: { 'Content-Type': 'application/json', Cookie: cookie },
      body: body ? JSON.stringify(body) : undefined,
    });
    return { status: r.status, data: await r.json().catch(() => null) };
  };
  const setup = await fetch(base + '/setup', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ name: 'Админ', email: 'a@example.test', password: 'passphrase-for-tests' }),
  });
  const adminId = (await setup.json()).id;
  // роль — по прежнему полю role, тем же переносом, что при первом запуске: без роли сервер не пускает
  const memberId = Number(
    db
      .prepare("INSERT INTO users (name,email,password_hash,role_id) VALUES ('Сотрудник','m@example.test','x',?)")
      .run(roleForOld(db, { role: 'member' })).lastInsertRowid,
  );
  // правило 100 дней действует уже месяц (иначе всё старое получило бы 10 дней отсрочки — это проверено ниже)
  db.prepare("INSERT OR REPLACE INTO app_settings (key,value) VALUES ('trash_policy_since',?)").run(
    new Date(Date.now() - 30 * 86400000).toISOString(),
  );
  const asAdmin = sessionFor(adminId),
    asMember = sessionFor(memberId);
  const stage = db.prepare("SELECT id FROM stages WHERE kind='active' ORDER BY id LIMIT 1").get().id;
  const ago = days => new Date(Date.now() - days * 86400000).toISOString().slice(0, 19).replace('T', ' ');
  const dealField = Number(
    db.prepare("INSERT INTO custom_fields (entity_type,name,field_type) VALUES ('deal','Город','text')").run()
      .lastInsertRowid,
  );
  const contactField = Number(
    db.prepare("INSERT INTO custom_fields (entity_type,name,field_type) VALUES ('contact','tg','text')").run()
      .lastInsertRowid,
  );
  const addDeal = (name, deletedDays) => {
    const id = Number(
      db
        .prepare('INSERT INTO deals (name,stage_id,price,deleted_at) VALUES (?,?,0,?)')
        .run(name, stage, deletedDays == null ? null : ago(deletedDays)).lastInsertRowid,
    );
    db.prepare('INSERT INTO notes (deal_id,body) VALUES (?,?)').run(id, `Заметка ${name}`);
    db.prepare('INSERT INTO tasks (title,deal_id) VALUES (?,?)').run(`Задача ${name}`, id);
    db.prepare('INSERT INTO activity (deal_id,event) VALUES (?,?)').run(id, `Правка ${name}`);
    db.prepare('INSERT INTO custom_field_values (field_id,entity_id,value) VALUES (?,?,?)').run(dealField, id, name);
    const stored = `file-${name}.bin`;
    writeFileSync(join(uploads, stored), name);
    db.prepare(
      "INSERT INTO attachments (entity_type,entity_id,filename,mime_type,byte_size,stored_name) VALUES ('deal',?,?,?,?,?)",
    ).run(id, `${name}.txt`, 'text/plain', 3, stored);
    return id;
  };
  const expired = addDeal('expired', 101),
    soon = addDeal('soon', 95),
    fresh = addDeal('fresh', 10),
    live = addDeal('live', null);
  const contact = Number(
    db.prepare('INSERT INTO contacts (name,deleted_at) VALUES (?,?)').run('Старый контакт', ago(120)).lastInsertRowid,
  );
  db.prepare("INSERT INTO entity_notes (entity_type,entity_id,body) VALUES ('contact',?,'заметка')").run(contact);
  db.prepare("INSERT INTO entity_activity (entity_type,entity_id,event) VALUES ('contact',?,'правка')").run(contact);
  db.prepare('INSERT INTO custom_field_values (field_id,entity_id,value) VALUES (?,?,?)').run(
    contactField,
    contact,
    '@x',
  );
  const merged = Number(
    db.prepare('INSERT INTO contacts (name,deleted_at,merged_into) VALUES (?,?,?)').run('Объединён', ago(150), contact)
      .lastInsertRowid,
  );
  const lonelyTask = Number(
    db.prepare('INSERT INTO tasks (title,deleted_at) VALUES (?,?)').run('Одна в корзине', ago(100.5)).lastInsertRowid,
  );

  // уведомления: администратору — про корзину (срок вышел или выйдет за 10 дней), сотруднику — ничего
  // Предупреждение о месте на диске машины тестов к делу не относится: его пороги — entities/notices.rs
  const noteIds = async who =>
    (await call(who, '/notifications')).data.map(note => note.id).filter(id => id !== 'disk');
  const notes = (await call(asAdmin, '/notifications')).data;
  assert.deepEqual(await noteIds(asAdmin), ['trash']);
  assert.equal(notes[0].id, 'trash');
  assert.equal(notes[0].count, 4, 'expired, soon, старый контакт, одинокая задача; объединённый дубль — не корзина');
  assert.deepEqual((await call(asMember, '/notifications')).data, []);
  assert.equal((await call(asMember, '/trash/expiring')).status, 403);
  const expiring = (await call(asAdmin, '/trash/expiring')).data;
  assert.deepEqual(
    expiring.map(item => `${item.kind}:${item.id}`).sort(),
    [`contact:${contact}`, `deal:${expired}`, `deal:${soon}`, `task:${lonelyTask}`].sort(),
  );
  assert.equal(expiring.find(item => item.id === soon && item.kind === 'deal').days_left, 5);

  // ночной прогон: удаляется только то, у чего вышли 100 дней
  const run = (await call(asAdmin, '/maintenance/run', 'POST')).data;
  assert.deepEqual(run.purged, { deal: 1, contact: 1, company: 0, task: 1 });
  const count = (sql, ...args) => db.prepare(sql).get(...args).n;
  assert.equal(count('SELECT COUNT(*) n FROM deals WHERE id=?', expired), 0);
  for (const table of ['notes', 'tasks', 'activity'])
    assert.equal(count(`SELECT COUNT(*) n FROM ${table} WHERE deal_id=?`, expired), 0, `${table} удалены со сделкой`);
  assert.equal(
    count('SELECT COUNT(*) n FROM custom_field_values WHERE field_id=? AND entity_id=?', dealField, expired),
    0,
  );
  assert.equal(count("SELECT COUNT(*) n FROM attachments WHERE entity_type='deal' AND entity_id=?", expired), 0);
  assert.equal(existsSync(join(uploads, 'file-expired.bin')), false, 'файл удалён');
  assert.equal(count('SELECT COUNT(*) n FROM contacts WHERE id=?', contact), 0);
  assert.equal(count("SELECT COUNT(*) n FROM entity_notes WHERE entity_type='contact' AND entity_id=?", contact), 0);
  assert.equal(count("SELECT COUNT(*) n FROM entity_activity WHERE entity_type='contact' AND entity_id=?", contact), 0);
  assert.equal(
    count('SELECT COUNT(*) n FROM custom_field_values WHERE field_id=? AND entity_id=?', contactField, contact),
    0,
  );
  assert.equal(count('SELECT COUNT(*) n FROM tasks WHERE id=?', lonelyTask), 0);
  // остальное цело
  for (const id of [soon, fresh, live]) assert.equal(count('SELECT COUNT(*) n FROM deals WHERE id=?', id), 1);
  assert.equal(existsSync(join(uploads, 'file-soon.bin')), true);
  assert.equal(
    count('SELECT COUNT(*) n FROM contacts WHERE id=?', merged),
    0,
    'дубль, объединённый в удалённый контакт, — вместе с ним',
  );
  assert.ok(run.db_bytes > 0);

  // удалить сразу: без подтверждения — нет; запись не из корзины — не трогается
  assert.equal((await call(asAdmin, '/trash/purge', 'POST', { items: [{ kind: 'deal', id: soon }] })).status, 400);
  assert.equal((await call(asMember, '/trash/purge', 'POST', { items: [], confirm: true })).status, 403);
  const now = (
    await call(asAdmin, '/trash/purge', 'POST', {
      confirm: true,
      items: [
        { kind: 'deal', id: soon },
        { kind: 'deal', id: live },
      ],
    })
  ).data;
  assert.deepEqual(now.purged, { deal: 1, contact: 0, company: 0, task: 0 });
  assert.equal(count('SELECT COUNT(*) n FROM deals WHERE id=?', live), 1, 'живую сделку не удалить');
  assert.deepEqual(await noteIds(asAdmin), []);

  // правило только что включили: запись, которая уже 200 дней в корзине, удалится не сразу, а через 10 дней
  db.prepare("INSERT OR REPLACE INTO app_settings (key,value) VALUES ('trash_policy_since',?)").run(
    new Date().toISOString(),
  );
  const ancient = Number(
    db.prepare('INSERT INTO tasks (title,deleted_at) VALUES (?,?)').run('Очень старая', ago(200)).lastInsertRowid,
  );
  const pending = (await call(asAdmin, '/trash/expiring')).data.find(item => item.id === ancient);
  assert.ok(pending.days_left >= 9 && pending.days_left <= 10, `через ${pending.days_left} дн.`);
  assert.equal((await call(asAdmin, '/maintenance/run', 'POST')).data.purged.task, 0, 'сразу не удаляется');

  // файлы-сироты: старше суток — в карантин, в карантине старше 30 дней — удалить, свежий не трогать
  const sweep = async () => {
    const { quarantined, removed } = (await call(asAdmin, '/maintenance/run', 'POST')).data.files;
    return { quarantined, removed };
  };
  const age = (path, days) =>
    utimesSync(path, new Date(Date.now() - days * 86400000), new Date(Date.now() - days * 86400000));
  const old = join(uploads, 'orphan-old.bin'),
    young = join(uploads, 'orphan-young.bin');
  writeFileSync(old, 'x');
  writeFileSync(young, 'y');
  age(old, 2);
  assert.deepEqual(await sweep(), { quarantined: 1, removed: 0 });
  assert.equal(existsSync(join(uploads, '.quarantine', 'orphan-old.bin')), true);
  assert.equal(existsSync(young), true);
  assert.equal(existsSync(join(uploads, 'file-fresh.bin')), true, 'файл с записью в базе не трогаем');
  age(young, 2);
  age(join(uploads, '.quarantine', 'orphan-old.bin'), 31);
  assert.deepEqual(await sweep(), { quarantined: 1, removed: 1 });
  assert.equal(existsSync(join(uploads, '.quarantine', 'orphan-old.bin')), false);
});
