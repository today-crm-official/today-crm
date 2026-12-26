// Повтор запроса в браузере (src/api.ts, src/comms-live.ts): отказ «сервер занят» дочитывается. Недочитанный ответ Chrome
// считает незаконченным запросом: он занимает одно из шести соединений с CRM, а страница не доходит до тишины в сети
import test, { after, before } from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';
import { build } from 'esbuild';
import { browserSource } from './browser-source.js';

const dir = mkdtempSync(join(tmpdir(), 'today-api-retry-'));
let api, download;
// api.ts берёт имя события из UndoToast.tsx, а .tsx Node сам не читает
before(async () => {
  const outfile = join(dir, 'api.mjs');
  await build({
    entryPoints: [browserSource('api')],
    outfile,
    bundle: true,
    format: 'esm',
    platform: 'node',
    jsx: 'automatic',
    loader: { '.css': 'empty' },
    banner: { js: "import { createRequire as __cr } from 'node:module'; const require = __cr(import.meta.url);" },
    logLevel: 'error',
  });
  ({ api, download } = await import(pathToFileURL(outfile).href));
});
after(() => rmSync(dir, { recursive: true, force: true }));

const refusal = status => Response.json({ error: 'Сервер занят' }, { status, headers: { 'Retry-After': '1' } });

for (const status of [429, 503])
  test(`${status} с Retry-After: ответ дочитан, запрос повторён`, async t => {
    const busy = refusal(status);
    const answers = [busy, Response.json({ ok: true })];
    t.mock.method(globalThis, 'fetch', async () => answers.shift());
    assert.deepEqual(await api('/reports/day'), { ok: true });
    assert.equal(answers.length, 0);
    assert.equal(busy.bodyUsed, true, 'тело отказа не прочитано');
  });

const line = status =>
  Response.json({ error: 'Сервер занят' }, { status, headers: { 'Retry-After': '0.01', 'X-Queue': '1' } });

test('очередь отчётов: повторяем, пока не дождёмся, отказ до человека не доходит', async t => {
  const answers = [...Array.from({ length: 12 }, (_, i) => line(i % 2 ? 429 : 503)), Response.json({ ok: true })];
  t.mock.method(globalThis, 'fetch', async () => answers.shift());
  assert.deepEqual(await api('/reports?from=1'), { ok: true });
  assert.equal(answers.length, 0);
});

test('без отметки очереди — три повтора и ошибка сервера; не построившийся отчёт — ошибка сразу', async t => {
  let calls = 0;
  t.mock.method(globalThis, 'fetch', async () => {
    calls++;
    return Response.json({ error: 'Сервер занят' }, { status: 503, headers: { 'Retry-After': '0.01' } });
  });
  await assert.rejects(api('/reports'), { status: 503 });
  assert.equal(calls, 4);
  t.mock.method(globalThis, 'fetch', async () => {
    calls++;
    return Response.json({ error: 'Отчёт не построился, повторите' }, { status: 503 });
  });
  await assert.rejects(api('/reports'), { message: 'Отчёт не построился, повторите' });
  assert.equal(calls, 5);
});

test('отменённый отчёт больше не спрашивает', async t => {
  const gone = new AbortController();
  let calls = 0;
  t.mock.method(globalThis, 'fetch', async (url, { signal }) => {
    signal.throwIfAborted();
    if (++calls === 3) gone.abort();
    return line(503);
  });
  await assert.rejects(api('/reports', { signal: gone.signal }), { name: 'AbortError' });
  assert.equal(calls, 3);
});

test('выгрузка: ждёт очереди и скачивает один файл, второе нажатие её не повторяет', async t => {
  const answers = [line(503), line(429), new Response('id;name')];
  t.mock.method(globalThis, 'fetch', async () => answers.shift());
  const clicked = [];
  globalThis.document = {
    createElement: () => ({
      click() {
        clicked.push([this.download, this.href]);
      },
    }),
  };
  t.after(() => delete globalThis.document);
  const later = globalThis.setTimeout;
  t.mock.method(globalThis, 'setTimeout', (run, ms) => later(run, ms).unref());
  const alive = setInterval(() => {}, 1000);
  t.after(() => clearInterval(alive));
  await Promise.all([download('/export/deals.csv'), download('/export/deals.csv')]);
  assert.equal(answers.length, 0);
  assert.equal(clicked.length, 1);
  assert.equal(clicked[0][0], 'deals.csv');
  assert.match(clicked[0][1], /^blob:/);
});

test('ждущий запрос переписки: отказ дочитан', async t => {
  const { onCommsEvents } = await import('../src/comms-live.ts');
  const busy = refusal(429);
  let calls = 0;
  t.mock.method(globalThis, 'fetch', async (url, { signal }) => {
    if (!calls++) return busy;
    return new Promise((resolve, reject) => signal.addEventListener('abort', () => reject(signal.reason)));
  });
  const stop = onCommsEvents(() => {});
  t.after(stop);
  const end = Date.now() + 3000;
  while (calls < 2 && Date.now() < end) await new Promise(resolve => setTimeout(resolve, 20));
  assert.equal(calls, 2, 'после отказа запрос не повторён');
  assert.equal(busy.bodyUsed, true, 'тело отказа не прочитано');
});
