// Ждущий запрос переписки в браузере (src/comms-live.ts): смена слушателя не задерживает сообщения
import test from 'node:test';
import assert from 'node:assert/strict';

const { onCommsEvents } = await import('../src/comms-live.ts');

// сервер держит запрос, пока его не оборвут или тест не ответит сам
function holdRequests(t) {
  const requests = [];
  t.mock.method(
    globalThis,
    'fetch',
    (url, { signal }) =>
      new Promise((resolve, reject) => {
        requests.push({ url, at: Date.now(), answer: data => resolve(Response.json(data)) });
        signal.addEventListener('abort', () => reject(signal.reason));
      }),
  );
  return requests;
}
const until = async (condition, ms) => {
  const end = Date.now() + ms;
  while (!condition() && Date.now() < end) await new Promise(resolve => setTimeout(resolve, 20));
  return condition();
};

test('окно свернули в плашку: обрыв своего запроса — не сбой сети, следующий уходит без паузы в 5 с', async t => {
  const requests = holdRequests(t);
  const stopWindow = onCommsEvents(() => {});
  assert.ok(await until(() => requests.length === 1, 500));
  requests[0].answer({ last: 7, events: [] });
  assert.ok(await until(() => requests.length === 2, 2000));

  // React сначала отписывает окно, потом сразу подписывает плашку
  const seen = [];
  stopWindow();
  const stopPlaque = onCommsEvents(message => seen.push(message));
  t.after(stopPlaque);
  assert.ok(await until(() => requests.length === 3, 2500), 'новый запрос не ушёл за 2,5 с');
  assert.match(requests[2].url, /after=7$/);
  requests[2].answer({ last: 8, events: [{ deal_id: 1 }] });
  assert.ok(await until(() => seen.length === 1, 500));
  assert.deepEqual(seen[0], { reset: false, events: [{ deal_id: 1 }] });
});
