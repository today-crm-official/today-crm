// Инструменты MCP import_preview, import_apply, import_help.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mcpRequest, mcpTool, startServer } from './access-helpers.mjs';
import { sleep, withServer } from './comms-kit.mjs';
import { personalKey } from './crm-kit.mjs';

const t = await startServer('mcp-import-tools', { IMPORT_WAIT_APPLY_MS: '300', IMPORT_WAIT_COMPUTE_MS: '300' });
// вторая программа, у которой расчёт и запись плана длятся почти секунду
const slowly = run => withServer({ IMPORT_TEST_SLEEP_MS: '900' }, second => run(second + '/mcp'));
const { db, base, call, login, newRole, newUser, newPipeline } = t;
const url = base + '/mcp';
await newPipeline('Загрузка MCP');
const IMPORT = ['api.mcp', 'deals.import', 'contacts.import', 'deals.edit', 'contacts.edit', 'contacts.create'];

async function agent(rights) {
  const role = await newRole({ rights });
  const user = await newUser(role.id);
  const made = await call(await login(user.email), 'POST', '/me/keys', { kind: 'mcp', name: 'Агент' });
  const h = { Authorization: `Bearer ${made.body.token}` };
  return {
    user,
    h,
    tool: (name, args, at = url) => mcpTool(at, h, name, args),
    names: async () => (await mcpRequest(url, h, 'tools/list', {})).tools.map(x => x.name),
  };
}
const rows = (n, p = 'М') => Array.from({ length: n }, (_, i) => ({ Название: `${p}${i}` }));
const SETTINGS = { pipeline: 'Загрузка MCP', deal_name: '{Название}' };

test('роль без deals.import: tools/list без import_*, прямой вызов — «Нет прав»', async () => {
  const a = await agent(['api.mcp', 'contacts.import', 'deals.edit']);
  const names = await a.names();
  assert.ok(!names.some(n => n.startsWith('import_')));
  const r = await a.tool('import_help', {});
  assert.equal(r.isError, true);
  assert.match(r.text, /^Ошибка: today CRM ответила 403: /);
  const b = await agent(IMPORT);
  const list = await b.names();
  for (const n of ['import_preview', 'import_apply', 'import_help']) assert.ok(list.includes(n), n);
});

test('import_preview → import_preview(done) → import_apply через /api/mcp ключом менеджера', async () => {
  const a = await agent(IMPORT);
  const help = await a.tool('import_help', {});
  assert.equal(help.isError, false);
  assert.match(help.json.help, /new_deals/);
  const first = await a.tool('import_preview', {
    kind: 'new_deals',
    settings: SETTINGS,
    columns: ['Название'],
    rows: [['Ж0'], ['Ж1']],
  });
  assert.equal(first.isError, false, first.text);
  assert.equal(first.json.status, 'collecting');
  const id = first.json.plan_id;
  const more = await a.tool('import_preview', { plan_id: id, rows: rows(3, 'Ж-') });
  assert.equal(more.json.rows, 5);
  const wrong = await a.tool('import_preview', { plan_id: id, settings: SETTINGS });
  assert.equal(wrong.isError, true);
  assert.match(wrong.text, /Настройки задаются только в первом вызове/);
  const plan = await a.tool('import_preview', { plan_id: id, done: true });
  assert.equal(plan.json.status, 'ready', plan.text);
  assert.equal(plan.json.summary.сделок, 5);
  assert.equal((await a.tool('import_preview', { plan_id: id })).json.status, 'ready');
  const applied = await a.tool('import_apply', { plan_id: id });
  assert.equal(applied.isError, false, applied.text);
  assert.equal(applied.json.status, 'applied');
  assert.equal(db.prepare("SELECT COUNT(*) FROM deals WHERE name LIKE 'Ж%'").pluck().get(), 5);
  const again = await a.tool('import_apply', { plan_id: id });
  assert.equal(again.json.status, 'applied');
  assert.equal(db.prepare("SELECT COUNT(*) FROM deals WHERE name LIKE 'Ж%'").pluck().get(), 5);
  // ошибка маршрута как есть
  const missing = await a.tool('import_apply', { plan_id: 99999 });
  assert.equal(missing.text, 'Ошибка: План не найден');
  assert.equal((await a.tool('import_apply', {})).isError, true);
  // снять план
  const second = await a.tool('import_preview', { kind: 'new_deals', settings: SETTINGS, rows: rows(1, 'Сн') });
  const gone = await a.tool('import_preview', { plan_id: second.json.plan_id, cancel: true });
  assert.equal(gone.json.deleted, true);
});

test('план с ошибками: import_apply отдаёт 409 с номерами строк', async () => {
  const a = await agent(IMPORT);
  const r = await a.tool('import_preview', {
    kind: 'new_deals',
    settings: {
      pipeline: 'Загрузка MCP',
      deal_name: '{Название}',
      stage: { column: 'Э', map: { бред: 'Нет такого' } },
    },
    rows: [
      { Название: 'Е1', Э: '' },
      { Название: 'Е2', Э: 'бред' },
    ],
    done: true,
  });
  assert.equal(r.json.status, 'blocked');
  const apply = await a.tool('import_apply', { plan_id: r.json.plan_id });
  assert.equal(apply.isError, true);
  assert.match(apply.text, /есть ошибки[\s\S]*"row":2/);
});

test('import_apply на долгом применении: «applying», второй вызов — результат (поток замедлен в тесте)', async () => {
  const a = await agent(IMPORT);
  const r = await a.tool('import_preview', { kind: 'new_deals', settings: SETTINGS, rows: rows(4, 'Д'), done: true });
  assert.equal(r.json.status, 'ready');
  await slowly(async at => {
    const apply = () => a.tool('import_apply', { plan_id: r.json.plan_id }, at);
    const slow = await apply();
    assert.equal(slow.isError, false, slow.text);
    assert.equal(slow.json.status, 'applying');
    assert.match(slow.json.next, /ещё раз/);
    // повторный import_apply во время записи: внешний POST /api/mcp ворота не ждёт, ответ приходит за срок ожидания маршрута
    const t0 = Date.now();
    const again = await apply();
    assert.ok(Date.now() - t0 < 1500, `повтор ответил за ${Date.now() - t0} мс`);
    assert.ok(['applying', 'applied'].includes(again.json?.status), again.text);
    let last;
    for (let i = 0; i < 20 && last?.json?.status !== 'applied'; i++) last = await apply();
    assert.equal(last.json.status, 'applied');
    assert.equal(db.prepare("SELECT COUNT(*) FROM deals WHERE name LIKE 'Д%'").pluck().get(), 4);
  });
});

test('второй расчёт того же сотрудника, пока идёт первый: 409 с понятным текстом (правка 2.4)', async () => {
  const a = await agent(IMPORT);
  const plan = (prefix, at) =>
    a.tool('import_preview', { kind: 'new_deals', settings: SETTINGS, rows: rows(2, prefix), done: true }, at);
  await slowly(async at => {
    const first = await plan('Дв1', at);
    assert.equal(first.json.status, 'computing', 'расчёт идёт дольше срока ожидания маршрута: ' + first.text);
    const second = await plan('Дв2', at);
    assert.equal(second.isError, true);
    assert.match(second.text, /уже идёт расчёт или применение/);
    // дождаться конца первого и убедиться, что после него второй считается
    let again;
    for (let i = 0; i < 20 && again?.json?.status !== 'ready'; i++) {
      await sleep(150);
      again = await a.tool('import_preview', { plan_id: first.json.plan_id }, at);
    }
    assert.equal(again.json.status, 'ready');
  });
  assert.equal((await plan('Дв3')).json.status, 'ready');
});

test('instructions: абзац про загрузку до 600 знаков, у администратора всё не длиннее 4000', async () => {
  const instructions = async h => (await mcpRequest(url, h, 'initialize', { capabilities: {} })).instructions;
  const admin = db.prepare("SELECT id FROM users WHERE email='admin@example.test'").pluck().get();
  const text = await instructions(personalKey(db, admin, 'mcp'));
  assert.ok(text.length <= 4000, String(text.length));
  const paragraph = text.split('\n').find(line => line.startsWith('Загрузка таблицы:'));
  assert.ok(paragraph.includes('import_help') && paragraph.includes('import_apply'));
  assert.ok(paragraph.length <= 600, String(paragraph.length));
  const without = await instructions((await agent(['api.mcp'])).h);
  assert.ok(!without.includes('Загрузка таблицы:'));
});
