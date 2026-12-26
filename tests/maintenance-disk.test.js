// «Обслуживание»: шкала диска и сжатие PNG. Шкала и предупреждения — только администраторам,
// пороги 90, 95, 100% и тексты — disk_notice в rust/crates/crm-core/src/entities/notices.rs; с 90% — красная цифра у «Настроек» (уведомление).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { cookieClient, openServer } from './api-harness.mjs';
import { roleForOld } from './crm-kit.mjs';

test('маршруты «Обслуживания»: диск, настройки и запуск сжатия — только администратору', async () => {
  const { db, base, close } = await openServer('disk');
  const request = cookieClient(base);
  try {
    await request('/setup', 'POST', { name: 'Admin', email: 'admin@example.test', password: 'passphrase-for-tests' });
    const data = await request('/maintenance');
    assert.ok(data.now.disk_total > 0 && data.now.disk_free > 0, 'диск прочитан');
    assert.deepEqual(data.compress.settings, { enabled: true, day: 0, hour: 2 });
    assert.equal(data.compress.running, false);
    assert.ok(Date.parse(data.compress.next) > Date.now());

    await request('/maintenance/compress', 'PUT', { enabled: false, day: 6, hour: 1 });
    assert.deepEqual((await request('/maintenance')).compress.settings, { enabled: false, day: 6, hour: 1 });
    await request('/maintenance/compress', 'PUT', { enabled: true, day: 6, hour: 5 }, 400);
    assert.equal((await request('/maintenance/compress/run', 'POST', {}, 202)).started, true);

    await request(
      '/users',
      'POST',
      {
        name: 'Ольга',
        email: 'o@example.test',
        password: 'olga-password-1',
        role_id: roleForOld(db, { role: 'member' }),
      },
      201,
    );
    request.cookie = '';
    await request('/login', 'POST', { email: 'o@example.test', password: 'olga-password-1' });
    await request('/maintenance', 'GET', null, 403);
    await request('/maintenance/compress/run', 'POST', {}, 403);
  } finally {
    await close();
  }
});
