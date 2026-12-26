// Сжатие PNG в JPEG силами самой CRM: непрозрачные PNG → JPEG 85% того же размера, прозрачные и те, где JPEG больше, не
// трогаем. Прогон — кнопкой «Сжать сейчас», расписание — настройкой (время следующего прогона —
// rust/crates/crm-core/src/maintenance/compress.rs, next_like_node).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { existsSync, readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';
import { startServer } from './access-helpers.mjs';

const require = createRequire(import.meta.url);
const { PNG } = require('../vendor/pngjs-7.0.0/lib/png.js');

// картинка «как скриншот с фото»: шум даёт PNG тяжелее JPEG
function png(width, height, pixel) {
  const image = new PNG({ width, height });
  for (let i = 0; i < width * height; i++) image.data.set(pixel(i), i * 4);
  return PNG.sync.write(image, { colorType: 6 });
}
let seed = 7;
const random = () => (seed = (seed * 1103515245 + 12345) & 0x7fffffff) % 256;

const { db, call, owner, dir, newPipeline, newDeal } = await startServer('png-compress');
const uploads = join(dir, 'uploads');
const state = async () => (await call(owner, 'GET', '/maintenance')).body.compress;
// прогон идёт в фоне: ждём новый итог
async function compress() {
  const before = JSON.stringify((await state()).last ?? null);
  assert.ok((await call(owner, 'POST', '/maintenance/compress/run')).status < 300);
  for (let i = 0; i < 200; i++) {
    const { last } = await state();
    if (last && JSON.stringify(last) !== before) return last;
    await sleep(50);
  }
  return assert.fail('прогон не закончился');
}

test('сжатие PNG: непрозрачный — в JPEG с превью, прозрачный и мелкий — как были', async () => {
  const deal = newDeal('Сделка', (await newPipeline('Картинки')).active, 1);
  const add = (name, bytes) => {
    const stored = `f-${name}`;
    writeFileSync(join(uploads, stored), bytes);
    return db
      .prepare(
        "INSERT INTO attachments (entity_type,entity_id,filename,mime_type,byte_size,stored_name) VALUES ('deal',?,?,?,?,?)",
      )
      .run(deal, name, 'image/png', bytes.length, stored).lastInsertRowid;
  };
  const opaque = png(240, 160, () => [random(), random(), random(), 255]);
  const photo = add('Скриншот.png', opaque);
  const glass = add(
    'Логотип.png',
    png(120, 80, () => [random(), random(), random(), 128]),
  );
  const flat = add(
    'Точка.png',
    png(8, 8, () => [10, 20, 30, 255]),
  );

  const summary = await compress();
  assert.equal(summary.files, 1);
  assert.equal(summary.skipped_alpha, 1);
  assert.equal(summary.skipped_bigger, 1);
  assert.equal(summary.failed, 0);
  assert.ok(summary.saved_bytes > 0);

  const row = db.prepare('SELECT * FROM attachments WHERE id=?').get(photo);
  assert.equal(row.mime_type, 'image/jpeg');
  assert.equal(row.filename, 'Скриншот.jpg');
  assert.notEqual(row.stored_name, 'f-Скриншот.png');
  const bytes = readFileSync(join(uploads, row.stored_name));
  assert.equal(row.byte_size, bytes.length);
  assert.deepEqual([...bytes.subarray(0, 3)], [0xff, 0xd8, 0xff], 'JPEG');
  assert.ok(bytes.length < opaque.length);
  assert.equal(existsSync(join(uploads, 'f-Скриншот.png')), false, 'старый файл удалён');
  assert.ok(
    readdirSync(uploads).some(name => name !== row.stored_name && name.startsWith(row.stored_name.split('.')[0])),
    'превью собрано',
  );
  for (const [id, name] of [
    [glass, 'f-Логотип.png'],
    [flat, 'f-Точка.png'],
  ]) {
    const kept = db.prepare('SELECT * FROM attachments WHERE id=?').get(id);
    assert.equal(kept.mime_type, 'image/png');
    assert.equal(kept.stored_name, name);
    assert.ok(existsSync(join(uploads, name)));
  }
  assert.equal((await compress()).files, 0, 'повтор ничего не трогает');
});

test('расписание: по умолчанию ночь на воскресенье, 02:00; неверный день и час — отказ', async () => {
  const { settings, next } = await state();
  assert.deepEqual(settings, { enabled: true, day: 0, hour: 2 });
  // 02:00 по Москве — 23:00 субботы по UTC
  assert.match(next, /T23:00:00/);
  assert.equal(new Date(next).getUTCDay(), 6);
  const save = body => call(owner, 'PUT', '/maintenance/compress', body);
  assert.equal((await save({ enabled: false, day: 3, hour: 1 })).status, 200);
  assert.deepEqual((await state()).settings, { enabled: false, day: 3, hour: 1 });
  assert.equal((await state()).next, null);
  for (const [body, text] of [
    [{ enabled: true, day: 9, hour: 2 }, /день/],
    [{ enabled: true, day: 1, hour: 4 }, /час/],
  ]) {
    const answer = await save(body);
    assert.equal(answer.status, 400);
    assert.match(answer.body.error, text);
  }
});
