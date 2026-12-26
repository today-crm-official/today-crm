// Ключ разговора столбцом deal_communications.conv_key: тот же HMAC, что thread в ленте
// (server/comms/thread-key.js). Перенос старых строк — пачками при подготовке базы, повтор ничего не меняет. Ответы
// окна чата после перехода на столбец — те же, что давал прежний перебор сообщений сделки: прежний алгоритм живёт
// в тесте эталоном и сверяется с новыми запросами на маленькой сделке с разными написаниями, каналами и подключениями
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { startApi, uniq } from './api-harness.mjs';
import { threadKey as keyOf, upgradedCopy } from './crm-kit.mjs';
import { planOf, sqlTrace } from './sql-trace.mjs';

const trace = sqlTrace();
const api = await startApi('comms-conv-key', trace.env);
const { db, admin, stages } = api;
const activeStage = stages.find(stage => stage.kind === 'active');
const threadKey = (linkId, channel, peer) => keyOf(db, linkId, channel, peer);

const link = name =>
  Number(
    db
      .prepare("INSERT INTO integration_links (name,kind,channels_json) VALUES (?,'messaging',?)")
      .run(name, JSON.stringify(['whatsapp', 'telegram'])).lastInsertRowid,
  );
const linkA = link('Подключение А');
const linkB = link('Подключение Б');
const deal = () =>
  Number(
    db.prepare('INSERT INTO deals (name,stage_id,owner_id) VALUES (?,?,?)').run(uniq('Сделка'), activeStage.id, 1)
      .lastInsertRowid,
  );
// строка как у прежней версии: без conv_key
const insert = db.prepare(`INSERT INTO deal_communications
  (deal_id,kind,direction,body,source,integration_id,channel,peer,seen_at,created_at)
  VALUES (@deal,@kind,@direction,@body,@source,@link,@channel,@peer,@seen,@at)`);
let minute = 0;
const put = (dealId, row) =>
  Number(
    insert.run({
      deal: dealId,
      kind: 'message',
      direction: 'incoming',
      body: 'x',
      source: 'integration',
      link: linkA,
      channel: 'whatsapp',
      peer: '+7 916 123-45-67',
      seen: null,
      at: `2026-12-01 10:${String(minute++ % 60).padStart(2, '0')}:00`,
      ...row,
    }).lastInsertRowid,
  );

// маленькая сделка: один разговор в двух написаниях номера, телеграм, тот же номер в другом подключении, звонок,
// ручная запись, пустой собеседник, строка удалённого подключения и тот же собеседник в соседней сделке
const busy = deal();
const neighbour = deal();
const fixture = [
  [busy, {}],
  [busy, { direction: 'outgoing', peer: '+79161234567', seen: '2026-12-01 10:00:00' }],
  [busy, { channel: 'telegram', peer: '@client' }],
  [busy, {}],
  [busy, { link: linkB }],
  [busy, { kind: 'call', channel: 'whatsapp', seen: '2026-12-01 10:00:00' }],
  [busy, { source: 'manual', link: null, channel: null, peer: null, seen: '2026-12-01 10:00:00' }],
  [busy, { peer: '' }],
  [busy, { channel: 'telegram', peer: '@client', direction: 'outgoing', seen: '2026-12-01 10:00:00' }],
  [neighbour, {}],
  [busy, { peer: '8 (916) 123-45-67' }],
];
const ids = fixture.map(([dealId, row]) => put(dealId, row));
db.prepare('UPDATE deal_communications SET conv_key=NULL WHERE id IN (SELECT value FROM json_each(?))').run(
  JSON.stringify(ids),
);
// строка подключения, которое удалят после переноса (ON DELETE SET NULL оставит её без integration_id)
const orphan = put(busy, { link: linkB, peer: '@gone', channel: 'telegram' });
db.prepare('UPDATE deal_communications SET conv_key=NULL WHERE id=?').run(orphan);

// --- прежний алгоритм (прежний): перебор сообщений сделки, HMAC на написание ---
const OLD_PEERS = `SELECT id,integration_id,channel,peer FROM deal_communications
  WHERE deal_id=? AND kind='message' AND source='integration' AND integration_id IS NOT NULL
    AND channel IS NOT NULL AND peer IS NOT NULL AND peer<>'' ORDER BY id DESC`;
function oldConversation(dealId, thread) {
  let found = null;
  for (const row of db.prepare(OLD_PEERS).all(dealId)) {
    if (threadKey(row.integration_id, row.channel, row.peer) !== thread) continue;
    found ??= { id: row.id, integration_id: row.integration_id, channel: row.channel, peers: new Set() };
    found.peers.add(row.peer);
  }
  return found && { ...found, peers: [...found.peers] };
}
function oldPage(dealId, thread, before, limit) {
  const found = oldConversation(dealId, thread);
  return db
    .prepare(
      `SELECT id FROM deal_communications WHERE deal_id=? AND id<? AND kind='message' AND integration_id=?
        AND channel=? AND peer IN (SELECT value FROM json_each(?)) ORDER BY id DESC LIMIT ?`,
    )
    .pluck()
    .all(dealId, before, found.integration_id, found.channel, JSON.stringify(found.peers), limit);
}
function oldGroups(dealId) {
  const groups = db
    .prepare(
      `SELECT integration_id,channel,peer,MAX(id) last_id,SUM(direction='incoming' AND seen_at IS NULL) unseen,
        MIN(CASE WHEN direction='incoming' AND seen_at IS NULL THEN created_at END) oldest FROM deal_communications
       WHERE deal_id=? AND kind='message' AND source='integration' AND integration_id IS NOT NULL
         AND channel IS NOT NULL AND peer IS NOT NULL AND peer<>'' GROUP BY integration_id,channel,peer`,
    )
    .all(dealId);
  const out = new Map();
  for (const group of groups) {
    const key = threadKey(group.integration_id, group.channel, group.peer);
    const item = out.get(key);
    if (!item) out.set(key, { unseen: group.unseen, oldest: group.oldest, last_id: group.last_id });
    else {
      item.unseen += group.unseen;
      if (group.oldest && (!item.oldest || group.oldest < item.oldest)) item.oldest = group.oldest;
      item.last_id = Math.max(item.last_id, group.last_id);
    }
  }
  return [...out.entries()].map(([thread, item]) => ({ thread, ...item })).sort((a, b) => b.last_id - a.last_id);
}
const oldUnseen = (dealId, thread) =>
  db
    .prepare(
      "SELECT id,integration_id,channel,peer FROM deal_communications WHERE deal_id=? AND direction='incoming' AND seen_at IS NULL",
    )
    .all(dealId)
    .filter(row => row.integration_id != null && row.channel && row.peer)
    .filter(row => threadKey(row.integration_id, row.channel, row.peer) === thread)
    .map(row => row.id)
    .sort((a, b) => a - b);

// --- перенос ---

test('перенос: conv_key старых строк, тот же HMAC; повтор ничего не меняет', () => {
  const keyIn = base => id => base.prepare('SELECT conv_key FROM deal_communications WHERE id=?').pluck().get(id);
  const filled = upgradedCopy(db, copy =>
    copy.prepare("DELETE FROM app_settings WHERE key='comms_conv_key_filled'").run(),
  );
  for (const id of [...ids, orphan]) {
    const row = db.prepare('SELECT integration_id,channel,peer FROM deal_communications WHERE id=?').get(id);
    // ручная запись и пустой собеседник — без ключа
    const expected = row.integration_id && row.peer ? threadKey(row.integration_id, row.channel, row.peer) : null;
    assert.equal(keyIn(filled)(id), expected, `строка ${id}`);
    db.prepare('UPDATE deal_communications SET conv_key=? WHERE id=?').run(expected, id);
  }
  // подготовка базы отмечает перенос сделанным: следующий запуск таблицу не перебирает
  assert.equal(filled.prepare("SELECT value FROM app_settings WHERE key='comms_conv_key_filled'").pluck().get(), '1');
  const again = upgradedCopy(filled, copy =>
    copy.prepare('UPDATE deal_communications SET conv_key=NULL WHERE id=?').run(ids[0]),
  );
  assert.equal(keyIn(again)(ids[0]), null, 'повторный запуск строки не трогает');
  filled.close();
  again.close();
  db.prepare('UPDATE deal_communications SET integration_id=NULL WHERE id=?').run(orphan);
});

// --- ответы как прежде ---

test('разговор, страницы истории, вкладки и «прочитано» — как у прежнего перебора', async () => {
  const keys = [...new Set(oldGroups(busy).map(group => group.thread))];
  assert.equal(keys.length, 3, 'whatsapp А (три написания), telegram А, whatsapp Б');
  for (const thread of keys) {
    // страницы по 2 до конца
    let before = Number.MAX_SAFE_INTEGER;
    for (;;) {
      const expected = oldPage(busy, thread, before, 2);
      const page = await admin.raw(`/deals/${busy}/communications?thread=${thread}&limit=2&before=${before}`);
      assert.equal(page.status, 200);
      assert.deepEqual(
        (await page.json()).map(row => row.id),
        expected,
        'страница',
      );
      const next = page.headers.get('X-Next-Before');
      if (!next) break;
      before = Number(next);
    }
  }
  // вкладки окна
  const shown = (await admin.get(`/deals/${busy}/conversations`)).conversations.map(item => ({
    thread: item.thread,
    unseen: item.unseen,
    oldest: item.oldest_unseen_at,
    last_id: item.last_id,
  }));
  assert.deepEqual(shown, oldGroups(busy));
  // чужая сделка с тем же собеседником — свой разговор
  const next = await admin.get(`/deals/${neighbour}/communications?thread=${keys[0]}&limit=2`);
  assert.deepEqual(
    next.map(row => row.id),
    oldConversation(neighbour, keys[0]) ? oldPage(neighbour, keys[0], Number.MAX_SAFE_INTEGER, 2) : [],
  );
  // «прочитано» отмечает те же строки
  for (const thread of keys) {
    const expected = oldUnseen(busy, thread);
    const answer = await admin.post(`/deals/${busy}/conversations/${thread}/seen`, {});
    assert.equal(answer.seen, expected.length);
    for (const id of expected)
      assert.ok(db.prepare('SELECT seen_at FROM deal_communications WHERE id=?').pluck().get(id), `строка ${id}`);
  }
  assert.equal(
    db.prepare('SELECT seen_at FROM deal_communications WHERE id=?').pluck().get(ids[9]),
    null,
    'соседняя сделка не тронута',
  );
});

test('строка ленты: thread — conv_key; у строки удалённого подключения ключа нет', async () => {
  const rows = await admin.get(`/deals/${busy}/communications`);
  for (const row of rows) {
    const stored = db.prepare('SELECT kind,integration_id,conv_key FROM deal_communications WHERE id=?').get(row.id);
    const expected = stored.kind === 'message' && stored.integration_id != null ? stored.conv_key : null;
    assert.equal(row.thread ?? null, expected, `строка ${row.id}`);
    assert.equal('conv_key' in row, false, 'столбец наружу не уходит');
  }
});

// --- план на занятой сделке ---

test('тихий разговор в занятой сделке читает только свои строки: план после ANALYZE', async () => {
  const [loud, side] = [deal(), deal()];
  const add = db.prepare(`INSERT INTO deal_communications (deal_id,kind,direction,body,source,integration_id,channel,
    peer,conv_key,seen_at) VALUES (?,'message',?,'x','integration',?,'whatsapp',?,?,?)`);
  const put = (count, dealId, direction, peer, seen) => {
    for (let i = 0; i < count; i++)
      add.run(dealId, direction(i), linkA, peer, threadKey(linkA, 'whatsapp', peer), seen);
  };
  db.transaction(() => {
    put(3000, loud, i => (i % 2 ? 'incoming' : 'outgoing'), '+79160000001', 'x');
    put(3, loud, () => 'incoming', '+79160000002', null);
    put(500, side, () => 'incoming', '+79160000003', 'x');
  })();
  db.exec('ANALYZE');
  const quiet = threadKey(linkA, 'whatsapp', '+79160000002');
  // план запросов, в которых участвует переписка, при одном обращении к серверу
  async function plans(run) {
    const queries = await trace.during(run);
    const found = queries.filter(sql => /\bdeal_communications\b/.test(sql)).map(sql => [sql, planOf(db, sql)]);
    assert.ok(found.length, 'переписку не читали');
    for (const [sql, plan] of found)
      assert.ok(!plan.some(line => /^SCAN (c|deal_communications)\b/.test(line)), sql + '\n' + plan.join(' | '));
    return found.flatMap(([, plan]) => plan);
  }
  const conv = /idx_deal_communications_conv \(deal_id=\? AND conv_key=\?/;
  let page;
  const first = await plans(async () => {
    page = await admin.get(`/deals/${loud}/communications?thread=${quiet}&limit=50`);
  });
  assert.equal(page.length, 3);
  assert.ok(
    page.every(row => row.thread === quiet),
    'строки страницы — только тихого разговора',
  );
  assert.ok(
    first.some(line => conv.test(line)),
    first.join(' | '),
  );
  const tabs = await plans(() => admin.get(`/deals/${loud}/conversations`));
  assert.ok(
    tabs.some(line => /idx_deal_communications_conv \(deal_id=\? AND conv_key>\?/.test(line)),
    tabs.join(' | '),
  );
  const seen = await plans(async () => {
    assert.equal((await admin.post(`/deals/${loud}/conversations/${quiet}/seen`, {})).seen, 3);
  });
  assert.ok(
    seen.some(line => conv.test(line) || /idx_deal_communications_unseen \(deal_id=\?/.test(line)),
    seen.join(' | '),
  );
});
