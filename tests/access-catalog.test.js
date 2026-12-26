import test from 'node:test';
import assert from 'node:assert/strict';
import { startServer } from './access-helpers.mjs';
import { ALL_RIGHTS, guestAllowed } from './crm-kit.mjs';

const { owner, call, close } = await startServer('catalog');
// каталог прав, как его получает экран «Роли»
const RIGHTS = (await call(owner, 'GET', '/rights')).body;
await close();

test('каталог: коды из проекта, без повторов, гостю — только просмотр и четыре отчёта', () => {
  assert.equal(new Set(ALL_RIGHTS).size, ALL_RIGHTS.length);
  assert.ok(ALL_RIGHTS.includes('deals.delete') && ALL_RIGHTS.includes('api.mcp'));
  assert.deepEqual(
    RIGHTS.filter(r => r.guest)
      .map(r => r.code)
      .sort(),
    [
      'reports.ceo',
      'reports.compare',
      'reports.control',
      'reports.rop',
      'see.contact_details',
      'see.files',
      'see.notes',
    ],
  );
  for (const r of RIGHTS) assert.ok(r.title && r.section, r.code);
});

test('каталог: что можно гостю, число прав, порядок', () => {
  assert.equal(guestAllowed('see.files'), true);
  assert.equal(guestAllowed('deals.edit'), false);
  assert.equal(guestAllowed('нет.такого'), false);
  assert.ok(ALL_RIGHTS.includes('api.personal') && !ALL_RIGHTS.includes('deal.delete'));
  assert.equal(ALL_RIGHTS.length, 34);
  assert.deepEqual(
    ALL_RIGHTS,
    RIGHTS.map(r => r.code),
  );
});

// полное название — для журнала и подсказок, короткое — подпись кнопки на экране «Роли»
test('каталог: у каждого права название и короткая подпись, кавычки-ёлочки', () => {
  for (const r of RIGHTS) {
    assert.ok(typeof r.title === 'string' && r.title.trim(), r.code);
    assert.ok(typeof r.short === 'string' && r.short.trim(), r.code);
    assert.ok(!/[„“”]/.test(r.title) && !/[„“”]/.test(r.short), r.code + ': ' + r.title);
  }
  const rightTitle = code => RIGHTS.find(r => r.code === code).title;
  assert.equal(rightTitle('reports.rop'), 'Отчёт «Руководителю продаж»');
  assert.equal(rightTitle('reports.control'), 'Отчёт «Контроль менеджера»');
  assert.equal(rightTitle('deals.delete'), 'Удалять сделки');
  const short = Object.fromEntries(RIGHTS.map(r => [r.code, r.short]));
  assert.deepEqual(
    ['reports.day', 'reports.ceo', 'reports.rop', 'reports.compare', 'reports.control', 'reports.journal'].map(
      c => short[c],
    ),
    ['Мой день', 'Директору', 'Руководителю продаж', 'Сравнение менеджеров', 'Контроль менеджера', 'Журнал действий'],
  );
  assert.deepEqual(
    ['see.contact_details', 'see.files', 'see.notes'].map(c => short[c]),
    ['Контакты: телефоны и почты', 'Файлы', 'Примечания и история'],
  );
  assert.deepEqual(
    ['settings.pipelines', 'settings.users', 'settings.roles', 'settings.integrations', 'settings.maintenance'].map(
      c => short[c],
    ),
    ['Воронки, этапы и поля', 'Сотрудники и отделы', 'Роли', 'Интеграции', 'Обслуживание'],
  );
  assert.deepEqual(
    ['section.base', 'section.inbox', 'section.files', 'api.mcp', 'api.personal'].map(c => short[c]),
    ['База', 'Входящие', 'Файлы', 'Свой агент по MCP', 'Личный ключ API'],
  );
  // таблица «Действия»: короткая подпись — столбец
  assert.deepEqual(
    ['deals.create', 'deals.edit', 'deals.delete', 'deals.export', 'deals.import'].map(c => short[c]),
    ['Создавать', 'Править', 'Удалять', 'Выгружать', 'Загружать'],
  );
  assert.equal(short['notes.create'], 'Создавать');
  assert.equal(short['files.upload'], 'Создавать');
});
