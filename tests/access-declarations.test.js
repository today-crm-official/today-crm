// Объявление права у каждого маршрута — tests/access-declarations.json. Сервер обязан отвечать именно так.
// Сторож «403» (access-deny-sweep.test.js) проверяет только пустую роль: у неё любой код права даёт 403, поэтому
// неверный код, понижение до «вошёл» или слишком широкий набор он не заметит. Здесь у каждого маршрута с правом
// отнимается по одному коду, затем остаются только они.
// Новый маршрут или смена права — осознанная правка снимка: tests/access-declarations.json и его копия
// rust/crates/crm-core/fixtures/declarations.json. Что маршрут без объявления не соберётся — тип Declared<H>
// (rust/crates/crm-core/src/access/route.rs), что объявление появилось в коде, но не в снимке — последний тест.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { startServer } from './access-helpers.mjs';
import { ALL_RIGHTS, declaredRoutes, newKeyToken, personalKey, sessionCookie, sha256 } from './crm-kit.mjs';

const { db, call, newPipeline, newDeal, newUser } = await startServer('declarations');
const ROUTES = declaredRoutes();
const DENIED = 'Нет прав на это действие';
const line = await newPipeline('Объявления');
const me = (await newUser()).id;
const role = Number(
  db
    .prepare(
      `INSERT INTO roles (name,kind,rights_json,deal_scope,pipeline_scope,updated_at) VALUES ('Проверка','staff','[]','all','all',1)`,
    )
    .run().lastInsertRowid,
);
db.prepare('UPDATE users SET role_id=? WHERE id=?').run(role, me);
const setRights = codes =>
  db.prepare('UPDATE roles SET rights_json=?,updated_at=updated_at+1 WHERE id=?').run(JSON.stringify(codes), role);

const verb = method => (method === 'ALL' ? 'POST' : method);
// номера записей не существуют; сделка — живая и видимая: невидимая ответила бы 404 раньше права
const address = path =>
  path
    .replace(/^\/api/, '')
    .replace('/deals/:id', () => `/deals/${newDeal('Проверка права', line.active, me)}`)
    .replace(':kind.csv', 'contacts.csv')
    .replace(/\{\*[^}]*\}/g, 'x')
    .replace(/:[A-Za-z_]\w*/g, '999999');
const ask = (route, cookie, headers) =>
  call(cookie, verb(route.method), address(route.path), verb(route.method) === 'GET' ? undefined : {}, headers);
const refused = answer => answer.status === 403 && answer.body?.error === DENIED;
const label = route => `${route.method} ${route.path}`;
const without = codes => ALL_RIGHTS.filter(code => !codes.includes(code));

// Обработчик не зовём: он пошёл бы в сеть (проверка обновлений на GitHub)
const NETWORK = ['POST /api/updates/check', 'POST /api/updates/install'];
// У маршрута есть второе право — по содержимому запроса. Здесь запрос пустой, и одних кодов объявления мало
const TABS = 'без вкладки отчёт отдаётся целиком: нужны права всех вкладок';
const NOTES = 'писать клиенту может только тот, кто видит переписку: see.notes';
const INNER = {
  'GET /api/reports': [['reports.ceo', 'reports.rop', 'reports.control'], TABS],
  'GET /api/report-rows': [['reports.ceo', 'reports.control'], 'без вида списка — список вкладки «РОП»'],
  'POST /api/chats/:thread/messages': [['section.inbox'], NOTES],
  'POST /api/deals/:id/communications/:cid/retry': [['deals.edit'], NOTES],
  'POST /api/deals/:id/messages': [['deals.edit'], NOTES],
};

test('need и any: без кода — отказ, с кодами из объявления — нет', async () => {
  const bad = [];
  let checked = 0;
  for (const route of ROUTES.filter(r => ['need', 'any'].includes(r.access.type))) {
    const { type, codes } = route.access;
    // право отнято: у need — по одному коду, у any — все сразу
    for (const lost of type === 'need' ? codes.map(code => [code]) : [codes]) {
      setRights(without(lost));
      const answer = await ask(route, sessionCookie(db, me));
      if (!refused(answer)) bad.push(`${label(route)} без ${lost}: ${answer.status}`);
    }
    if (NETWORK.includes(label(route))) continue;
    for (const kept of type === 'need' ? [codes] : codes.map(code => [code])) {
      setRights(kept);
      const answer = await ask(route, sessionCookie(db, me));
      const inner = INNER[label(route)]?.[0].includes(kept[0]);
      if (answer.status >= 500 || refused(answer) !== !!inner)
        bad.push(`${label(route)} с ${kept}: ${answer.status} ${JSON.stringify(answer.body).slice(0, 80)}`);
    }
    checked++;
  }
  assert.deepEqual(bad, []);
  assert.ok(checked >= 100, `проверено маршрутов: ${checked}`);
});

test('signed: без входа — 401, роли без прав открыт; open: без входа открыт', async () => {
  setRights([]);
  const bad = [];
  for (const route of ROUTES) {
    if (route.access.type === 'signed') {
      const guest = await ask(route, '');
      if (guest.status !== 401) bad.push(`${label(route)} без входа: ${guest.status}`);
      const answer = await ask(route, sessionCookie(db, me));
      if (refused(answer) || answer.status === 401 || answer.status >= 500)
        bad.push(`${label(route)}: ${answer.status}`);
    } else if (route.access.type === 'open') {
      const answer = await ask(route, '');
      if (answer.status === 401 && answer.body?.error === 'Нужен вход в систему')
        bad.push(`${label(route)}: нужен вход`);
    } else if (route.access.type !== 'key') {
      const answer = await ask(route, '');
      if (answer.status !== 401) bad.push(`${label(route)} без входа: ${answer.status}`);
    }
  }
  assert.deepEqual(bad, []);
});

test('ключ API: без ключа — 401, чужая область — 403, своя — пропускает; личному ключу нужны права маршрута', async () => {
  const integration = scopes => {
    const token = newKeyToken();
    db.prepare('INSERT INTO api_keys (name,prefix,token_hash,scopes_json) VALUES (?,?,?,?)').run(
      'Проверка',
      token.slice(0, 13),
      sha256(token),
      JSON.stringify(scopes),
    );
    return { Authorization: `Bearer ${token}` };
  };
  // /api/mcp принимает только личный ключ MCP: tests/access-stage5.test.js и tests/mcp-*.test.js
  const keyed = ROUTES.filter(r => r.access.type === 'key' && r.path !== '/api/mcp');
  const SCOPES = [...new Set(keyed.flatMap(r => r.access.codes))];
  assert.ok(SCOPES.length >= 4, SCOPES.join());
  const only = Object.fromEntries(SCOPES.map(scope => [scope, integration([scope])]));
  const others = Object.fromEntries(SCOPES.map(scope => [scope, integration(SCOPES.filter(s => s !== scope))]));
  const personal = personalKey(db, me);
  const bad = [];
  for (const route of keyed) {
    const [scope] = route.access.codes;
    const none = await ask(route, '');
    if (none.status !== 401 || none.body?.error !== 'Нужен действующий ключ API')
      bad.push(`${label(route)}: без ключа`);
    const wrong = await ask(route, '', others[scope]);
    if (wrong.status !== 403) bad.push(`${label(route)} без ${scope}: ${wrong.status}`);
    const right = await ask(route, '', only[scope]);
    // событиям связи мало области: ключ должен быть привязан к подключению — это проверяет уже обработчик
    const unbound = scope === 'comms:write' && right.body?.error === 'Ключ не привязан к подключению';
    if (!unbound && ([401, 403].includes(right.status) || right.status >= 500))
      bad.push(`${label(route)} с ${scope}: ${right.status} ${JSON.stringify(right.body).slice(0, 80)}`);
    for (const code of route.keyRights) {
      setRights(without([code]));
      const lost = await ask(route, '', personal);
      if (lost.status !== 403) bad.push(`${label(route)} личным ключом без ${code}: ${lost.status}`);
    }
  }
  assert.deepEqual(bad, []);
});

// Маршрут на Rust нельзя завести без объявления, но снимок о нём узнаёт только из этого счёта
test('объявлений в коде столько же, сколько было при последней сверке снимка', () => {
  const root = fileURLToPath(new URL('../rust/crates/', import.meta.url));
  const found = {};
  for (const crate of ['crm-core', 'crm-server'])
    for (const name of readdirSync(`${root}${crate}/src`, { recursive: true })) {
      if (!name.endsWith('.rs') || name === 'access/route.rs') continue;
      const text = readFileSync(`${root}${crate}/src/${name}`, 'utf8');
      const count = text.match(/Declaration::(?:need|need_any|signed_in|personal|open|api_key)\(/g)?.length;
      if (count) found[`${crate}/src/${name}`] = count;
    }
  assert.deepEqual(
    found,
    {
      'crm-core/src/api.rs': 7,
      'crm-core/src/auth/manage.rs': 8,
      'crm-core/src/comms/bridge.rs': 1,
      'crm-core/src/personal.rs': 11,
      'crm-core/src/records.rs': 51,
      'crm-core/src/records/api.rs': 2,
      'crm-core/src/records/copy.rs': 2,
      'crm-core/src/routes.rs': 51,
      'crm-core/src/skins.rs': 1,
      'crm-core/src/uploads.rs': 1,
    },
    'Объявления права в коде сервера изменились: внесите маршрут в tests/access-declarations.json и ' +
      'rust/crates/crm-core/fixtures/declarations.json, проверьте права и поправьте счёт в этом тесте',
  );
});
