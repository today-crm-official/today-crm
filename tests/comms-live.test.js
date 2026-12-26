// Ждущий запрос переписки:
// GET /api/comms/wait?after=<номер события>. Опроса раз в несколько секунд нет: у вкладки один ждущий запрос, сервер
// держит его до 25 с и отвечает сразу, как пришло событие по сделке или заявке, которую сотрудник видит (see.notes).
// События раздаются из памяти процесса (кольцо последних событий), в покое база не читается. Не больше трёх ждущих
// запросов на сотрудника — сверх 429. Номер старше кольца или из другого запуска — { reset: true }: браузер один раз
// перечитывает, что нужно
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { ADMIN_LOGIN, startApi, uniq } from './api-harness.mjs';
import { bridge, bridgeKey, enter, sleep, waitFor, withServer } from './comms-kit.mjs';
import { oldToRights, roleForRights } from './crm-kit.mjs';
import { sqlTrace } from './sql-trace.mjs';

const trace = sqlTrace();
const api = await startApi('comms-live', trace.env);
const { db, admin, owner, stages, base } = api;
const activeStage = stages.find(stage => stage.kind === 'active');
const RING_SIZE = 1000;

// --- данные ---
function newLink(kind = 'messaging') {
  const { id: keyId, token } = bridgeKey(db, uniq('Ключ'));
  const id = Number(
    db
      .prepare('INSERT INTO integration_links (name,kind,channels_json,pipeline_id,api_key_id) VALUES (?,?,?,?,?)')
      .run(uniq('Подключение'), kind, JSON.stringify(['whatsapp']), activeStage.pipeline_id, keyId).lastInsertRowid,
  );
  return { id, token };
}
const link = newLink();

let phoneSeq = 2000;
const newPhone = () => `+7 916 444-${phoneSeq++}`;
function dealOf(ownerId = owner.id) {
  const phone = newPhone();
  const contactId = Number(
    db.prepare('INSERT INTO contacts (name,phone) VALUES (?,?)').run(uniq('Контакт'), phone).lastInsertRowid,
  );
  const dealId = Number(
    db
      .prepare('INSERT INTO deals (name,stage_id,contact_id,owner_id) VALUES (?,?,?,?)')
      .run(uniq('Сделка'), activeStage.id, contactId, ownerId).lastInsertRowid,
  );
  db.prepare('INSERT INTO deal_contacts (deal_id,contact_id) VALUES (?,?)').run(dealId, contactId);
  return { dealId, phone };
}

// сообщение мостика по HTTP: ответ { id, deal_id } или { id, inbox_lead_id }
async function bridgeMessage(phone, text = 'Добрый день') {
  const { status, data } = await bridge(base, link.token, 'messages', {
    external_id: uniq('m').replace(' ', '-'),
    direction: 'incoming',
    channel: 'whatsapp',
    peer: phone,
    text,
  });
  assert.equal(status, 201, JSON.stringify(data));
  return data;
}

const MEMBER_RIGHTS = oldToRights({
  role: 'member',
  deal_access: 'all',
  task_access: 'all',
  contact_access: 'all',
  company_access: 'all',
  permissions_json: '{}',
}).rights;
async function member(name, { drop = [], scope = 'all' } = {}) {
  const roleId = roleForRights(
    db,
    MEMBER_RIGHTS.filter(code => !drop.includes(code)),
    scope,
  );
  const credentials = { email: `${uniq('m').replace(/\s/g, '')}@example.test`, password: 'member-passphrase-1' };
  const user = await admin.post('/users', { name, ...credentials, role_id: roleId }, 201);
  const client = api.newClient();
  await client.logIn(credentials);
  return { user, client };
}

// ждущий запрос: { promise (→ { status, data, at, retry }), abort }
function wait(client, after) {
  const controller = new AbortController();
  const promise = client
    .raw(`/comms/wait${after === undefined ? '' : `?after=${after}`}`, { signal: controller.signal })
    .then(async reply => ({
      status: reply.status,
      retry: reply.headers.get('Retry-After'),
      data: await reply.json(),
      at: performance.now(),
    }));
  promise.catch(() => {});
  return { promise, abort: () => controller.abort() };
}
const lastId = async (client = admin) => (await wait(client).promise).data.last;
// ответ пришёл не раньше ms: null, если ещё ждёт
const settled = (promise, ms) => Promise.race([promise, sleep(ms).then(() => null)]);
// запросы ушли и встали в ожидание: на ответ без события серверу хватает нескольких миллисекунд
const waiting = async (...held) => {
  for (const { promise } of held) assert.equal(await settled(promise, 60), null, 'без события запрос ждёт');
};

const ownOnly = await member('Только свои', { scope: 'own' });
const noNotes = await member('Без истории', { drop: ['see.notes'] });
const noInbox = await member('Без входящих', { drop: ['section.inbox'] });

test('без after — сразу номер последнего события', async () => {
  const first = await wait(admin).promise;
  assert.equal(first.status, 200);
  assert.deepEqual(first.data.events, []);
  assert.ok(Number.isSafeInteger(first.data.last));
  // неверный номер — 400
  assert.equal((await wait(admin, 'abc').promise).status, 400);
});

test('ждущий запрос отвечает за 50 мс после события', async () => {
  const { dealId, phone } = dealOf();
  const after = await lastId();
  const held = wait(admin, after);
  await waiting(held);
  const sent = await bridgeMessage(phone);
  const bridgeDone = performance.now();
  const { status, data, at } = await held.promise;
  assert.equal(status, 200);
  assert.ok(at - bridgeDone < 50, `ответ через ${Math.round(at - bridgeDone)} мс после мостика`);
  assert.equal(data.events.length, 1);
  assert.deepEqual(
    {
      what: data.events[0].what,
      communication_id: data.events[0].communication_id,
      deal_id: data.events[0].deal_id,
    },
    { what: 'new', communication_id: sent.id, deal_id: dealId },
  );
  assert.equal(data.last, data.events[0].id);
  // событие уже было до запроса — ответ сразу, из памяти
  const again = await wait(admin, after).promise;
  assert.deepEqual(
    again.data.events.map(event => event.communication_id),
    [sent.id],
  );
});

test('без события — пустой ответ через срок ожидания (в тесте 300 мс вместо 25 с)', async () => {
  await withServer({ TODAY_CRM_COMMS_WAIT_MS: '300' }, async second => {
    const client = await enter(second, ADMIN_LOGIN);
    const after = await lastId(client);
    const started = performance.now();
    const { status, data, at } = await wait(client, after).promise;
    assert.equal(status, 200);
    assert.deepEqual(data.events, []);
    assert.equal(data.last, after);
    assert.ok(at - started >= 290 && at - started < 1500, `ответ через ${Math.round(at - started)} мс`);
  });
});

test('событие по невидимой сделке ждущему не приходит', async () => {
  const foreign = dealOf(owner.id);
  const own = dealOf(ownOnly.user.id);
  const after = await lastId(ownOnly.client);
  const held = wait(ownOnly.client, after);
  const blind = wait(noNotes.client, after);
  await waiting(held, blind);
  await bridgeMessage(foreign.phone, 'чужая сделка');
  assert.equal(await settled(held.promise, 150), null, 'чужая сделка запрос не будит');
  const mine = await bridgeMessage(own.phone, 'своя сделка');
  const { data } = await held.promise;
  assert.deepEqual(
    data.events.map(event => event.communication_id),
    [mine.id],
  );
  // без see.notes переписки не видно совсем: и своя сделка запрос не будит
  assert.equal(await settled(blind.promise, 150), null);
  blind.abort();
});

test('заявка «Входящих»: событие видно с разделом «Входящие», без него — нет', async () => {
  const after = await lastId();
  const withInbox = wait(admin, after);
  const without = wait(noInbox.client, after);
  await waiting(withInbox, without);
  const sent = await bridgeMessage(newPhone(), 'незнакомый номер');
  assert.ok(sent.inbox_lead_id);
  const { data } = await withInbox.promise;
  assert.deepEqual(
    data.events.map(event => [event.communication_id, event.inbox_lead_id]),
    [[sent.id, sent.inbox_lead_id]],
  );
  assert.equal(await settled(without.promise, 150), null);
  without.abort();
});

test('четвёртый ждущий запрос сотрудника — 429; закрытый запрос место освобождает', async () => {
  const after = await lastId();
  const held = [wait(admin, after), wait(admin, after), wait(admin, after)];
  await waiting(...held);
  const fourth = await wait(admin, after).promise;
  assert.equal(fourth.status, 429);
  assert.ok(Number(fourth.retry) >= 1);
  // другой сотрудник ждёт как обычно
  const other = wait(ownOnly.client, after);
  await waiting(other);
  // вкладку закрыли — запрос уходит из ожидания, место свободно
  held[0].abort();
  let fresh;
  const seated = await waitFor(async () => {
    fresh = wait(admin, after);
    return (await settled(fresh.promise, 60)) === null;
  });
  assert.ok(seated, 'место закрытого запроса не освободилось');
  for (const item of [...held.slice(1), fresh, other]) item.abort();
});

test('в покое база не читается: ждущие запросы не делают запросов к базе', async () => {
  const after = await lastId();
  const held = [wait(admin, after), wait(ownOnly.client, after)];
  await waiting(...held);
  trace.take();
  await sleep(300);
  assert.deepEqual(trace.take(), [], 'ждущие запросы читали базу');
  for (const item of held) item.abort();
});

test('номер старше кольца или из будущего — reset: браузер перечитывает один раз', async () => {
  const { phone } = dealOf();
  const after = await lastId();
  for (let i = 0; i < RING_SIZE + 5; i++) await bridgeMessage(phone);
  const old = await wait(admin, after).promise;
  assert.equal(old.status, 200);
  assert.equal(old.data.reset, true);
  assert.equal(old.data.last, after + RING_SIZE + 5);
  const future = await wait(admin, old.data.last + 10).promise;
  assert.equal(future.data.reset, true);
  // номер из кольца — обычный ответ
  const fresh = await wait(admin, old.data.last - 2).promise;
  assert.equal(fresh.data.reset, undefined);
  assert.equal(fresh.data.events.length, 2);
});

test('статус отправленного (PATCH мостика) и повтор события — тоже события', async () => {
  const { dealId, phone } = dealOf();
  const callLink = newLink('telephony');
  const after = await lastId();
  const event = { external_id: 'live-call-1', direction: 'incoming', from: phone, status: 'answered' };
  const { data: first } = await bridge(base, callLink.token, 'calls', event);
  assert.equal((await bridge(base, callLink.token, 'calls', { ...event, duration_sec: 5 })).status, 200);
  const { data } = await wait(admin, after).promise;
  assert.deepEqual(
    data.events.map(event => [event.what, event.communication_id, event.deal_id]),
    [
      ['new', first.id, dealId],
      ['status', first.id, dealId],
    ],
  );
  // PATCH /api/v1/messages/:id: статус отправленного из CRM поднялся — событие status; тот же статус ещё раз — нет
  const sent = Number(
    db
      .prepare(
        "INSERT INTO deal_communications (deal_id,kind,direction,body,source,integration_id,channel,peer,status) VALUES (?,'message','outgoing','Счёт','integration',?,'whatsapp',?,'pending')",
      )
      .run(dealId, link.id, phone).lastInsertRowid,
  );
  const patch = status => bridge(base, link.token, 'messages/' + sent, { status }, 'PATCH');
  const before = data.last;
  const held = wait(admin, before);
  await waiting(held);
  assert.equal((await patch('delivered')).status, 200);
  const delivered = await held.promise;
  assert.deepEqual(
    delivered.data.events.map(event => [event.what, event.communication_id, event.deal_id]),
    [['status', sent, dealId]],
  );
  assert.equal((await patch('delivered')).status, 200);
  assert.equal(await lastId(), delivered.data.last, 'повтор того же статуса — без события');
});

// видимость считается один раз на событие и ждущего: «только свои» при потоке чужих событий
// не перепроверяет на каждой рассылке всё, что пришло после его after
test('видимость события проверяется один раз на ждущего, без повторов на каждой рассылке', async () => {
  const COUNT = 40;
  const foreign = Array.from({ length: COUNT }, () => dealOf(owner.id));
  const mine = dealOf(ownOnly.user.id);
  // видимость сделки сервер проверяет одним и тем же запросом; какой это запрос, показывает своё событие
  const lookup = async (client, run) => {
    const held = wait(client, await lastId(client));
    await waiting(held);
    trace.take();
    await run();
    await sleep(30);
    return { held, sql: trace.take() };
  };
  const quiet = await lookup(noNotes.client, () => bridgeMessage(mine.phone));
  quiet.held.abort();
  const own = await lookup(ownOnly.client, () => bridgeMessage(mine.phone));
  assert.equal((await own.held.promise).data.events.length, 1);
  const check = own.sql.find(sql => !quiet.sql.includes(sql) && /\bdeals\b/.test(sql));
  assert.ok(check, 'запроса видимости сделки нет в журнале');

  const flood = await lookup(ownOnly.client, async () => {
    for (const { phone } of foreign) await bridgeMessage(phone); // каждое событие — своя рассылка
  });
  assert.equal(flood.sql.filter(sql => sql === check).length, COUNT);
  assert.equal(await settled(flood.held.promise, 30), null, 'чужие события запрос не будят');
  flood.held.abort();
});

// перенос заявки в сделку (moved): событие уходит после транзакции принятия; номер, который сотрудник не видит
// (заявка без раздела «Входящие», сделка без доступа), в событии пустой
test('принятие заявки: событие moved после транзакции, невидимый номер пустой', async () => {
  const sent = await bridgeMessage(newPhone(), 'хочу купить');
  const after = await lastId();
  const full = wait(admin, after);
  const noLead = wait(noInbox.client, after);
  await waiting(full, noLead);
  const { deal_id: dealId } = await admin.post(`/inbox/${sent.inbox_lead_id}/accept`, { stage_id: activeStage.id });
  const moved = event => [event.what, event.deal_id, event.inbox_lead_id];
  assert.deepEqual((await full.promise).data.events.map(moved), [['moved', dealId, sent.inbox_lead_id]]);
  assert.deepEqual((await noLead.promise).data.events.map(moved), [['moved', dealId, null]]);
});

test('перенос записей заявки в откаченной транзакции событий не даёт', async () => {
  const sent = await bridgeMessage(newPhone(), 'откат');
  const leadOf = id => db.prepare('SELECT inbox_lead_id FROM deal_communications WHERE id=?').pluck().get(id);
  const last = await lastId();
  // принятие падает на переносе записей: сделка и контакт к этому времени заведены, откатывается всё
  db.exec(`CREATE TRIGGER fail_accept AFTER UPDATE OF deal_id ON deal_communications WHEN NEW.id=${sent.id}
    BEGIN SELECT RAISE(ABORT,'откат'); END`);
  try {
    await admin.post(`/inbox/${sent.inbox_lead_id}/accept`, { stage_id: activeStage.id }, 500);
  } finally {
    db.exec('DROP TRIGGER fail_accept');
  }
  assert.equal(await lastId(), last);
  assert.equal(leadOf(sent.id), sent.inbox_lead_id);
});
