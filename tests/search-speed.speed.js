// Поиск на большой базе (rust/crates/crm-core/src/sql/search): попадания даёт триграммный индекс FTS5, а ответ
// /api/search — тот же, что у простого перебора. Перебор написан здесь отдельно от сервера: слово запроса ищется
// с начала слов каждой записи, цифры — в любом месте. Сверяются состав, порядок, страницы, поля, фильтры страницы поиска, опечатка,
// чужая раскладка, телефоны и видимость у ролей с узким охватом.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { cookieClient, openSeeded } from './api-harness.mjs';
import { scansOf, sqlTrace } from './sql-trace.mjs';

const trace = sqlTrace();
const { db, base } = await openSeeded('search-speed', { deals: 1500, pipelines: 3, users: 12 }, trace.env);
const enter = async n => {
  const call = cookieClient(base);
  await call('/login', 'POST', { email: `load${n}@load.test`, password: 'load-test-only' });
  return call;
};
const owner = await enter('01');
const url = (q, extra = '') => `/search?q=${encodeURIComponent(q)}${extra}`;

// слова из самой базы: компания, фамилия и имя контакта, телефон
const one = (sql, ...args) =>
  db
    .prepare(sql)
    .pluck()
    .get(...args);
const companyWord = one('SELECT name FROM companies WHERE id=7').match(/«([^-]+)-/)[1];
const [surname, name] = one('SELECT name FROM contacts WHERE id=11').split(' ');
const phone = one("SELECT phone FROM contacts WHERE phone<>'' LIMIT 1");
const email = one("SELECT email FROM contacts WHERE email<>'' LIMIT 1");
const digits = text => text.replace(/\D/g, '');
const LAYOUT = Object.fromEntries(
  [...'йцукенгшщзхъфывапролджэячсмитьбю'].map((c, i) => [c, "qwertyuiop[]asdfghjkl;'zxcvbnm,."[i]]),
);
const typedInLatin = [...companyWord.toLowerCase()].map(c => LAYOUT[c] ?? c).join('');

// ── перебор ──
const fold = text =>
  String(text ?? '')
    .toLocaleLowerCase('ru-RU')
    .replaceAll('ё', 'е');
const spaced = text => (fold(text).match(/[\p{L}\p{N}]+/gu) ?? []).join(' ');
// слова запроса разделяет пробел; знаки внутри слова — пробелы, и такое слово ищется фразой
const wordsOf = text => text.split(/\s+/).map(spaced).filter(Boolean);
// варианты запроса, любого достаточно: все слова в любом порядке, а у набранного цифрами — ещё и цифры подряд
const variants = q => [wordsOf(q), ...(/^[\d\s()+.-]+$/.test(q) && digits(q).length >= 4 ? [[digits(q)]] : [])];
const has = (text, word) => (/^\d+$/.test(word) ? text.includes(word) : (' ' + text).includes(' ' + word));
const texts = type =>
  new Map(
    db
      .prepare('SELECT entity_id id,text FROM search_index WHERE entity_type=?')
      .all(type)
      .map(r => [r.id, r.text]),
  );
const TEXT = { deal: texts('deal'), contact: texts('contact_details'), company: texts('company_details') };
const suits = (text, q) => variants(q).some(list => list.every(word => has(text, word)));
const hits = (type, q) => new Set([...TEXT[type]].filter(([, text]) => suits(text, q)).map(([id]) => id));
const deals = db
  .prepare(
    `SELECT d.id,d.name,d.price,d.company_id,d.contact_id,d.owner_id,d.updated_at,s.pipeline_id,p.name pipeline_name,
      s.name stage_name,s.kind stage_kind,s.color stage_color,c.name contact_name,co.name company_name,u.name owner_name
    FROM deals d JOIN stages s ON s.id=d.stage_id JOIN pipelines p ON p.id=s.pipeline_id
      LEFT JOIN users u ON u.id=d.owner_id LEFT JOIN contacts c ON c.id=d.contact_id LEFT JOIN companies co ON co.id=d.company_id
    WHERE d.deleted_at IS NULL ORDER BY s.kind<>'active',d.updated_at DESC,d.id DESC`,
  )
  .all();
const contacts = db
  .prepare(
    `SELECT c.id,c.name,c.position,c.phone,c.email,c.company_id,co.name company_name FROM contacts c
      LEFT JOIN companies co ON co.id=c.company_id WHERE c.deleted_at IS NULL ORDER BY c.name COLLATE NOCASE,c.id`,
  )
  .all();
const companies = db
  .prepare('SELECT id,name,phone,email,website FROM companies WHERE deleted_at IS NULL ORDER BY name COLLATE NOCASE,id')
  .all();
const linked = new Map();
for (const { deal_id, contact_id } of db.prepare('SELECT deal_id,contact_id FROM deal_contacts').all())
  linked.set(deal_id, [...(linked.get(deal_id) ?? []), contact_id]);

const pick = (row, keys) => Object.fromEntries(keys.map(key => [key, row[key]]));
const DEAL =
  'id name price company_id updated_at pipeline_name stage_name stage_kind stage_color contact_name company_name owner_name match_by';
// filter — условие на сделку (воронка, этап); contacts и companies с ним — только со связанной подходящей сделкой
function expected(q, filter = null) {
  const [ofDeal, ofContact, ofCompany] = ['deal', 'contact', 'company'].map(type => hits(type, q));
  const by = d =>
    ofDeal.has(d.id)
      ? 'deal'
      : ofCompany.has(d.company_id)
        ? 'company'
        : ofContact.has(d.contact_id)
          ? 'contact'
          : linked.get(d.id)?.some(id => ofContact.has(id))
            ? 'linked'
            : null;
  const suitable = filter ? deals.filter(filter) : deals;
  const withDeal = {
    contact: new Set(suitable.flatMap(d => [d.contact_id, ...(linked.get(d.id) ?? [])])),
    company: new Set(suitable.map(d => d.company_id)),
  };
  // нашлись по самому названию — первыми; слово короче трёх знаков триграмм не даёт, и порядок остаётся по названию
  const exact = wordsOf(q).every(word => word.length >= 3);
  const named = row => suits(spaced(row.name), q);
  const ranked = rows => (exact ? [...rows.filter(named), ...rows.filter(row => !named(row))] : rows);
  return {
    deals: suitable
      .map(d => ({ ...d, match_by: by(d) }))
      .filter(d => d.match_by)
      .map(d => pick(d, DEAL.split(' '))),
    contacts: ranked(
      contacts.filter(
        c => (ofContact.has(c.id) || ofCompany.has(c.company_id)) && (!filter || withDeal.contact.has(c.id)),
      ),
    ).map(c => pick(c, ['id', 'name', 'position', 'phone', 'email', 'company_name'])),
    companies: ranked(companies.filter(c => ofCompany.has(c.id) && (!filter || withDeal.company.has(c.id)))).map(c => {
      const own = deals.filter(d => d.company_id === c.id);
      return { ...c, deals_total: own.length, deals_open: own.filter(d => d.stage_kind === 'active').length };
    }),
  };
}
const GROUPS = ['deals', 'contacts', 'companies'];
const strip = rows => rows.map(({ found: _found, match_contact: _contact, ...row }) => row);
const plain = rows => rows.map(row => ({ ...row }));

// [что набрано, что имелось в виду]: опечатка и раскладка находят то же, что верное слово
const queries = [
  [companyWord, companyWord],
  [companyWord.slice(0, -1) + 'ы', companyWord, true],
  [typedInLatin, companyWord, true],
  [surname, surname],
  [`${name} ${surname}`, `${surname} ${name}`],
  [surname.slice(0, 2), surname.slice(0, 2)],
  [phone, digits(phone).slice(1)],
  ...[`${digits(phone).slice(1, 4)} ${digits(phone).slice(4, 7)}`].map(q => [q, q]),
  [digits(phone).slice(-4), digits(phone).slice(-4)],
  [email.slice(0, 9), email.slice(0, 9)],
  [`${companyWord}-1`, `${companyWord}-1`],
  [`${name} ${surname.slice(0, 2)}`, `${name} ${surname.slice(0, 2)}`],
  ['Сделка 12', 'сделка 12'],
  ['1234', '1234'],
  ['zzzz', 'zzzz'],
];

test('владелец: состав, порядок, страницы и поля — как у перебора', async () => {
  let compared = 0;
  for (const [typed, meant, fuzzy = false] of queries) {
    const want = expected(meant);
    for (const [limit, offset, kind] of [
      [8, 0, ''],
      [50, 0, ''],
      [50, 8, 'deals'],
      [8, 3, 'contacts'],
    ]) {
      const got = await owner(url(typed, `&limit=${limit}&offset=${offset}${kind && '&kind=' + kind}`));
      for (const group of GROUPS) {
        const all = kind && kind !== group ? [] : want[group];
        assert.equal(got.totals[group], all.length, `${typed} → ${group}: сколько нашлось`);
        assert.deepEqual(strip(got[group]), plain(all.slice(offset, offset + limit)), `${typed} ${limit}/${offset}`);
        compared += all.length;
      }
      assert.equal(got.fuzzy === true, fuzzy, `${typed}: пометка о похожих словах`);
    }
  }
  assert.ok(compared > 1000, `запросы должны что-то находить, иначе проверка пустая: ${compared}`);
});

test('фильтры страницы поиска: этапы и воронка, записи — со связанной подходящей сделкой', async () => {
  const pipeline = one('SELECT max(id) FROM pipelines');
  for (const [extra, filter] of [
    ['&states=active,won', d => ['active', 'won'].includes(d.stage_kind)],
    ['&states=lost', d => d.stage_kind === 'lost'],
    [`&pipelines=${pipeline}`, d => d.pipeline_id === pipeline],
    [`&pipelines=${pipeline}&states=active`, d => d.pipeline_id === pipeline && d.stage_kind === 'active'],
  ]) {
    const want = expected(companyWord, filter);
    const got = await owner(url(companyWord, '&limit=50' + extra));
    assert.ok(want.deals.length && want.contacts.length && want.companies.length, extra);
    for (const group of GROUPS) {
      assert.equal(got.totals[group], want[group].length, `${extra} ${group}`);
      assert.deepEqual(strip(got[group]), plain(want[group].slice(0, 50)), `${extra} ${group}`);
    }
  }
});

test('узкий охват роли: найдены все видимые записи и ни одной чужой', async () => {
  let complete = 0;
  // руководитель отдела, «назначенные воронки», «только свои»
  for (const n of ['03', '04', '10']) {
    const call = await enter(n);
    // что роль видит — по спискам самой CRM, их видимость проверяют tests/access-*.test.js
    const all = async path => {
      const seen = new Set();
      for (let offset = 0; ;) {
        const page = await call.full(`${path}${path.includes('?') ? '&' : '?'}limit=200&offset=${offset}`);
        for (const row of page.data) seen.add(row.id);
        if (!page.data.length || seen.size >= page.total) return seen;
        offset += page.data.length;
      }
    };
    const open = await call('/pipelines');
    const see = {
      deals: new Set((await Promise.all(open.map(p => all(`/deals?pipeline_id=${p.id}`)))).flatMap(ids => [...ids])),
      contacts: await all('/contacts'),
      companies: await all('/companies'),
    };
    assert.ok(see.deals.size > 0 && see.deals.size < deals.length, `load${n}: охват узкий`);
    for (const [typed, meant] of queries) {
      const want = expected(meant);
      const visible = Object.fromEntries(
        GROUPS.map(group => [group, want[group].filter(row => see[group].has(row.id))]),
      );
      const got = await call(url(typed, '&limit=50'));
      for (const group of ['deals', 'companies']) {
        assert.equal(got.totals[group], visible[group].length, `load${n} ${typed}: ${group}`);
        assert.deepEqual(
          got[group].map(row => row.id),
          visible[group].slice(0, 50).map(row => row.id),
          `load${n} ${typed}: ${group}`,
        );
      }
      // контакт по чужой компании не находится: её названия роль не видит
      const ofContact = hits('contact', meant),
        ofCompany = hits('company', meant);
      const people = contacts.filter(
        c =>
          see.contacts.has(c.id) &&
          (ofContact.has(c.id) || (ofCompany.has(c.company_id) && see.companies.has(c.company_id))),
      );
      assert.equal(got.totals.contacts, people.length, `load${n} ${typed}: контакты`);
      complete += people.length + visible.deals.length + visible.companies.length;
    }
  }
  assert.ok(complete > 100, `проверка полноты не пустая: ${complete}`);
});

test('слова от трёх знаков ищет FTS: строки индекса не перебираются и не читаются для сверки', async () => {
  for (const [typed] of queries.filter(([q]) => wordsOf(q).every(word => word.length >= 3))) {
    const ran = await trace.during(() => owner(url(typed, '&limit=50')));
    assert.ok(
      ran.some(sql => /search_fts/.test(sql)),
      typed,
    );
    assert.deepEqual(scansOf(db, ran), [], typed);
  }
});

test('индекс следует за правками: новое название находится, удалённая сделка пропадает', async () => {
  const id = deals[0].id;
  const found = async () => (await owner(url('ромашкоцвет'))).deals.map(d => d.id);
  await owner(`/deals/${id}`, 'PATCH', { name: 'Ромашкоцвет плюс' });
  assert.deepEqual(await found(), [id]);
  await owner(`/deals/${id}`, 'DELETE', { reason: 'Не целевой' });
  assert.deepEqual(await found(), []);
});
