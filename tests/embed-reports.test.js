// Окно «Отчётов» для промо-сайта: свой контейнер, свои настройки и данные. Кому страница /embed/reports разрешает себя
// встроить — rust/crates/crm-server/src/files/tests.rs (embed_requires_valid_sites_and_its_own_page, embed_sites_like_node)
import test from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import Database from '../scripts/lib/sqlite.mjs';

test('today CRM: окно отчётов — свой контейнер: встраивание только на промо-сайт, наружу только чтение отчётов', () => {
  const win = readFileSync('scripts/reports-window.mjs', 'utf8'),
    start = win.indexOf('await startCrm(');
  // программа CRM — по одной на язык: настройки задаются до первого запуска
  assert.ok(start > 0);
  // адреса сайтов задаёт выкладка, в коде их нет: без переменной окно никуда не встраивается
  assert.ok(!win.includes('TODAY_CRM_EMBED_ANCESTORS ||='));
  for (const name of ['RATE_LIMIT_BURST', 'RATE_LIMIT_RPS', 'HEAVY_PER_CLIENT'])
    assert.ok(win.indexOf(`process.env.${name} ||=`) > 0 && win.indexOf(`process.env.${name} ||=`) < start, name);
  assert.ok(!win.includes('HEAVY_CONCURRENCY'), 'общая очередь тяжёлых прежняя');
  assert.ok(win.indexOf("process.env.VITE_PUBLIC_DEMO !== '1'") < start);
  assert.match(win, /'--coffee', '--lang', lang/);
  assert.match(win, /const LANGS = \['ru', 'en', 'sr'\]/);
  // нынешнее демо окно не встраивает
  assert.ok(!readFileSync('scripts/public-demo.mjs', 'utf8').includes('TODAY_CRM_EMBED_ANCESTORS'));
});

test('today CRM: окно отчётов не пропускает «..» в адресах файлов', () => {
  const win = readFileSync('scripts/reports-window.mjs', 'utf8');
  const FILES = new RegExp(/const FILES = \/(.+)\/;/.exec(win)[1]);
  for (const ok of ['/assets/embed/embed-kGIUGNZu.js', '/embed-boot.js', '/skins/barbie/backdrop.jpg'])
    assert.ok(FILES.test(ok), ok);
  for (const bad of [
    '/assets/embed/..',
    '/assets/embed/.env',
    '/skins/barbie/..png',
    '/skins/../x.png',
    '/assets/x.js',
  ])
    assert.ok(!FILES.test(bad), bad);
});

test('today CRM: окно отчётов — вымышленные данные на трёх языках, у каждого своя валюта', () => {
  const dir = mkdtempSync(join(tmpdir(), 'today-crm-window-lang-'));
  try {
    const seen = {};
    for (const lang of ['ru', 'en', 'sr']) {
      const file = join(dir, `${lang}.db`);
      execFileSync(process.execPath, ['scripts/seed-reports-demo.mjs', file, '--coffee', '--lang', lang], {
        stdio: 'ignore',
      });
      const db = new Database(file, { readonly: true });
      seen[lang] = {
        currency: db.prepare("SELECT value FROM app_settings WHERE key='currency'").get().value,
        pipelines: db
          .prepare('SELECT name FROM pipelines ORDER BY sort_order')
          .all()
          .map(r => r.name),
        cyrillic: db
          .prepare('SELECT name FROM deals UNION ALL SELECT name FROM users UNION ALL SELECT title FROM tasks')
          .all()
          .filter(r => /[а-яё]/i.test(r.name)).length,
      };
      db.close();
    }
    assert.deepEqual(seen.ru.pipelines, ['Новые клиенты', 'Повторные поставки']);
    assert.deepEqual(seen.en.pipelines, ['New clients', 'Repeat deliveries']);
    assert.deepEqual(seen.sr.pipelines, ['Novi klijenti', 'Ponovne isporuke']);
    assert.deepEqual([seen.ru.currency, seen.en.currency, seen.sr.currency], ['RUB', 'USD', 'RSD']);
    // по-английски и по-сербски в сделках, сотрудниках и задачах нет кириллицы
    assert.equal(seen.en.cyrillic, 0);
    assert.equal(seen.sr.cyrillic, 0);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
