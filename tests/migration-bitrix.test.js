// Переезд из Битрикс24: подключение по вебхуку, выгрузка, перенос и повтор; обе CRM через прокси облака. Клиент
// (адреса, методы, паузы, переходы) — тесты rust/crates/crm-server/src/migration/bitrix_client.rs.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { URL } from 'node:url';
import { BITRIX_BASE, BITRIX_HOOK, BITRIX_KEY, fakeBitrix } from './fixtures/bitrix/fake-bitrix.mjs';
import { FAKE_BASE, FAKE_TOKEN, egressProxy, fakeSource, openMigration, waitFor } from './migration-kit.mjs';

const CDN = 'files.bitrix24-cdn.com';
const BUCKET = 'amocrm-drive-prod.s3.eu-central-1.amazonaws.com';
const hook = { source: 'bitrix24', webhook: BITRIX_HOOK };

const portal = fakeBitrix();
const source = await fakeSource();
source.on = (url, ask) => (url.hostname.endsWith('.bitrix24.ru') ? portal.reply(url, ask) : null);
const crm = await openMigration('bitrix', { source });

test('Вебхук стирается, повтор не дублирует данные, лид со сделкой исключается даже без выбора её направления', async () => {
  const { db, api, ok } = crm;
  const one = sql => db.prepare(sql).pluck().get();
  const foreign = { source: 'bitrix24', webhook: 'https://test.bitrix24.ru.evil.test/rest/1/key/' };
  assert.equal((await api('POST', '/connect', foreign)).status, 400);
  assert.equal(source.requests.length, 0);

  portal.unauthorized = true;
  assert.equal((await api('POST', '/connect', hook)).status, 401);
  portal.unauthorized = false;
  portal.limited = true;
  for (const first of [true, false]) {
    const job = await crm.connect(hook);
    assert.equal(job.accountUrl, BITRIX_BASE);
    assert.equal(crm.job().token, BITRIX_HOOK);
    assert.equal(job.overview.users.length, 2);
    assert.equal((await ok('GET', '/pipelines/2/count')).count, 1);
    const settings = {
      pipelines: [{ id: 1 }],
      files: 'all',
      loose: false,
      users: { [job.overview.users[0].id]: { mode: 'me' } },
    };
    portal.unauthorized = first;
    await crm.plan(settings, first ? 'paused_auth' : 'planned');
    if (first) {
      portal.unauthorized = false;
      const other = BITRIX_HOOK.replace('test-migration', 'different');
      assert.equal((await api('POST', '/token', { token: other })).status, 400);
      await ok('POST', '/token', { token: BITRIX_HOOK });
      await crm.until('planned');
    }
    assert.equal((await ok('GET', '/plan')).counts.deals, 1);
    settings.pipelines.unshift({ id: 2 });
    settings.loose = true;
    await crm.plan(settings);
    const counts = { deals: 2, contacts: 4, companies: 1, notes: 5, tasks: 2, files: 2, fileBytes: 8 };
    assert.deepEqual((await ok('GET', '/plan')).counts, counts);
    for (const files of ['none', 'open']) {
      await crm.plan({ ...settings, files });
      assert.equal((await ok('GET', '/plan')).counts.files, files === 'none' ? 0 : 2);
    }
    const saved = fs.readdirSync(crm.jobDir(), { recursive: true }).filter(name => name.endsWith('.json'));
    assert.ok(saved.length > 0);
    for (const name of saved)
      assert.ok(!fs.readFileSync(path.join(crm.jobDir(), name), 'utf8').includes(BITRIX_KEY), 'секрет в выгрузке');
    await ok('POST', '/start', undefined, 202);
    assert.equal(crm.job().token, null);
    await crm.until('done');
    const { report } = await ok('GET', '/report');
    const failed = report.pipelines.map(p => p.error ?? p.verify.rows.filter(r => !r.ok));
    assert.equal(report.ok, true, JSON.stringify(failed));
    assert.equal(report.totals.deals, first ? 2 : 0);
    assert.ok(report.pipelines.every(p => p.verify.sample.every(f => f.ok)));
    await waitFor(() => !fs.existsSync(crm.jobDir()));
  }

  assert.equal(one("SELECT COUNT(*) FROM deals WHERE name='Лид 9'"), 0);
  assert.equal(one("SELECT COUNT(*) FROM deals WHERE name='Лид 10'"), 1);
  assert.equal(one("SELECT kind FROM stages JOIN deals ON deals.stage_id=stages.id WHERE deals.name='Лид 10'"), 'won');
  assert.equal(one("SELECT COUNT(*) FROM stages WHERE kind='lost' AND name='LOSE'"), 2);
  assert.equal(one("SELECT source FROM deals WHERE name='Договор'"), 'Сайт');
  assert.equal(one("SELECT created_at FROM deals WHERE name='Договор'"), '2026-02-12 07:00:00');
  assert.equal(one("SELECT COUNT(*) FROM deal_contacts JOIN deals ON deal_id=deals.id WHERE deals.name='Договор'"), 2);
  assert.equal(one("SELECT COUNT(*) FROM contacts WHERE name='Олег'"), 1);
  assert.equal(one("SELECT COUNT(*) FROM companies WHERE email='office@example.test'"), 1);
  for (const value of ['EUR', '150.75', 'Первый', '0'])
    assert.ok(db.prepare('SELECT 1 FROM custom_field_values WHERE value=?').get(value), value);
  assert.equal(one("SELECT COUNT(*) FROM notes WHERE body LIKE '%200|EUR%'"), 1);
  assert.equal(one("SELECT COUNT(*) FROM notes WHERE body='Вторая страница'"), 1);
  assert.equal(one("SELECT COUNT(*) FROM deal_communications WHERE kind IN ('call','email')"), 2);
  assert.equal(one('SELECT COUNT(*) FROM tasks'), 2);
  assert.equal(one('SELECT COUNT(*) FROM attachments WHERE byte_size=4'), 2);
  assert.equal(portal.files.length, 4);
  assert.ok(portal.calls.includes('batch'));
  for (const table of ['access_activity', 'migration_jobs'])
    assert.ok(!JSON.stringify(db.prepare(`SELECT * FROM ${table}`).all()).includes(BITRIX_KEY), table);
  assert.ok(!crm.output().includes(BITRIX_KEY), 'секрет в журнале сервера');
});

test('Облако ходит только через прокси: обе CRM, файлы, запрет 403 в отчёте, недоступный прокси', async () => {
  const cloud = 'cloud-migration.bitrix24.ru';
  const hosts = [cloud, CDN, new URL(FAKE_BASE).hostname, 'drive-b.amocrm.ru', BUCKET];
  const move = (host, at) => new Response(null, { status: 302, headers: { Location: `https://${host}${at}` } });
  source.reset();
  source.on = (url, ask) => {
    if (url.hostname === BUCKET) return new Response('FILE:f-103');
    if (url.hostname === CDN) return new Response('file');
    if (url.pathname === '/download/f-103') return move(BUCKET, '/contract.pdf');
    if (url.pathname === '/rest/download.json') return move(CDN, '/file');
    return url.hostname === cloud ? portal.reply(url, ask) : null;
  };
  const proxy = await egressProxy(source, hosts);
  // Мимо прокси дороги нет: прямое соединение не нашло бы ни одного имени.
  const away = { origin: undefined, missing: hosts, private: hosts };
  const { db, api, ok, ...inner } = await openMigration('cloud', {
    source,
    env: proxy.env,
    net: { ...away, ca: proxy.ca },
  });
  const bitrix = { ...hook, webhook: BITRIX_HOOK.replace(BITRIX_BASE, 'https://' + cloud) };
  const amo = { url: FAKE_BASE, token: FAKE_TOKEN };
  const files = () => db.prepare('SELECT COUNT(*) FROM attachments').pluck().get();

  for (const [credentials, id, fileHost] of [
    [bitrix, 2, CDN],
    [amo, 1, BUCKET],
  ]) {
    const before = files();
    for (const deny of [true, false]) {
      proxy.deny = target => (deny && target === fileHost + ':443' ? 403 : 0);
      const start = proxy.targets.length;
      await inner.connect(credentials);
      await ok('GET', `/pipelines/${id}/count`);
      await inner.plan({ pipelines: [{ id }], files: 'all', loose: false, users: {} });
      assert.equal(inner.progress().plan.counts.files, deny ? 1 : 2);
      await inner.start();
      const { report } = await ok('GET', '/report');
      assert.equal(report.ok, true);
      assert.equal(report.totals.filesFailed, deny ? 1 : 0);
      if (deny) assert.match(report.pipelines[0].filesFailed[0].error, /Прокси облака.*403/);
      assert.equal(files() - before, deny ? 1 : 2);
      assert.equal(proxy.targets.slice(start).filter(target => target === fileHost + ':443').length, 1);
    }
  }
  assert.deepEqual(new Set(proxy.targets), new Set(hosts.map(host => host + ':443')));

  source.requests = [];
  for (const [status, text] of [
    [403, /Прокси облака запретил/],
    [502, /Прокси облака не смог/],
  ]) {
    proxy.deny = () => status;
    for (const credentials of [bitrix, amo]) {
      const start = proxy.targets.length;
      const refused = await api('POST', '/connect', credentials);
      assert.equal(refused.status, 502);
      assert.match(refused.body.error, text);
      assert.equal(proxy.targets.length, start + 1, 'повторять запрос к запретившему прокси незачем');
    }
  }
  assert.ok(!proxy.targets.join('').includes(BITRIX_KEY));

  // Чужому сертификату за прокси ни токен, ни вебхук не достаются.
  proxy.deny = null;
  proxy.targets.length = 0;
  const strict = await openMigration('cloud-strict', { source, env: proxy.env, net: away });
  for (const credentials of [bitrix, amo])
    assert.equal((await strict.api('POST', '/connect', credentials)).status, 502);
  assert.deepEqual(new Set(proxy.targets), new Set([cloud, new URL(FAKE_BASE).hostname].map(host => host + ':443')));
  assert.deepEqual(source.requests, []);
});
