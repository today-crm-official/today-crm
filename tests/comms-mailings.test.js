// Рассылки по перепискам: права, отбор получателей, правка и запуск, отправка по таймеру сервера. Часы, паузы, сутки без
// повторов, лимит и срок ответа мостика — rust/crates/crm-core/src/comms/mailings/queue_tests.rs
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { startApi } from './api-harness.mjs';
import { bridge, sleep, waitFor, withServer } from './comms-kit.mjs';
import { roleForRights, threadKey } from './crm-kit.mjs';
import { planOf, sqlTrace } from './sql-trace.mjs';

const trace = sqlTrace();
const { admin, base, db, owner, addMember, pipeline, stages } = await startApi('mailings', trace.env);
const stage = stages.find(s => s.kind === 'active').id;
// вторая программа на той же базе, у которой рассылки идут каждые 20 мс, а не раз в секунду
const ticking = run => withServer({ TODAY_CRM_MAILING_TICK_MS: '20' }, run);
const make = (code, fields = {}) =>
  admin.post(
    '/integrations/links',
    {
      kind: 'messaging',
      name: code,
      channels: [{ code, title: code }],
      pipeline_id: pipeline.id,
      url: 'https://bridge.example.test/send',
      ...fields,
    },
    201,
  );
const form = link => ({
  integration_id: link.id,
  channel: link.name,
  name: 'Новости',
  text: '{имя} · {менеджер} · {сделка}',
  pause_sec: 20,
});
const create = (link, extra = {}, who = admin) => who.post('/mailings', { ...form(link), ...extra }, 201);
const act = (id, action, status = 200, who = admin) => who.post('/mailings/' + id + '/' + action, {}, status);
// окно рассылки — круглые сутки: тест идёт в любое время
const allDay = id => db.prepare("UPDATE mailings SET start_time='00:00',end_time='00:00' WHERE id=?").run(id);
const reached = (id, check) => waitFor(() => check(get(id)));
const get = id => db.prepare('SELECT * FROM mailings WHERE id=?').get(id);
let seq = 0;
function chat(
  link,
  {
    user = owner.id,
    peer = 'tg@' + ++seq,
    contact,
    direction = 'incoming',
    deleted = false,
    days = 0,
    tag = 'VIP',
    channel = link.name,
  } = {},
) {
  const contactId =
    contact || db.prepare("INSERT INTO contacts(name,owner_id) VALUES ('Анна',?)").run(user).lastInsertRowid;
  const deal = db
    .prepare("INSERT INTO deals(name,stage_id,owner_id,contact_id,tags,deleted_at) VALUES ('Счёт',?,?,?,?,?)")
    .run(stage, user, contactId, tag, deleted ? '2025-01-01' : null).lastInsertRowid;
  const key = threadKey(db, link.id, channel, peer);
  db.prepare(
    `INSERT INTO deal_communications (deal_id,kind,direction,source,integration_id,channel,peer,conv_key,body,created_at)
    VALUES (?,'message',?,'integration',?,?,?,?,'Текст',datetime('now',?))`,
  ).run(deal, direction, link.id, channel, peer, key, '-' + days + ' days');
  return { deal, key, contactId, peer, path: '/deals/' + deal + '/mailing-contact?thread=' + key };
}

test('только входящие живых видимых сделок, тот же аккаунт, фильтры, отказ и повторная проверка', async () => {
  const link = await make('eligible');
  const { user, client } = await addMember('Менеджер');
  // Редактор ролей запрещает сочетание настроек интеграций с узкой видимостью. Проверяем защиту и на старой роли.
  db.prepare('UPDATE users SET role_id=? WHERE id=?').run(
    roleForRights(db, ['settings.integrations', 'deals.edit', 'see.notes'], 'own'),
    user.id,
  );
  const mine = { user: user.id, days: 5 };
  const first = chat(link, mine);
  chat(link, { ...mine, direction: 'outgoing' });
  chat(link, { ...mine, deleted: true });
  chat(link, { ...mine, channel: 'foreign' });
  chat(link, { days: 5 });
  const prefs = await client.get(first.path);
  assert.equal(prefs.blocked, false);
  const block = blocked => client.put(first.path, { blocked, contact_id: first.contactId });
  await block(true);
  assert.equal((await create(link, {}, client)).count, 0);
  await block(false);
  chat(link, { ...mine, days: 8 });
  chat(link, { ...mine, days: 1 });
  chat(link, { ...mine, tag: 'VIP2' });
  const filters = {
    pipeline_id: pipeline.id,
    stage_id: stage,
    owner_id: user.id,
    tag: 'vip',
    min_days: 3,
    max_days: 6,
  };
  const { mailing, items, count } = await create(link, { filters }, client);
  assert.equal(count, 1);
  assert.deepEqual(items, [{ deal_id: first.deal, deal_name: 'Счёт', contact_name: 'Анна' }]);
  await act(mailing.id, 'start', 404);
  await act(mailing.id, 'start', 200, client);
  chat(link, mine);
  await block(true);
  allDay(mailing.id);
  await ticking(() => reached(mailing.id, row => row.state === 'done'));
  assert.equal(get(mailing.id).skipped, 1);
  assert.equal(get(mailing.id).state, 'done');
});

test('нет загрузки списков, проверка полей, ролей, назначения, личного ключа и повторного запуска', async () => {
  const link = await make('rights'),
    { client, user } = await addMember('Другой');
  chat(link);
  for (const extra of [
    { recipients: [1] },
    { filters: { peer: '@client' } },
    { pause_sec: 19 },
    { start_time: '24:00' },
    { filters: { min_days: 4, max_days: 3 } },
  ])
    await admin.post('/mailings', { ...form(link), ...extra }, 400);
  await client.get('/mailings', 403);
  await client.post('/mailings', form(link), 403);
  const { mailing } = await create(link, { pause_sec: undefined });
  assert.deepEqual([mailing.pause_sec, mailing.start_time, mailing.end_time], [60, '10:00', '20:00']);
  const key = await admin.post('/me/keys', { kind: 'personal', name: 'Проверка' }, 201);
  const headers = { Authorization: 'Bearer ' + key.token };
  assert.equal((await admin.raw('/mailings/' + mailing.id + '/start', { method: 'POST', headers })).status, 403);
  const senders = sender_ids => admin.patch('/integrations/links/' + link.id, { sender_ids });
  await senders([user.id]);
  assert.ok(!(await admin.get('/mailings/accounts')).some(l => l.integration_id === link.id));
  await admin.post('/mailings', form(link), 403);
  await act(mailing.id, 'start', 403);
  await senders([]);
  await act(mailing.id, 'start');
  await act(mailing.id, 'start', 409);
  await act((await create(link)).mailing.id, 'start', 409);
  await senders([user.id]);
  await act(mailing.id, 'stop', 403);
  await ticking(() => reached(mailing.id, row => row.state === 'paused'));
  assert.equal(get(mailing.id).reason, 'access');
  await senders([]);
  await act(mailing.id, 'stop');
});

test('таймер сервера: сообщение, ответ мостика, ошибка и повтор, метка только в ленте', async () => {
  const link = await make('timer');
  chat(link);
  chat(link);
  const { mailing } = await create(link);
  const { id } = await act(mailing.id, 'start');
  allDay(id);
  const messages = db
    .prepare('SELECT message_id FROM mailing_recipients WHERE mailing_id=? AND message_id IS NOT NULL ORDER BY seq')
    .pluck();
  const payload = () =>
    JSON.parse(
      db
        .prepare("SELECT payload_json FROM webhook_events WHERE event_type='message.send' ORDER BY id DESC LIMIT 1")
        .pluck()
        .get(),
    );
  const answer = async (message, status) =>
    assert.equal((await bridge(base, link.token, 'messages/' + message, { status }, 'PATCH')).status, 200);
  await ticking(async () => {
    assert.ok(await waitFor(() => messages.all(id).length === 1), 'сообщение не ушло');
    const [message] = messages.all(id);
    const row = db.prepare('SELECT * FROM deal_communications WHERE id=?').get(message);
    assert.deepEqual([row.subject, row.user_id, row.status], ['mailing', owner.id, 'pending']);
    assert.equal(row.body, 'Анна · Owner · Счёт');
    const sent = payload();
    assert.deepEqual([sent.text, sent.manager.id, sent.to], [row.body, owner.id, row.peer]);
    assert.ok(!('subject' in sent));
    await answer(message, 'failed');
    assert.equal(get(id).errors, 1);
    await admin.post('/deals/' + row.deal_id + '/communications/' + message + '/retry', {});
    assert.deepEqual(payload(), sent);
    // пауза вышла, но прошлая доставка ещё без ответа: второе сообщение ждёт его
    const hurry = () => db.prepare('UPDATE mailings SET next_ms=0 WHERE id=?').run(id);
    hurry();
    assert.ok(await reached(id, now => now.reason === 'pending'));
    await answer(message, 'sent');
    assert.deepEqual([get(id).sent, get(id).errors], [1, 0]);
    await act(id, 'pause');
    hurry();
    await sleep(100);
    assert.equal(messages.all(id).length, 1, 'на паузе рассылка молчит');
    await act(id, 'resume');
    assert.ok(await waitFor(() => messages.all(id).length === 2), 'второе сообщение не ушло');
    await answer(messages.all(id)[1], 'sent');
    hurry();
    assert.ok(await reached(id, now => now.state === 'done'));
    assert.equal(get(id).sent, 2);
  });
  await act(id, 'resume', 409);
});

test('правка только в черновике, остановленную не продолжить', async () => {
  const link = await make('draft');
  chat(link);
  const { mailing } = await create(link);
  const path = '/mailings/' + mailing.id;
  const changed = await admin.put(path, { ...form(link), name: 'Новый текст' });
  assert.equal(changed.mailing.name, 'Новый текст');
  await act(mailing.id, 'start');
  await admin.put(path, form(link), 409);
  await act(mailing.id, 'stop');
  assert.equal(get(mailing.id).state, 'stopped');
  await act(mailing.id, 'resume', 409);
});

test('2 000 уникальных получателей, первые 20, страницы и планы индексов', async () => {
  const link = await make('large');
  db.transaction(() => {
    for (let i = 0; i < 2003; i++) chat(link);
  })();
  const last = chat(link);
  chat(link, { peer: last.peer });
  trace.take();
  const { mailing, count, items } = await create(link);
  assert.equal(count, 2000);
  assert.equal(items.length, 20);
  await act(mailing.id, 'start');
  const url = '/mailings/' + mailing.id + '/recipients?limit=30';
  const page = await admin.raw(url);
  assert.equal(page.headers.get('x-total-count'), '2000');
  assert.equal(page.headers.get('x-next-offset'), '30');
  assert.equal((await page.json()).length, 30);
  assert.equal((await admin.get(url + '&offset=1998')).length, 2);
  await admin.get(last.path);
  allDay(mailing.id);
  const event = db.prepare('SELECT max(id) FROM webhook_events').pluck();
  const before = event.get();
  await ticking(async () => assert.ok(await waitFor(() => event.get() > before)));
  await act(mailing.id, 'stop');
  const queries = trace.queries();
  const find = (what, ...marks) => {
    const sql = queries.find(text => marks.every(mark => text.includes(mark)));
    assert.ok(sql, 'нет в журнале: ' + what);
    return [what, sql];
  };
  for (const [what, sql] of [
    find('отбор', 'INDEXED BY idx_mailing_account', '@before'),
    find('проверка перед отправкой', 'INDEXED BY sqlite_autoindex_comms_chats_1', '@thread'),
    find('отказ клиента', 'mailing_optouts', 'contact_name'),
    find('чья очередь', 'FROM mailings', 'next_ms<='),
    find('следующий получатель', 'FROM mailing_recipients', 'ORDER BY seq LIMIT 1'),
  ]) {
    const plan = planOf(db, sql).join('\n');
    assert.doesNotMatch(plan, /SCAN |TEMP B-TREE/, what);
    assert.match(plan, /SEARCH /, what);
  }
});
