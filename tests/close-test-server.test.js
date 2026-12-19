import { test } from 'node:test';
import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { openServer, cookieClient } from './api-harness.mjs';
import { closeTestServer } from './close-test-server.mjs';

test('завершение после поиска и исключения можно повторить с уже закрытой базой', async () => {
  const { base, server, db, dir, close } = await openServer('поиск с пробелами');
  const request = cookieClient(base);
  const { searchThreadStats } = await import('../server/search-thread.js');
  const failure = new Error('тестовая ошибка');
  await assert.rejects(
    async () => {
      try {
        await request('/setup', 'POST', { name: 'Admin', email: 'test@example.test', password: 'test-password-123' });
        await request('/search?q=example');
        assert.ok(searchThreadStats().alive);
        throw failure;
      } finally {
        await close();
      }
    },
    error => error === failure,
  );
  assert.equal(server.listening, false);
  assert.equal(searchThreadStats().alive, false);
  assert.equal(db.open, false);
  assert.equal(existsSync(dir), false);
  await closeTestServer(server, db, dir);
});
