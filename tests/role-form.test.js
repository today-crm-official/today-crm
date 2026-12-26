// Экран «Роли»: раскладка прав по таблице «Действия» и рядам кнопок, гостевая роль,
// подпись роли в списке. Кто какую роль правит и назначает — tests/access-mirror.test.js.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { startServer } from './access-helpers.mjs';
import { ALL_RIGHTS } from './crm-kit.mjs';
import { ACTION_ROWS, CHIP_GROUPS, draftOf, draftChanged, bodyOf, visibleCodes } from '../src/role-form.ts';
import { roleSummary } from '../src/access.ts';
import en from '../src/i18n/en.ts';
import sr from '../src/i18n/sr.ts';

const { owner, call, close } = await startServer('role-form');
// каталог прав, как его получает экран «Роли»
const RIGHTS = (await call(owner, 'GET', '/rights')).body;
await close();

const ACTION_SECTIONS = ['Сделки', 'Контакты и компании', 'Задачи и примечания'];
const actionCodes = () => ACTION_ROWS.flatMap(row => Object.values(row.cells).filter(Boolean));
const chipCodes = () => CHIP_GROUPS.flatMap(group => group.codes);

test('таблица действий покрывает все права разделов «Сделки», «Контакты и компании», «Задачи и примечания» ровно один раз', () => {
  const expected = RIGHTS.filter(r => ACTION_SECTIONS.includes(r.section)).map(r => r.code);
  const codes = actionCodes();
  assert.equal(new Set(codes).size, codes.length, 'код права в таблице дважды');
  assert.deepEqual([...codes].sort(), [...expected].sort());
  // столбцы одни на все строки: создавать, править, удалять, выгружать, загружать
  for (const row of ACTION_ROWS)
    assert.deepEqual(Object.keys(row.cells), ['create', 'edit', 'delete', 'export', 'import'], row.label);
  assert.deepEqual(
    ACTION_ROWS.map(row => row.label),
    ['Сделки', 'Контакты и компании', 'Задачи', 'Примечания', 'Файлы'],
  );
});

test('группы кнопок покрывают остальные права каталога ровно один раз', () => {
  const all = [...actionCodes(), ...chipCodes()];
  assert.equal(new Set(all).size, all.length, 'код права и в таблице, и в кнопках, или в двух группах');
  assert.deepEqual([...all].sort(), [...ALL_RIGHTS].sort());
  assert.deepEqual(
    CHIP_GROUPS.map(group => group.title),
    ['Разделы', 'Отчёты', 'Внутри сделки', 'Настройки CRM', 'API и MCP'],
  );
  // группа — раздел каталога с тем же названием
  for (const group of CHIP_GROUPS)
    assert.deepEqual(
      group.codes,
      RIGHTS.filter(r => r.section === group.title).map(r => r.code),
      group.title,
    );
});

test('гостевая роль: видны только права «можно гостю»', () => {
  const guest = RIGHTS.filter(r => r.guest).map(r => r.code);
  assert.equal(guest.length, 7);
  assert.deepEqual(visibleCodes('guest', RIGHTS), guest);
  assert.deepEqual(visibleCodes('staff', RIGHTS), ALL_RIGHTS);
  assert.deepEqual(visibleCodes('owner', RIGHTS), ALL_RIGHTS);
});

test('подпись роли', () => {
  assert.equal(
    roleSummary({ kind: 'staff', users: 6, deal_scope: 'own', pipeline_scope: 'all', rights: ['deals.create'] }),
    '6 · свои сделки, без удаления',
  );
  assert.equal(
    roleSummary({ kind: 'owner', users: 2, deal_scope: 'all', pipeline_scope: 'all', rights: ALL_RIGHTS }),
    '2 · всё',
  );
  assert.equal(
    roleSummary({ kind: 'guest', users: 3, deal_scope: 'all', pipeline_scope: 'assigned', rights: [] }),
    '3 · назначенные воронки, только чтение',
  );
  assert.equal(
    roleSummary({ kind: 'staff', users: 1, deal_scope: 'group', pipeline_scope: 'all', rights: ['deals.delete'] }),
    '1 · сделки отдела',
  );
  assert.equal(
    roleSummary({ kind: 'staff', users: 0, deal_scope: 'all', pipeline_scope: 'assigned', rights: [] }),
    '0 · все сделки, назначенные воронки, без удаления',
  );
});

test('черновик роли: изменён или нет, тело запроса', () => {
  const role = {
    id: 5,
    name: 'Менеджер',
    kind: 'staff',
    rights: ['deals.create', 'reports.day'],
    deal_scope: 'own',
    pipeline_scope: 'all',
  };
  const draft = draftOf(role);
  assert.equal(draftChanged(draft, role), false);
  assert.equal(draftChanged({ ...draft, name: ' Менеджер ' }, role), false, 'пробелы по краям — не правка');
  assert.equal(draftChanged({ ...draft, name: 'Продавец' }, role), true);
  assert.equal(draftChanged({ ...draft, deal_scope: 'group' }, role), true);
  assert.equal(draftChanged({ ...draft, pipeline_scope: 'assigned' }, role), true);
  assert.equal(draftChanged({ ...draft, rights: ['reports.day', 'deals.create'] }, role), false, 'порядок прав');
  assert.equal(draftChanged({ ...draft, rights: ['deals.create'] }, role), true);
  assert.deepEqual(bodyOf({ ...draft, name: ' Стажёр ', rights: ['reports.day', 'deals.create'] }), {
    name: 'Стажёр',
    // порядок каталога
    rights: ['deals.create', 'reports.day'],
    deal_scope: 'own',
    pipeline_scope: 'all',
  });
  // новая роль: черновик без роли — пустое название, без прав, свои сделки, все воронки (как у сервера)
  const blank = draftOf(null);
  assert.deepEqual(blank, { name: '', rights: [], deal_scope: 'own', pipeline_scope: 'all' });
  assert.equal(draftChanged(blank, null), false);
  assert.equal(draftChanged({ ...blank, name: 'Стажёр' }, null), true);
});

// подписи кнопок прав приходят с сервера (/api/rights, short) и переводятся словарём: сборщик ключей их не видит
test('короткие подписи прав переведены на оба языка', () => {
  const shorts = [...new Set(RIGHTS.map(r => r.short))];
  assert.deepEqual(
    shorts.filter(s => !en[s]),
    [],
    'нет английского перевода',
  );
  assert.deepEqual(
    shorts.filter(s => !sr[s]),
    [],
    'нет сербского перевода',
  );
});
