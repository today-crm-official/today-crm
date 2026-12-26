// today CRM (жалоба команды): поиск по словам в любом порядке, «@ник» и ссылка t.me, знаки не мешают,
// опечатки — вторым проходом с пометкой fuzzy. Разбор запроса и расстояние между словами проверяет
// rust/crates/crm-core/src/sql/search/tests.rs. И «Пинг» / «КП» ставятся без текста.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { taskLabel, taskTextOk } from '../src/task-types.ts';
import { cookieClient, openServer } from './api-harness.mjs';

test('подпись и правило текста задачи: «Пинг» и «КП» без текста, остальные — с текстом', () => {
  assert.equal(taskTextOk('', 'пинг'), true);
  assert.equal(taskTextOk('  ', 'КП'), true);
  assert.equal(taskTextOk('', 'Связаться'), false);
  assert.equal(taskTextOk('x'.repeat(501), 'КП'), false);
  assert.equal(taskLabel({ task_type: 'КП', title: '' }), 'КП');
  assert.equal(taskLabel({ task_type: 'КП', title: 'Счёт' }), 'КП — Счёт');
});

test('поиск по API: слова в любом порядке, ник в своём поле, опечатки; задача «Пинг» без текста', async () => {
  const { base, close } = await openServer('search-words');
  const request = cookieClient(base);
  const found = async q => {
    const r = await request('/search?q=' + encodeURIComponent(q));
    return { names: r.contacts.map(c => c.name), fuzzy: !!r.fuzzy };
  };
  try {
    await request('/setup', 'POST', { name: 'Admin', email: 'admin@example.test', password: 'test-password-123' });
    const made = await request('/contacts', 'POST', { name: 'Наталья Ясенева', email: 'ivan.petrov@mail.ru' }, 201);
    const contactId = made.id ?? made.data.id;
    const tg = await request('/custom-fields', 'POST', { entity_type: 'contact', name: 'tg', field_type: 'text' }, 201);
    await request(`/custom-fields/${tg.id}/values/${contactId}`, 'PUT', { value: 'https://t.me/yasenka' });

    assert.deepEqual(await found('@yasenka'), { names: ['Наталья Ясенева'], fuzzy: false });
    assert.deepEqual(await found('Ясенева Наталья'), { names: ['Наталья Ясенева'], fuzzy: false });
    assert.deepEqual(await found('ivanpetrov'), { names: ['Наталья Ясенева'], fuzzy: false });
    assert.deepEqual(await found('Ясенва'), { names: ['Наталья Ясенева'], fuzzy: true });
    assert.deepEqual(await found('Наталья Петрова'), { names: [], fuzzy: false });
    // опечатка во второй части слова через дефис («абрау дюрссо» не находил «Абрау-Дюрсо»)
    await request('/contacts', 'POST', { name: 'Абрау-Дюрсо Иван' }, 201);
    assert.deepEqual(await found('абрау дюрссо'), { names: ['Абрау-Дюрсо Иван'], fuzzy: true });

    // транслит и неверная раскладка — вторым проходом, с пометкой fuzzy
    const company = async q => {
      const r = await request('/search?q=' + encodeURIComponent(q));
      return { names: r.companies.map(c => c.name), fuzzy: !!r.fuzzy };
    };
    await request('/companies', 'POST', { name: 'Nestle' }, 201);
    await request('/companies', 'POST', { name: 'ООО «Яндекс»' }, 201);
    await request('/companies', 'POST', { name: 'Microsoft' }, 201);
    assert.deepEqual(await company('Nestle'), { names: ['Nestle'], fuzzy: false });
    assert.deepEqual(await company('Нестле'), { names: ['Nestle'], fuzzy: true });
    assert.deepEqual(await company('Ytcnkt'), { names: ['Nestle'], fuzzy: true }, 'Нестле в английской раскладке');
    assert.deepEqual(await company('туыеду'), { names: ['Nestle'], fuzzy: true }, 'Nestle в русской раскладке');
    assert.deepEqual(await company('yandex'), { names: ['ООО «Яндекс»'], fuzzy: true });
    assert.deepEqual(await company('Майкрософт'), { names: ['Microsoft'], fuzzy: true }, 'основы с одной разницей');
    assert.deepEqual(await found('Наталья Петрова'), { names: [], fuzzy: false }, 'почта в транслит не идёт');

    const ping = await request(
      '/tasks',
      'POST',
      { title: '', task_type: 'пинг', contact_id: contactId, due_at: new Date().toISOString() },
      201,
    );
    await request('/tasks', 'POST', { title: '', task_type: 'Связаться', contact_id: contactId }, 400);
    await request(`/tasks/${ping.id}`, 'PATCH', { important: true });
  } finally {
    await close();
  }
});
