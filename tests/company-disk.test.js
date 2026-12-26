import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readdirSync } from 'node:fs';
import { cookieClient, openServer, ADMIN_LOGIN } from './api-harness.mjs';

// Заполнить диск в тесте нельзя, поэтому пороги уведомления проверяет crm-core/src/entities/notices.rs, а отказ до записи
// файла — crm-server/src/native/upload.rs. Здесь — что настройка облака доходит до ответов
test('облако: место считается от лимита компании 1 ГБ, а не от диска сервера', async () => {
  const { base, dir } = await openServer('company-disk', { TODAY_CRM_COMPANY_DISK: '1' });
  const call = cookieClient(base);
  await call('/setup', 'POST', { name: 'Админ', ...ADMIN_LOGIN });
  const { now } = await call('/maintenance');
  assert.equal(now.company_disk, true);
  assert.equal(now.disk_total, 1024 ** 3);
  assert.ok(now.disk_free <= now.disk_total);

  const pipeline = await call('/pipelines', 'POST', { name: 'Продажи' }, 201);
  const [stage] = await call('/stages?pipeline_id=' + pipeline.id);
  const deal = await call('/deals', 'POST', { name: 'Сделка', stage_id: stage.id }, 201);
  await call('/attachments/deal/' + deal.id, 'POST', Buffer.from('file'), 201, {
    'Content-Type': 'application/octet-stream',
    'x-file-name': 'file.txt',
  });
  assert.equal(readdirSync(dir + '/uploads').length, 1);
});
