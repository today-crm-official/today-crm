// Рабочий сервер сам разбирает очередь вебхуков: запускаем его как на боевой (NODE_ENV=production) и ждём, что заявка
// дойдёт до приёмника с подписью — без ручного вызова очереди.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createHmac } from 'node:crypto';
import { createServer } from 'node:http';
import { cookieClient, openServer } from './api-harness.mjs';

const sleep = ms => new Promise(wake => setTimeout(wake, ms));
// повторять check каждые 50 мс, пока не вернёт истину; false — не дождались за ms
async function waitFor(check, ms) {
  for (const deadline = Date.now() + ms; Date.now() < deadline; await sleep(50)) if (await check()) return true;
  return false;
}

test('рабочий сервер доставляет вебхук сам, с подписью', { timeout: 20000 }, async t => {
  const received = [];
  const receiver = createServer(async (req, res) => {
    const parts = [];
    for await (const part of req) parts.push(part);
    received.push({ body: Buffer.concat(parts).toString(), headers: req.headers });
    res.writeHead(204).end();
  });
  await new Promise(ready => receiver.listen(0, '127.0.0.1', ready));
  t.after(() => receiver.close());
  const { base } = await openServer('worker', {
    NODE_ENV: 'production',
    TODAY_CRM_WEBHOOK_ALLOWED_HOSTS: '127.0.0.1',
  });
  const call = cookieClient(base, { lenient: true });
  await call('/setup', 'POST', { name: 'Админ', email: 'admin@example.test', password: 'test-password-123' });
  const [pipeline] = await call('/pipelines');
  const hook = await call('/integrations/webhooks', 'POST', {
    name: 'Приёмник',
    url: `http://127.0.0.1:${receiver.address().port}/hook`,
    events: ['lead.created'],
  });
  await call('/inbox', 'POST', { pipeline_id: pipeline.id, title: 'Заявка', contact_name: 'Анна' });

  assert.ok(await waitFor(() => received.length > 0, 9000), 'вебхук не пришёл за 9 секунд');
  assert.equal(received.length, 1);
  const [{ body, headers }] = received;
  assert.strictEqual(JSON.parse(body).type, 'lead.created');
  const signed = createHmac('sha256', hook.secret).update(`${headers['x-today-crm-timestamp']}.${body}`).digest('hex');
  assert.equal(headers['x-today-crm-signature'], `sha256=${signed}`);
});
