// Инструкция агенту: общая часть и часть по ключу — имя сотрудника, роль, охват сделок и
// воронок, недоступные роли инструменты. Права не меняет: охват и воронки берутся из политики.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mcpRequest, startServer } from './access-helpers.mjs';
import { personalKey } from './crm-kit.mjs';

const s = await startServer('mcp-instructions');
const MODERN = '2026-07-28';

// инструкция, которую получает агент с личным ключом этого сотрудника
const keyOf = userId => personalKey(s.db, userId, 'mcp');
const instructionsOf = async (userId, key = keyOf(userId)) =>
  (await mcpRequest(s.base + '/mcp', key, 'initialize', { protocolVersion: '2025-11-25', capabilities: {} }))
    .instructions;
const MANAGER_RIGHTS = ['api.mcp', 'deals.edit', 'notes.create', 'tasks.create', 'tasks.edit', 'see.notes'];

test('менеджер «только свои»: имя, роль, «свои сделки», строка «Недоступно вашей роли»', async () => {
  const role = await s.newRole({
    name: 'Менеджер по MCP',
    deal_scope: 'own',
    pipeline_scope: 'all',
    rights: MANAGER_RIGHTS,
  });
  const user = await s.newUser(role.id);
  const text = await instructionsOf(user.id);
  assert.match(text, new RegExp(`от имени сотрудника ${user.name}, роль «Менеджер по MCP»`));
  assert.match(text, /Видно то же, что ему: свои сделки, все воронки\./);
  assert.match(text, /^Недоступно вашей роли: report, compare_managers, reaction, .*copy_leads\.$/m);
  // недоступный инструмент не советуется в сценариях
  assert.match(text, /сводка по воронке — aggregate/);
  assert.doesNotMatch(text, /— report/);
  assert.match(text, /Запись: move_lead_stage, add_task, complete_task, add_note/);
  assert.match(text, /«Нет прав»/);
  assert.match(text, /«Не найдено или нет доступа»/);
  assert.match(text, /all_pages/);
  // звонки и переписка — только чтение
  assert.match(text, /звонки, сообщения и письма — list_communications по сделке, контакту или за период/);
  // без права видеть примечания звонков и переписки нет — и в сценариях их нет
  const blind = await s.newRole({ name: 'Без переписки', rights: MANAGER_RIGHTS.filter(code => code !== 'see.notes') });
  assert.doesNotMatch(await instructionsOf((await s.newUser(blind.id)).id), /звонки, сообщения и письма/);
  // отдел — «сделки отдела»
  const team = await s.newRole({ name: 'Старший по отделу', deal_scope: 'group', rights: MANAGER_RIGHTS });
  const lead = await s.newUser(team.id);
  s.setGroup(lead.id, s.newGroup());
  assert.match(await instructionsOf(lead.id), /Видно то же, что ему: сделки отдела, все воронки\./);
});

test('назначенные воронки: названия только назначенных', async () => {
  const sales = await s.newPipeline('Продажи');
  const fairs = await s.newPipeline('Выставки');
  await s.newPipeline('Скрытая воронка');
  const role = await s.newRole({
    name: 'Выставочный',
    deal_scope: 'own',
    pipeline_scope: 'assigned',
    rights: ['api.mcp', 'tasks.create', 'tasks.edit', 'notes.create'],
  });
  const user = await s.newUser(role.id);
  await s.setPipelines(user.id, [sales.id, fairs.id]);
  const text = await instructionsOf(user.id);
  assert.match(text, /Видно то же, что ему: свои сделки, воронки: Выставки, Продажи\./);
  assert.doesNotMatch(text, /Скрытая/);
  // сделки двигать нельзя — шаг «Запись» без этого инструмента
  assert.match(text, /Запись: add_task, complete_task, add_note/);
  // без назначенных воронок
  const empty = await s.newUser(role.id);
  assert.match(await instructionsOf(empty.id), /свои сделки, воронок не назначено\./);
});

test('администратор: «все сделки», строки «Недоступно» нет', async () => {
  const admin = s.db
    .prepare('SELECT u.id,u.name,r.name role_name FROM users u JOIN roles r ON r.id=u.role_id WHERE u.email=?')
    .get('admin@example.test');
  const text = await instructionsOf(admin.id);
  assert.match(text, new RegExp(`от имени сотрудника ${admin.name}, роль «${admin.role_name}»`));
  assert.match(text, /Видно то же, что ему: все сделки, все воронки\./);
  assert.doesNotMatch(text, /Недоступно/);
  assert.match(text, /сводка по воронке — report или aggregate/);
});

test('не длиннее 4000 знаков; в тексте нет ключа и почты сотрудника', async () => {
  const role = await s.newRole({
    name: 'Много воронок',
    deal_scope: 'own',
    pipeline_scope: 'assigned',
    rights: ['api.mcp'],
  });
  const user = await s.newUser(role.id);
  // имя с переносом строки и очень длинное — в обход формы, как могло лечь из старой базы
  s.db.prepare('UPDATE users SET name=? WHERE id=?').run('Иван\nПетров   ' + 'очень длинное имя '.repeat(20), user.id);
  const insert = s.db.prepare('INSERT INTO pipelines (name) VALUES (?)');
  const ids = [];
  for (let i = 0; i < 120; i++) ids.push(Number(insert.run(`Воронка ${i} ${'x'.repeat(150)}`).lastInsertRowid));
  const link = s.db.prepare('INSERT INTO user_pipelines (user_id,pipeline_id) VALUES (?,?)');
  for (const id of ids) link.run(user.id, id);
  const key = keyOf(user.id);
  const text = await instructionsOf(user.id, key);
  assert.ok(text.length <= 4000, `длина ${text.length}`);
  assert.match(text, /и ещё \d+/);
  assert.doesNotMatch(text, /Иван\n/);
  assert.doesNotMatch(text, /@/);
  assert.doesNotMatch(text, /tcrm_/);
  assert.ok(!text.includes(key.Authorization.slice(-20)) && !text.includes(user.email));
});

test('initialize и server/discover отдают ту же инструкцию', async () => {
  const role = await s.newRole({ name: 'Проверка протокола', rights: MANAGER_RIGHTS });
  const user = await s.newUser(role.id);
  const key = keyOf(user.id);
  const response = await fetch(s.base + '/mcp', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Accept: 'application/json, text/event-stream',
      'MCP-Protocol-Version': MODERN,
      'Mcp-Method': 'server/discover',
      ...key,
    },
    body: JSON.stringify({
      jsonrpc: '2.0',
      id: 2,
      method: 'server/discover',
      params: {
        _meta: {
          'io.modelcontextprotocol/protocolVersion': MODERN,
          'io.modelcontextprotocol/clientCapabilities': {},
        },
      },
    }),
  });
  const modern = await response.json();
  assert.equal(await instructionsOf(user.id, key), modern.result?.instructions, JSON.stringify(modern));
  assert.match(modern.result.instructions, new RegExp(user.name));
});
