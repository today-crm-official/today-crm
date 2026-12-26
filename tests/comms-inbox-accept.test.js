// Заявка из звонка или сообщения, привязанная к известному контакту (server/comms/resolve.js), при принятии берёт
// этот контакт (inbox_leads.contact_id), а не ищет его заново по телефону и почте: у контакта из channel_peers их может
// не быть, а мостик может прислать contact_id с другим номером. Дубль контакта при принятии не заводится
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { startServer } from './access-helpers.mjs';
import { keyPrefix, newKeyToken, sha256 } from './crm-kit.mjs';

const t = await startServer('comms-inbox-accept');
const { db, call, owner } = t;
const stage = db.prepare("SELECT id,pipeline_id FROM stages WHERE kind='active' ORDER BY id LIMIT 1").get();
// подключение мессенджера со своим ключом: сообщения приходят, как от мостика, через POST /api/v1/messages
const token = newKeyToken();
const keyId = db
  .prepare("INSERT INTO api_keys (name,token_hash,prefix,scopes_json) VALUES ('Мостик',?,?,?)")
  .run(sha256(token), keyPrefix(token), '["comms:write"]').lastInsertRowid;
const linkId = db
  .prepare(
    "INSERT INTO integration_links (name,kind,channels_json,pipeline_id,api_key_id) VALUES ('Мессенджеры','messaging',?,?,?)",
  )
  .run('["telegram","whatsapp"]', stage.pipeline_id, keyId).lastInsertRowid;
let external = 0;
async function receive(body) {
  const reply = await fetch(t.base + '/v1/messages', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', Authorization: `Bearer ${token}` },
    body: JSON.stringify({ external_id: `m-${++external}`, direction: 'incoming', text: 'Здравствуйте', ...body }),
  });
  const answer = await reply.json();
  assert.ok(reply.ok, JSON.stringify(answer));
  return answer;
}
const leadContact = id => db.prepare('SELECT contact_id FROM inbox_leads WHERE id=?').pluck().get(id);
const count = () => db.prepare('SELECT COUNT(*) n FROM contacts').pluck().get();

const accept = async leadId => {
  const r = await call(owner, 'POST', `/inbox/${leadId}/accept`, { stage_id: stage.id });
  assert.equal(r.status, 200, JSON.stringify(r.body));
  return db.prepare('SELECT deal_id FROM inbox_leads WHERE id=?').pluck().get(leadId);
};
const dealContacts = dealId =>
  db.prepare('SELECT contact_id FROM deal_contacts WHERE deal_id=? ORDER BY contact_id').pluck().all(dealId);

test('принятие: контакт только из channel_peers (без телефона и почты) — сделка с ним, без дубля', async () => {
  const olga = Number(db.prepare("INSERT INTO contacts (name) VALUES ('Ольга из Telegram')").run().lastInsertRowid);
  db.prepare('INSERT INTO channel_peers (integration_id,channel,peer,contact_id) VALUES (?,?,?,?)').run(
    linkId,
    'telegram',
    '@olga',
    olga,
  );
  const target = await receive({ channel: 'telegram', peer: '@olga' });
  assert.equal(leadContact(target.inbox_lead_id), olga);
  const before = count();
  const dealId = await accept(target.inbox_lead_id);
  assert.equal(count(), before, 'новый контакт не заведён');
  assert.equal(db.prepare('SELECT contact_id FROM deals WHERE id=?').pluck().get(dealId), olga);
  assert.deepEqual(dealContacts(dealId), [olga]);
});

test('принятие: мостик прислал contact_id, номер собеседника другой — сделка с присланным контактом', async () => {
  const ivan = Number(
    db.prepare("INSERT INTO contacts (name,phone) VALUES ('Иван Мостиков','+7 916 222-33-44')").run().lastInsertRowid,
  );
  const target = await receive({ channel: 'whatsapp', peer: '+79035550011', contact_id: ivan });
  assert.equal(leadContact(target.inbox_lead_id), ivan);
  assert.equal(target.deal_id ?? null, null);
  const before = count();
  const dealId = await accept(target.inbox_lead_id);
  assert.equal(count(), before, 'контакт по номеру собеседника не заведён');
  assert.equal(db.prepare('SELECT contact_id FROM deals WHERE id=?').pluck().get(dealId), ivan);
  assert.deepEqual(dealContacts(dealId), [ivan]);
});

test('принятие: контакт заявки ушёл в корзину — как раньше, поиск по телефону', async () => {
  const gone = Number(
    db.prepare("INSERT INTO contacts (name,phone) VALUES ('Ушедший','+7 916 444-55-66')").run().lastInsertRowid,
  );
  const target = await receive({ channel: 'whatsapp', peer: '+79164445566' });
  assert.equal(leadContact(target.inbox_lead_id), gone);
  db.prepare("UPDATE contacts SET deleted_at='2026-12-06 12:00:00' WHERE id=?").run(gone);
  const dealId = await accept(target.inbox_lead_id);
  const linked = db.prepare('SELECT contact_id FROM deals WHERE id=?').pluck().get(dealId);
  assert.notEqual(linked, gone);
  assert.ok(linked, 'контакт заведён по телефону заявки');
});
