#!/usr/bin/env node
// today CRM: окно «Отчётов» для промо-сайта (/embed/reports). Отдельно
// от демо: своя маленькая вымышленная команда (scripts/seed-reports-demo.mjs --coffee), только экран отчётов, только
// чтение. При старте база создаётся заново во временной папке, перезапуск раз в сутки освежает даты.
// Три языка (?lang=ru|en|sr): у каждого своя база и свой процесс CRM.
// Прослойка отдаёт только страницу окна, её файлы и чтение отчётов; всё остальное — 404, запись — 405.
import { spawnSync } from 'node:child_process';
import { createHash, randomBytes } from 'node:crypto';
import { mkdirSync, rmSync } from 'node:fs';
import { createServer } from 'node:http';
import { join } from 'node:path';
import { openCrm, startCrm } from './lib/crm.mjs';

// вход без пароля допустим только в образе демо (VITE_PUBLIC_DEMO=1), как у scripts/public-demo.mjs
if (process.env.VITE_PUBLIC_DEMO !== '1') {
  console.error('reports-window.mjs запускается только в образе демо (VITE_PUBLIC_DEMO=1)');
  process.exit(1);
}

const folder = join(process.env.DEMO_DIR || '/tmp', 'today-crm-reports-window');
rmSync(folder, { recursive: true, force: true });
mkdirSync(folder, { recursive: true });

// окно на трёх языках (промо-сайт): у каждого языка своя вымышленная база и свой процесс CRM. Язык запроса — заголовок X-Lang, его шлёт src/api.ts
const LANGS = ['ru', 'en', 'sr'];
const innerPort = Number(process.env.DEMO_INNER_PORT) || 3111;
// куда можно встроить окно — TODAY_CRM_EMBED_ANCESTORS, адреса сайтов через пробел; без неё окно
// никуда не встраивается. Адреса задаёт выкладка (deploy/compose.reports-window.yaml)
// все посетители — один сотрудник: пределы «на человека» шире, чтобы пятеро разом не получали
// 429; каждого посетителя по адресу и всё окно целиком держит прослойка ниже, общая очередь тяжёлых прежняя
process.env.RATE_LIMIT_BURST ||= '300';
process.env.RATE_LIMIT_RPS ||= '60';
process.env.HEAVY_PER_CLIENT ||= '20';
const inner = {};
const servers = [];
let stopping = false;
for (const [i, lang] of LANGS.entries()) {
  const dbPath = join(folder, `window-${lang}.db`);
  const seeded = spawnSync(
    process.execPath,
    [new URL('./seed-reports-demo.mjs', import.meta.url).pathname, dbPath, '--coffee', '--lang', lang],
    { stdio: ['ignore', 'pipe', 'inherit'] },
  );
  if (seeded.status !== 0) {
    console.error(`База окна (${lang}) не создана`);
    process.exit(1);
  }
  const port = innerPort + i;
  // роль владельца — чтобы видеть все вкладки и всю команду. Окно открывается «Моим днём» ровного менеджера.
  // Изменить ничего нельзя: прослойка пропускает только чтение отчётов
  const db = openCrm(dbPath);
  const steady = db.prepare("SELECT id FROM users WHERE email='marina@coffee.example'").pluck().get();
  db.prepare("UPDATE users SET role_id=(SELECT id FROM roles WHERE kind='owner') WHERE id=?").run(steady);
  const token = randomBytes(32).toString('hex');
  db.prepare('INSERT INTO sessions (token_hash,user_id,expires_at) VALUES (?,?,?)').run(
    createHash('sha256').update(token).digest('hex'),
    steady,
    Date.now() + 400 * 86400000,
  );
  db.close();
  const crm = await startCrm({ database: dbPath, uploads: join(folder, `uploads-${lang}`), port });
  // сервер языка остановился — окно без него бесполезно: выходим, Docker поднимет контейнер заново
  crm.exited.then(() => {
    if (stopping) return;
    console.error(`Сервер окна (${lang}) остановился`);
    process.exit(1);
  });
  inner[lang] = { base: crm.base, cookie: `today_session=${token}` };
  servers.push(crm);
}
// язык только из известных: «__proto__» и прочее — русский (проверка безопасности)
const target = req => (Object.hasOwn(inner, req.headers['x-lang']) ? inner[req.headers['x-lang']] : inner.ru);

// что видно снаружи: страница окна, её файлы, скины и чтение для экрана отчётов
const PAGE = /^\/embed\/reports\/?$/;
// имя файла не начинается с точки: «..» иначе прошёл бы проверку, а fetch свернул бы путь выше папки
const FILES = /^\/(assets\/embed\/[\w-][\w.-]*|embed-boot\.js|skins\/[a-z0-9-]+\/[\w-][\w.-]*\.(png|jpg))$/;
const API =
  /^\/api\/(status|me|pipelines|pipeline-groups|pipeline-favorites|users|reports(\/(day|team|compare|journal|journal\/summary))?|report-rows)$/;

// предел запросов: на адрес 240 в минуту, на всё окно 3000 в минуту (как у демо)
const PER_IP = Number(process.env.DEMO_RATE_IP) || 240,
  TOTAL = Number(process.env.DEMO_RATE_TOTAL) || 3000;
let windowStart = Date.now(),
  total = 0,
  perIp = new Map();
const limited = req => {
  const now = Date.now();
  if (now - windowStart > 60000) {
    windowStart = now;
    total = 0;
    perIp = new Map();
  }
  const ip = String(req.headers['x-forwarded-for'] || req.socket.remoteAddress || '')
    .split(',')[0]
    .trim();
  const n = (perIp.get(ip) || 0) + 1;
  perIp.set(ip, n);
  total++;
  return n > PER_IP || total > TOTAL;
};
const send = (res, code, error, extra = {}) => {
  res.writeHead(code, { 'Content-Type': 'application/json; charset=utf-8', 'Cache-Control': 'no-store', ...extra });
  res.end(JSON.stringify({ error }));
};
const allowed = path => PAGE.test(path) || FILES.test(path) || API.test(path);
const proxy = createServer(async (req, res) => {
  try {
    if (limited(req)) return send(res, 429, 'Слишком много запросов, подождите минуту', { 'Retry-After': '60' });
    if (!['GET', 'HEAD'].includes(req.method))
      return send(res, 405, 'Окно отчётов только для просмотра', { Allow: 'GET, HEAD' });
    if (Number(req.headers['content-length'] || 0) > 0) return send(res, 413, 'Тело запроса не поддерживается');
    const path = req.url.split('?')[0];
    if (path === '/') {
      res.writeHead(302, { Location: '/embed/reports', 'Cache-Control': 'no-cache' });
      return res.end();
    }
    if (!allowed(path)) return send(res, 404, 'Не найдено');
    req.resume();
    const { base, cookie } = target(req);
    const headers = { Cookie: cookie };
    for (const key of ['accept', 'range', 'if-none-match', 'x-lang'])
      if (req.headers[key]) headers[key] = req.headers[key];
    const response = await fetch(base + req.url, { method: req.method, headers, redirect: 'manual' });
    res.statusCode = response.status;
    for (const key of [
      'content-type',
      'cache-control',
      'content-range',
      'content-security-policy',
      'x-content-type-options',
      'referrer-policy',
      'etag',
    ]) {
      const value = response.headers.get(key);
      if (value) res.setHeader(key, value);
    }
    res.setHeader('X-Robots-Tag', 'noindex, nofollow');
    res.end(req.method === 'HEAD' ? undefined : Buffer.from(await response.arrayBuffer()));
  } catch {
    res.statusCode = 502;
    res.end('Ошибка сервера окна');
  }
});
const port = Number(process.env.DEMO_PORT) || 3001;
proxy.listen(port, process.env.DEMO_HOST || '0.0.0.0', () =>
  console.log(`today CRM окно отчётов: порт ${port}, только чтение, вымышленные данные`),
);
for (const signal of ['SIGINT', 'SIGTERM'])
  process.once(signal, async () => {
    stopping = true;
    proxy.close();
    await Promise.all(servers.map(server => server.stop()));
    rmSync(folder, { recursive: true, force: true });
    process.exit(0);
  });
