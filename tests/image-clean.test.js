// Пересохранение картинок: от присланного файла остаются только пиксели. «Двойник» PNG+HTML, приписанный в конец
// скрипт, текстовые блоки и EXIF исчезают; фото с камеры поворачивается по отметке EXIF; испорченные и огромные
// картинки отклоняются, не роняя сервер. Кодеки и очередь — rust/crates/crm-server/src/picture.rs.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import zlib from 'node:zlib';
import { startServer } from './access-helpers.mjs';

const require = createRequire(import.meta.url);
const { PNG } = require('../vendor/pngjs-7.0.0/lib/png.js');
const jpeg = require('../vendor/jpeg-js-0.4.4/index.js');

const { db, base, owner, newPipeline, newDeal } = await startServer('image-clean');
const deal = newDeal('Картинки', (await newPipeline('Картинки')).active, 1);

const upload = async (bytes, name = 'картинка.png', type = 'image/png') => {
  const answer = await fetch(`${base}/attachments/deal/${deal}`, {
    method: 'POST',
    headers: {
      Cookie: owner,
      'Content-Type': 'application/octet-stream',
      'x-file-name': encodeURIComponent(name),
      'x-file-type': type,
    },
    body: bytes,
  });
  return { status: answer.status, body: await answer.json() };
};
// загрузить и скачать обратно: { mime, buffer }
async function clean(bytes, name, type) {
  const { status, body } = await upload(bytes, name, type);
  assert.equal(status, 201, JSON.stringify(body));
  const row = db.prepare('SELECT mime_type,byte_size FROM attachments WHERE id=?').get(body.id);
  const file = await fetch(`${base}/attachments/${body.id}/download`, { headers: { Cookie: owner } });
  const buffer = Buffer.from(await file.arrayBuffer());
  assert.equal(row.byte_size, buffer.length);
  return { mime: row.mime_type, buffer };
}

const makePng = (width, height, paint) => {
  const png = new PNG({ width, height });
  for (let y = 0; y < height; y++) for (let x = 0; x < width; x++) png.data.set(paint(x, y), (y * width + x) * 4);
  return PNG.sync.write(png);
};
// блок PNG (длина, тип, данные, CRC)
const chunk = (type, data) => {
  const body = Buffer.concat([Buffer.from(type, 'latin1'), data]);
  const crc = Buffer.alloc(4);
  crc.writeUInt32BE(zlib.crc32(body) >>> 0);
  const len = Buffer.alloc(4);
  len.writeUInt32BE(data.length);
  return Buffer.concat([len, body, crc]);
};

test('PNG: пиксели те же, приписанный HTML и текстовые блоки исчезают', async () => {
  const red = makePng(4, 3, () => [255, 0, 0, 255]);
  const iend = red.length - 12;
  const evil = Buffer.concat([
    red.subarray(0, iend),
    chunk('tEXt', Buffer.from('Comment\0<script>alert(1)</script>', 'latin1')),
    red.subarray(iend),
    Buffer.from('<html><script>alert(2)</script></html>'),
  ]);
  const out = await clean(evil);
  assert.equal(out.mime, 'image/png');
  assert.ok(!out.buffer.includes('script'));
  const back = PNG.sync.read(out.buffer);
  assert.deepEqual([back.width, back.height, ...back.data.subarray(0, 4)], [4, 3, 255, 0, 0, 255]);
});

test('JPEG: EXIF стирается, фото поворачивается по отметке камеры', async () => {
  // 4×2: левая половина белая, правая чёрная; отметка 6 — повернуть на 90° по часовой
  const data = Buffer.alloc(4 * 2 * 4);
  for (let y = 0; y < 2; y++)
    for (let x = 0; x < 4; x++) data.set(x < 2 ? [255, 255, 255, 255] : [0, 0, 0, 255], (y * 4 + x) * 4);
  const plain = jpeg.encode({ data, width: 4, height: 2 }, 95).data;
  const tiff = Buffer.from([
    0x4d, 0x4d, 0, 0x2a, 0, 0, 0, 8, 0, 1, 0x01, 0x12, 0, 3, 0, 0, 0, 1, 0, 6, 0, 0, 0, 0, 0, 0, 0, 0,
  ]);
  const payload = Buffer.concat([Buffer.from('Exif\0\0', 'latin1'), tiff, Buffer.from('GPS 55.75 37.61')]);
  const app1 = Buffer.concat([Buffer.from([0xff, 0xe1, 0, 0]), payload]);
  app1.writeUInt16BE(payload.length + 2, 2);
  const photo = Buffer.concat([plain.subarray(0, 2), app1, plain.subarray(2)]);
  const out = await clean(photo, 'фото.jpg', 'image/jpeg');
  assert.equal(out.mime, 'image/jpeg');
  assert.ok(!out.buffer.includes('Exif') && !out.buffer.includes('GPS'));
  const back = jpeg.decode(out.buffer, { useTArray: true });
  assert.deepEqual([back.width, back.height], [2, 4]);
  // после поворота верх белый, низ чёрный
  assert.ok(back.data[0] > 200 && back.data[3 * 2 * 4] < 60);
});

test('не картинка, испорченная и огромная — отказ без падения', async () => {
  const files = () => db.prepare('SELECT count(*) FROM attachments').pluck().get();
  const before = files();
  const broken = makePng(8, 8, () => [0, 0, 0, 255]);
  broken.fill(0x41, 40, 60);
  const huge = makePng(1, 1, () => [0, 0, 0, 255]);
  huge.writeUInt32BE(100000, 16);
  huge.writeUInt32BE(100000, 20);
  for (const [what, bytes] of [
    ['испорченная', broken],
    ['огромная', huge],
  ]) {
    const { status, body } = await upload(bytes);
    assert.equal(status, 400, what);
    assert.match(body.error, /повреждена|слишком большая/, what);
  }
  assert.equal(files(), before);
  // тип решает содержимое, а не слова браузера: HTML под видом картинки в браузере не откроется
  const { status, body } = await upload(Buffer.from('<svg onload="alert(1)"></svg>'));
  if (status === 201) {
    const view = await fetch(`${base}/attachments/${body.id}/view`, { headers: { Cookie: owner } });
    assert.doesNotMatch(view.headers.get('content-type') ?? '', /^image\/|html|svg/);
  } else assert.equal(status, 400);
});

test('очередь: шесть картинок сразу — обработаны все', async () => {
  const png = makePng(64, 64, (x, y) => [x * 4, y * 4, 0, 255]);
  const answers = await Promise.all(Array.from({ length: 6 }, () => upload(png)));
  assert.deepEqual(
    answers.map(answer => answer.status),
    Array(6).fill(201),
  );
});
