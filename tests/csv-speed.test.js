// Выгрузка сделок CSV на большой базе (скорость): строка файла берёт только свои 11 полей, без счётчиков задач, своих
// полей и переписки полной карточки — 284 с на 200 000 сделок. Каждая строка файла — то же, что показывает карточка
// этой сделки: у администратора и у менеджера «только свои» с «только своими» контактами.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { cookieClient, openSeeded } from './api-harness.mjs';
import { readCsv } from './crm-kit.mjs';
import { scansOf, sqlTrace } from './sql-trace.mjs';

const FIELDS = [
  'id',
  'name',
  'stage_name',
  'loss_reason',
  'price',
  'company_name',
  'contact_name',
  'owner_name',
  'source',
  'tags',
  'description',
];
const trace = sqlTrace();
const { db, base } = await openSeeded('csv-speed', { deals: 1300, pipelines: 2, users: 10 }, trace.env);

test('выгрузка сделок CSV: те же сделки и те же значения, что в карточках', async () => {
  // в описании — кавычки, запятые и перевод строки; часть сделок в корзине; у части нет контакта и компании
  db.prepare('UPDATE deals SET description=\'Сказал: "перезвонить", потом\nещё\' WHERE id % 7 = 0').run();
  db.prepare("UPDATE deals SET deleted_at=datetime('now') WHERE id % 11 = 0").run();
  db.prepare('UPDATE deals SET contact_id=NULL, company_id=NULL WHERE id % 13 = 0').run();
  db.prepare("UPDATE contacts SET deleted_at=datetime('now') WHERE id % 17 = 0").run();
  let compared = 0;
  for (const email of ['load01@load.test', 'load08@load.test']) {
    const call = cookieClient(base);
    const me = await call('/login', 'POST', { email, password: 'load-test-only' });
    let file;
    const ran = await trace.during(async () => {
      // байты как есть: text() съел бы метку BOM в начале файла
      file = Buffer.from(await (await call.send('/export/deals.csv')).arrayBuffer()).toString('utf8');
    });
    assert.ok(file.startsWith('\uFEFF' + FIELDS.join(',') + '\r\n'), file.slice(0, 200));
    assert.ok(!file.endsWith('\r\n'));
    const rows = readCsv(file).slice(1);
    const own = me.deal_scope === 'own' ? 1 : 0;
    const want = db
      .prepare('SELECT id FROM deals WHERE deleted_at IS NULL AND (@own=0 OR owner_id=@me) ORDER BY id')
      .pluck()
      .all({ own, me: me.id });
    assert.deepEqual(
      rows.map(row => Number(row[0])),
      want,
      email,
    );
    // карточка — раз в несколько сделок: 1300 карточек подряд шли бы дольше самой выгрузки
    for (const row of rows.filter((_, i) => i % 9 === 0)) {
      const card = await call(`/deals/${row[0]}`);
      // «=», «+», «-», «@» в начале ячейки выгрузка прикрывает апострофом
      const cells = FIELDS.map(name => String(card[name] ?? '').replace(/^\s*(?=[=+\-@])/, "'"));
      assert.deepEqual(row, cells, `${email}: сделка ${row[0]}`);
      compared++;
    }
    // выгрузке положено прочитать все сделки по порядку; остальные таблицы — только по индексу, полей карточки нет
    const exported = ran.filter(sql => /\bdeals\b/.test(sql) && /description/.test(sql));
    assert.equal(exported.length, 1, ran.join('\n'));
    for (const heavy of ['tasks', 'custom_field_values', 'deal_communications', 'attachments'])
      assert.ok(!new RegExp(`\\b${heavy}\\b`).test(exported[0]), `выгрузка читает ${heavy}`);
    assert.deepEqual(
      scansOf(db, exported).filter(line => !/^SCAN d\b/.test(line)),
      [],
      email,
    );
  }
  assert.ok(compared > 100, `сверено карточек: ${compared}`);
});
