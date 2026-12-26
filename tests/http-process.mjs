/* global process, fetch, AbortController, setTimeout, clearTimeout */
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { rmSync } from 'node:fs';
import { createServer } from 'node:net';
import { after } from 'node:test';
import { setTimeout as sleep } from 'node:timers/promises';
import { Database, registerFunctions } from './crm-kit.mjs';

const host = '127.0.0.1';
// Файл теста, упавший при загрузке, завершается без события exit, и сервер остался бы сиротой. Поэтому рядом с ним
// в той же группе ждёт сторож: конец канала 3 значит, что процесса теста больше нет, — и он гасит всю группу.
const WATCHER = '(read -r _ <&3; kill -KILL 0) >/dev/null 2>&1 &\nexec 3<&-\n';

async function freePort() {
  // Номер порта нужен тесту до запуска: сервер его не сообщает.
  const socket = createServer().listen(0, host);
  await once(socket, 'listening');
  const { port } = socket.address();
  await new Promise(resolve => socket.close(resolve));
  return port;
}

async function waitReady(base, child, timeoutMs) {
  // Общий срок ограничивает и попытки до listen, и запрос к серверу, который принял соединение и молчит.
  const controller = new AbortController();
  const fail = message => controller.abort(new Error(message));
  const timer = setTimeout(() => fail(`Нет ответа на GET /api/status за ${timeoutMs} мс`), timeoutMs);
  const onExit = (code, signal) => fail(`Сервер завершился при запуске (${signal ?? code})`);
  // не close: его задержал бы сторож, который держит свой конец канала
  child.once('exit', onExit);
  try {
    const { signal } = controller;
    while (!signal.aborted) {
      try {
        const response = await fetch(base + '/status', { signal, redirect: 'manual' });
        await response.body?.cancel();
        if (response.ok) return;
      } catch {
        // До открытия порта отказ в соединении ожидаем.
      }
      await sleep(50);
    }
    throw signal.reason;
  } finally {
    clearTimeout(timer);
    child.off('exit', onExit);
  }
}

export async function openProcess(dir, command, timeoutMs = 15000) {
  let child, db, exited, closing;
  let output = '';
  const capture = data => {
    output = (output + data).slice(-16000);
  };
  // Команду разбирает оболочка. Останавливаем всю группу, чтобы сервер не остался сиротой.
  function signalGroup(signal) {
    if (!child?.pid) return;
    try {
      process.kill(-child.pid, signal);
    } catch (error) {
      // macOS отвечает EPERM, когда в группе остались только завершившиеся процессы.
      if (!['ESRCH', 'EPERM'].includes(error.code)) throw error;
    }
  }
  function cleanup() {
    signalGroup('SIGKILL');
    if (db?.open) db.close();
    rmSync(dir, { recursive: true, force: true });
  }
  async function stop() {
    const timer = setTimeout(() => signalGroup('SIGKILL'), 2000);
    try {
      signalGroup('SIGTERM');
      await exited;
    } finally {
      clearTimeout(timer);
      process.off('exit', cleanup);
      cleanup();
    }
  }
  try {
    const port = await freePort();
    const base = `http://${host}:${port}/api`;
    const env = { ...process.env, HOST: host, PORT: String(port) };
    child = spawn(WATCHER + command, { env, shell: true, detached: true, stdio: ['ignore', 'pipe', 'pipe', 'pipe'] });
    process.once('exit', cleanup);
    child.stdout.setEncoding('utf8').on('data', capture);
    child.stderr.setEncoding('utf8').on('data', capture);
    child.on('error', error => capture(error.message));
    exited = new Promise(resolve => child.once('close', resolve));
    await waitReady(base, child, timeoutMs);
    // Схему и WAL готовит сам сервер. Если файл не появился, нельзя подменять его пустой базой.
    db = new Database(env.DATABASE_PATH, { fileMustExist: true });
    registerFunctions(db);
    const close = () =>
      (closing ??= (async () => {
        const crashed = child.exitCode !== null || child.signalCode !== null;
        await stop();
        if (crashed) throw new Error(`Сервер завершился до закрытия теста\n${output}`);
      })());
    after(close);
    return { dir, db, base, close, pid: child.pid, output: () => output };
  } catch (error) {
    await stop();
    throw new Error(`${command}: ${error.message}\n${output}`, { cause: error });
  }
}
