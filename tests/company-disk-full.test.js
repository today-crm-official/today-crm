// Лимит хранилища компании (crm-core/src/room.rs): на 95% нет новых записей и файлов, на 99% остаются вход, удаление
// и обслуживание. Свободное место сервер в тестах читает из файла.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { cookieClient, openServer, ADMIN_LOGIN } from './api-harness.mjs';

const MB = 1024 ** 2;
const disk = join(mkdtempSync(join(tmpdir(), 'today-crm-disk-free-')), 'free');
const free = bytes => writeFileSync(disk, String(bytes));

test('облако: почти полное хранилище не принимает новое, полное — только удаляет', async () => {
  free(500 * MB);
  const { db, base } = await openServer('company-disk-full', {
    TODAY_CRM_COMPANY_DISK: '1',
    TODAY_CRM_TEST_DISK_FREE: disk,
  });
  const call = cookieClient(base);
  await call('/setup', 'POST', { name: 'Админ', ...ADMIN_LOGIN });
  const pipeline = await call('/pipelines', 'POST', { name: 'Продажи' }, 201);
  const [stage] = await call('/stages?pipeline_id=' + pipeline.id);
  const form = await call(`/pipelines/${pipeline.id}/forms`, 'POST', { title: 'Сайт' }, 201);
  const add = (status, name = 'Сделка') => call('/deals', 'POST', { name, stage_id: stage.id }, status);
  const file = (id, status) =>
    call('/attachments/deal/' + id, 'POST', Buffer.from('file'), status, {
      'Content-Type': 'application/octet-stream',
      'x-file-name': 'file.txt',
    });
  const lead = status => call('/public/forms/' + form.token, 'POST', { name: 'Анна', phone: '+79161234567' }, status);
  const first = await add(201);
  const second = await add(201);
  const third = await add(201);
  const task = await call('/tasks', 'POST', { title: 'Перезвонить', deal_id: first.id }, 201);
  await file(first.id, 201);

  // 95%: новое не принимаем, правки, заявки и удаление идут
  free(51 * MB);
  const refused = await add(507);
  assert.match(refused.error, /новые записи и файлы не сохраняются\. Удалите лишнее/);
  await call('/contacts', 'POST', { name: 'Анна' }, 507);
  await call('/tasks', 'POST', { title: 'Позвонить', deal_id: first.id }, 507);
  await call('/deals/bulk-copy', 'POST', { ids: [first.id], stage_id: stage.id }, 507);
  await file(first.id, 507);
  await call('/deals/' + first.id, 'PATCH', { name: 'Правка' });
  await lead(201);
  const note = (await call('/notifications')).find(n => n.id === 'disk');
  assert.equal(note.level, 95);
  assert.match(note.text, /Осталось 51 МБ\. Новые записи и файлы не сохраняются/);
  // без входа о месте не рассказываем
  await cookieClient(base)('/deals', 'POST', { name: 'Чужая' }, 401);

  // 99%: только вход, удаление и обслуживание
  free(8 * MB);
  assert.match((await call('/deals/' + first.id, 'PATCH', { name: 'Ещё' }, 507)).error, /можно только удалять/);
  await lead(507);
  await cookieClient(base)('/login', 'POST', ADMIN_LOGIN);
  await call('/deals/' + second.id, 'DELETE', { reason: 'Не целевой' });
  // массовое удаление — то же удаление, массовая правка — правка
  const bulk = (path, body, status) => call(path, 'POST', body, status);
  await bulk('/deals/bulk', { action: 'stage', ids: [third.id], stage_id: stage.id }, 507);
  await bulk('/tasks/bulk', { action: 'important', ids: [task.id], important: true }, 507);
  await bulk('/tasks/bulk', { action: 'delete', ids: [task.id] }, 200);
  await bulk('/deals/bulk', { action: 'delete', ids: [third.id], loss_reason: 'Не целевой' }, 200);
  await cookieClient(base)('/deals/bulk', 'POST', { action: 'stage', ids: [third.id] }, 401);
  await call('/trash/purge', 'POST', {}, null);
  await call('/maintenance/run', 'POST', {});

  // удалили много: файл базы прежний, но новые записи займут освобождённые страницы. Файлам нужен сам диск
  db.exec(`CREATE TABLE ballast(x); INSERT INTO ballast VALUES (zeroblob(${60 * MB})); DROP TABLE ballast`);
  await add(201, 'После уборки');
  await file(first.id, 507);
  const { now } = await call('/maintenance');
  assert.ok(now.disk_free > 60 * MB, 'освобождённое базой видно на шкале');

  // место докупили
  free(400 * MB);
  await file(first.id, 201);
});

test('облако: загрузка таблицы сверяет место по числу строк до записи', async () => {
  free(120 * MB);
  const { db, base } = await openServer('company-disk-import', {
    TODAY_CRM_COMPANY_DISK: '1',
    TODAY_CRM_TEST_DISK_FREE: disk,
  });
  const call = cookieClient(base);
  await call('/setup', 'POST', { name: 'Админ', ...ADMIN_LOGIN });
  await call('/pipelines', 'POST', { name: 'Продажи' }, 201);
  const { plan_id: id } = await call(
    '/import/plans',
    'POST',
    {
      kind: 'new_deals',
      settings: { pipeline: 'Продажи', deal_name: '{Название}' },
      rows: [{ Название: 'Первая' }],
      done: true,
    },
    null,
  );
  assert.ok(id);
  const rows = db.prepare('UPDATE import_plans SET rows_count=? WHERE id=?');
  rows.run(10000, id);
  assert.match((await call(`/import/plans/${id}/apply`, 'POST', {}, 507)).error, /очистите корзину/);
  rows.run(1, id);
  await call(`/import/plans/${id}/apply`, 'POST', {});
  await call('/import/contacts.csv', 'POST', { csv: 'имя\n' + 'Анна\n'.repeat(400_000) }, 507);
});
