// today CRM: замер загрузки таблиц на большой базе: расчёт плана и применение 10 000 строк «новые сделки»,
// «обновить» и «обновить по телефону» под ролью «свои», ответы чтения и записи во время применения.
// Идёт тем же путём, что MCP и окно загрузки: /api/import/plans. Боевая медленнее машины разработчика примерно в 13 раз.
//   node scripts/seed-scale.mjs tmp/agent-import/big/crm.db --deals 200000 --pipelines 25 --users 50
//   node scripts/load/import-times.mjs <база.db> [строк=10000]
// База меняется (загрузка пишет сделки): скрипт сам работает с копией <база>.work рядом. Только вымышленные данные.
import { copyFileSync, rmSync } from 'node:fs';
import { formatPhone } from '../../src/phone-mask.ts';
import { openCrm, startCrm } from '../lib/crm.mjs';
import { freePort } from '../lib/free-port.mjs';
import { login } from './route-tour.mjs';

const [file, rowsArg = '10000'] = process.argv.slice(2);
if (!file) throw new Error('укажите базу: node scripts/load/import-times.mjs tmp/agent-import/big/crm.db');
const N = Number(rowsArg);
const work = `${file}.work`;
const sleep = time => new Promise(resolve => setTimeout(resolve, time));
const ms = since => Math.round(performance.now() - since);
for (const ext of ['', '-wal', '-shm']) rmSync(work + ext, { force: true });
{
  // чистая копия: контрольная точка WAL, потом файл
  const source = openCrm(file, { schema: false });
  source.pragma('wal_checkpoint(TRUNCATE)');
  source.close();
  copyFileSync(file, work);
}

// данные и права — до запуска: пока CRM работает, в базу пишет только она
const db = openCrm(work);
const all = (sql, ...args) =>
  db
    .prepare(sql)
    .pluck()
    .all(...args);
const pipes = db.prepare("SELECT id,name FROM pipelines WHERE name LIKE 'Демо%' ORDER BY id").all();
const pipeline = pipes[2];
const ten = pipes.slice(0, 10);
const phones = all("SELECT phone FROM contacts WHERE phone<>'' ORDER BY id LIMIT 5000");
const companies = all('SELECT name FROM companies ORDER BY id LIMIT 5000');
const dealIds = all(
  `SELECT d.id FROM deals d JOIN stages s ON s.id=d.stage_id WHERE s.kind='active'
     AND s.pipeline_id IN (SELECT value FROM json_each(?)) ORDER BY d.id LIMIT ?`,
  JSON.stringify(ten.map(p => p.id)),
  N,
);
const own = db.prepare("SELECT id,role_id FROM users WHERE email='load10@load.test'").get();
const rights = db.prepare('SELECT rights_json FROM roles WHERE id=?').pluck().get(own.role_id);
db.prepare('UPDATE roles SET rights_json=? WHERE id=?').run(
  JSON.stringify([
    ...new Set([...JSON.parse(rights), 'deals.import', 'deals.edit', 'contacts.edit', 'contacts.create']),
  ]),
  own.role_id,
);
// телефоны вымышленной базы записаны без дефисов («+7 (900) 1000000»), а сервер ищет по маске
const mask = db.prepare('UPDATE contacts SET phone=? WHERE phone=?');
const ownPhones = all(
  `SELECT DISTINCT c.phone FROM deals d JOIN contacts c ON c.id=d.contact_id JOIN stages s ON s.id=d.stage_id
     WHERE d.owner_id=? AND d.deleted_at IS NULL AND s.kind='active' AND c.phone<>'' LIMIT ?`,
  own.id,
  N,
).map(phone => {
  const masked = formatPhone(phone);
  if (masked !== phone) mask.run(masked, phone);
  return masked;
});
const ownPipes = all(
  `SELECT name FROM pipelines WHERE id IN
     (SELECT s.pipeline_id FROM deals d JOIN stages s ON s.id=d.stage_id WHERE d.owner_id=?)`,
  own.id,
);
db.close();

const crm = await startCrm({
  database: work,
  uploads: process.env.UPLOAD_DIR || '/tmp/today-import-times-uploads',
  port: await freePort(),
  stdio: 'ignore',
  env: { RATE_LIMIT_RPS: '500', RATE_LIMIT_BURST: '2000' },
});
const out = [];
const say = (name, value, note = '') => {
  out.push(`| ${name} | ${value} | ${note} |`);
  console.log(`${name}: ${value} ${note}`);
};
const caller =
  cookie =>
  async (method, path, body, ok = [200, 201, 202]) => {
    const response = await fetch(crm.base + path, {
      method,
      headers: { Cookie: cookie, 'Content-Type': 'application/json' },
      body: body && JSON.stringify(body),
    });
    const data = await response.json();
    if (!ok.includes(response.status)) throw new Error(`${method} ${path}: ${response.status} ${data.error}`);
    return { status: response.status, data };
  };

// чтение и одна правка сделки, пока идёт применение
async function during(call, job) {
  let done = false;
  const finished = job.finally(() => (done = true));
  const reads = [];
  const write = sleep(150).then(async () => {
    const since = performance.now();
    const { status } = await call('PATCH', `/api/deals/${dealIds[0]}`, { price: 123 }, [200, 404, 409, 503]);
    return `${ms(since)} мс (${status})`;
  });
  while (!done) {
    const since = performance.now();
    await call('GET', `/api/deals?pipeline_id=${pipeline.id}&limit=100`);
    reads.push(ms(since));
    await sleep(100);
  }
  return { reads, write: await write, plan: await finished };
}
// расчёт и применение отвечают 202, если не уложились в срок ответа: дальше ждём по плану
async function settle(call, first) {
  let { status, data } = first;
  while (status === 202 || ['computing', 'applying'].includes(data.status)) {
    await sleep(50);
    ({ status, data } = await call('GET', `/api/import/plans/${data.plan_id}`));
  }
  return data;
}
async function measure(label, call, kind, settings, rows) {
  const { data: made } = await call('POST', '/api/import/plans', { kind, settings });
  const path = `/api/import/plans/${made.plan_id}`;
  let since = performance.now();
  for (let i = 0; i < rows.length; i += 500) await call('POST', `${path}/rows`, { rows: rows.slice(i, i + 500) });
  say(`${label}: отправка строк`, `${ms(since)} мс`);
  since = performance.now();
  const plan = await settle(call, await call('POST', `${path}/compute`, {}));
  say(`${label}: расчёт плана`, `${ms(since)} мс`, JSON.stringify(plan.summary));
  if (plan.status !== 'ready') throw new Error(`${label}: план не готов: ${JSON.stringify(plan).slice(0, 600)}`);
  since = performance.now();
  const job = call('POST', `${path}/apply`, {}).then(first => settle(call, first));
  const {
    reads,
    write,
    plan: applied,
  } = await during(
    call,
    job.then(result => ({ ...result, took: ms(since) })),
  );
  if (applied.status !== 'applied') throw new Error(`${label}: не применён: ${JSON.stringify(applied).slice(0, 600)}`);
  say(`${label}: применение`, `${applied.took} мс`);
  say(`${label}: чтение во время применения`, `худшее ${Math.max(...reads)} мс`, `запросов ${reads.length}`);
  say(`${label}: правка сделки во время применения`, write, 'ждёт ворота записи');
}

try {
  const admin = caller((await login(crm.base, 'load01@load.test')).cookie);
  // 30% контактов и компаний уже есть
  await measure(
    `Новые сделки, ${N} строк`,
    admin,
    'new_deals',
    {
      pipeline: pipeline.name,
      deal_name: '{Название}',
      stage: 'Новые',
      tags: ['замер'],
      company: { name: 'Компания' },
      contact: { name: 'Имя', phone: 'Телефон' },
    },
    Array.from({ length: N }, (_, i) => ({
      Название: `Загрузка ${i}`,
      Компания: i % 10 < 3 ? companies[i % companies.length] : `Новая компания ${i}`,
      Имя: `Имя ${i}`,
      Телефон: i % 10 < 3 ? phones[i % phones.length] : `8903${1000000 + i}`,
    })),
  );
  // сделки из десяти воронок: новый этап, тег, телефон в контакт
  await measure(
    `Обновить, ${dealIds.length} строк`,
    admin,
    'update_deals',
    {
      find: { deal_id: 'Сделка', pipelines: ten.map(p => p.name) },
      stage: 'Проверено',
      create_stage_after: 'Новые',
      add_tags: ['замер2'],
      contact: { fill: { phone: 'Телефон' } },
    },
    dealIds.map((id, i) => ({ Сделка: String(id), Телефон: `8905${2000000 + i}` })),
  );
  // роль «свои»: условие видимости на каждую строку
  const manager = caller((await login(crm.base, 'load10@load.test')).cookie);
  await measure(
    `Обновить по телефону, роль «свои», ${ownPhones.length} строк`,
    manager,
    'update_deals',
    { find: { contact_phone: 'Телефон', pipelines: ownPipes }, add_tags: ['замер3'] },
    ownPhones.map(phone => ({ Телефон: phone })),
  );
  console.log('\n| Замер | Значение | Примечание |\n|---|---|---|\n' + out.join('\n'));
} finally {
  await crm.stop();
  for (const ext of ['', '-wal', '-shm']) rmSync(work + ext, { force: true });
}
