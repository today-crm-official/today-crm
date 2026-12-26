// /api/mcp: вход только по личному ключу MCP, права и видимость — те же, что у маршрутов, в
// которые инструмент делает внутренний запрос. Общий ключ интеграции, личный ключ API и сессия браузера сюда не
// входят.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { request } from 'node:http';
import { startServer } from './access-helpers.mjs';
import { keyPrefix, mcpCatalog, sha256 } from './crm-kit.mjs';

const t = await startServer('mcp-route');
const { db, base, call, login, owner, newRole, newUser, newPipeline, newDeal } = t;
const TOOLS = mcpCatalog().map(({ schema, write }) => ({ name: schema.name, write }));

const DENIED = 'Нет прав на это действие';
const DEAD = 'Ключ не действует';
const SHARED_ONLY = 'Этот ключ — для /api/v1 и /api/v4';
const MCP_ONLY = 'Для MCP нужен ключ MCP: Настройки → Ключи';
const REPORTS = ['report', 'compare_managers', 'reaction'];
const JOURNAL = ['activity', 'entity_activity', 'access_activity', 'deal_field_history'];

const managerRole = await newRole({
  name: 'Менеджер MCP',
  deal_scope: 'own',
  rights: ['api.mcp', 'api.personal', 'deals.edit', 'notes.create', 'tasks.create', 'tasks.edit', 'see.notes'],
});
const mcpOnlyRole = await newRole({ name: 'Только MCP без отчётов', deal_scope: 'own', rights: ['api.mcp'] });
const apiOnlyRole = await newRole({ name: 'Только ключ API', deal_scope: 'own', rights: ['api.personal'] });
const pipe = await newPipeline('Воронка MCP');
const adminId = db.prepare("SELECT id FROM users WHERE email='admin@example.test'").pluck().get();

// сотрудник, его кука и ключ нужного вида
async function keyed(roleId = managerRole.id, kind = 'mcp') {
  const user = await newUser(roleId);
  const cookie = await login(user.email);
  const made = await call(cookie, 'POST', '/me/keys', { kind, name: 'Агент' });
  assert.equal(made.status, 201, JSON.stringify(made.body));
  return { user, cookie, token: made.body.token, keyId: made.body.id };
}
const bearer = token => ({ Authorization: `Bearer ${token}` });

// один POST /api/mcp: ответ, заголовки и тело (JSON или текст)
let rpcId = 0;
async function mcp(token, method, params, { headers = {}, httpMethod = 'POST', raw } = {}) {
  const response = await fetch(`${base}/mcp`, {
    method: httpMethod,
    headers: {
      'Content-Type': 'application/json',
      Accept: 'application/json, text/event-stream',
      ...(token ? bearer(token) : {}),
      ...headers,
    },
    body:
      httpMethod === 'GET' || httpMethod === 'HEAD'
        ? undefined
        : (raw ?? JSON.stringify({ jsonrpc: '2.0', id: ++rpcId, method, ...(params ? { params } : {}) })),
  });
  const text = await response.text();
  let body = text;
  try {
    body = JSON.parse(text);
  } catch {
    // не JSON — как есть
  }
  return { status: response.status, headers: response.headers, body };
}
// инструмент: { isError, data } — data разобрана из текста ответа, если это JSON
async function tool(token, name, args = {}, options) {
  const r = await mcp(token, 'tools/call', { name, arguments: args }, options);
  assert.equal(r.status, 200, JSON.stringify(r.body));
  assert.ok(r.body.result, JSON.stringify(r.body));
  const text = r.body.result.content[0].text;
  let data = text;
  try {
    data = JSON.parse(text);
  } catch {
    // текст ошибки
  }
  return { isError: r.body.result.isError, text, data };
}
const toolNames = async token => {
  const r = await mcp(token, 'tools/list');
  assert.equal(r.status, 200, JSON.stringify(r.body));
  return r.body.result.tools.map(x => x.name);
};
const journalCount = () =>
  Object.fromEntries(JOURNAL.map(table => [table, db.prepare(`SELECT count(*) FROM ${table}`).pluck().get()]));
const delta = (before, after) => Object.fromEntries(JOURNAL.map(table => [table, after[table] - before[table]]));

test('ключ MCP менеджера: tools/call list_leads — только его сделки, как /api/v4/leads по тому же ключу', async () => {
  const me = await keyed();
  const mine = newDeal('Своя сделка MCP', pipe.active, me.user.id);
  const foreign = newDeal('Чужая сделка MCP', pipe.active, adminId);
  const viaTool = await tool(me.token, 'list_leads');
  assert.equal(viaTool.isError, false, viaTool.text);
  const direct = await call('', 'GET', '/v4/leads', null, bearer(me.token));
  assert.equal(direct.status, 200);
  assert.deepEqual(viaTool.data, direct.body);
  const ids = viaTool.data._embedded.leads.map(l => l.id);
  assert.ok(ids.includes(mine));
  assert.ok(!ids.includes(foreign));
  // чтение через MCP журнала не пишет
  const before = journalCount();
  await tool(me.token, 'get_lead', { lead_id: mine });
  assert.deepEqual(delta(before, journalCount()), Object.fromEntries(JOURNAL.map(x => [x, 0])));
  // чужая сделка по номеру — как у маршрута
  const hidden = await tool(me.token, 'get_lead', { lead_id: foreign });
  const route = await call('', 'GET', `/v4/leads/${foreign}`, null, bearer(me.token));
  assert.equal(hidden.isError, true);
  assert.equal(hidden.text, `Ошибка: today CRM ответила ${route.status}: ${JSON.stringify(route.body)}`);
});

test('запись через MCP: add_note своей сделки — в журнале via=mcp и автор — менеджер; чужой — «Не найдено или нет доступа», в базе без изменений', async () => {
  const me = await keyed();
  const viaRoute = newDeal('Примечание маршрутом', pipe.active, me.user.id);
  const viaTool = newDeal('Примечание инструментом', pipe.active, me.user.id);
  const foreign = newDeal('Чужая для примечания', pipe.active, adminId);

  // тот же ключ напрямую в маршрут и через инструмент — одинаковые строки журнала
  let before = journalCount();
  const direct = await call('', 'POST', `/deals/${viaRoute}/notes`, { body: 'Написал агент' }, bearer(me.token));
  assert.ok(direct.status < 300, JSON.stringify(direct.body));
  const routeRows = delta(before, journalCount());
  before = journalCount();
  const made = await tool(me.token, 'add_note', { lead_id: viaTool, text: 'Написал агент' });
  assert.equal(made.isError, false, made.text);
  assert.deepEqual(delta(before, journalCount()), routeRows);
  const row = db.prepare('SELECT user_id,via FROM activity WHERE deal_id=? ORDER BY id DESC LIMIT 1').get(viaTool);
  assert.deepEqual({ ...row }, { user_id: me.user.id, via: 'mcp' });

  const notes = () => db.prepare('SELECT count(*) FROM notes').pluck().get();
  const count = notes();
  before = journalCount();
  const refused = await tool(me.token, 'add_note', { lead_id: foreign, text: 'Чужая' });
  assert.deepEqual([refused.isError, refused.text], [true, 'Ошибка: Не найдено или нет доступа']);
  assert.equal(notes(), count);
  assert.deepEqual(delta(before, journalCount()), Object.fromEntries(JOURNAL.map(x => [x, 0])));
});

test('tools/list по роли: без reports.* нет report, compare_managers, reaction; tools/call report — isError «Нет прав» из маршрута', async () => {
  for (const roleId of [managerRole.id, mcpOnlyRole.id]) {
    const me = await keyed(roleId);
    const names = await toolNames(me.token);
    for (const name of REPORTS) assert.ok(!names.includes(name), name);
    assert.ok(names.includes('list_leads'));
    const report = await tool(me.token, 'report');
    assert.equal(report.isError, true);
    assert.equal(report.text, `Ошибка: today CRM ответила 403: ${JSON.stringify({ error: DENIED })}`);
  }
  // запись — по правам маршрутов: у роли «только MCP» инструментов записи нет, у менеджера — все четыре
  const bare = await toolNames((await keyed(mcpOnlyRole.id)).token);
  assert.deepEqual(
    TOOLS.filter(x => x.write && bare.includes(x.name)),
    [],
  );
  const manager = await toolNames((await keyed()).token);
  for (const name of ['move_lead_stage', 'add_task', 'complete_task', 'add_note']) assert.ok(manager.includes(name));
  // администратор видит все по порядку списка каталога
  const adminKey = await call(owner, 'POST', '/me/keys', { kind: 'mcp', name: 'Админ' });
  assert.equal(adminKey.status, 201);
  assert.deepEqual(
    await toolNames(adminKey.body.token),
    TOOLS.map(x => x.name),
  );
});

test('initialize и server/discover отдают инструкцию по ключу: имя, роль, недоступные инструменты, без ключа', async () => {
  const me = await keyed(mcpOnlyRole.id);
  const init = await mcp(me.token, 'initialize', {
    protocolVersion: '2025-11-25',
    capabilities: {},
    clientInfo: { name: 'test', version: '1' },
  });
  assert.equal(init.status, 200, JSON.stringify(init.body));
  const { version } = JSON.parse(readFileSync(new URL('../package.json', import.meta.url)));
  assert.deepEqual(init.body.result.serverInfo, { name: 'today-crm', version });
  const text = init.body.result.instructions;
  assert.match(text, new RegExp(`от имени сотрудника ${me.user.name}, роль «Только MCP без отчётов»`));
  assert.match(text, /Недоступно вашей роли: .*report, compare_managers, reaction/);
  assert.ok(!text.includes(me.token));
  assert.ok(!text.includes(me.user.email));

  const meta = {
    'io.modelcontextprotocol/protocolVersion': '2026-07-28',
    'io.modelcontextprotocol/clientCapabilities': {},
  };
  const discover = await mcp(
    me.token,
    'server/discover',
    { _meta: meta },
    { headers: { 'MCP-Protocol-Version': '2026-07-28', 'Mcp-Method': 'server/discover' } },
  );
  assert.equal(discover.status, 200, JSON.stringify(discover.body));
  assert.equal(discover.body.result.instructions, text);
  // новая ревизия: tools/call с заголовками
  const listed = await mcp(
    me.token,
    'tools/call',
    { name: 'list_pipelines', arguments: {}, _meta: meta },
    { headers: { 'MCP-Protocol-Version': '2026-07-28', 'Mcp-Method': 'tools/call', 'Mcp-Name': 'list_pipelines' } },
  );
  assert.equal(listed.status, 200, JSON.stringify(listed.body));
  assert.equal(listed.body.result.isError, false);
});

test('общий ключ crm:read — 401 «Этот ключ — для /api/v1 и /api/v4», внутренних запросов нет', async () => {
  const token = 'tcrm_' + 'M'.repeat(43);
  db.prepare(
    "INSERT INTO api_keys (name,token_hash,prefix,scopes_json,kind) VALUES ('Общий MCP',?,?,?,'integration')",
  ).run(sha256(token), keyPrefix(token), JSON.stringify(['crm:read']));
  for (const method of ['tools/list', 'initialize']) {
    const r = await mcp(token, method);
    assert.deepEqual([r.status, r.body], [401, { error: SHARED_ONLY }], method);
  }
  const r = await mcp(token, 'tools/call', { name: 'add_note', arguments: { lead_id: 1, text: 'x' } });
  assert.deepEqual([r.status, r.body], [401, { error: SHARED_ONLY }]);
});

test('личный ключ API — 403 «Для MCP нужен ключ MCP…»; сессия браузера — 401; выдуманный Bearer — 401 «Ключ не действует»', async () => {
  // ключ API у роли с api.mcp — 403 о виде ключа; у роли без api.mcp — 403 как у любого маршрута без права
  const api = await keyed(managerRole.id, 'personal');
  const r = await mcp(api.token, 'tools/list');
  assert.deepEqual([r.status, r.body], [403, { error: MCP_ONLY }]);
  const bare = await keyed(apiOnlyRole.id, 'personal');
  const denied = await mcp(bare.token, 'tools/list');
  assert.deepEqual([denied.status, denied.body], [403, { error: DENIED }]);

  const session = await mcp(null, 'tools/list', null, { headers: { Cookie: owner } });
  assert.deepEqual([session.status, session.body], [401, { error: 'Нужен действующий ключ API' }]);
  const fake = await mcp('tcrm_' + 'z'.repeat(43), 'tools/list');
  assert.deepEqual([fake.status, fake.body], [401, { error: DEAD }]);
  const nothing = await mcp(null, 'tools/list');
  assert.deepEqual([nothing.status, nothing.body], [401, { error: 'Нужен действующий ключ API' }]);
});

test('у роли сняли api.mcp — 401 «Ключ не действует»; ключ отозван — 401', async () => {
  const role = await newRole({ name: 'Потеряет MCP-адрес', deal_scope: 'own', rights: ['api.mcp'] });
  const me = await keyed(role.id);
  assert.equal((await mcp(me.token, 'tools/list')).status, 200);
  const patched = await call(owner, 'PATCH', `/roles/${role.id}`, { rights: ['deals.create'] });
  assert.equal(patched.status, 200, JSON.stringify(patched.body));
  const asleep = await mcp(me.token, 'tools/call', { name: 'list_pipelines', arguments: {} });
  assert.deepEqual([asleep.status, asleep.body], [401, { error: DEAD }]);

  const other = await keyed();
  assert.equal((await mcp(other.token, 'tools/list')).status, 200);
  assert.equal((await call(other.cookie, 'DELETE', `/me/keys/${other.keyId}`)).status, 200);
  const revoked = await mcp(other.token, 'tools/list');
  assert.deepEqual([revoked.status, revoked.body], [401, { error: DEAD }]);
});

test('отключённый сотрудник: его ключ MCP — 401 «Ключ не действует», вызов инструмента тоже', async () => {
  const me = await keyed();
  assert.equal((await mcp(me.token, 'tools/list')).status, 200);
  t.disable(me.user.id);
  const list = await mcp(me.token, 'tools/list');
  assert.deepEqual([list.status, list.body], [401, { error: DEAD }]);
  const run = await mcp(me.token, 'tools/call', { name: 'list_pipelines', arguments: {} });
  assert.deepEqual([run.status, run.body], [401, { error: DEAD }]);
});

test('два заголовка Authorization на /api/mcp — отказ, ключ не принят ни первым, ни вторым', async () => {
  const me = await keyed();
  const url = new URL(`${base}/mcp`);
  const body = JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'tools/list' });
  // setHeader с массивом отправляет несколько строк одного заголовка
  const send = authorization =>
    new Promise((resolve, reject) => {
      const outgoing = request({ host: url.hostname, port: url.port, path: url.pathname, method: 'POST' }, response => {
        let text = '';
        response.on('data', chunk => (text += chunk));
        response.on('end', () => resolve({ status: response.statusCode, text }));
      });
      outgoing.on('error', reject);
      outgoing.setHeader('Content-Type', 'application/json');
      outgoing.setHeader('Accept', 'application/json, text/event-stream');
      outgoing.setHeader('MCP-Protocol-Version', '2025-11-25');
      outgoing.setHeader('Authorization', authorization);
      outgoing.end(body);
    });
  const auth = `Bearer ${me.token}`;
  const both = await send([auth, auth]);
  const one = await send(auth);
  assert.equal(one.status, 200, one.text);
  assert.equal(both.status, 400, both.text);
  assert.ok(!both.text.includes('"tools"'), both.text);
});

test('Bearer и куки администратора вместе: решает ключ менеджера', async () => {
  const me = await keyed(mcpOnlyRole.id);
  const foreign = newDeal('Сделка администратора для куки', pipe.active, adminId);
  const names = await toolNames(me.token);
  const withCookie = (await mcp(me.token, 'tools/list', null, { headers: { Cookie: owner } })).body.result.tools;
  assert.deepEqual(
    withCookie.map(x => x.name),
    names,
  );
  const leads = await tool(me.token, 'list_leads', {}, { headers: { Cookie: owner } });
  assert.equal(leads.isError, false, leads.text);
  assert.ok(!(leads.data?._embedded?.leads ?? []).some(l => l.id === foreign));
  const report = await tool(me.token, 'report', {}, { headers: { Cookie: owner } });
  assert.equal(report.isError, true);
});

test('GET /api/mcp — 405 Allow: POST; Origin чужого сайта — 403', async () => {
  const me = await keyed();
  for (const httpMethod of ['GET', 'DELETE', 'PUT']) {
    const r = await mcp(me.token, 'ping', null, { httpMethod });
    assert.equal(r.status, 405, httpMethod);
    assert.equal(r.headers.get('allow'), 'POST');
  }
  const evil = await mcp(me.token, 'ping', null, { headers: { Origin: 'https://evil.example' } });
  assert.deepEqual([evil.status, evil.body], [403, { error: 'Запрос с другого сайта отклонён' }]);
  const ping = await mcp(me.token, 'ping');
  assert.deepEqual([ping.status, ping.body.result], [200, {}]);
  // тело не JSON — ошибка JSON-RPC −32700, после входа по ключу
  const broken = await mcp(me.token, null, null, { raw: '{"jsonrpc":' });
  assert.equal(broken.status, 400);
  assert.equal(broken.body.error.code, -32700);
  const brokenNoKey = await mcp(null, null, null, { raw: '{"jsonrpc":' });
  assert.equal(brokenNoKey.status, 401);
});

test('Mcp-Session-Id не выдаётся и не мешает', async () => {
  const me = await keyed();
  const init = await mcp(me.token, 'initialize', { protocolVersion: '2025-06-18', capabilities: {} });
  assert.equal(init.status, 200);
  assert.equal(init.headers.get('mcp-session-id'), null);
  const r = await mcp(me.token, 'tools/list', null, { headers: { 'Mcp-Session-Id': 'session-from-elsewhere-123' } });
  assert.equal(r.status, 200);
  assert.equal(r.headers.get('mcp-session-id'), null);
  assert.deepEqual(
    r.body.result.tools.map(x => x.name),
    await toolNames(me.token),
  );
});

// финальная проверка: тело больше предела (1 МБ) — короткая ошибка JSON-RPC после входа по ключу
test('тело /api/mcp больше 1 МБ — 413 и −32600 «Запрос больше 1 МБ»', async () => {
  const me = await keyed();
  const huge = JSON.stringify({
    jsonrpc: '2.0',
    id: 5,
    method: 'tools/call',
    params: { name: 'list_leads', arguments: { query: 'я'.repeat(700_000) } },
  });
  const r = await mcp(me.token, null, null, { raw: huge });
  assert.equal(r.status, 413, JSON.stringify(r.body));
  assert.deepEqual(r.body, { jsonrpc: '2.0', id: null, error: { code: -32600, message: 'Запрос больше 1 МБ' } });
  // без ключа — как всегда, 401 до разбора
  const noKey = await mcp(null, null, null, { raw: huge });
  assert.equal(noKey.status, 401);
  // обычный запрос после большого — работает
  const ping = await mcp(me.token, 'ping');
  assert.deepEqual([ping.status, ping.body.result], [200, {}]);
});

test('инструмент не отдаёт ответ CRM больше 16 МБ', async () => {
  const me = await keyed();
  const deal = newDeal('Длинные примечания', pipe.active, me.user.id);
  const add = db.prepare('INSERT INTO notes (deal_id,body) VALUES (?,?)');
  db.transaction(() => {
    for (let i = 0; i < 250; i++) add.run(deal, 'x'.repeat(70 * 1024));
  })();
  const list = limit =>
    mcp(me.token, 'tools/call', { name: 'list_notes', arguments: { entity: 'leads', entity_id: deal, limit } });
  const large = await list(250);
  assert.equal(large.body.result.isError, true);
  assert.match(large.body.result.content[0].text, /больше 16 МБ: сузьте запрос/);
  assert.equal((await list(5)).body.result.isError, false);
});
