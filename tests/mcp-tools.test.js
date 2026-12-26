// Список инструментов MCP, каким его видит агент: снимок tests/mcp-tools.json, маршруты и права. Какие запросы уходят
// в CRM, пределы страниц и тексты ошибок — rust/crates/crm-server/src/mcp/tool_tests.rs (примеры из того же снимка)
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { mcpRequest, startServer } from './access-helpers.mjs';
import { mcpCatalog, personalKey } from './crm-kit.mjs';

const read = name => JSON.parse(readFileSync(new URL(name, import.meta.url), 'utf8'));
const fixture = read('./mcp-tools.json');
const catalog = mcpCatalog();
const t = await startServer('mcp-tools');
const adminId = t.db.prepare("SELECT id FROM users WHERE email='admin@example.test'").pluck().get();

// инструменты сверх первых 28: в снимок с примерами они не входят
const LATER = ['import_preview', 'import_apply', 'import_help', 'copy_pipeline', 'copy_leads', 'list_communications'];

test('28 прежних инструментов совпадают со снимком, шесть новых — после них', async () => {
  const { tools } = await mcpRequest(t.base + '/mcp', personalKey(t.db, adminId, 'mcp'), 'tools/list', {});
  assert.equal(fixture.tools.length, 28);
  assert.deepEqual(tools.slice(0, 28), fixture.tools);
  assert.deepEqual(
    tools.slice(28).map(tool => tool.name),
    LATER,
  );
  assert.deepEqual(
    catalog.filter(tool => tool.write && !LATER.includes(tool.schema.name)).map(tool => tool.schema.name),
    ['move_lead_stage', 'add_task', 'complete_task', 'add_note'],
  );
  // переписка сделки — в get_lead через with; в списке сделок её нет (30 строк на каждую из 250 сделок)
  const withOf = name => tools.find(tool => tool.name === name).inputSchema.properties.with.items.enum;
  assert.ok(withOf('get_lead').includes('communications'));
  assert.ok(!withOf('list_leads').includes('communications'));
});

test('примеры покрывают каждое свойство каждой схемы', () => {
  for (const tool of fixture.tools) {
    const calls = fixture.calls.filter(call => call.tool === tool.name);
    const used = new Set(calls.flatMap(call => Object.keys(call.args)));
    assert.ok(calls.length, `нет примера для ${tool.name}`);
    for (const prop of Object.keys(tool.inputSchema.properties))
      assert.ok(used.has(prop), `${tool.name}: нет примера со свойством ${prop}`);
  }
});

test('маршруты инструментов есть в CRM, права инструмента — права его маршрутов', async () => {
  const declared = new Map(read('./access-declarations.json').map(line => line.split(' → ')));
  // роль без единого права, кроме входа агента: маршруты /api/v4 отвечают ей 403, только если требуют права
  const bare = await t.newUser((await t.newRole({ rights: ['api.mcp'] })).id);
  const key = personalKey(t.db, bare.id, 'mcp');
  for (const { schema, routes, rights } of catalog) {
    assert.ok(routes.length > 0, schema.name);
    const needs = new Set();
    for (const route of routes) {
      const rule = declared.get(route);
      assert.ok(rule, `${schema.name}: маршрута ${route} нет в CRM`);
      const [type, ...codes] = rule.split(' ');
      if (type === 'need') {
        for (const code of codes) needs.add(code);
        continue;
      }
      assert.equal(rule, 'key crm:read', route);
      const [method, path] = route.split(' ');
      const reply = await t.call('', method, path.replace('/api', '').replace(':id', '1'), null, key);
      assert.equal(reply.status === 403, rights.length > 0, `${schema.name}: ${route} — ${reply.status}`);
    }
    if (needs.size) assert.deepEqual([...needs], rights, schema.name);
  }
  const rightsOf = name => catalog.find(tool => tool.schema.name === name).rights;
  assert.deepEqual(rightsOf('report'), ['reports.ceo', 'reports.rop', 'reports.control']);
  assert.deepEqual(rightsOf('compare_managers'), ['reports.compare']);
  assert.deepEqual(rightsOf('list_events'), ['see.notes']);
});
