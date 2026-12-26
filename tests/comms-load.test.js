// Нагрузка от переписки: ни длинная
// переписка, ни мостик, ни менеджер не могут перегрузить сервер.
// - карточка сделки несёт последние 30 записей переписки и курсор, раньше — GET /api/deals/:id/communications страницами
//   по ключу id < before; ответ тот же, что прежняя карточка целиком (сравнение с копией прежнего запроса);
// - у ключа подключения своё ведро частоты: 30 разом, 10 в секунду, сверх — 429 с Retry-After; тело события
//   до 64 КБ;
// - новых заявок от одного подключения не больше 60 в минуту, дальше — в последнюю заявку с пометкой;
// - «Написать» и «Позвонить» — не больше 30 в минуту на сотрудника;
// - превью фото от клиента считается при первом показе в отдельном потоке и дальше отдаётся с диска.
// Пределы потоков записи (2 на сотрудника — 429, 20 на CRM — 503) — tests/comms-recording.test.js
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { existsSync, readdirSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { join } from 'node:path';
import { startApi, uniq } from './api-harness.mjs';
import { bridge, bridgeKey, listen, sleep, withServer } from './comms-kit.mjs';
import { oldToRights, roleForRights, threadKey } from './crm-kit.mjs';

// предел частоты включён (в тестах он выключен по умолчанию): ведро ключа подключения — своё, со своими 30 и 10 в
// секунду; ведро сессии здесь широкое, чтобы остальные запросы файла в него не упирались
process.env.RATE_LIMIT = 'on';
process.env.RATE_LIMIT_BURST = '100000';
process.env.RATE_LIMIT_RPS = '100000';
// вебхуки «Позвонить» — на 127.0.0.1 (сам вебхук не доставляется: обработчик очереди выключен)
process.env.TODAY_CRM_WEBHOOK_ALLOWED_HOSTS = '127.0.0.1';
// сервис вложений слушает 127.0.0.1
process.env.TODAY_CRM_COMMS_MEDIA_ALLOWED_HOSTS = '127.0.0.1';

const api = await startApi('comms-load');
const { db, admin, owner, stages, base } = api;
const activeStage = stages.find(stage => stage.kind === 'active');
const LEADS_PER_MINUTE = 60;
const FLOOD_MARK = 'Много звонков подряд: события с новых номеров сверх 60 в минуту собраны в этой заявке';
const SENDS_PER_MINUTE = 30;

const require = createRequire(import.meta.url);
const { PNG } = require('../vendor/pngjs-7.0.0/lib/png.js');
const jpeg = require('../vendor/jpeg-js-0.4.4/index.js');

// --- данные ---
function newLink(kind = 'telephony') {
  const { id: keyId, token } = bridgeKey(db, uniq('Ключ'));
  const id = Number(
    db
      .prepare('INSERT INTO integration_links (name,kind,channels_json,pipeline_id,api_key_id) VALUES (?,?,?,?,?)')
      .run(uniq('Подключение'), kind, JSON.stringify(['whatsapp']), activeStage.pipeline_id, keyId).lastInsertRowid,
  );
  return { id, token };
}
let phoneSeq = 1000;
const newPhone = () => `+7 916 333-${phoneSeq++}`;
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
  return { dealId, phone, contactId };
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
const noDetails = await member('Без контактов', { drop: ['see.contact_details'] });
const noFiles = await member('Без файлов', { drop: ['see.files'] });
const noNotes = await member('Без истории', { drop: ['see.notes'] });
const ownOnly = await member('Только свои', { scope: 'own' });

// длинная переписка: count строк в сделке одной транзакцией — звонки, входящие и исходящие, с адресами сервиса
function longThread(dealId, count, link) {
  const insert = db.prepare(`INSERT INTO deal_communications
    (deal_id,user_id,kind,direction,body,created_at,source,integration_id,external_id,channel,peer,status,recording_url,
     external_files_json,seen_at,conv_key) VALUES (?,?,?,?,?,?,'integration',?,?,?,?,?,?,?,?,?)`);
  const conversation = threadKey(db, link.id, 'whatsapp', '+7 916 000-11-22');
  db.transaction(() => {
    for (let i = 0; i < count; i++) {
      const call = i % 20 === 0;
      const incoming = i % 3 !== 2;
      const time = new Date(Date.UTC(2026, 0, 1) + i * 60000).toISOString().slice(0, 19).replace('T', ' ');
      insert.run(
        dealId,
        incoming ? null : owner.id,
        call ? 'call' : 'message',
        incoming ? 'incoming' : 'outgoing',
        call ? '' : `Сообщение ${i} +7 916 000-00-${String(i % 100).padStart(2, '0')}`,
        time,
        link.id,
        `long-${dealId}-${i}`,
        call ? null : 'whatsapp',
        '+7 916 000-11-22',
        call ? 'answered' : incoming ? null : 'read',
        call ? 'https://records.example.com/r.mp3' : null,
        i % 7 === 0
          ? JSON.stringify([{ url: 'https://files.example.com/a.png', name: 'a.png', mime: 'image/png' }])
          : '[]',
        i === count - 1 ? null : time,
        call ? null : conversation,
      );
    }
  })();
}

// Вся переписка сделки разом, как её должен увидеть сотрудник: строка базы, где служебные столбцы заменены на то, что
// нужно окну. Правила скрытия — rust/crates/crm-core/src/access/present.rs, здесь они записаны отдельно
const phoneMask = text => text.replace(/\+7 916 000-00-\d\d/, 'скрыто');
const wholeThread = (dealId, { details = true, files = true } = {}) =>
  db
    .prepare(
      `SELECT c.*,u.name author,l.name link_name FROM deal_communications c LEFT JOIN users u ON u.id=c.user_id
       LEFT JOIN integration_links l ON l.id=c.integration_id WHERE c.deal_id=? ORDER BY c.id DESC`,
    )
    .all(dealId)
    .map(({ recording_url, external_files_json, meta_json, conv_key, thread_key, ...row }) => ({
      ...row,
      ...(conv_key ? { thread: conv_key } : {}),
      body: details ? row.body : phoneMask(row.body),
      peer: details ? row.peer : 'скрыто',
      has_recording: !!recording_url,
      external_files: files
        ? JSON.parse(external_files_json).map(({ name, mime }, n) => ({ n, name, mime, size: null }))
        : [],
      attachments: JSON.parse(row.attachments_json),
      mail: meta_json ?? thread_key ?? null,
    }));

// вся переписка через новую карточку и страницы «раньше»
async function pagedCommunications(client, dealId, limit) {
  const card = await client.get(`/deals/${dealId}`);
  const all = [...card.communications];
  let before = card.communications_before;
  let pages = 0;
  while (before) {
    const reply = await client.raw(`/deals/${dealId}/communications?before=${before}${limit ? `&limit=${limit}` : ''}`);
    assert.equal(reply.status, 200);
    const page = await reply.json();
    assert.ok(page.length <= 50);
    all.push(...page);
    before = reply.headers.get('X-Next-Before');
    pages++;
    if (before) assert.equal(Number(before), page.at(-1).id);
  }
  return { card, all, pages };
}

const threadLink = newLink('messaging');
const thread = dealOf();
longThread(thread.dealId, 5000, threadLink);

test('карточка сделки с 5000 сообщений отдаёт 30 и курсор', async () => {
  const card = await admin.get(`/deals/${thread.dealId}`);
  assert.equal(card.communications.length, 30);
  const ids = db
    .prepare('SELECT id FROM deal_communications WHERE deal_id=? ORDER BY id DESC LIMIT 30')
    .pluck()
    .all(thread.dealId);
  assert.deepEqual(
    card.communications.map(row => row.id),
    ids,
  );
  assert.equal(card.communications_before, ids.at(-1));
  // ответ карточки не растёт с длиной переписки
  const size = JSON.stringify(card).length;
  assert.ok(size < 60_000, `карточка ${size} байт`);

  // короткая переписка: курсора нет
  const short = dealOf();
  longThread(short.dealId, 3, threadLink);
  const small = await admin.get(`/deals/${short.dealId}`);
  assert.equal(small.communications.length, 3);
  assert.equal(small.communications_before, null);
});

test('страницы «раньше»: по 50, предел 50; вся переписка — тот же ответ, что прежняя карточка', async () => {
  for (const who of [
    { client: admin },
    { client: noDetails.client, sees: { details: false } },
    { client: noFiles.client, sees: { files: false } },
  ]) {
    const old = wholeThread(thread.dealId, who.sees);
    const { card, all, pages } = await pagedCommunications(who.client, thread.dealId);
    // первые 30 — последние 30 прежнего ответа, дальше — по порядку без пропусков
    assert.deepEqual(card.communications, old.slice(0, 30));
    assert.deepEqual(all, old);
    assert.equal(pages, Math.ceil((5000 - 30) / 50));
  }
  // limit больше 50 — 50, меньше — как просили
  const big = await admin.raw(`/deals/${thread.dealId}/communications?limit=500`);
  assert.equal((await big.json()).length, 50);
  const two = await admin.raw(`/deals/${thread.dealId}/communications?limit=2`);
  const rows = await two.json();
  assert.equal(rows.length, 2);
  assert.equal(Number(two.headers.get('X-Next-Before')), rows[1].id);
  // без before — последние
  const latest = db.prepare('SELECT MAX(id) FROM deal_communications WHERE deal_id=?').pluck().get(thread.dealId);
  assert.equal(rows[0].id, latest);
  // неверный before — 400
  assert.equal((await admin.raw(`/deals/${thread.dealId}/communications?before=abc`)).status, 400);
});

test('страницы «раньше»: права как у карточки', async () => {
  // невидимая сделка — 404, без see.notes — пусто
  assert.equal((await ownOnly.client.raw(`/deals/${thread.dealId}/communications`)).status, 404);
  const hidden = await noNotes.client.raw(`/deals/${thread.dealId}/communications`);
  assert.equal(hidden.status, 200);
  assert.deepEqual(await hidden.json(), []);
  assert.equal(hidden.headers.get('X-Next-Before'), null);
  const card = await noNotes.client.get(`/deals/${thread.dealId}`);
  assert.deepEqual(card.communications, []);
  assert.equal(card.communications_before, null);
  // адреса сервиса не уходят браузеру, номер без see.contact_details скрыт
  const [row] = await (await noDetails.client.raw(`/deals/${thread.dealId}/communications?limit=1`)).json();
  assert.equal(row.recording_url, undefined);
  assert.equal(row.external_files_json, undefined);
  assert.notEqual(row.peer, '+7 916 000-11-22');
  // сделка в корзине — 404
  const trashed = dealOf();
  db.prepare('UPDATE deals SET deleted_at=CURRENT_TIMESTAMP WHERE id=?').run(trashed.dealId);
  assert.equal((await admin.raw(`/deals/${trashed.dealId}/communications`)).status, 404);
});

// --- мостик ---

const callBody = phone => ({
  external_id: uniq('c').replace(' ', '-'),
  direction: 'incoming',
  from: phone,
  status: 'answered',
});
const ring = (link, body, at = base) => bridge(at, link.token, 'calls', body);

test('ключ подключения: 31-й запрос разом — 429 с Retry-After; ведро ключа своё', async () => {
  const link = newLink();
  const { phone } = dealOf();
  const started = performance.now();
  const replies = await Promise.all(Array.from({ length: 40 }, () => ring(link, callBody(phone))));
  // ведро пополняется по 10 в секунду: на медленной машине CI за время залпа приходит ещё жетон-другой
  const refill = Math.ceil(((performance.now() - started) / 1000) * 10);
  const ok = replies.filter(reply => reply.status === 201).length;
  const limited = replies.filter(reply => reply.status === 429);
  assert.ok(ok >= 30 && ok <= 31 + refill, `прошло ${ok}, пополнение за залп ${refill}`);
  assert.equal(ok + limited.length, 40, `429: ${limited.length}`);
  assert.ok(Number(limited[0].headers.get('Retry-After')) >= 1);
  // ведро ключа не задевает другое подключение и сотрудников
  assert.equal((await ring(newLink(), callBody(phone))).status, 201);
  assert.equal((await admin.raw('/me')).status, 200);
  // ведро пополняется по 10 в секунду
  await sleep(300);
  assert.equal((await ring(link, callBody(phone))).status, 201);
});

test('тело события больше 64 КБ — 413', async () => {
  const link = newLink();
  const reply = await ring(link, { ...callBody(newPhone()), pad: 'x'.repeat(70_000) });
  assert.equal(reply.status, 413);
});

// поток заявок шлём второй программе без предела частоты: здесь проверяется предел заявок, а не ведро ключа. Счёт
// заявок за минуту у каждой программы свой
const flooded = run => withServer({ RATE_LIMIT: 'off' }, run);
const each = async (list, run) => {
  const out = [];
  for (const item of list) out.push(await run(item));
  return out;
};
const saved = ({ status, data }) => {
  assert.equal(status, 201, JSON.stringify(data));
  return data;
};

// через минуту счёт начинается заново — flood_counts_one_minute в rust/crates/crm-core/src/comms/resolve.rs
test('61-я заявка подключения за минуту ложится в последнюю заявку с пометкой', () =>
  flooded(async at => {
    const link = newLink();
    const call = async (from = link, phone = newPhone()) => saved(await ring(from, callBody(phone), at)).inbox_lead_id;
    const numbers = Array(LEADS_PER_MINUTE).fill();
    const leads = await each(numbers, () => call());
    assert.equal(new Set(leads).size, LEADS_PER_MINUTE, 'до предела — заявка на номер');
    const last = leads.at(-1);
    const over = [await call(), await call(), await call()];
    assert.deepEqual(over, [last, last, last]);
    const lead = db.prepare('SELECT * FROM inbox_leads WHERE id=?').get(last);
    assert.equal(lead.message.split(FLOOD_MARK).length - 1, 1, 'пометка — один раз');
    assert.equal(db.prepare('SELECT COUNT(*) FROM deal_communications WHERE inbox_lead_id=?').pluck().get(last), 4);
    // другое подключение считает своё
    assert.ok(!leads.includes(await call(newLink())));
    // повтор номера, уже ждущего в заявке, — в свою заявку, как всегда
    const known = db.prepare('SELECT phone FROM inbox_leads WHERE id=?').pluck().get(leads[0]);
    assert.equal(await call(link, known), leads[0]);
    // последнюю заявку приняли — переполнение идёт в новую заявку, а не в принятую
    const flood = newLink();
    const floodLeads = await each(numbers, () => call(flood));
    db.prepare("UPDATE inbox_leads SET status='accepted' WHERE id=?").run(floodLeads.at(-1));
    const next = await call(flood);
    assert.ok(!floodLeads.includes(next));
    assert.equal(await call(flood), next);
  }));

// --- отправка менеджером ---

// принятие заявки переполнения : в ней сообщения многих собеседников, а контакт сделки — собеседник
// самой заявки. За контактом запоминается только он; остальные собеседники остаются незнакомыми, их следующее сообщение
// снова придёт заявкой, а не в эту сделку
test('принятие заявки переполнения: за контактом запоминается только собеседник заявки', () =>
  flooded(async at => {
    const link = newLink('messaging');
    const say = peer =>
      bridge(at, link.token, 'messages', {
        external_id: uniq('flood').replace(/\s/g, '-'),
        direction: 'incoming',
        channel: 'whatsapp',
        peer,
        text: 'Здравствуйте',
      }).then(reply => saved(reply).inbox_lead_id);
    const peers = Array.from({ length: LEADS_PER_MINUTE }, newPhone);
    const leads = await each(peers, say);
    const last = leads.at(-1);
    const strangers = [newPhone(), newPhone()];
    for (const peer of strangers) assert.equal(await say(peer), last, 'сверх предела — в последнюю заявку');
    const { deal_id: dealId } = await admin.post(`/inbox/${last}/accept`, { stage_id: activeStage.id });
    const remembered = db
      .prepare('SELECT peer FROM channel_peers WHERE integration_id=? ORDER BY peer')
      .pluck()
      .all(link.id);
    assert.deepEqual(remembered, [peers.at(-1)]);
    assert.equal(
      db.prepare('SELECT COUNT(*) FROM deal_communications WHERE deal_id=?').pluck().get(dealId),
      3,
      'все записи заявки — в сделке',
    );
  }));

test('«Позвонить» и «Написать»: 31-й запрос сотрудника за минуту — 429 с Retry-After', async () => {
  const hook = await admin.post(
    '/integrations/webhooks',
    { name: uniq('Мостик'), url: 'http://127.0.0.1:9/hook', events: ['call.requested'] },
    201,
  );
  db.prepare('UPDATE integration_links SET active=0').run();
  db.prepare('INSERT INTO integration_links (name,kind,webhook_endpoint_id) VALUES (?,?,?)').run(
    uniq('Телефония'),
    'telephony',
    hook.id,
  );
  const { dealId } = dealOf();
  const caller = await member('Звонит много');
  const call = client =>
    client.raw(`/deals/${dealId}/call`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: '{}',
    });
  for (let i = 0; i < SENDS_PER_MINUTE; i++) assert.equal((await call(caller.client)).status, 202);
  const over = await call(caller.client);
  assert.equal(over.status, 429);
  assert.ok(Number(over.headers.get('Retry-After')) >= 1);
  // «Написать» считается вместе со звонками
  const message = await caller.client.raw(`/deals/${dealId}/messages`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ channel: 'whatsapp', text: 'x' }),
  });
  assert.equal(message.status, 429);
  // предел — у каждого сотрудника свой
  assert.equal((await call(admin)).status, 202);
});

// --- превью фото ---

const png = (width, height) => {
  const image = new PNG({ width, height });
  for (let i = 0; i < image.data.length; i += 4) image.data.set([i % 251, 80, 160, 255], i);
  return PNG.sync.write(image);
};
const PICTURE = png(800, 600);
const hits = new Map();
const port = await listen((req, res) => {
  hits.set(req.url, (hits.get(req.url) ?? 0) + 1);
  if (req.url === '/photo.png') {
    res.writeHead(200, { 'Content-Type': 'image/png', 'Content-Length': PICTURE.length });
    return res.end(PICTURE);
  }
  // разные фото одного сообщения: отдаются с задержкой, чтобы первые показы шли разом
  if (/^\/many\/\d+\.png$/.test(req.url)) {
    setTimeout(() => {
      res.writeHead(200, { 'Content-Type': 'image/png', 'Content-Length': PICTURE.length });
      res.end(PICTURE);
    }, 150);
    return;
  }
  if (req.url === '/doc.pdf') {
    res.writeHead(200, { 'Content-Type': 'application/pdf' });
    return res.end('%PDF-1.4');
  }
  if (req.url === '/broken.png') {
    res.writeHead(200, { 'Content-Type': 'image/png' });
    return res.end('не картинка');
  }
  res.writeHead(404).end();
});
test('превью фото от клиента: первый показ считает и сохраняет, дальше — с диска; не картинка — 404', async () => {
  const { dealId } = dealOf();
  const link = newLink('messaging');
  const files = [
    { url: `http://127.0.0.1:${port}/photo.png`, name: 'фото.png', mime: 'image/png', size: PICTURE.length },
    { url: `http://127.0.0.1:${port}/doc.pdf`, name: 'счёт.pdf', mime: 'application/pdf', size: 8 },
    { url: `http://127.0.0.1:${port}/broken.png`, name: 'битая.png', mime: 'image/png', size: 10 },
  ];
  const id = Number(
    db
      .prepare(
        `INSERT INTO deal_communications (deal_id,kind,direction,body,source,integration_id,external_id,channel,peer,
         external_files_json) VALUES (?,'message','incoming','',  'integration',?,?,'whatsapp','+7 916 000-00-01',?)`,
      )
      .run(dealId, link.id, uniq('p'), JSON.stringify(files)).lastInsertRowid,
  );
  const preview = (client, n) => client.raw(`/communications/${id}/files/${n}/preview`);
  const first = await preview(admin, 0);
  assert.equal(first.status, 200);
  assert.equal(first.headers.get('content-type'), 'image/jpeg');
  const bytes = Buffer.from(await first.arrayBuffer());
  const decoded = jpeg.decode(bytes);
  assert.ok(Math.max(decoded.width, decoded.height) <= 400, `${decoded.width}×${decoded.height}`);
  assert.equal(decoded.width, 320);
  const second = await preview(admin, 0);
  assert.equal(second.status, 200);
  assert.deepEqual(Buffer.from(await second.arrayBuffer()), bytes);
  assert.equal(hits.get('/photo.png'), 1, 'оригинал у сервиса — один раз');
  // разом несколько первых показов одного фото — один запрос к сервису
  const id2 = Number(
    db
      .prepare(
        `INSERT INTO deal_communications (deal_id,kind,direction,body,source,integration_id,external_id,channel,peer,
         external_files_json) VALUES (?,'message','incoming','','integration',?,?,'whatsapp','+7 916 000-00-01',?)`,
      )
      .run(dealId, link.id, uniq('p'), JSON.stringify([files[0]])).lastInsertRowid,
  );
  const together = await Promise.all(
    [1, 2, 3].map(() => admin.raw(`/communications/${id2}/files/0/preview`).then(reply => reply.status)),
  );
  assert.deepEqual(together, [200, 200, 200]);
  assert.equal(hits.get('/photo.png'), 2);
  // не картинка и испорченная картинка — 404 (браузер покажет ссылку на файл); сервис PDF даже не спрашиваем
  assert.equal((await preview(admin, 1)).status, 404);
  assert.equal(hits.get('/doc.pdf'), undefined);
  assert.equal((await preview(admin, 2)).status, 404);
  assert.equal((await preview(admin, 9)).status, 404);
  // права — как у файла: без see.files и без see.contact_details — 404, и с диска тоже
  assert.equal((await preview(noFiles.client, 0)).status, 404);
  assert.equal((await preview(noDetails.client, 0)).status, 404);
  assert.equal((await preview(ownOnly.client, 0)).status, 404);
});

// финальная проверка, I2: превью не занимают места потоков сотрудника (2 на записи и файлы). Пять новых фото в чате
// разом — пять превью, ни одной сломанной картинки; запись звонка при этом всё так же ограничена двумя потоками
test('превью фото: пять новых фото разом — все показаны; файлы превью с отпечатком адреса, сироты убираются', async () => {
  const { dealId } = dealOf();
  const link = newLink('messaging');
  const files = [1, 2, 3, 4, 5].map(n => ({
    url: `http://127.0.0.1:${port}/many/${n}.png`,
    name: `фото-${n}.png`,
    mime: 'image/png',
    size: PICTURE.length,
  }));
  const id = Number(
    db
      .prepare(
        `INSERT INTO deal_communications (deal_id,kind,direction,body,source,integration_id,external_id,channel,peer,
         external_files_json) VALUES (?,'message','incoming','','integration',?,?,'whatsapp','+7 916 000-00-01',?)`,
      )
      .run(dealId, link.id, uniq('p'), JSON.stringify(files)).lastInsertRowid,
  );
  const statuses = await Promise.all(
    files.map((_, n) => admin.raw(`/communications/${id}/files/${n}/preview`).then(reply => reply.status)),
  );
  assert.deepEqual(statuses, [200, 200, 200, 200, 200]);

  // M2: имя файла превью — номер записи, номер файла и отпечаток адреса; ночная уборка убирает превью записей,
  // которых больше нет, и превью, у которых адрес файла сменился
  const dir = join(process.env.UPLOAD_DIR, 'comms-previews');
  // ночную уборку владелец запускает и сам
  const sweep = () => admin.post('/maintenance/run', {});
  const mine = () =>
    readdirSync(dir)
      .filter(name => name.startsWith(`${id}-`))
      .sort();
  assert.equal(mine().length, 5);
  for (const name of mine()) assert.match(name, new RegExp(`^${id}-[0-4]-[0-9a-f]{12}\\.jpg$`));
  const gone = id + 1_000_000;
  writeFileSync(join(dir, `${gone}-0-0123456789ab.jpg`), 'x');
  writeFileSync(join(dir, `${id}-0-0123456789ab.jpg`), 'x');
  await sweep();
  assert.equal(existsSync(join(dir, `${gone}-0-0123456789ab.jpg`)), false, 'превью удалённой записи убрано');
  assert.equal(existsSync(join(dir, `${id}-0-0123456789ab.jpg`)), false, 'превью прежнего адреса убрано');
  assert.equal(mine().length, 5, 'живые превью на месте');
  db.prepare('DELETE FROM deal_communications WHERE id=?').run(id);
  await sweep();
  assert.deepEqual(mine(), []);
});
