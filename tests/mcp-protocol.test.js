// Протокол MCP: JSON-RPC 2.0 без пакетов, ревизия 2026-07-28 (без рукопожатия,
// server/discover, заголовки сверяются с телом) и прежние ревизии через initialize. Список и вызов инструментов — настоящие, как их
// видит агент владельца CRM.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { startServer } from './access-helpers.mjs';
import { mcpCatalog, personalKey } from './crm-kit.mjs';

const LEGACY = ['2025-11-25', '2025-06-18', '2025-03-26'];
const MODERN = ['2026-07-28'];
const { version } = JSON.parse(readFileSync(new URL('../package.json', import.meta.url), 'utf8'));
const SERVER_INFO = { name: 'today-crm', version };
const TOOLS = mcpCatalog().map(tool => tool.schema);

const { db, base, newPipeline, newDeal } = await startServer('mcp-protocol');
const owner = db.prepare("SELECT id FROM users WHERE email='admin@example.test'").pluck().get();
const key = personalKey(db, owner, 'mcp');
const lead = newDeal('Сделка агента', (await newPipeline('Протокол')).active, owner);
const notes = () => db.prepare('SELECT count(*) FROM notes').pluck().get();

const V = MODERN[0];
const META = {
  'io.modelcontextprotocol/protocolVersion': V,
  'io.modelcontextprotocol/clientInfo': { name: 'test', version: '1' },
  'io.modelcontextprotocol/clientCapabilities': {},
};
// запрос новой ревизии и его заголовки (как их ставит клиент)
const modern = (method, params = {}, extraHeaders = {}) => {
  const body = { jsonrpc: '2.0', id: 1, method, params: { ...params, _meta: { ...META, ...params._meta } } };
  const headers = { 'mcp-protocol-version': V, 'mcp-method': method, ...extraHeaders };
  if (method === 'tools/call' && !('mcp-name' in extraHeaders)) headers['mcp-name'] = params.name;
  for (const [k, v] of Object.entries(headers)) if (v === undefined) delete headers[k];
  return [body, headers];
};
// ответ сервера: { status, json }; тело undefined — не JSON
const send = async (body, headers = {}) => {
  const reply = await fetch(base + '/mcp', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', ...key, ...headers },
    body: body === undefined ? '{"jsonrpc":' : JSON.stringify(body),
  });
  const text = await reply.text();
  return { status: reply.status, json: text ? JSON.parse(text) : undefined };
};
const legacy = (method, params, id = 7) => send({ jsonrpc: '2.0', id, method, ...(params ? { params } : {}) });

test('initialize прежней ревизии: версия клиента, serverInfo, instructions; неизвестная версия — 2025-11-25', async () => {
  const r = await legacy('initialize', { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: {} });
  const { instructions } = r.json.result;
  assert.match(instructions, /^today CRM/);
  assert.equal(r.status, 200);
  assert.deepEqual(r.json, {
    jsonrpc: '2.0',
    id: 7,
    result: {
      protocolVersion: '2025-06-18',
      capabilities: { tools: { listChanged: false } },
      serverInfo: SERVER_INFO,
      instructions,
    },
  });
  const other = await legacy('initialize', { protocolVersion: '2099-01-01' });
  assert.equal(other.json.result.protocolVersion, '2025-11-25');
  const none = await legacy('initialize');
  assert.equal(none.json.result.protocolVersion, '2025-11-25');
  // прежняя ревизия: ping — пустой результат, tools/list — список как есть
  assert.deepEqual((await legacy('ping')).json.result, {});
  assert.deepEqual((await legacy('tools/list')).json.result, { tools: TOOLS });
});

test('уведомление и ответ клиента — 202 без тела', async () => {
  for (const body of [
    { jsonrpc: '2.0', method: 'notifications/initialized' },
    { jsonrpc: '2.0', method: 'notifications/cancelled', params: { requestId: 1 } },
    { jsonrpc: '2.0', id: 5, result: {} },
    { jsonrpc: '2.0', id: 5, error: { code: -1, message: 'x' } },
  ]) {
    const r = await send(body, { 'mcp-protocol-version': V });
    assert.equal(r.status, 202, JSON.stringify(body));
    assert.equal(r.json, undefined);
  }
});

test('новая ревизия: server/discover — supportedVersions, capabilities.tools, instructions, resultType', async () => {
  const r = await send(...modern('server/discover'));
  const { instructions } = r.json.result;
  assert.match(instructions, /^today CRM/);
  assert.equal(r.status, 200);
  assert.deepEqual(r.json, {
    jsonrpc: '2.0',
    id: 1,
    result: {
      resultType: 'complete',
      supportedVersions: ['2026-07-28', '2025-11-25', '2025-06-18', '2025-03-26'],
      capabilities: { tools: {} },
      instructions,
      _meta: { 'io.modelcontextprotocol/serverInfo': SERVER_INFO },
    },
  });
  // у каждого результата новой ревизии — resultType и serverInfo в _meta
  for (const [method, params] of [
    ['ping', {}],
    ['tools/list', {}],
    ['tools/call', { name: 'get_lead', arguments: { lead_id: lead } }],
  ]) {
    const res = await send(...modern(method, params));
    assert.equal(res.status, 200, method);
    assert.equal(res.json.result.resultType, 'complete', method);
    assert.deepEqual(res.json.result._meta, { 'io.modelcontextprotocol/serverInfo': SERVER_INFO }, method);
  }
  const list = await send(...modern('tools/list'));
  assert.deepEqual(list.json.result.tools, TOOLS);
  const call = await send(...modern('tools/call', { name: 'get_lead', arguments: { lead_id: lead } }));
  const [content, ...more] = call.json.result.content;
  assert.deepEqual(more, []);
  assert.equal(content.type, 'text');
  assert.equal(JSON.parse(content.text).id, lead);
  assert.equal(call.json.result.isError, false);
});

test('новая ревизия: версия 1900-01-01 — 400 и −32022 со списком supported и requested', async () => {
  const [body, headers] = modern('server/discover', {
    _meta: { 'io.modelcontextprotocol/protocolVersion': '1900-01-01' },
  });
  const r = await send(body, { ...headers, 'mcp-protocol-version': '1900-01-01' });
  assert.equal(r.status, 400);
  assert.equal(r.json.id, 1);
  assert.equal(r.json.error.code, -32022);
  assert.deepEqual(r.json.error.data, { supported: [...MODERN, ...LEGACY], requested: '1900-01-01' });
});

test('заголовки: нет MCP-Protocol-Version, Mcp-Method или Mcp-Name, или не совпали с телом — 400 −32020', async () => {
  const cases = [
    modern('tools/list', {}, { 'mcp-protocol-version': undefined }),
    modern('tools/list', {}, { 'mcp-method': undefined }),
    modern('tools/call', { name: 'list_leads' }, { 'mcp-name': undefined }),
    modern('tools/list', {}, { 'mcp-protocol-version': '2025-11-25' }),
    modern('tools/list', {}, { 'mcp-method': 'tools/call' }),
    modern('tools/call', { name: 'list_leads' }, { 'mcp-name': 'list_tasks' }),
    modern('tools/call', { name: 'list_leads' }, { 'mcp-name': '=?base64?bGlzdF90YXNrcw==?=' }),
  ];
  // запись с чужим именем в заголовке не выполняется
  const [note, headers] = modern('tools/call', { name: 'add_note', arguments: { lead_id: lead, text: 'Нет' } });
  cases.push([note, { ...headers, 'mcp-name': 'list_leads' }]);
  const before = notes();
  for (const [body, headers] of cases) {
    const r = await send(body, headers);
    assert.equal(r.status, 400, JSON.stringify(headers));
    assert.equal(r.json.error.code, -32020, JSON.stringify(headers));
    assert.equal(r.json.id, 1);
  }
  assert.equal(notes(), before, 'инструмент не вызывался');
});

test('Mcp-Name в =?base64?…?= (так шлют кириллицу) сверяется с телом после расшифровки', async () => {
  const encoded = `=?base64?${Buffer.from('сводка', 'utf8').toString('base64')}?=`;
  // такого инструмента в CRM нет, но отказ уже про имя, а не про несовпадение заголовка с телом. Прочие написания
  // заголовка — encoded_name_and_duplicate_headers и headers_like_node в rust/crates/crm-server/src/mcp/protocol.rs
  const r = await send(...modern('tools/call', { name: 'сводка', arguments: {} }, { 'mcp-name': encoded }));
  assert.equal(r.status, 200);
  assert.deepEqual([r.json.error.code, r.json.error.message], [-32602, 'Нет инструмента сводка']);
  const base64 = `=?base64?${Buffer.from('get_lead').toString('base64')}?=`;
  const known = modern('tools/call', { name: 'get_lead', arguments: { lead_id: lead } }, { 'mcp-name': base64 });
  assert.equal((await send(...known)).json.result.isError, false);
});

test('нет clientCapabilities — 400 −32602', async () => {
  const [body, headers] = modern('tools/list');
  delete body.params._meta['io.modelcontextprotocol/clientCapabilities'];
  const r = await send(body, headers);
  assert.equal(r.status, 400);
  assert.equal(r.json.error.code, -32602);
  assert.equal(r.json.id, 1);
});

test('неизвестный метод: новая ревизия — 404 −32601, прежняя — 200 −32601', async () => {
  const m = await send(...modern('resources/list'));
  assert.equal(m.status, 404);
  assert.equal(m.json.error.code, -32601);
  assert.equal(m.json.id, 1);
  const l = await legacy('resources/list');
  assert.equal(l.status, 200);
  assert.equal(l.json.error.code, -32601);
  assert.equal(l.json.id, 7);
  // server/discover без _meta — прежняя ревизия, такого метода там нет
  const d = await legacy('server/discover');
  assert.equal(d.status, 200);
  assert.equal(d.json.error.code, -32601);
});

test('пакет — 400 −32600; не JSON — 400 −32700', async () => {
  const batch = await send([{ jsonrpc: '2.0', id: 1, method: 'ping' }]);
  assert.equal(batch.status, 400);
  assert.equal(batch.json.error.code, -32600);
  assert.equal(batch.json.error.message, 'Пакеты не поддерживаются');
  assert.equal(batch.json.id, null);
  // тело — только объект или массив: число и строка сами по себе до протокола не доходят
  for (const body of [undefined, 'ping', null, 42]) {
    const r = await send(body);
    assert.equal(r.status, 400, JSON.stringify(body));
    assert.equal(r.json.error.code, -32700, JSON.stringify(body));
    assert.equal(r.json.id, null);
  }
  for (const body of [
    { jsonrpc: '1.0', id: 1, method: 'ping' },
    { id: 1, method: 'ping' },
    { jsonrpc: '2.0', id: 1, method: 5 },
    { jsonrpc: '2.0', id: { x: 1 }, method: 'ping' },
    { jsonrpc: '2.0', id: null, method: 'ping' },
  ]) {
    const r = await send(body);
    assert.equal(r.status, 400, JSON.stringify(body));
    assert.equal(r.json.error.code, -32600, JSON.stringify(body));
  }
});

test('tools/call неизвестного инструмента — −32602', async () => {
  const l = await legacy('tools/call', { name: 'drop_database', arguments: {} });
  assert.equal(l.status, 200);
  assert.equal(l.json.error.code, -32602);
  assert.equal(l.json.error.message, 'Нет инструмента drop_database');
  const m = await send(...modern('tools/call', { name: 'drop_database', arguments: {} }));
  assert.equal(m.status, 200);
  assert.equal(m.json.error.code, -32602);
  // имя не строка и аргументы не объект — тоже −32602, без вызова инструмента
  const before = notes();
  for (const params of [{ name: 5 }, { name: 'add_note', arguments: [1] }, { name: 'add_note', arguments: 'x' }]) {
    const r = await legacy('tools/call', params);
    assert.equal(r.json.error.code, -32602, JSON.stringify(params));
  }
  assert.equal(notes(), before);
  // аргументов нет — пустой объект
  const empty = await legacy('tools/call', { name: 'list_pipelines' });
  assert.equal(empty.json.result.isError, false);
  assert.ok(JSON.parse(empty.json.result.content[0].text)._embedded.pipelines.length);
});

test('прежняя ревизия: заголовок MCP-Protocol-Version 2024-01-01 — 400; без заголовка — работает', async () => {
  const body = { jsonrpc: '2.0', id: 3, method: 'tools/list' };
  const bad = await send(body, { 'mcp-protocol-version': '2024-01-01' });
  assert.equal(bad.status, 400);
  assert.equal(bad.json.error.code, -32600);
  assert.equal(bad.json.id, 3);
  // новая ревизия в заголовке без _meta в теле — тоже не прежняя ревизия
  assert.equal((await send(body, { 'mcp-protocol-version': V })).status, 400);
  for (const version of LEGACY) assert.equal((await send(body, { 'mcp-protocol-version': version })).status, 200);
  const ok = await send(body);
  assert.equal(ok.status, 200);
  assert.deepEqual(ok.json.result, { tools: TOOLS });
});

test('ошибка инструмента — result.isError, не ошибка JSON-RPC', async () => {
  // отказ маршрута и ошибка в аргументах
  for (const [args, text] of [
    [{ lead_id: 999999 }, /^Ошибка: today CRM ответила 404: /],
    [{ lead_id: 'вчера' }, /^Ошибка: lead_id: нужно целое число$/],
  ]) {
    const r = await legacy('tools/call', { name: 'get_lead', arguments: args });
    assert.equal(r.status, 200);
    assert.equal(r.json.error, undefined);
    assert.equal(r.json.result.isError, true);
    assert.equal(r.json.result.content.length, 1);
    assert.match(r.json.result.content[0].text, text);
  }
});

// финальная проверка: клиент 2025 шлёт MCP-Protocol-Version только после рукопожатия, но некоторые ставят его и на
// initialize (в том числе ту же версию, что в теле). Заголовок на initialize не решает ничего: версию выбирает тело
test('initialize прежней ревизии: заголовок MCP-Protocol-Version не мешает, версию решает тело', async () => {
  const init = { jsonrpc: '2.0', id: 11, method: 'initialize', params: { protocolVersion: '2025-11-25' } };
  for (const header of ['2025-11-25', '2025-06-18', V, '2024-01-01']) {
    const r = await send(init, { 'mcp-protocol-version': header });
    assert.equal(r.status, 200, `${header}: ${JSON.stringify(r.json)}`);
    assert.equal(r.json.result.protocolVersion, '2025-11-25', header);
  }
  // после рукопожатия заголовок по-прежнему сверяется
  const list = await send({ jsonrpc: '2.0', id: 12, method: 'tools/list' }, { 'mcp-protocol-version': '2024-01-01' });
  assert.equal(list.status, 400);
});
