// Сторож планов запросов: растущая таблица (BIG в tests/sql-trace.mjs) не перебирается целиком. Сервер записывает
// каждый выполненный SQL, тест строит план в своём соединении к той же базе. Отдельные сторожа проверяют доску, карточку,
// поиск, отчёты и выгрузку (board-plan, deal-card-speed, search-speed.speed.js, report-speed, csv-speed), а этот — всё
// остальное и всё новое: обходит все GET-маршруты из tests/access-declarations.json (новый маршрут попадает сюда сам)
// у владельца, «только свои», руководителя отдела, «только назначенных воронок» и гостя, потом проходит события
// подключений и действия с заявками. Нужен перебор — строка в ALLOWED с причиной; лучше — индекс и план с SEARCH.
//
// Чего сторож не видит: запрос, который читает все строки по индексу (этап за этапом), в плане тоже SEARCH. Такие места
// ловит только замер на большой базе — scripts/load/route-times.mjs. Подробно — docs/dev/performance.md.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { login, PARAMS, serverRoutes, SKIP, tourIds, tourPaths } from '../scripts/load/route-tour.mjs';
import { openSeeded } from './api-harness.mjs';
import { createDb, keyPrefix, newKeyToken, personalKey, sha256 } from './crm-kit.mjs';
import { BIG, bigScans, planOf, sqlTrace } from './sql-trace.mjs';

// [адрес (номера — :id), таблица, почему перебор допустим, у кого из обхода (необязательно)]. «норма» — перебор дешёвый
// и останется, «долг» — стоит переделать. Время — на 200 000 сделок и 190 000 контактов на машине разработчика (боевое
// ядро медленнее примерно в 13 раз). Новая строка — только с замером
const ALLOWED = [
  ['/api/v4/companies', 'companies', 'норма: страница в порядке номера, чтение останавливается на LIMIT, 2 мс'],
  ['/api/v4/contacts', 'contacts', 'норма: страница в порядке номера, 2 мс'],
  ['/api/v4/leads', 'deals', 'норма: страница в порядке номера, 1–18 мс'],
  ['/api/v4/leads/unsorted', 'inbox_leads', 'норма: число заявок по индексу ожидающих, 1 мс'],
  ['/api/v4/today/aggregate?entity=unsorted', 'inbox_leads', 'норма: число заявок по индексу ожидающих, 6 мс'],
  ['/api/v4/today/aggregate?entity=contacts', 'contacts', 'норма: итог по всей базе читает индекс, 11 мс'],
  ['/api/v4/today/aggregate?entity=companies', 'companies', 'норма: итог по всей базе читает индекс, 11 мс'],
  ['/api/v4/today/aggregate?entity=leads', 'deals', 'норма: итог по всем сделкам, 31–39 мс, место в тяжёлой очереди'],
  ['/api/v4/tasks', 'tasks', 'норма: виды задач по индексу, 7 мс на 77 000 задач'],
  ['/api/entity-tags?kind=contact', 'contacts', 'норма: теги собираются из всех контактов, 10 мс'],
  ['/api/entity-tags?kind=company', 'companies', 'норма: теги собираются из всех компаний, 8 мс'],
  ['/api/v4/contacts/tags', 'contacts', 'норма: те же теги по ключу, 10 мс'],
  ['/api/v4/companies/tags', 'companies', 'норма: те же теги по ключу, 8 мс'],
  ['/api/v4/leads/tags', 'deals', 'долг: 65 мс — теги собираются из всех сделок'],
  ['/api/v4/leads/notes', 'attachments', 'долг: 73 мс вместе с примечаниями всех сделок'],
  ['/api/v4/events', 'deal_stage_history', 'долг: 114 мс — журнал всей базы, место в тяжёлой очереди'],
  ['/api/v4/events', 'deal_field_history', 'долг: вместе с историей этапов'],
  ['/api/v4/today/stage_times?pipeline_id=:id', 'deals', 'долг: 28–44 мс, место в тяжёлой очереди'],
  ['/api/v4/account?with=task_types', 'tasks', 'долг: 13–48 мс — виды задач видимых сделок'],
];

// без обхода: ответ не 2xx и у владельца. [маршрут, причина]
const NO_ANSWER = [
  ['/api/migration/plan', 'плана переезда в базе обхода нет'],
  ['/api/migration/report', 'отчёта переезда в базе обхода нет'],
];

// журналы и карты, которые растут, но в общий список не входят: их перебирают по делу другие проверки
const TABLES = [...BIG, 'access_activity', 'channel_peers', 'entity_merges', 'chat_rooms'];

const trace = sqlTrace();
const { db, base: api } = await openSeeded(
  'query-plans',
  { deals: 900, pipelines: 3, users: 12, messages: 600 },
  {
    ...trace.env,
    TODAY_CRM_GUESTS: '1',
    TODAY_CRM_WEBHOOK_ALLOWED_HOSTS: '127.0.0.1',
    TODAY_CRM_WEBHOOK_WORKER: '1',
    TODAY_CRM_WEBHOOK_TICK: '0',
  },
);
const base = api.replace(/\/api$/, '');
const day = ms => new Date(ms).toISOString().slice(0, 10);
const [from, to] = [day(Date.now() - 90 * 864e5), day(Date.now())];

// адрес без номеров: /api/contacts/12 → /api/contacts/:id, pipeline_id=26 → pipeline_id=:id (limit=100 остаётся)
const shape = path => path.replace(/\/\d+(?=\/|$|\?)/g, '/:id').replace(/(\w*id)=\d+/g, '$1=:id');

// Маршруты, которым без параметров отвечать нечего, и тяжёлые: обход route-tour.mjs зовёт их голыми или пропускает
const more = ids => [
  `/api/reports?pipeline_ids=${ids.pipeline}&from=${from}&to=${to}`,
  `/api/reports/compare?pipeline_ids=${ids.pipeline}&from=${from}&to=${to}`,
  `/api/reports/day?pipeline_ids=${ids.pipeline}`,
  `/api/reports/team?pipeline_ids=${ids.pipeline}`,
  `/api/reports/settings?pipeline_id=${ids.pipeline}`,
  `/api/reports/journal?from=${from}&to=${to}`,
  `/api/reports/journal/summary?from=${from}&to=${to}`,
  '/api/export/deals.csv',
  '/api/export/contacts.csv',
  '/api/export/companies.csv',
  '/api/search?q=Кедр',
  `/api/access-history?type=role&id=1`,
  ...['pending', 'all', 'rejected'].map(state => `/api/inbox?pipeline_id=${ids.pipeline}&state=${state}`),
  ...['contact', 'company'].flatMap(kind => [
    `/api/duplicates?kind=${kind}`,
    `/api/duplicates/similar?kind=${kind}`,
    `/api/merges?kind=${kind}`,
    `/api/trash/entities?kind=${kind}`,
    `/api/entity-list?kind=${kind}&limit=100`,
    `/api/entity-tags?kind=${kind}`,
    `/api/me/entity-columns?kind=${kind}`,
    `/api/file-targets?kind=${kind}&q=ке`,
  ]),
  `/api/deals/${ids.deal}/communications?before=1000000`,
];
// чтение по ключу: у адресов v4 свои параметры
const byKey = ids => [
  ...['leads', 'tasks', 'contacts', 'companies', 'unsorted'].map(e => `/api/v4/today/aggregate?entity=${e}`),
  `/api/v4/today/communications?filter[lead_id]=${ids.deal}`,
  `/api/v4/today/communications?filter[contact_id]=${ids.contact}`,
  `/api/v4/today/communications?filter[created_at][from]=${Math.floor(Date.parse(from) / 1000)}`,
  `/api/v4/today/communications?filter[created_at][from]=${Math.floor(Date.parse(from) / 1000)}&filter[kind]=call`,
  `/api/v4/today/stage_times?pipeline_id=${ids.pipeline}`,
  `/api/v4/today/report?pipeline_ids=${ids.pipeline}`,
  '/api/v4/opencrm/aggregate?entity=tasks',
  `/api/v4/opencrm/communications?filter[lead_id]=${ids.deal}`,
  `/api/v4/opencrm/stage_times?pipeline_id=${ids.pipeline}`,
  '/api/v4/account?with=task_types',
  '/api/v4/leads?query=Сделка&with=contacts',
  '/api/v4/contacts?query=Анна',
];
const isKeyed = path => /^\/api\/v[14]\//.test(path);

// { маршрут или шаг: [перебор — SQL] } без разрешённых
const used = new Set();
function scans(where, who, queries, out) {
  for (const sql of queries)
    for (const { table, detail } of bigScans(db, sql, TABLES)) {
      const allowed = ALLOWED.find(
        ([route, big, , users]) => route === where && big === table && (!users || users.includes(who)),
      );
      if (allowed) used.add(allowed);
      else out.set(`['${where}', '${table}']`, `${who}: ${detail} — ${sql.replace(/\s+/g, ' ').slice(0, 300)}`);
    }
}
const none = found => assert.deepEqual([...found], [], 'перебор большой таблицы целиком');

test('сторож видит перебор: прямой, под псевдонимом, по индексу без условия и ради временного индекса', () => {
  for (const sql of [
    'SELECT count(*) FROM deals',
    "SELECT d.id FROM deals d WHERE d.description LIKE '%x%'",
    'SELECT s.id FROM stages s LEFT JOIN tasks t ON t.title=s.name',
    "UPDATE contacts SET notes='' WHERE notes='x'",
  ])
    assert.equal(bigScans(db, sql, TABLES).length, 1, sql);
  assert.deepEqual(bigScans(db, 'SELECT id FROM deals WHERE id=1', TABLES), []);
  assert.deepEqual(bigScans(db, 'SELECT id FROM pipelines', TABLES), []);
});

test('все GET-маршруты у пяти ролей: большие таблицы — по индексу', async () => {
  // личный ключ есть не у каждой роли, а планы адресов v4 нужны и при узкой видимости
  for (const { id, rights_json } of db.prepare('SELECT id,rights_json FROM roles').all())
    if (!rights_json.includes('api.personal'))
      db.prepare('UPDATE roles SET rights_json=? WHERE id=?').run(
        JSON.stringify([...JSON.parse(rights_json), 'api.personal']),
        id,
      );
  const pipeline = db.prepare("SELECT min(id) FROM pipelines WHERE name LIKE 'Демо%'").pluck().get();
  const lead = await (async () => {
    const { cookie } = await login(base, 'load01@load.test');
    const reply = await fetch(base + '/api/inbox', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', Cookie: cookie },
      body: JSON.stringify({ pipeline_id: pipeline, title: 'Заявка обхода', contact_name: 'Анна' }),
    });
    return (await reply.json()).id;
  })();
  assert.ok(lead);
  // диалог без сделки и заявки: такой заводит мостик мессенджера
  db.prepare(
    "INSERT INTO chat_rooms (conv_key,peer_key,pipeline_id,title,contact_name,source) VALUES ('tour','tour',?,'Диалог','Анна','whatsapp')",
  ).run(pipeline);

  const found = new Map(),
    answered = new Set(),
    seen = new Set();
  let calls = 0;
  for (const who of ['load01', 'load10', 'load03', 'load04', 'guest01']) {
    const { cookie, user } = await login(base, `${who}@load.test`);
    const ids = tourIds(db, user.id);
    const tour = tourPaths(ids);
    assert.deepEqual(tour.missing, [], 'маршрут с новым параметром: строка в PARAMS (scripts/load/route-tour.mjs)');
    const key = who === 'guest01' ? null : personalKey(db, user.id);
    for (const path of [...tour.paths, ...more(ids), ...(key ? byKey(ids) : [])]) {
      if (isKeyed(path) && !key) continue;
      let status;
      const ran = await trace.during(async () => {
        const reply = await fetch(base + path, { headers: isKeyed(path) ? key : { Cookie: cookie } });
        await reply.arrayBuffer();
        status = reply.status;
      });
      calls++;
      assert.ok(status < 500, `${who} ${path}: ${status}`);
      if (status < 300) answered.add(shape(path.split('?')[0]));
      for (const sql of ran) seen.add(sql);
      // opencrm — прежнее имя тех же адресов
      scans(shape(path).replace('/v4/opencrm/', '/v4/today/'), who, ran, found);
    }
  }
  none(found);
  assert.ok(calls > 900 && seen.size > 400, `обход слишком мал: ${calls} запросов, ${seen.size} SQL`);

  // отказ 400 или 404 запросов почти не делает: каждый маршрут должен хоть раз ответить по делу
  const outside = [
    ...SKIP.map(([route]) => route).filter(route => route === '/api/report-rows'),
    ...NO_ANSWER.map(([route]) => route),
  ];
  const skipped = route =>
    outside.includes(route) ||
    Object.entries(PARAMS).some(
      ([prefix, value]) =>
        (route === prefix || route.startsWith(prefix + '/') || route.startsWith(prefix + '.')) &&
        value({ user: 1, deal: 1, contact: 1, company: 1, task: 1, pipeline: 1, chat: 1, lead: 1 }) === null,
    );
  assert.deepEqual(
    serverRoutes().filter(route => !skipped(route) && !answered.has(route.replace(/:\w+/g, ':id'))),
    [],
    'маршрут ни разу не ответил 2xx: параметры — в more() или причина в NO_ANSWER',
  );
});

// ── события подключений: мостик присылает их сам, и на каждое сервер ищет контакт, сделку, заявку и прежнюю запись ──

test('подключение: звонок, сообщение, письмо, ответ, статус и заявка — по индексам', async t => {
  const receiver = createServer((req, res) => req.resume().on('end', () => res.writeHead(204).end()));
  await new Promise(ready => receiver.listen(0, '127.0.0.1', ready));
  t.after(() => receiver.close());

  const { cookie } = await login(base, 'load01@load.test');
  const send = async (headers, path, method, body, wanted) => {
    const reply = await fetch(api + path, {
      method,
      headers: { 'Content-Type': 'application/json', ...headers },
      body: body && JSON.stringify(body),
    });
    const text = await reply.text();
    assert.ok(wanted ? reply.status === wanted : reply.ok, `${method} ${path}: ${reply.status} ${text}`);
    return text && reply.headers.get('content-type')?.includes('json') ? JSON.parse(text) : text;
  };
  const crm = (path, method = 'GET', body) => send({ Cookie: cookie }, path, method, body);
  const pipeline = db.prepare("SELECT min(id) FROM pipelines WHERE name LIKE 'Демо%'").pluck().get();
  const stage = db.prepare("SELECT id FROM stages WHERE pipeline_id=? AND kind='active'").pluck().get(pipeline);
  const hook = await crm('/integrations/webhooks', 'POST', {
    name: 'Мостик',
    url: `http://127.0.0.1:${receiver.address().port}/hook`,
    events: ['message.send', 'call.requested'],
  });
  const newLink = (kind, channels) => {
    const token = newKeyToken();
    const key = db
      .prepare('INSERT INTO api_keys (name,token_hash,prefix,scopes_json) VALUES (?,?,?,\'["comms:write"]\')')
      .run(kind, sha256(token), keyPrefix(token)).lastInsertRowid;
    db.prepare(
      `INSERT INTO integration_links (name,kind,channels_json,pipeline_id,missed_task,api_key_id,webhook_endpoint_id,
        mailbox,mail_inbox) VALUES (?,?,?,?,1,?,?,'sales@bridge.test',1)`,
    ).run('Обход ' + kind, kind, JSON.stringify(channels), pipeline, key, hook.id);
    return (path, method, body) => send({ Authorization: `Bearer ${token}` }, path, method, body);
  };
  db.exec('UPDATE integration_links SET active=0');
  const calls = newLink('telephony', []);
  const chat = newLink('messaging', ['whatsapp']);
  const mail = newLink('mail', ['email']);

  const phone = '+7 916 555-10-10';
  const contact = await crm('/contacts', 'POST', { name: 'Анна Обходова', phone, email: 'anna@bridge.test' });
  const deal = await crm('/deals', 'POST', { name: 'Сделка обхода', stage_id: stage, contact_id: contact.id });
  const thread = id => db.prepare('SELECT conv_key FROM deal_communications WHERE id=?').pluck().get(id);

  const state = {};
  const call = extra => ({
    external_id: 'call-1',
    direction: 'incoming',
    from: phone,
    to: '+7 495 000-00-00',
    ...extra,
  });
  const letter = extra => ({
    channel: 'email',
    direction: 'incoming',
    message_id: '<m1@bridge.test>',
    from: 'anna@bridge.test',
    to: ['sales@bridge.test'],
    subject: 'КП',
    text: 'Письмо',
    ...extra,
  });
  const message = extra => ({
    channel: 'whatsapp',
    external_id: 'w1',
    direction: 'incoming',
    peer: phone,
    text: 'Привет',
    ...extra,
  });
  const steps = {
    'пропущенный звонок': () => calls('/v1/calls', 'POST', call({ status: 'missed' })),
    'повтор звонка': () => calls('/v1/calls', 'POST', call({ status: 'missed' })),
    'звонок с незнакомого номера': () =>
      calls('/v1/calls', 'POST', call({ external_id: 'call-2', from: '+7 916 555-20-20', status: 'missed' })),
    'сообщение контакта': async () => (state.message = await chat('/v1/messages', 'POST', message())),
    'ответ на сообщение': () => chat('/v1/messages', 'POST', message({ external_id: 'w2', reply_to: 'w1' })),
    'сообщение незнакомца': async () =>
      (state.lead = await chat('/v1/messages', 'POST', message({ external_id: 'w3', peer: '+7 916 555-30-30' }))),
    письмо: async () => (state.mail = await mail('/v1/messages', 'POST', letter())),
    'письмо в той же цепочке': () =>
      mail(
        '/v1/messages',
        'POST',
        letter({ message_id: '<m2@bridge.test>', in_reply_to: '<m1@bridge.test>', references: ['<m1@bridge.test>'] }),
      ),
    'написать из сделки': async () =>
      (state.sent = await crm(`/deals/${deal.id}/messages`, 'POST', {
        channel: 'whatsapp',
        contact_id: contact.id,
        text: 'Добрый день',
      })),
    'статус сообщения': () =>
      chat(`/v1/messages/${state.sent.id}`, 'PATCH', { status: 'delivered', external_id: 'w9' }),
    позвонить: () => crm(`/deals/${deal.id}/call`, 'POST', { contact_id: contact.id }),
    'переписка сделки': () => crm(`/deals/${deal.id}/communications?before=100000000`),
    'окно чата': async () => crm(`/deals/${deal.id}/communications?thread=${thread(state.message.id)}`),
    прочитано: async () => crm(`/deals/${deal.id}/conversations/${thread(state.message.id)}/seen`, 'POST', {}),
    'карточка контакта': () => crm(`/contacts/${contact.id}`),
    диалоги: () => crm('/chats'),
    'звонки заявки': () => crm(`/inbox/${state.lead.inbox_lead_id}/communications`),
    'заявки воронки': () => crm(`/inbox?pipeline_id=${pipeline}&state=pending`),
    'принятие заявки': () => crm(`/inbox/${state.lead.inbox_lead_id}/accept`, 'POST', { stage_id: stage }),
    'удаление сделки': () => crm(`/deals/${deal.id}`, 'DELETE', { reason: 'Не целевой' }),
  };
  // уборка событий старше месяца перебирает таблицу — раз в час, а не каждым тактом очереди (hooks.rs, CLEAN_EVERY)
  const isCleaning = sql => /^DELETE FROM (webhook_events|api_idempotency) WHERE created_at</.test(sql);
  let cleanings = 0;
  const found = new Map();
  for (const [name, run] of Object.entries(steps)) {
    const ran = await trace.during(run);
    assert.ok(ran.length, name);
    if (ran.some(isCleaning)) cleanings++;
    scans(
      name,
      'load01',
      ran.filter(sql => !isCleaning(sql)),
      found,
    );
    // страница переписки читает ровно страницу: порядок даёт индекс, а не сортировка всей ленты
    for (const sql of ran.filter(sql => /FROM deal_communications c\b[\s\S]*ORDER BY c\.id DESC\s+LIMIT/.test(sql)))
      assert.ok(
        !planOf(db, sql).some(line => /TEMP B-TREE/.test(line)),
        `${name}: ${sql}\n${planOf(db, sql).join('\n')}`,
      );
  }
  none(found);
  assert.ok(cleanings <= 1, `уборка вебхуков прошла в ${cleanings} шагах подряд`);
});

test('в ALLOWED нет лишних строк', () => {
  assert.deepEqual(
    ALLOWED.filter(row => !used.has(row)).map(([route, table]) => `${route} ${table}`),
    [],
    'уберите строки, которые больше не срабатывают',
  );
});

// ответы на сообщения: reply_to_id ссылается на ту же таблицу с ON DELETE SET NULL. Удаление
// строки переписки (корзина сделок, «Удалить навсегда», отмена) ищет ответы на неё — без индекса это перебор всей
// переписки на каждую удалённую строку: 727 мс на сделку с 10 сообщениями при 2 млн строк на машине разработчика, с индексом 0 мс.
// План проверки внешнего ключа EXPLAIN QUERY PLAN не показывает, поэтому сторож смотрит байт-код удаления: поиск
// ответов открывает частичный индекс idx_deal_communications_reply
test('удаление переписки и подключения: ссылки reply_to_id и integration_id — по индексам', async () => {
  const db = createDb(':memory:');
  const names = Object.fromEntries(
    db
      .prepare("SELECT rootpage,name FROM sqlite_master WHERE tbl_name='deal_communications' AND rootpage>0")
      .raw()
      .all(),
  );
  const opened = sql =>
    db
      .prepare('EXPLAIN ' + sql)
      .all(1)
      .filter(row => row.opcode === 'OpenRead')
      .map(row => names[row.p2]);
  for (const sql of ['DELETE FROM deal_communications WHERE id=?', 'DELETE FROM deals WHERE id=?'])
    assert.ok(opened(sql).includes('idx_deal_communications_reply'), `${sql}: ${opened(sql).join(', ')}`);
  // Удаление подключения без переписки ищет его строки (integration_id ... ON DELETE SET NULL) по частичному индексу
  const link = 'DELETE FROM integration_links WHERE id=?';
  assert.ok(opened(link).includes('idx_deal_communications_link'), `${link}: ${opened(link).join(', ')}`);
  const plan = db
    .prepare('EXPLAIN QUERY PLAN SELECT id FROM deal_communications WHERE reply_to_id=?')
    .all(1)
    .map(row => row.detail);
  assert.ok(
    plan.some(line => /^SEARCH deal_communications USING (COVERING )?INDEX idx_deal_communications_reply/.test(line)),
    plan.join(' | '),
  );
  db.close();
});
