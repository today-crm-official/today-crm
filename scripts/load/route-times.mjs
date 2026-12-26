// today CRM: время каждого GET-маршрута на большой базе — замер раньше правки. Обход тот же, что у
// сторожа планов (scripts/load/route-tour.mjs), у администратора и менеджера «только свои»; каждый адрес — 3 раза,
// в таблице лучший и худший. Боевая медленнее машины разработчика примерно в 13 раз (LOAD-TEST.md, cpu-bench).
//   node scripts/load/route-times.mjs <база.db> [мс-порог=20]
// База меняется (вход пишет сессии) — берите копию или тестовую базу (tmp/load/crm.db).
import { openCrm, startCrm } from '../lib/crm.mjs';
import { freePort } from '../lib/free-port.mjs';
import { login, tourIds, tourPaths } from './route-tour.mjs';

const [file, limit = '20'] = process.argv.slice(2);
if (!file) throw new Error('укажите базу: node scripts/load/route-times.mjs tmp/load/crm.db');
const people = ['load01@load.test', 'load10@load.test'];
const db = openCrm(file);
const ids = Object.fromEntries(
  people.map(email => [email, tourIds(db, db.prepare('SELECT id FROM users WHERE email=?').pluck().get(email))]),
);
db.close();
const crm = await startCrm({
  database: file,
  uploads: process.env.UPLOAD_DIR || '/tmp/today-route-times-uploads',
  port: await freePort(),
  stdio: 'ignore',
  // обход шлёт запросы подряд от одного человека
  env: { RATE_LIMIT_RPS: '500', RATE_LIMIT_BURST: '2000' },
});
const { base } = crm;
const rows = [];
for (const email of people) {
  const { cookie } = await login(base, email);
  const { paths } = tourPaths(ids[email]);
  for (const path of paths) {
    const times = [];
    let status = 0;
    for (let i = 0; i < 3; i++) {
      const t0 = performance.now();
      const r = await fetch(base + path, { headers: { Cookie: cookie } });
      await r.arrayBuffer();
      status = r.status;
      times.push(performance.now() - t0);
    }
    rows.push({ who: email.slice(0, 6), path, status, best: Math.min(...times), worst: Math.max(...times) });
  }
}
await crm.stop();
const slow = rows.filter(r => r.best >= Number(limit)).sort((a, b) => b.best - a.best);
console.log(`| Кто | Адрес | Ответ | Лучшее, мс | Худшее, мс |\n|---|---|---|---|---|`);
for (const r of slow)
  console.log(`| ${r.who} | ${r.path} | ${r.status} | ${Math.round(r.best)} | ${Math.round(r.worst)} |`);
console.log(`\nВсего адресов: ${rows.length}, не быстрее ${limit} мс: ${slow.length}`);
