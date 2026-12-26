// Политика доступа (server/access/policy.js): права по коду, видимость сделок, владелец, вход по роли.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { randomBytes, createHash } from 'node:crypto';
import { cookieClient, openServer } from './api-harness.mjs';
import { hashPassword, roleForOld } from './crm-kit.mjs';

// Разбор прав роли (опечатка, чужой код, битый JSON, владелец, гость) — access.rs и access/people.rs в
// rust/crates/crm-core; здесь — вход и видимость на живом сервере.
test('вход и видимость на сервере: роль, отдел, отключённые, срок доступа, поля роли', async () => {
  const { db, base, close } = await openServer('policy');
  const request = cookieClient(base);
  const nowSec = () => Math.floor(Date.now() / 1000);
  const roleOf = id => db.prepare('SELECT role_id FROM users WHERE id=?').get(id).role_id;
  try {
    const owner = await request('/setup', 'POST', {
      name: 'Admin',
      email: 'admin@example.test',
      password: 'passphrase-for-tests',
    });
    const adminCookie = request.cookie;
    const me = await request('/me');
    // прежних полей (role, *_access, permissions) нет: браузер читает роль и права
    assert.equal(me.role_kind, 'owner');
    assert.equal(me.deal_scope, 'all');
    assert.equal(me.role, undefined);
    assert.equal(me.permissions, undefined);

    const member = await request(
      '/users',
      'POST',
      {
        name: 'Менеджер',
        email: 'member@example.test',
        password: 'member-password',
        role_id: roleForOld(db, { role: 'member' }),
      },
      201,
    );
    // роль, перенесённая из прежних полей (права задаёт только роль): сервер читает только роль
    await request(`/users/${member.id}`, 'PATCH', {
      role_id: roleForOld(db, {
        role: 'member',
        deal_access: 'own',
        contact_access: 'own',
        company_access: 'own',
        permissions_json: JSON.stringify({ deal: { delete: false }, task: { delete: false } }),
      }),
    });
    const login = await request('/login', 'POST', { email: 'member@example.test', password: 'member-password' });
    const memberCookie = request.cookie;
    const view = await request('/me');
    for (const user of [login, view]) {
      assert.equal(user.role_kind, 'staff');
      assert.equal(user.deal_scope, 'own');
      assert.ok(!user.rights.includes('section.base'));
      assert.ok(!user.rights.includes('deals.delete'));
      assert.ok(!user.rights.includes('tasks.delete'));
      assert.ok(user.rights.includes('deals.edit'));
      for (const key of ['role', 'deal_access', 'task_access', 'contact_access', 'company_access', 'permissions'])
        assert.equal(user[key], undefined, key);
      assert.equal(user.password_hash, undefined);
    }
    await request('/settings', 'PATCH', { name: 'Нельзя' }, 403);

    // ошибки входа одинаковые: отключённый и с вышедшим сроком не отличить от неверного пароля
    const wrong = await request('/login', 'POST', { email: 'member@example.test', password: 'wrong-password' }, 401);
    db.prepare('UPDATE users SET disabled_at=? WHERE id=?').run(nowSec(), member.id);
    request.cookie = memberCookie;
    await request('/me', 'GET', null, 401);
    assert.deepEqual(
      await request('/login', 'POST', { email: 'member@example.test', password: 'member-password' }, 401),
      wrong,
    );
    db.prepare('UPDATE users SET disabled_at=NULL, access_until=? WHERE id=?').run(nowSec() - 1, member.id);
    request.cookie = memberCookie;
    await request('/me', 'GET', null, 401);
    assert.deepEqual(
      await request('/login', 'POST', { email: 'member@example.test', password: 'member-password' }, 401),
      wrong,
    );
    db.prepare('UPDATE users SET access_until=? WHERE id=?').run(nowSec() + 3600, member.id);
    request.cookie = memberCookie;
    await request('/me');
    await request('/login', 'POST', { email: 'member@example.test', password: 'member-password' });

    // сотрудник без роли (голая вставка мимо маршрутов) не входит и не проходит по сессии: по умолчанию закрыто
    const raw = Number(
      db
        .prepare('INSERT INTO users (name,email,password_hash) VALUES (?,?,?)')
        .run('Сырой', 'raw@example.test', hashPassword('raw-password-1')).lastInsertRowid,
    );
    const token = randomBytes(32).toString('hex');
    db.prepare('INSERT INTO sessions (token_hash,user_id,expires_at) VALUES (?,?,?)').run(
      createHash('sha256').update(token).digest('hex'),
      raw,
      Date.now() + 6e5,
    );
    request.cookie = `today_session=${token}`;
    await request('/me', 'GET', null, 401);
    await request('/deals?pipeline_id=any', 'GET', null, 401);
    request.cookie = '';
    assert.deepEqual(
      await request('/login', 'POST', { email: 'raw@example.test', password: 'raw-password-1' }, 401),
      wrong,
    );
    assert.equal(roleOf(raw), null, 'вход не назначает роль');

    // отдел: руководитель видит сделки сотрудников своего отдела, в том числе отключённых (переназначает их),
    // без отдела — только свои
    const group = db.prepare("INSERT INTO user_groups (name) VALUES ('Продажи')").run().lastInsertRowid;
    const other = db.prepare("INSERT INTO user_groups (name) VALUES ('Склад')").run().lastInsertRowid;
    const lead = db.prepare("SELECT * FROM roles WHERE builtin='lead'").get();
    const secret = hashPassword('staff-password-1');
    const addUser = (email, groupId, extra = '') =>
      Number(
        db
          .prepare(
            `INSERT INTO users (name,email,password_hash,role_id,group_id${extra ? ',' + extra : ''}) VALUES (?,?,?,?,?${extra ? ',?' : ''})`,
          )
          .run(...[email, email, secret, lead.id, groupId, ...(extra ? [nowSec()] : [])]).lastInsertRowid,
      );
    const boss = addUser('boss@example.test', group);
    const mate = addUser('mate@example.test', group);
    const gone = addUser('gone@example.test', group, 'disabled_at');
    const stranger = addUser('stranger@example.test', other);
    const loner = addUser('loner@example.test', null);
    const stage = db.prepare("SELECT id FROM stages WHERE kind='active' ORDER BY id LIMIT 1").get().id;
    const deal = ownerId =>
      Number(
        db.prepare('INSERT INTO deals (name,stage_id,owner_id) VALUES (?,?,?)').run('Сделка', stage, ownerId)
          .lastInsertRowid,
      );
    const deals = {
      boss: deal(boss),
      mate: deal(mate),
      gone: deal(gone),
      stranger: deal(stranger),
      loner: deal(loner),
    };
    // запросы от имени сотрудника; прежний вход request не трогаем
    const as = async (email, password = 'staff-password-1') => {
      const client = cookieClient(base);
      await client('/login', 'POST', { email, password });
      return client;
    };
    const pipelineId = db.prepare('SELECT pipeline_id FROM stages WHERE id=?').pluck().get(stage);
    const visible = async client => new Set((await client('/deals?pipeline_id=' + pipelineId)).map(row => row.id));
    const asBoss = await as('boss@example.test');
    const bossSees = await visible(asBoss);
    assert.ok(bossSees.has(deals.boss) && bossSees.has(deals.mate) && bossSees.has(deals.gone));
    assert.ok(!bossSees.has(deals.stranger) && !bossSees.has(deals.loner));
    assert.deepEqual([...(await visible(await as('loner@example.test')))], [deals.loner]);
    await asBoss('/deals/' + deals.mate);
    await asBoss('/deals/' + deals.stranger, 'GET', null, 404);
    assert.equal(
      (await cookieClient(base)('/login', 'POST', { email: 'gone@example.test', password: 'staff-password-1' }, 401))
        .error,
      wrong.error,
      'отключённый не входит',
    );

    // права — только по роли
    const asMember = await as('member@example.test', 'member-password');
    const asOwner = await as('admin@example.test', 'passphrase-for-tests');
    const own = deal(member.id);
    await asMember('/deals/' + own, 'PATCH', { name: 'Правка разрешена' });
    await asMember('/deals/' + own, 'DELETE', null, 403);
    await asMember('/deals/' + deals.boss, 'GET', null, 404);
    await asOwner('/deals/' + deals.boss);
    // задача — по номеру (условие видимости задач в SQL); без сделки видна только назначенная мне
    const looseTask = ownerId =>
      Number(db.prepare('INSERT INTO tasks (title,owner_id) VALUES (?,?)').run('Задача', ownerId).lastInsertRowid);
    const mine = looseTask(member.id);
    const theirs = looseTask(owner.id);
    await asMember(`/tasks/${mine}/checklist`);
    await asMember(`/tasks/${theirs}/checklist`, 'GET', null, 404);
    // переносит срок своей задачи; владелец — любой
    await asMember('/tasks/' + mine, 'PATCH', { due_at: '2099-01-01T10:00:00Z' });
    await asOwner('/tasks/' + mine, 'PATCH', { due_at: '2099-01-02T10:00:00Z' });

    // последнего администратора по роли не понизить
    request.cookie = adminCookie;
    await request(`/users/${owner.id}`, 'PATCH', { role_id: roleForOld(db, { role: 'member' }) }, 409);
  } finally {
    await close();
  }
});
