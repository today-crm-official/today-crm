/* global fetch, process */
// Общие средства тестов переписки: ожидание, программа сервера с другими настройками рядом с основной, запросы мостика
import { mkdtempSync } from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { after } from 'node:test';
import { setTimeout as sleep } from 'node:timers/promises';
import { cookieClient } from './api-harness.mjs';
import { keyPrefix, newKeyToken, serverCommand, sha256 } from './crm-kit.mjs';
import { openProcess } from './http-process.mjs';

export { sleep };
export async function waitFor(check, ms = 3000) {
  for (const deadline = Date.now() + ms; Date.now() < deadline; await sleep(10)) if (await check()) return true;
  return false;
}

// Настройки окружения сервер читает при запуске. Тест, которому нужны другие, поднимает вторую программу на той же
// базе: withServer({ ИМЯ: 'значение' или undefined }, async base => …)
export async function withServer(values, run) {
  const before = Object.fromEntries(Object.keys(values).map(key => [key, process.env[key]]));
  const set = vars => {
    for (const [key, value] of Object.entries(vars))
      if (value === undefined) delete process.env[key];
      else process.env[key] = value;
  };
  let server;
  set(values);
  try {
    // папка — для уборки после процесса, база и вложения остаются у основного сервера
    server = await openProcess(mkdtempSync(join(tmpdir(), 'today-crm-second-')), serverCommand());
  } finally {
    set(before);
  }
  try {
    return await run(server.base);
  } finally {
    await server.close();
  }
}
// клиент второй программы: свой вход, вызовы как у cookieClient, raw — запрос без проверки
export async function enter(base, credentials) {
  const call = cookieClient(base);
  await call('/login', 'POST', credentials);
  const raw = (path, init = {}) => fetch(base + path, { ...init, headers: { Cookie: call.cookie, ...init.headers } });
  return Object.assign(call, { raw });
}

// ключ подключения с правом мостика, выпущенный мимо экрана: { id, token }
export function bridgeKey(db, name = 'Ключ мостика') {
  const token = newKeyToken();
  const { lastInsertRowid } = db
    .prepare('INSERT INTO api_keys (name,token_hash,prefix,scopes_json) VALUES (?,?,?,?)')
    .run(name, sha256(token), keyPrefix(token), '["comms:write"]');
  return { id: Number(lastInsertRowid), token };
}
// запрос мостика: { status, data, headers }
export async function bridge(base, token, path, body, method = 'POST') {
  const reply = await fetch(`${base}/v1/${path}`, {
    method,
    headers: { 'Content-Type': 'application/json', Authorization: `Bearer ${token}` },
    body: JSON.stringify(body),
  });
  return { status: reply.status, data: await reply.json(), headers: reply.headers };
}

// внешний сервис теста на 127.0.0.1, закрывается после файла: возвращает порт
export async function listen(handler) {
  const server = createServer(handler);
  await new Promise(ready => server.listen(0, '127.0.0.1', ready));
  after(async () => {
    server.closeAllConnections();
    await new Promise(closed => server.close(closed));
  });
  return server.address().port;
}
