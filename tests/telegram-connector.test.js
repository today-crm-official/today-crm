// Коннектор Telegram для своей установки CRM (connectors/telegram/serve.mjs, compose.telegram.yaml) и то, как CRM
// передаёт ему страницу подключения (rust/crates/crm-server/src/telegram.rs). Мост и страница те же, что в облаке: их правила
// проверяют tests/cloud-telegram-*.test.js, здесь — только то, чем своя установка отличается.
import { test } from './cloud-telegram-test.js';
import assert from 'node:assert/strict';
import Database from '../scripts/lib/sqlite.mjs';
import { once } from 'node:events';
import { execFileSync, spawnSync } from 'node:child_process';
import { mkdtempSync, readFileSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { loadTelegram } from '../connectors/telegram/runtime.mjs';
import { ADMIN_LOGIN, openServer, startApi } from './api-harness.mjs';
import { enter, listen as service, withServer } from './comms-kit.mjs';
import { threadKey } from './crm-kit.mjs';

const { SLOT, loadKey, settings, single } = await loadTelegram('serve');

const root = fileURLToPath(new URL('..', import.meta.url));
const cookie = 'c'.repeat(64);

async function listen(app) {
  const server = app.listen(0, '127.0.0.1');
  await once(server, 'listening');
  return { server, url: 'http://127.0.0.1:' + server.address().port };
}

test('коннектор: настройки по умолчанию и строгая проверка адресов и приложения Telegram', () => {
  const plain = settings({});
  assert.equal(plain.crm, 'http://today-crm:3001');
  assert.equal(plain.hookBase, 'http://telegram:3088');
  assert.equal(plain.app, undefined, 'без приложения — только боты');
  const app = settings({ TELEGRAM_API_ID: '123456', TELEGRAM_API_HASH: 'ab'.repeat(16) });
  assert.deepEqual(app.app, { apiId: 123456, apiHash: 'ab'.repeat(16) });
  for (const env of [
    { TELEGRAM_CRM_URL: 'ftp://crm' },
    { TELEGRAM_CRM_URL: 'http://user:pass@crm:3001' },
    { TELEGRAM_CRM_URL: 'http://crm:3001/api' },
    { TELEGRAM_HOOK_URL: 'https://telegram:3088' },
    { TELEGRAM_HOOK_URL: 'http://telegram' },
    { TELEGRAM_API_ID: '123456' },
    { TELEGRAM_API_ID: 'abc', TELEGRAM_API_HASH: 'ab'.repeat(16) },
    { TELEGRAM_API_ID: '123456', TELEGRAM_API_HASH: 'short' },
  ])
    assert.throws(() => settings(env), JSON.stringify(env));
});

test('коннектор: ключ создаётся один раз с правами 0600 и не перезаписывается', () => {
  const dir = mkdtempSync(join(tmpdir(), 'tg-connector-'));
  const first = loadKey(dir);
  assert.equal(first.length, 32);
  assert.equal(statSync(join(dir, 'telegram.key')).mode & 0o777, 0o600);
  assert.deepEqual(loadKey(dir), first);
  writeFileSync(join(dir, 'telegram.key'), 'short');
  assert.throws(() => loadKey(dir), /повреждён/);
});

test('коннектор: страница подключения одной CRM — владелец проверяется у CRM, запись без своего Origin', async t => {
  const asked = [];
  const crm = 'http://today-crm:3001';
  const request = async (url, options) => {
    asked.push([url, options.headers.cookie]);
    if (url === crm + '/api/me') return Response.json({ role_kind: 'owner' });
    if (url === crm + '/api/integrations/links') return Response.json([]);
    // Telegram не узнал токен бота
    if (url.startsWith('https://api.telegram.org/bot'))
      return Response.json({ ok: false, error_code: 401, description: 'Unauthorized' }, { status: 401 });
    return new Response(null, { status: 404 });
  };
  const db = new Database(':memory:');
  const { bridge, web } = single({ crm, hookBase: 'http://telegram:3088', db, key: Buffer.alloc(32, 7), request });
  t.after(async () => {
    await bridge.close();
    db.close();
  });
  const { server, url } = await listen(web);
  t.after(() => server.close());
  assert.equal((await fetch(url + '/healthz')).status, 200);
  // организация одна: другое имя — 404
  assert.equal((await fetch(url + '/telegram/sever/', { headers: { 'X-Telegram-View': 'settings' } })).status, 404);
  const status = await fetch(url + '/telegram/crm/', {
    headers: { 'X-Telegram-View': 'settings', cookie: 'today_session=' + cookie },
  });
  assert.equal(status.status, 200);
  assert.ok(await status.json());
  assert.deepEqual(asked.slice(0, 2), [
    [crm + '/api/me', 'today_session=' + cookie],
    [crm + '/api/integrations/links', 'today_session=' + cookie],
  ]);
  // запись принимается без Origin: его сверила CRM, через которую пришёл браузер
  const cancel = await fetch(url + '/telegram/crm/', {
    method: 'POST',
    headers: {
      'X-Telegram-View': 'settings',
      cookie: 'today_session=' + cookie,
      'content-type': 'application/x-www-form-urlencoded',
    },
    body: 'action=cancel',
  });
  // Origin не спрашивали (не 403): ответил сам мост — отменять нечего
  assert.notEqual(cancel.status, 403);
  assert.match((await cancel.json()).error ?? '', /\S/);
  // неверный токен бота — понятный текст, а не «нет связи»
  const bot = await fetch(url + '/telegram/crm/', {
    method: 'POST',
    headers: {
      'X-Telegram-View': 'settings',
      cookie: 'today_session=' + cookie,
      'content-type': 'application/x-www-form-urlencoded',
    },
    body: new URLSearchParams({ action: 'bot', botToken: '1234567:' + 'A'.repeat(35), consent: '1' }),
  });
  assert.equal(bot.status, 400);
  assert.equal((await bot.json()).error, 'Проверьте токен Telegram Bot.');
  // не владелец — отказ
  const denied = single({
    crm,
    hookBase: 'http://telegram:3088',
    db: new Database(':memory:'),
    key: Buffer.alloc(32, 7),
    request: async () => Response.json({ role_kind: 'manager' }),
  });
  t.after(() => denied.bridge.close());
  const other = await listen(denied.web);
  t.after(() => other.server.close());
  const refused = await fetch(other.url + '/telegram/crm/', {
    headers: { 'X-Telegram-View': 'settings', cookie: 'today_session=' + cookie },
  });
  assert.equal(refused.status, 403);
  assert.equal(SLOT.name, 'crm');
});

test('CRM: /telegram/ передаётся коннектору — только своя запись, одна кука сессии, предел тела', async () => {
  const seen = [];
  const port = await service(async (req, res) => {
    const parts = [];
    for await (const part of req) parts.push(part);
    // коннектор упал, не ответив
    if (req.headers['x-telegram-view'] === 'down') return req.socket.destroy();
    seen.push({ url: req.url, method: req.method, headers: req.headers, body: Buffer.concat(parts).toString() });
    if (req.method === 'POST') return res.writeHead(303, { location: 'https://evil.example/' }).end();
    res.writeHead(200, { 'content-type': 'application/json', 'x-secret': 'no' }).end('{"bot":{}}');
  });
  const { base } = await openServer('telegram-page', { TODAY_CRM_TELEGRAM_URL: 'http://127.0.0.1:' + port });
  const url = new URL(base).origin;

  const read = await fetch(url + '/telegram/', {
    headers: {
      'X-Telegram-View': 'settings',
      cookie: `other=1; today_session=${cookie}; theme=dark`,
      authorization: 'Bearer tcrm_secret',
    },
  });
  assert.equal(read.status, 200);
  assert.deepEqual(await read.json(), { bot: {} });
  assert.equal(read.headers.get('x-secret'), null);
  assert.equal(seen[0].url, '/telegram/crm/');
  const { host, ...sent } = seen[0].headers;
  assert.equal(host, '127.0.0.1:' + port);
  assert.deepEqual(sent, { cookie: 'today_session=' + cookie, 'x-telegram-view': 'settings' });

  const form = { 'content-type': 'application/x-www-form-urlencoded', cookie: 'today_session=' + cookie };
  // чужая страница не пишет
  for (const headers of [{ origin: 'https://evil.example' }, {}, { origin: url, 'sec-fetch-site': 'cross-site' }]) {
    const res = await fetch(url + '/telegram/', {
      method: 'POST',
      headers: { ...form, ...headers },
      body: 'action=cancel',
    });
    assert.equal(res.status, 403, JSON.stringify(headers));
  }
  assert.equal(seen.length, 1);
  // своя страница: тело как есть, переход — только внутри CRM
  const own = await fetch(url + '/telegram/', {
    method: 'POST',
    redirect: 'manual',
    headers: { ...form, origin: url },
    body: 'action=cancel',
  });
  assert.equal(own.status, 303);
  assert.equal(own.headers.get('location'), '/');
  assert.equal(seen[1].body, 'action=cancel');
  assert.equal(seen[1].headers['content-type'], 'application/x-www-form-urlencoded');
  // больше 16 КБ — 413, коннектору не уходит
  const big = await fetch(url + '/telegram/', {
    method: 'POST',
    headers: { ...form, origin: url },
    body: 'action=cancel&x=' + 'a'.repeat(20000),
  });
  assert.equal(big.status, 413);
  assert.equal(seen.length, 2);
  assert.equal((await fetch(url + '/telegram/', { method: 'PUT' })).status, 405);
  assert.equal((await fetch(url + '/telegram', { redirect: 'manual' })).headers.get('location'), '/telegram/');
  const gone = await fetch(url + '/telegram/', { headers: { 'X-Telegram-View': 'down' } });
  assert.equal(gone.status, 502);
  // без адреса коннектора маршрута нет
  await withServer({ TODAY_CRM_TELEGRAM_URL: undefined }, async plain => {
    const page = await fetch(new URL(plain).origin + '/telegram/', { headers: { 'X-Telegram-View': 'settings' } });
    assert.notEqual(page.status, 502);
    assert.equal(seen.length, 2);
  });
});

test('CRM: события коннектору — облако edge, своя установка — адрес из TODAY_CRM_TELEGRAM_HOOKS', async () => {
  const api = await startApi('telegram-hooks', { TODAY_CRM_TELEGRAM_PORTAL: '1' });
  const { db, stages } = api;
  const insert = (sql, ...params) => Number(db.prepare(sql).run(...params).lastInsertRowid);
  const deal = insert("INSERT INTO deals (name,stage_id) VALUES ('Сделка',?)", stages[0].id);
  // сообщение прочитано в окне чата: мост на адресе hooks узнаёт об этом событием telegram.read
  let number = 0;
  const readBy = async (client, hooks) => {
    const hook = insert(
      "INSERT INTO webhook_endpoints (name,url,secret,events_json) VALUES ('Мост',?,'s','[]')",
      hooks + '/send/12345678-1234-1234-1234-1234567890ab',
    );
    const link = insert(
      `INSERT INTO integration_links (name,kind,channels_json,webhook_endpoint_id)
        VALUES ('Telegram','messaging','["tg_personal"]',?)`,
      hook,
    );
    const thread = threadKey(db, link, 'tg_personal', 'tg@25.7');
    const through_id = insert(
      `INSERT INTO deal_communications (deal_id,kind,direction,body,source,integration_id,channel,peer,conv_key,external_id)
        VALUES (?,'message','incoming','Привет','integration',?,'tg_personal','tg@25.7',?,?)`,
      deal,
      link,
      thread,
      'tg@25.7:' + ++number,
    );
    await client('/deals/' + deal + '/conversations/' + thread + '/seen', 'POST', { through_id });
    return db.prepare('SELECT COUNT(*) FROM webhook_deliveries WHERE endpoint_id=?').pluck().get(hook);
  };
  const cloud = 'http://edge:3088';
  const own = 'http://telegram:3088';
  const admin = await enter(api.base, ADMIN_LOGIN);
  assert.deepEqual([await readBy(admin, cloud), await readBy(admin, own)], [1, 0]);
  await withServer({ TODAY_CRM_TELEGRAM_HOOKS: own }, async base => {
    const client = await enter(base, ADMIN_LOGIN);
    assert.deepEqual([await readBy(client, cloud), await readBy(client, own)], [0, 1]);
  });
});

test('своя установка: коннектор работает из образа CRM, включается compose.telegram.yaml, VPN держит его сеть', t => {
  const dockerfile = readFileSync(join(root, 'Dockerfile'), 'utf8');
  assert.match(dockerfile, /npm prune --prefix connectors\/telegram --omit=dev --ignore-scripts/);
  assert.match(dockerfile, /COPY --chown=node:node connectors\/telegram\/\*\.mjs/);
  assert.match(dockerfile, /\/app\/telegram-data/);
  if (spawnSync('docker', ['compose', 'version'], { timeout: 5000, killSignal: 'SIGKILL' }).status !== 0)
    return t.skip('Нужен Docker Compose');
  const configure = (env, ...files) =>
    JSON.parse(
      execFileSync('docker', ['compose', ...files.flatMap(f => ['-f', f]), 'config', '--format', 'json'], {
        cwd: root,
        timeout: 5000,
        killSignal: 'SIGKILL',
        env: { ...process.env, TODAY_CRM_WEBHOOK_ALLOWED_HOSTS: 'n8n', ...env },
      }),
    ).services;
  const config = (...files) => configure({}, ...files);
  const plain = config('compose.yaml');
  assert.ok(!plain.telegram, 'без файла коннектора его нет');
  const on = config('compose.yaml', 'compose.telegram.yaml');
  const crm = on['today-crm'].environment;
  assert.equal(crm.TODAY_CRM_TELEGRAM_PORTAL, '1');
  assert.equal(crm.TODAY_CRM_TELEGRAM_URL, 'http://telegram:3087');
  assert.equal(crm.TODAY_CRM_TELEGRAM_HOOKS, 'http://telegram:3088');
  assert.equal(crm.TODAY_CRM_WEBHOOK_ALLOWED_HOSTS, 'telegram,n8n', 'свой список хостов сохраняется');
  const connector = on.telegram;
  assert.equal(connector.image, on['today-crm'].image, 'один образ: обновлятор перезапускает их вместе');
  assert.ok(!on['today-crm'].build, 'на сервере ничего не собирается');
  const files = ['compose.yaml', 'compose.git-updates.yaml', 'compose.telegram.yaml'];
  const git = configure({ TODAY_CRM_DIR: '/opt/today-crm' }, ...files);
  assert.match(git['today-crm'].build.context, /deploy\/image\/release$/, '«сборка» только скачивает образ');
  assert.equal(git['today-crm'].build.args.RELEASE_IMAGE, git['today-crm'].image);
  assert.equal(git.telegram.image, git['today-crm'].image);
  const own = configure(
    { TODAY_CRM_IMAGE: 'today-crm:local' },
    'compose.yaml',
    'compose.telegram.yaml',
    'compose.build.yaml',
  );
  assert.equal(own['today-crm'].build.target, 'bundle', 'из исходников собирается образ с коннектором');
  assert.deepEqual([own['today-crm'].image, own.telegram.image], ['today-crm:local', 'today-crm:local']);
  assert.deepEqual(connector.command, ['node', 'connectors/telegram/serve.mjs']);
  assert.ok(connector.read_only);
  assert.deepEqual(connector.cap_drop, ['ALL']);
  assert.equal(connector.ports?.length ?? 0, 0, 'наружу коннектор не открыт');
  assert.ok(connector.volumes.some(v => v.target === '/app/telegram-data' && v.type === 'volume'));
  assert.ok(!on['today-crm'].volumes.some(v => v.target === '/app/telegram-data'), 'ключ Telegram не в CRM');
  const vpn = config('compose.yaml', 'compose.telegram.yaml', 'compose.telegram-vpn.yaml');
  assert.equal(vpn.telegram.network_mode, 'service:telegram-vpn');
  assert.equal(vpn.telegram.depends_on['telegram-vpn'].condition, 'service_healthy');
  assert.deepEqual(vpn['telegram-vpn'].networks.default.aliases, ['telegram']);
  assert.deepEqual(vpn['telegram-vpn'].cap_add, ['NET_ADMIN']);
  const sb = config(
    'compose.yaml',
    'compose.telegram.yaml',
    'compose.telegram-vpn.yaml',
    'compose.telegram-vpn-sing-box.yaml',
  );
  assert.equal(sb['telegram-vpn'].environment.TELEGRAM_VPN_TYPE, 'device');
  assert.equal(sb['telegram-vpn-client'].network_mode, 'service:telegram-vpn');
});
