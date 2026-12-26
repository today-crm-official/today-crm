import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { existsSync, mkdtempSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { setTimeout as sleep } from 'node:timers/promises';
import files from './http-files.json' with { type: 'json' };
import { openServer } from './api-harness.mjs';
import { serverCommand } from './crm-kit.mjs';
import { openProcess } from './http-process.mjs';

test('в списке HTTP-тестов нет пропавших файлов и повторов', () => {
  assert.ok(files.length > 0);
  assert.equal(new Set(files).size, files.length);
  for (const file of files) assert.ok(statSync(file).isFile(), file);
});

test('сервер завершился до запуска: видны оба потока вывода, папка удалена', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'today-crm-exit-'));
  await assert.rejects(openProcess(dir, 'echo stdout-test; echo stderr-test >&2; exit 42'), error => {
    assert.match(error.message, /\(42\)/);
    assert.match(error.message, /\nstdout-test/);
    assert.match(error.message, /\nstderr-test/);
    return true;
  });
  assert.equal(existsSync(dir), false);
});

test('сервер принял соединение и молчит: срок ожидания ограничен, папка удалена', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'today-crm-timeout-'));
  const command = `node -e "require('http').createServer(() => console.log('waiting')).listen(+process.env.PORT, process.env.HOST)"`;
  await assert.rejects(openProcess(dir, command, 1500), /Нет ответа.*\nwaiting/);
  assert.equal(existsSync(dir), false);
});

test('своя команда получает окружение и видит запись теста, повторное закрытие безопасно', async () => {
  const command = `node -e '
    const env = process.env;
    const { DatabaseSync } = require("node:sqlite");
    const db = new DatabaseSync(env.DATABASE_PATH);
    db.exec("PRAGMA journal_mode = WAL");
    db.exec("CREATE TABLE probe (value TEXT)");
    require("node:http").createServer((req, res) => {
      res.end(JSON.stringify([env.NODE_ENV, env.UPLOAD_DIR, env.PROBE, db.prepare("SELECT value FROM probe").get()?.value]));
    }).listen(+env.PORT, env.HOST);
    console.log("pid", process.pid);
  '`;
  const server = await openServer('probe', { TODAY_CRM_TEST_SERVER: command, PROBE: 'ok' });
  assert.deepEqual(Object.keys(server).sort(), ['base', 'close', 'db', 'dir', 'output', 'pid']);
  const { db, base, dir, close, pid, output } = server;
  // По pid тесты находят дочерние процессы сервера: он старший в своей группе.
  assert.ok(process.kill(-pid, 0));
  db.prepare('INSERT INTO probe VALUES (?)').run('проверка');
  assert.deepEqual(await (await fetch(base + '/status')).json(), ['test', join(dir, 'uploads'), 'ok', 'проверка']);
  await Promise.all([close(), close()]);
  assert.equal(db.open, false);
  assert.equal(existsSync(dir), false);
  assert.match(output(), /^pid \d+$/m);
});

test('файл теста упал при загрузке: его сервер не остаётся работать', async t => {
  const dir = mkdtempSync(join(tmpdir(), 'today-crm-crash-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const file = join(dir, 'crash.mjs');
  writeFileSync(
    file,
    `import { openServer } from ${JSON.stringify(new URL('./api-harness.mjs', import.meta.url).href)};
    const { pid } = await openServer('crash');
    console.log('pid', pid);
    throw new Error('упал при загрузке');`,
  );
  const run = spawnSync(process.execPath, [file], { encoding: 'utf8' });
  assert.notEqual(run.status, 0);
  const pid = Number(/^pid (\d+)$/m.exec(run.stdout)[1]);
  const alive = () => {
    try {
      return process.kill(-pid, 0);
    } catch {
      return false;
    }
  };
  for (const until = Date.now() + 5000; alive() && Date.now() < until;) await sleep(20);
  assert.equal(alive(), false);
});

test('программы нет — ошибка говорит, как её собрать', t => {
  const saved = process.env.TODAY_CRM_TEST_SERVER;
  delete process.env.TODAY_CRM_TEST_SERVER;
  t.after(() => {
    if (saved !== undefined) process.env.TODAY_CRM_TEST_SERVER = saved;
  });
  assert.throws(
    () => serverCommand('/нет/today-crm-server'),
    /cargo build --release -p crm-server[\s\S]*TODAY_CRM_TEST_SERVER/,
  );
});
