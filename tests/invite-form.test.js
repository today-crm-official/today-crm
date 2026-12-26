// Окно «Пригласить гостя» и список приглашений: тело срока доступа, подписи, ссылка
// (право приглашать и срок, который принимает сервер, — tests/access-mirror.test.js).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import {
  ACCESS_CHOICES,
  accessBody,
  accessLabel,
  inviteStatusText,
  inviteUrl,
  linkLifeText,
  minAccessDate,
} from '../src/invite-form.ts';

test('accessBody по выбору', () => {
  assert.deepEqual(accessBody('14'), { days: 14 });
  assert.deepEqual(accessBody('7'), { days: 7 });
  assert.deepEqual(accessBody('90'), { days: 90 });
  assert.deepEqual(accessBody('forever'), { forever: true });
  assert.deepEqual(accessBody('date', '2026-12-15'), { until: '2026-12-15' });
  assert.equal(accessBody('date', ''), null);
  assert.equal(accessBody('date'), null);
  assert.equal(accessBody('date', '15.12.2026'), null);
  // дней, которых нет в выборе, сервер не примет — и окно их не шлёт
  assert.equal(accessBody('10'), null);
  assert.equal(accessBody(''), null);
  assert.deepEqual(
    ACCESS_CHOICES.map(([key]) => key),
    ['forever', '7', '14', '30', '90', 'date'],
  );
});

test('дата доступа — не раньше завтрашней по Москве', () => {
  // 4 декабря 01:30 по Москве, хотя по UTC ещё 3-е
  assert.equal(minAccessDate(Date.parse('2026-12-03T22:30:00Z')), '2026-12-05');
});

test('статусы приглашений', () => {
  assert.equal(inviteStatusText('active'), 'Действует');
  assert.equal(inviteStatusText('accepted'), 'Принято');
  assert.equal(inviteStatusText('expired'), 'Истекло');
  assert.equal(inviteStatusText('revoked'), 'Отозвано');
  assert.equal(inviteStatusText('что-то'), '—');
});

test('срок приглашения в списке', () => {
  assert.equal(accessLabel({ days: 14 }), '14 дней');
  assert.equal(accessLabel({ forever: true }), 'Бессрочно');
  assert.equal(accessLabel({ until: '2026-12-15' }), 'до 15 декабря 2026 г.');
  assert.equal(accessLabel(null), '—');
});

test('ссылка приглашения — адрес CRM и путь от сервера', () => {
  const saved = globalThis.location;
  globalThis.location = { origin: 'https://crm.example.test' };
  try {
    assert.equal(inviteUrl('/invite/abc'), 'https://crm.example.test/invite/abc');
  } finally {
    globalThis.location = saved;
  }
});

test('срок ссылки под окном — expires_at из ответа, а не «7 дней» (финальное ревью этапа 4, пункт 6)', () => {
  const now = Date.parse('2026-12-03T09:00:00Z');
  // неделя: 10 декабря 12:00 МСК
  assert.equal(
    linkLifeText(Math.floor(now / 1000) + 7 * 86400, now),
    'Ссылка одноразовая и действует до 10 декабря в 12:00 (МСК). Покажем её только сейчас.',
  );
  // доступ «до 5 декабря» короче недели: ссылка — до конца 5 декабря по Москве
  assert.equal(
    linkLifeText(Date.parse('2026-12-05T23:59:59+03:00') / 1000, now),
    'Ссылка одноразовая и действует до 5 декабря в 23:59 (МСК). Покажем её только сейчас.',
  );
  // другой год — с годом
  assert.match(linkLifeText(Date.parse('2027-01-02T10:00:00+03:00') / 1000, now), /до 2 января 2027 г\./);
  assert.equal(linkLifeText(undefined, now), 'Ссылка одноразовая. Покажем её только сейчас.');
});

test('«Бессрочно» у доступа гостя — своя строка, «Без срока» задач не задевает', async () => {
  const en = (await import('../src/i18n/en.ts')).default;
  const sr = (await import('../src/i18n/sr.ts')).default;
  assert.equal(ACCESS_CHOICES.find(([key]) => key === 'forever')[1], 'Бессрочно');
  assert.equal(en['Бессрочно'], 'No end date');
  assert.equal(en['Без срока'], 'No due date');
  assert.ok(sr['Бессрочно'] && sr['Бессрочно'] !== sr['Без срока']);
});
