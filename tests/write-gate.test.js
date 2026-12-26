// Ворота записи: пока идёт долгая запись (загрузка таблицы, копирование), чтение отвечает сразу, обычная запись ждёт её
// конца, а заявки с форм сайта уходят в файл и возвращаются сами. Сроки, тексты и отметки каждого вида записи —
// rust/crates/crm-server/src/gate.rs.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';
import { startServer } from './access-helpers.mjs';
import { cookieClient, openServer } from './api-harness.mjs';
import { createDb } from './crm-kit.mjs';

const ctx = await startServer('write-gate', { TODAY_CRM_LEAD_TICK_MS: '100' });
const { db, call, owner, dir, newPipeline, newDeal } = ctx;
const queueFile = join(dir, 'lead-queue.jsonl');
const queued = () => (existsSync(queueFile) ? readFileSync(queueFile, 'utf8').split('\n').filter(Boolean).length : 0);
const leads = (where, ...args) =>
  db
    .prepare(`SELECT COUNT(*) FROM inbox_leads WHERE ${where}`)
    .pluck()
    .get(...args);
async function until(done, what) {
  for (let i = 0; i < 200; i++) {
    if (await done()) return;
    await sleep(50);
  }
  assert.fail(what);
}

// Загрузка таблицы пишет в отдельном процессе с закрытыми воротами. Её сделка вставляется медленно: триггер считает
// несколько секунд. Замком SQLite её не остановить: отметку «применяется» сервер пишет ещё до ворот
db.exec(`CREATE VIEW slow AS WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<25000000) SELECT i FROM n;
  CREATE TRIGGER slow_import BEFORE INSERT ON deals WHEN NEW.name='Из загрузки' BEGIN SELECT count(*) FROM slow; END`);
async function whileImporting(name, during) {
  const plan = await call(owner, 'POST', '/import/plans', {
    kind: 'new_deals',
    settings: { pipeline: name, deal_name: '{Н}' },
    rows: [{ Н: 'Из загрузки' }],
    done: true,
  });
  assert.equal(plan.body.status, 'ready', JSON.stringify(plan.body));
  const applying = call(owner, 'POST', `/import/plans/${plan.body.plan_id}/apply`, {});
  await until(
    async () => (await call(owner, 'GET', '/status')).headers.get('x-writing') === '1',
    'загрузка не началась',
  );
  await during();
  assert.equal(
    (await call(owner, 'GET', '/status')).headers.get('x-writing'),
    '1',
    'загрузка кончилась раньше проверок',
  );
  const applied = await applying;
  assert.ok(applied.status < 300, JSON.stringify(applied.body));
  await until(
    async () => (await call(owner, 'GET', '/status')).headers.get('x-writing') === null,
    'ворота не открылись',
  );
}

test('PATCH /api/deals/:id во время загрузки ждёт и проходит после; GET отвечает сразу', async () => {
  const p = await newPipeline('Ворота');
  const deal = newDeal('Сделка ворот', p.active, 1);
  let write;
  await whileImporting('Ворота', async () => {
    const started = Date.now();
    const read = await call(owner, 'GET', `/deals/${deal}`);
    assert.equal(read.status, 200);
    assert.equal(read.headers.get('x-writing'), '1', 'ответы на время записи несут отметку для браузера');
    assert.ok(Date.now() - started < 400, 'чтение не ждёт ворот');
    let passed = false;
    write = call(owner, 'PATCH', `/deals/${deal}`, { name: 'Переименована' }).then(answer => {
      passed = true;
      return answer;
    });
    await sleep(300);
    assert.equal(passed, false, 'запись не ждёт ворот');
  });
  assert.equal((await write).status, 200);
  assert.equal(db.prepare('SELECT name FROM deals WHERE id=?').pluck().get(deal), 'Переименована');
  assert.equal(db.prepare("SELECT COUNT(*) FROM deals WHERE name='Из загрузки'").pluck().get(), 1);
  const free = await call(owner, 'PATCH', `/deals/${deal}`, { name: 'Свободно' });
  assert.deepEqual([free.status, free.headers.get('x-writing')], [200, null]);
});

test('заявки с форм сайта во время загрузки: проверки до очереди, предел частоты, без ключей в файле, возврат после', async () => {
  const pipe = await newPipeline('Заявки');
  const mkForm = async title => (await call(owner, 'POST', `/pipelines/${pipe.id}/forms`, { title })).body.token;
  const token = await mkForm('Сайт'),
    other = await mkForm('Другой сайт');
  const stamp = (await call('', 'GET', `/public/forms/${token}`)).body.stamp;
  const key = await call(owner, 'POST', '/integrations/keys', { name: 'Заявки', scopes: ['crm:read', 'leads:write'] });
  const auth = { Authorization: `Bearer ${key.body.token}` };
  const send = (form, body) => call('', 'POST', `/public/forms/${form}`, body);
  const before = leads('1');
  let v1;
  await whileImporting('Заявки', async () => {
    const started = Date.now();
    const sent = await send(token, { contact_name: 'Пётр', phone: '+7 900 000-11-22', stamp });
    assert.equal(sent.status, 201, JSON.stringify(sent.body));
    assert.deepEqual(sent.body, { ok: true, id: null, queued: true });
    assert.ok(Date.now() - started < 400, 'заявка не ждёт ворота');
    assert.equal(leads('1'), before, 'в базе её пока нет');
    // API v1 в очередь не идёт: ждёт ворота, как любая запись
    let answered = false;
    v1 = call('', 'POST', '/v1/leads', { pipeline_id: pipe.id, title: 'Из API' }, auth).then(answer => {
      answered = true;
      return answer;
    });
    await sleep(300);
    assert.equal(answered, false, 'v1/leads ждёт ворота');
    assert.equal(queued(), 1, 'API в очередь не попал');
    // проверки до постановки: чужая форма, битый %-код, ловушка бота, не JSON
    assert.equal((await send('нет-такой', { contact_name: 'X' })).status, 404);
    assert.equal((await send('%E0%A4%A', { contact_name: 'X' })).status, 404);
    assert.deepEqual((await send(token, { website_hidden: 'бот' })).body, { ok: true });
    const raw = await fetch(`${ctx.base}/public/forms/${token}`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: '{не json',
    });
    assert.equal(raw.status, 400);
    assert.equal(queued(), 1, 'в очереди только настоящая заявка');
    // лимит 20 в минуту на адрес и форму срабатывает при постановке; другая форма с того же адреса принимается
    for (let i = 0; i < 19; i++)
      assert.equal(
        (await send(token, { contact_name: `Л${i}`, phone: `+7 911 000-00-${String(i).padStart(2, '0')}` })).status,
        201,
      );
    assert.equal((await send(token, { contact_name: 'Лишний', phone: '+7 911 000-01-00' })).status, 429);
    assert.equal((await send(other, { contact_name: 'Чужая форма', phone: '+7 911 000-02-00' })).status, 201);
    assert.equal(queued(), 21);
    const text = readFileSync(queueFile, 'utf8');
    assert.ok(!/authorization|Bearer|tcrm_|cookie/i.test(text), 'в файле нет ключей');
  });
  assert.equal((await v1).status, 201, 'после ворот заявка из API записана');
  await until(() => leads('1') >= before + 22, `возвращено ${leads('1') - before} из 22`);
  await until(() => !existsSync(queueFile + '.processing'), 'рабочий файл не удалён');
  assert.equal(leads('1'), before + 22);
  assert.equal(leads("contact_name='Пётр'"), 1);
  assert.equal(queued(), 0);
});

test('сервер упал посреди возврата: потерь нет, доставленное не повторяется, негодное отброшено', async () => {
  const line = (n, over = {}) =>
    JSON.stringify({
      path: '/api/public/forms/site',
      headers: { 'user-agent': 'x' },
      body: { contact_name: `Заявка ${n}`, phone: `+7 912 000-00-0${n}` },
      at: Date.now(),
      ...over,
    });
  let file;
  // папка, какой её оставил упавший процесс: из рабочего файла доставлены строки 0 и 1, в очереди — новые заявки
  const crashed = await openServer('lead-crash', { TODAY_CRM_LEAD_TICK_MS: '100' }, (path, folder) => {
    const old = createDb(path);
    old
      .prepare(
        "INSERT INTO lead_forms (pipeline_id,title,token) VALUES ((SELECT id FROM pipelines LIMIT 1),'Сайт','site')",
      )
      .run();
    old.close();
    file = join(folder, 'lead-queue.jsonl');
    writeFileSync(file + '.processing', [line(1), line(2), line(3), ''].join('\n'));
    writeFileSync(file + '.done', '0\n1\n');
    writeFileSync(
      file,
      [
        line(4),
        line(5, { at: Date.now() - 25 * 3600 * 1000 }), // старше суток
        line(6, { path: '/api/public/forms/net-takoy' }), // форму удалили: 404
        '{"path":"/api/public/fo', // строка оборвана на полуслове
        line(7),
        '',
      ].join('\n'),
    );
  });
  const names = () => crashed.db.prepare('SELECT contact_name FROM inbox_leads ORDER BY contact_name').pluck().all();
  await until(() => names().length >= 3, `доставлено: ${names()}`);
  await until(() => !existsSync(file + '.processing') && !existsSync(file + '.done'), 'рабочие файлы не удалены');
  assert.deepEqual(names(), ['Заявка 3', 'Заявка 4', 'Заявка 7']);
  assert.equal(existsSync(file), false);
  assert.equal((await cookieClient(crashed.base).full('/status')).status, 200);
});
