import test from 'node:test';
import assert from 'node:assert/strict';
import { startServer } from './access-helpers.mjs';

const { base } = await startServer('mcp-download');

test('прежние адреса скачивания MCP отвечают как неизвестный путь', async () => {
  // Со сборкой сервер отдаёт index.html, без неё ответ зависит от обработки ошибки чтения файла.
  async function get(path) {
    const response = await fetch(new URL(path, base), { redirect: 'manual' });
    return { status: response.status, type: response.headers.get('content-type'), body: await response.text() };
  }
  const unknown = await get('/unknown.py');
  for (const path of ['/mcp/today-crm.py', '/mcp/opencrm.py']) assert.deepEqual(await get(path), unknown, path);
});
