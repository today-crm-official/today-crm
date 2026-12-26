// Зеркало прав: что браузер показывает или предлагает (src/access.js), то сервер и разрешает — и наоборот. Каждое
// решение браузера сверяется с настоящим ответом сервера на тот же запрос; данные браузер берёт, как в жизни, из
// /api/me, /api/users и /api/roles от имени самого сотрудника.
import { after, test } from 'node:test';
import assert from 'node:assert/strict';
import {
  assignable,
  assignableRole,
  assignableRoles,
  invitePipelines,
  inviteRoles,
  mayAssignRole,
  mayCopyPipeline,
  mayEditRole,
  mayInviteGuestAuth,
  mayManageUserAuth,
  ownerChoices,
  roleMoveAllowed,
} from '../src/access.ts';
import { MESSENGER_FIELD } from '../src/contact-details.ts';
import { ACCESS_CHOICES, accessBody, minAccessDate } from '../src/invite-form.ts';
import { startServer } from './access-helpers.mjs';
import { ALL_RIGHTS, sessionCookie } from './crm-kit.mjs';

const t = await startServer('access-mirror', { TODAY_CRM_GUESTS: '1', TRUST_PROXY: '1' });
after(t.close);
const { db, call, owner } = t;
const ownerId = db.prepare('SELECT id FROM users').pluck().get();
const pipeA = await t.newPipeline('Воронка А');
const pipeB = await t.newPipeline('Воронка Б');
const groupA = t.newGroup('Отдел 1');
const groupB = t.newGroup('Отдел 2');

let no = 0;
// роль прямо в базе: сервер не даёт сохранить несовместимые сочетания, а решать о них обязан
const addRole = (kind, rights, deal_scope = 'all', pipeline_scope = 'all') =>
  Number(
    db
      .prepare(
        "INSERT INTO roles (name,kind,rights_json,deal_scope,pipeline_scope,updated_at) VALUES ('Зеркало ' || ?,?,?,?,?,1)",
      )
      .run(++no, kind, JSON.stringify(rights), deal_scope, pipeline_scope).lastInsertRowid,
  );
const addUser = (roleId, groupId = null, pipes = []) => {
  const id = Number(
    db
      .prepare("INSERT INTO users (name,email,password_hash,group_id,role_id) VALUES (?,?,'x',?,?)")
      .run(`Человек ${++no}`, `mirror-${no}@example.test`, groupId, roleId).lastInsertRowid,
  );
  for (const pipe of pipes) db.prepare('INSERT INTO user_pipelines (user_id,pipeline_id) VALUES (?,?)').run(id, pipe);
  return id;
};
const get = async (cookie, path) => {
  const r = await call(cookie, 'GET', path);
  assert.equal(r.status, 200, `${path}: ${JSON.stringify(r.body)}`);
  return r.body;
};
// глазами сотрудника: его вход, /api/me, роли и люди
async function side(userId) {
  const cookie = userId === ownerId ? owner : sessionCookie(db, userId);
  const auth = await get(cookie, '/me');
  const manages = auth.rights.some(code => ['settings.users', 'settings.roles'].includes(code));
  return {
    cookie,
    auth,
    users: await get(cookie, '/users'),
    roles: manages ? await get(cookie, '/roles') : [],
  };
}
// true — разрешено, false — отказ сервера; ошибка сервера роняет тест
const allowed = async (...request) => {
  const r = await call(...request);
  assert.ok(r.status < 500 && r.status !== 401, JSON.stringify([request.slice(1), r.status, r.body]));
  return r.status < 300;
};

const roleShapes = scopes => {
  const out = [];
  for (const kind of ['owner', 'staff', 'guest'])
    for (const deal_scope of scopes)
      for (const pipeline_scope of ['all', 'assigned'])
        for (const rights of [[], ['deals.create']])
          out.push({ id: addRole(kind, rights, deal_scope, pipeline_scope), kind, deal_scope, pipeline_scope, rights });
  return out;
};

test('assignableRole и roleMoveAllowed: браузер переводит сотрудника на те же роли, что и сервер', async () => {
  const shapes = roleShapes(['all', 'group', 'own']);
  const person = addUser(shapes[0].id, null, [pipeA.id]);
  const put = db.prepare('UPDATE users SET role_id=? WHERE id=?');
  let yes = 0;
  for (const from of shapes.filter(role => role.deal_scope !== 'group'))
    for (const to of shapes) {
      put.run(from.id, person);
      const moved = await allowed(owner, 'PATCH', `/users/${person}`, { role_id: to.id });
      const text = `${JSON.stringify(from)} → ${JSON.stringify(to)}`;
      if (from.id !== to.id) assert.equal(roleMoveAllowed(from, to), moved, text);
      // назначить обычную роль сотруднику: гостевых в списке нет
      if (from.kind !== 'guest' && from.id !== to.id) assert.equal(assignableRole(to), moved, text);
      yes += moved;
    }
  assert.ok(yes > 0);
  assert.equal(roleMoveAllowed(shapes[0], null), false);
  assert.equal(assignableRole(null), false);
  // несовместимое сочетание сервер не назначает; через экран такую роль не сохранить
  put.run(addRole('staff', []), person);
  const broken = addRole('staff', ['settings.pipelines'], 'all', 'assigned');
  assert.equal(await allowed(owner, 'PATCH', `/users/${person}`, { role_id: broken }), false);
});

test('настройка воронок — только при всех воронках, ключи и обслуживание — при всей видимости', async () => {
  const save = async (rights, deal_scope, pipeline_scope) => {
    const r = await call(owner, 'POST', '/roles', {
      name: `Сочетание ${++no}`,
      kind: 'staff',
      rights,
      deal_scope,
      pipeline_scope,
    });
    return r.status === 201 ? null : r.body.error;
  };
  const TEXT = 'Это право требует видимости всех сделок и воронок';
  assert.equal(await save(['settings.pipelines'], 'all', 'assigned'), TEXT);
  assert.equal(await save(['settings.pipelines'], 'group', 'all'), null);
  for (const code of ['settings.integrations', 'settings.maintenance']) {
    for (const [deals, pipes] of [
      ['group', 'all'],
      ['own', 'all'],
      ['all', 'assigned'],
    ])
      assert.equal(await save([code], deals, pipes), TEXT, `${code} ${deals} ${pipes}`);
    assert.equal(await save([code], 'all', 'all'), null, code);
  }
  assert.equal(await save(['deals.create'], 'own', 'assigned'), null);
});

test('ownerChoices и assignable: браузер предлагает тех ответственных, которых сервер принимает; гостя — никогда', async () => {
  const team = addRole('staff', ['deals.create', 'deals.edit'], 'group');
  const boss = addUser(addRole('staff', ALL_RIGHTS), groupA);
  const lead = addUser(team, groupA);
  const mate = addUser(team, groupA);
  const outsider = addUser(team, null);
  const guest = addUser(addRole('guest', ['see.notes'], 'all', 'assigned'), groupA, [pipeA.id]);
  const gone = addUser(team, groupA);
  t.disable(gone);
  const people = [boss, lead, mate, outsider, guest, gone];
  const ids = list => list.map(user => user.id).filter(id => people.includes(id));
  const sorted = list => [...list].sort((a, b) => a - b);
  for (const who of [boss, lead]) {
    const { cookie, auth, users } = await side(who);
    const accepted = [];
    for (const id of people) {
      const deal = t.newDeal('Для выбора', pipeA.active, who);
      if (await allowed(cookie, 'PATCH', `/deals/${deal}`, { owner_id: id })) accepted.push(id);
    }
    assert.deepEqual(
      sorted(ids(ownerChoices(auth, users))),
      sorted(accepted),
      `ответственный сделки, сотрудник ${who}`,
    );
    // нынешний ответственный-гость (правка базы) в выборе не остаётся
    assert.ok(!ids(ownerChoices(auth, users, guest)).includes(guest), `гость как нынешний, сотрудник ${who}`);
  }
  // ответственный контакта с разделом «База»
  const { cookie, users } = await side(boss);
  const accepted = [];
  for (const id of people)
    if (await allowed(cookie, 'POST', '/contacts', { name: `Контакт ${++no}`, owner_id: id })) accepted.push(id);
  assert.deepEqual(sorted(ids(assignable(users))), sorted(accepted));
  assert.deepEqual(sorted(accepted), sorted([boss, lead, mate, outsider]));
});

test('mayManageUserAuth: кнопка «Изменить» у тех сотрудников, которых сервер даёт править', async () => {
  const hrGroup = addRole('staff', ['settings.users', 'deals.create', 'deals.edit'], 'group');
  const hrAll = addRole('staff', ['settings.users', 'deals.create', 'deals.edit']);
  const hrPipes = addRole('staff', ['settings.users', 'deals.create'], 'all', 'assigned');
  const narrow = addRole('staff', ['deals.create'], 'own');
  const narrowPipes = addRole('staff', ['deals.create'], 'all', 'assigned');
  const owner2 = addUser(addRole('owner', []));
  const hr = addUser(hrGroup, groupA);
  const hrWhole = addUser(hrAll, groupA);
  const hrPiped = addUser(hrPipes, null, [pipeA.id]);
  const mate = addUser(narrow, groupA);
  const stranger = addUser(narrow, groupB);
  const wider = addUser(addRole('staff', ['deals.create', 'deals.delete'], 'own'), groupA);
  const noGroup = addUser(narrow);
  const pipedIn = addUser(narrowPipes, null, [pipeA.id]);
  const pipedOut = addUser(narrowPipes, null, [pipeA.id, pipeB.id]);
  const expected = {
    [ownerId]: [owner2, hr, hrWhole, hrPiped, mate, stranger, wider, noGroup, pipedIn, pipedOut],
    // своего отдела, не шире своей роли и не себя
    [hr]: [mate],
    [hrWhole]: [hr, hrPiped, mate, stranger, noGroup, pipedIn, pipedOut],
    // только с воронками из своего набора
    [hrPiped]: [pipedIn],
  };
  const targets = [owner2, hr, hrWhole, hrPiped, mate, stranger, wider, noGroup, pipedIn, pipedOut];
  for (const who of Object.keys(expected).map(Number)) {
    const { cookie, auth, users, roles } = await side(who);
    const byServer = [];
    const byBrowser = [];
    for (const id of targets) {
      const name = db.prepare('SELECT name FROM users WHERE id=?').pluck().get(id);
      // своё имя сотрудник меняет в профиле: окно сотрудника для себя закрыто
      if (await allowed(cookie, 'PATCH', `/users/${id}`, { name })) byServer.push(id);
      if (
        mayManageUserAuth(
          auth,
          users.find(user => user.id === id),
          roles,
        )
      )
        byBrowser.push(id);
    }
    assert.deepEqual(byServer, expected[who], `сервер, сотрудник ${who}`);
    assert.deepEqual(byBrowser, byServer, `браузер, сотрудник ${who}`);
    assert.equal(mayManageUserAuth(auth, null, roles), false);
    assert.equal(mayManageUserAuth(null, users[0], roles), false);
  }
});

test('assignableRoles и mayEditRole: роли, которые браузер даёт назначить и править, — те же, что у сервера', async () => {
  const guard = ['settings.users', 'settings.roles'];
  const shapes = [
    addRole('owner', []),
    addRole('staff', ALL_RIGHTS),
    addRole('staff', ['deals.create', ...guard], 'group'),
    addRole('staff', ['deals.create', ...guard], 'own'),
    addRole('staff', ['deals.create', 'deals.delete', ...guard], 'own'),
    addRole('staff', ['deals.create', ...guard], 'all', 'assigned'),
    addRole('staff', ['deals.create'], 'own'),
    addRole('guest', ['reports.ceo'], 'all', 'assigned'),
  ];
  const seen = new Set();
  for (const roleId of shapes.slice(0, 6)) {
    const who = addUser(roleId, groupA, [pipeA.id]);
    const { cookie, auth, roles } = await side(who);
    const own = roles.filter(role => shapes.includes(role.id));
    const assigned = [];
    const edited = [];
    for (const role of own) {
      const body = {
        name: 'Новый',
        email: `made-${++no}@example.test`,
        password: 'member-password',
        role_id: role.id,
        group_id: groupA,
        pipeline_ids: [pipeA.id],
      };
      if (await allowed(cookie, 'POST', '/users', body)) assigned.push(role.id);
      if (await allowed(cookie, 'PATCH', `/roles/${role.id}`, { name: role.name })) edited.push(role.id);
    }
    assert.deepEqual(
      assignableRoles(auth, own).map(role => role.id),
      assigned,
      `назначает роль ${roleId}`,
    );
    assert.deepEqual(
      own.filter(role => mayEditRole(auth, role)).map(role => role.id),
      edited,
      `правит роль ${roleId}`,
    );
    for (const role of own.filter(role => role.kind !== 'guest'))
      assert.equal(mayAssignRole(auth, role), assigned.includes(role.id), `${roleId} → ${role.id}`);
    seen.add(assigned.length);
  }
  assert.ok(seen.size > 2, 'разные роли назначают разное');
  assert.deepEqual(assignableRoles(null, [{ kind: 'staff' }]), []);
  assert.deepEqual(assignableRoles({ role_kind: 'owner' }, null), []);
  assert.equal(mayEditRole(null, { kind: 'staff' }), false);
  assert.equal(mayEditRole({ role_kind: 'owner' }, null), false);
});

test('mayInviteGuestAuth, inviteRoles, invitePipelines: окно приглашения предлагает ровно то, что сервер разрешит', async () => {
  const rights = ['settings.users', 'reports.ceo'];
  const people = [
    ownerId,
    addUser(addRole('staff', rights)),
    addUser(addRole('staff', rights, 'all', 'assigned'), null, [pipeA.id]),
    addUser(addRole('staff', rights, 'group'), groupA),
    addUser(addRole('staff', ['settings.users'])),
  ];
  const targets = [
    addRole('guest', ['reports.ceo'], 'all', 'assigned'),
    addRole('guest', [], 'all', 'assigned'),
    addRole('staff', [], 'own'),
    addRole('owner', []),
  ];
  const pipes = [pipeA, pipeB];
  let yes = 0;
  let total = 0;
  for (const who of people) {
    const { cookie, auth, roles } = await side(who);
    const own = roles.filter(role => targets.includes(role.id));
    assert.equal(own.length, targets.length);
    const invites = async (role, ids) =>
      allowed(cookie, 'POST', '/invites', { role_id: role.id, pipeline_ids: ids, access: { days: 14 } });
    for (const role of own)
      for (const ids of [[], [pipeA.id], [pipeB.id], [pipeA.id, pipeB.id]]) {
        const made = await invites(role, ids);
        total += 1;
        yes += made;
        assert.equal(mayInviteGuestAuth(auth, role, ids), made, `сотрудник ${who}, роль ${role.id}, воронки [${ids}]`);
      }
    const mine = invitePipelines(auth, pipes).map(pipe => pipe.id);
    assert.deepEqual(mine, auth.pipeline_ids ?? [pipeA.id, pipeB.id], `воронки, сотрудник ${who}`);
    const offered = inviteRoles(auth, own).map(role => role.id);
    const accepted = [];
    for (const role of own) if (await invites(role, [pipeA.id])) accepted.push(role.id);
    assert.deepEqual(offered, accepted, `роли, сотрудник ${who}`);
  }
  assert.ok(yes > 0 && yes < total, `разрешено ${yes} из ${total}`);
  assert.deepEqual(inviteRoles(null, [{ kind: 'guest' }]), []);
  assert.deepEqual(inviteRoles({ role_kind: 'owner' }, null), []);
});

test('срок доступа из окна приглашения сервер принимает; дата — не раньше завтрашней по Москве', async () => {
  const role_id = addRole('guest', [], 'all', 'assigned');
  const invite = access => allowed(owner, 'POST', '/invites', { role_id, pipeline_ids: [pipeA.id], access });
  for (const [key] of ACCESS_CHOICES.filter(([choice]) => choice !== 'date'))
    assert.equal(await invite(accessBody(key)), true, key);
  const tomorrow = minAccessDate(Date.now());
  assert.equal(await invite(accessBody('date', tomorrow)), true, tomorrow);
  const today = new Date(Date.parse(tomorrow) - 86400000).toISOString().slice(0, 10);
  assert.equal(await invite(accessBody('date', today)), false, 'сегодня по Москве — уже нельзя');
});

test('mayCopyPipeline: кнопку «Копировать» воронки видят те же роли, которых пускает сервер', async () => {
  for (const kind of ['owner', 'staff', 'guest'])
    for (const rights of [[], ['settings.pipelines', 'deals.create']]) {
      const user = addUser(addRole(kind, rights), null, [pipeA.id]);
      const cookie = sessionCookie(db, user);
      const r = await call(cookie, 'GET', `/pipelines/${pipeA.id}/copy-preview`);
      assert.ok([200, 403].includes(r.status), JSON.stringify(r.body));
      assert.equal(mayCopyPipeline(await get(cookie, '/me')), r.status === 200, `${kind} ${rights}`);
    }
});

// Поле-мессенджер в карточке: без see.contact_details его прячет сервер (access.rs, messenger), а кнопку «Написать»
// по тому же названию рисует браузер
test('поле-мессенджер: кнопка «Написать» и скрытие на сервере — у одних и тех же названий', async () => {
  const names = ['Telegram', 'телеграм', 'TG', 'WhatsApp', 'Whats App', 'ватсап', 'Вотсап', 'Город', 'tags', 'Сайт'];
  const contact = Number(db.prepare("INSERT INTO contacts (name) VALUES ('Мессенджеры')").run().lastInsertRowid);
  for (const name of names) {
    const id = db
      .prepare("INSERT INTO custom_fields (entity_type,name,field_type) VALUES ('contact',?,'text')")
      .run(name).lastInsertRowid;
    db.prepare("INSERT INTO custom_field_values (field_id,entity_id,value) VALUES (?,?,'ник')").run(id, contact);
  }
  const cookie = sessionCookie(db, addUser(addRole('staff', ['section.base'], 'all', 'all')));
  const fields = (await get(cookie, `/contacts/${contact}`)).custom_fields;
  const hidden = fields.filter(field => names.includes(field.name) && field.value !== 'ник').map(field => field.name);
  assert.deepEqual(hidden.sort(), names.filter(name => MESSENGER_FIELD.test(name)).sort());
  assert.equal(hidden.length, 7);
});
