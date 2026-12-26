// Напоминания у «Поддержать проект»: владельцу — через неделю, 1, 3, 6 месяцев, год и дальше каждые полгода; всем — один
// раз «Расскажите о today CRM» через две недели. Сами отметки месяцев — rust/crates/crm-core/src/boot/reminders.rs.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { startServer } from './access-helpers.mjs';

const { db, call, owner, newUser, login } = await startServer('reminders');
const DAY = 86_400_000;
const ago = days => new Date(Date.now() - days * DAY).toISOString();
const installed = days => db.prepare('UPDATE users SET created_at=?').run(ago(days).replace('T', ' ').slice(0, 19));
const seen = (column, at) => db.prepare(`UPDATE users SET ${column}=?`).run(at);
const ask = async (cookie, what) => {
  const { status, body } = await call(cookie, 'GET', `/me/${what}-reminder`);
  assert.equal(status, 200);
  return body;
};

test('поддержать проект: первые 6 дней тишина, через неделю — цифра', async () => {
  for (const [days, due] of [
    [6, false],
    [8, true],
    [40, true],
  ]) {
    installed(days);
    assert.equal((await ask(owner, 'donate')).due, due, `${days} дней`);
  }
});

test('открыл раздел — цифра гаснет до следующего срока', async () => {
  // 100 дней назад: последний срок — 3 месяца, это 89–92-й день, то есть 8–11 дней назад
  installed(100);
  seen('donate_seen_at', ago(5));
  assert.equal((await ask(owner, 'donate')).due, false, 'видел после срока');
  seen('donate_seen_at', ago(20));
  assert.deepEqual(await ask(owner, 'donate'), { due: true, months: 3, team: 1 }, 'видел до срока');
  assert.ok((await call(owner, 'POST', '/me/donate-reminder/seen')).status < 300);
  assert.equal((await ask(owner, 'donate')).due, false, 'раздел открыт');
  // наступил следующий срок: установка на полгода раньше
  installed(200);
  seen('donate_seen_at', ago(100));
  assert.equal((await ask(owner, 'donate')).months, 6);
});

test('рассказать о проекте: через 14 дней, один раз, у каждого своё', async () => {
  const person = await login((await newUser()).email);
  for (const [days, due] of [
    [13, false],
    [15, true],
    [200, true],
  ]) {
    installed(days);
    assert.deepEqual(await ask(person, 'share'), { due }, `${days} дней`);
  }
  assert.ok((await call(person, 'POST', '/me/share-reminder/seen')).status < 300);
  assert.deepEqual(await ask(person, 'share'), { due: false }, 'открыл раздел — гаснет навсегда');
  installed(900);
  assert.deepEqual(await ask(person, 'share'), { due: false });
  assert.deepEqual(await ask(owner, 'share'), { due: true }, 'у другого сотрудника — своё');
});
