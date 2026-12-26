// В облаке только control знает, кому сейчас принадлежит адрес. Даже после перезапуска
// нельзя отправлять данные по адресу из сохранённого подключения без новой проверки.
import express from 'express';
import { randomBytes } from 'node:crypto';
import { once } from 'node:events';
import { chmodSync, closeSync, constants, lstatSync, openSync, readFileSync, unlinkSync } from 'node:fs';
import { createServer } from 'node:http';
import { connect, type AddressInfo } from 'node:net';
import { isAbsolute, join } from 'node:path';
import type { DatabaseSync } from 'node:sqlite';

import { subscribe, type Slot } from './access.ts';
import { createBridge, type Options, type Bridge, type Recovery } from './bridge.ts';
import { openDatabase } from './sqlite.ts';
import { createPortal } from './portal.ts';

function privatePath(path: string, type: 'isSocket' | 'isFile' | 'isDirectory', mode: number) {
  const stat = lstatSync(path);
  if (!isAbsolute(path) || !stat[type]() || stat.uid !== process.geteuid!() || (stat.mode & 0o777) !== mode)
    throw Error('Проверьте владельца и права доступа');
}

function secret(path: string) {
  privatePath(path, 'isFile', 0o600);
  return readFileSync(path);
}

async function listen(server: import('node:http').Server, path: string) {
  try {
    await once(server.listen(path), 'listening');
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code !== 'EADDRINUSE') throw error;
    // После аварии остаётся файл сокета. Работающий процесс и чужие файлы не трогаем.
    privatePath(path, 'isSocket', 0o600);
    const probe = connect(path);
    try {
      await once(probe, 'connect');
      throw error;
    } catch (failure) {
      if ((failure as NodeJS.ErrnoException).code !== 'ECONNREFUSED') throw failure;
    } finally {
      probe.destroy();
    }
    unlinkSync(path);
    await once(server.listen(path), 'listening');
  }
  chmodSync(path, 0o600);
}

function summary(bridge: Bridge, slot: Slot) {
  try {
    // Даже локальному клиенту сводки не выдаём QR, названия каналов и данные аккаунтов.
    const state = bridge.status(slot, randomBytes(32).toString('hex'));
    const statuses = (mode: 'personal' | 'bot') =>
      state[mode].accounts.map(({ status }) => (['online', 'reauth'].includes(status) ? status : 'offline'));
    return { personal: statuses('personal'), bot: statuses('bot') };
  } catch {
    return null;
  }
}

export async function cloud({
  bot,
  personal,
  request,
  hooksPort = 3088,
  hooksHost = '0.0.0.0',
}: Pick<Options, 'bot' | 'personal' | 'request'> & { hooksPort?: number; hooksHost?: string } = {}) {
  process.umask(0o077);
  const {
    CLOUD_HOST: domain,
    CLOUD_TELEGRAM_DIR: dir,
    CLOUD_TELEGRAM_DB: file,
    CLOUD_TELEGRAM_APP: appFile,
  } = process.env;
  if (!domain || !isAbsolute(file!)) throw Error();
  privatePath(dir!, 'isDirectory', 0o700);
  const key = secret(process.env.CLOUD_TELEGRAM_KEY!);
  if (key.length !== 32) throw Error();
  let app: Options['app'];
  if (appFile) {
    const match = /^([1-9]\d{0,9}):([a-f0-9]{32})$/i.exec(secret(appFile).toString().trim());
    if (!match || Number(match[1]) > 2147483647) throw Error();
    app = { apiId: Number(match[1]), apiHash: match[2] };
  }
  // Базу готовят до запуска: опечатка в пути не должна скрыть прежние подключения.
  function database() {
    privatePath(file!, 'isFile', 0o600);
    const db = openDatabase(file!);
    if (db.prepare("SELECT 1 FROM sqlite_schema WHERE name='tenants'").get()) throw Error();
    db.exec('PRAGMA secure_delete = ON');
    return db;
  }
  let db: DatabaseSync | null = database(),
    bridge: Bridge | null | undefined,
    portal: ReturnType<typeof createPortal> | null | undefined;
  // Ответ на включение канала в CRM может прийти уже при другой подписке.
  // Между подписками сохраняем только состояние отката, без клиентов и допуска.
  const recovery: Recovery = {
    sessions: new Map(),
    configuring: new Set(),
    database: () => (db ??= database()),
    current: () => bridge,
  };
  const web = express().disable('x-powered-by').enable('case sensitive routing');
  web.use('/telegram', (req, res) => (portal ? portal(req, res) : res.sendStatus(503)));
  web.post<express.Request['params'], unknown, (Slot & { id: string })[]>(
    '/v1/summary',
    express.json({ limit: '64kb', inflate: false }),
    (req, res) => {
      const slots = req.body;
      if (!Array.isArray(slots) || slots.length > 100 || slots.some(s => typeof s?.id !== 'string'))
        return res.sendStatus(400);
      const rows = slots.map(slot => [slot.id, bridge ? summary(bridge, slot) : null]);
      res.json(Object.fromEntries(rows));
    },
  );
  web.use((_req, res) => res.sendStatus(404));
  web.use(((_error: unknown, _req, res, _next) => res.sendStatus(503)) satisfies express.ErrorRequestHandler);
  const server = createServer({ requestTimeout: 10000 }, web);
  // Два одновременных запуска могут проверить один старый сокет, после
  // чего второй удалит уже новый. Блокировка привязана к каталогу, даже
  // если пути баз разные. При аварии ОС сама снимет блокировку SQLite.
  const pathLock = join(dir!, 'bridge.lock');
  closeSync(openSync(pathLock, constants.O_CREAT | constants.O_RDWR | constants.O_NOFOLLOW, 0o600));
  privatePath(pathLock, 'isFile', 0o600);
  const lock = openDatabase(pathLock, 0);
  try {
    lock.exec('BEGIN IMMEDIATE');
    await listen(server, join(dir!, 'bridge.sock'));
  } finally {
    lock.close();
  }
  // Порты остаются у процесса. После обрыва ни один запрос не попадёт
  // в старый мост, а новый прочитает сохранённые сессии и смещения с диска.
  const hooks = createServer({ requestTimeout: 10000 }, (req, res) => {
    if (!bridge) return res.writeHead(503).end();
    bridge.hooks.emit('request', req, res);
  });
  await once(hooks.listen(hooksPort, hooksHost), 'listening');
  const path = join(dir!, 'control.sock');
  const unsubscribe = subscribe({
    path,
    domain,
    check() {
      privatePath(dir!, 'isDirectory', 0o700);
      privatePath(path, 'isSocket', 0o600);
    },
    start(registry, changed) {
      if (!bridge) {
        try {
          db ??= database();
          bridge = createBridge({ ...registry, db, key, app, bot, personal, request, isolated: true, recovery });
          portal = createPortal({ ...registry, bridge, request });
        } catch {
          // Переподключение к службе не исправит неверный ключ или повреждённую базу.
          console.error('Не удалось открыть подключения Telegram. Проверьте ключ и базу моста.');
          process.exit(1);
        }
      }
      bridge.resume(changed).catch(() => console.error('Ошибка восстановления подключений Telegram'));
    },
    stop() {
      portal = null;
      bridge?.close().catch(() => {});
      bridge = null;
      // Поздний ответ CRM не должен перезаписать смещение или сессию нового моста.
      db?.close();
      db = null;
    },
  });
  const stop = () => {
    unsubscribe();
    server.close();
    hooks.close();
    db?.close();
    process.exit(0);
  };
  process.on('SIGTERM', stop);
  process.on('SIGINT', stop);
  return (hooks.address() as AddressInfo).port;
}
