// Карточка сделки на большой базе (скорость): ни один запрос карточки не перебирает растущую таблицу.
// «Другие сделки» (той же компании или с общим контактом) — по индексам компании и связей контактов; список тот же,
// что у простого запроса ниже, у администратора и у менеджера «только свои».
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { cookieClient, openSeeded } from './api-harness.mjs';
import { scansOf, sqlTrace } from './sql-trace.mjs';

const trace = sqlTrace();
const { db, base } = await openSeeded('deal-card', { deals: 900, pipelines: 2, users: 12, companies: 60 }, trace.env);

// «другие сделки» прямым условием: медленно, зато без индексов и объединений
const related = db
  .prepare(
    `SELECT d.id FROM deals d WHERE d.deleted_at IS NULL AND d.id<>@id AND ((@company IS NOT NULL AND d.company_id=@company) OR EXISTS(SELECT 1 FROM deal_contacts candidate JOIN deal_contacts linked ON linked.contact_id=candidate.contact_id WHERE candidate.deal_id=d.id AND linked.deal_id=@id)) AND (@own=0 OR d.owner_id=@me) ORDER BY d.updated_at DESC,d.id DESC`,
  )
  .pluck();

test('карточка сделки: без перебора сделок, «Другие сделки» те же', async () => {
  // общие контакты у части сделок — иначе ветка «общий контакт» пустая
  const deals = db.prepare('SELECT id,contact_id FROM deals WHERE deleted_at IS NULL ORDER BY id').all();
  const link = db.prepare('INSERT OR IGNORE INTO deal_contacts (deal_id,contact_id) VALUES (?,?)');
  for (let i = 0; i + 7 < deals.length; i += 7) link.run(deals[i].id, deals[i + 7].contact_id);
  db.prepare(
    "UPDATE deals SET deleted_at=datetime('now') WHERE id IN (SELECT id FROM deals ORDER BY id LIMIT 20)",
  ).run();
  let checked = 0;
  for (const email of ['load01@load.test', 'load10@load.test']) {
    const call = cookieClient(base);
    const me = await call('/login', 'POST', { email, password: 'load-test-only' });
    const own = me.deal_scope === 'own' ? 1 : 0;
    const mine = db
      .prepare(
        'SELECT id,company_id FROM deals WHERE deleted_at IS NULL AND (@own=0 OR owner_id=@me) ORDER BY id LIMIT 60',
      )
      .all({ own, me: me.id });
    const ran = await trace.during(async () => {
      for (const deal of mine) {
        const card = await call(`/deals/${deal.id}`);
        const want = related.all({ id: deal.id, company: deal.company_id, own, me: me.id });
        assert.deepEqual(
          card.related_deals.map(d => d.id),
          want.slice(0, 100),
          `${email} сделка ${deal.id}`,
        );
        assert.equal(card.related_total, want.length);
        checked += want.length;
      }
    });
    assert.ok(ran.some(sql => /\bdeals\b/.test(sql)));
    assert.deepEqual(scansOf(db, ran), [], email);
  }
  assert.ok(checked > 100, 'у сделок должны быть другие сделки, иначе проверка пустая');
});
