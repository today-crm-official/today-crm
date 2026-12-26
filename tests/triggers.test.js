import { test } from 'node:test';
import assert from 'node:assert/strict';
import { setTimeout as sleep } from 'node:timers/promises';
import { cookieClient, openServer } from './api-harness.mjs';

// Срок задачи триггера (дни, рабочие дни, время по Москве) — rust/crates/crm-core/src/records/enter.rs

test('today CRM: несколько триггеров на этап, без движения, применить к текущим', async () => {
  // проверка «без движения» — раз в 50 мс вместо часа
  const { db, base, close } = await openServer('triggers', { TODAY_CRM_IDLE_TICK_MS: '50' });
  const request = cookieClient(base);
  try {
    const admin = await request('/setup', 'POST', {
      name: 'Admin',
      email: 'admin@example.test',
      password: 'test-password-123',
    });
    const pipeline = (await request('/pipelines'))[0];
    const stages = (await request(`/stages?pipeline_id=${pipeline.id}`)).filter(s => s.kind === 'active');
    const [first, second, third] = stages;
    // два триггера на один этап + тег
    await request(
      `/stages/${second.id}/triggers`,
      'POST',
      {
        event: 'enter',
        action: 'task',
        config: {
          title: 'Пингануть {контакт}',
          task_type: 'пинг',
          due_days: 2,
          due_mode: 'workdays',
          due_time: '11:00',
          assignee: 'deal_owner',
          important: true,
        },
      },
      201,
    );
    await request(
      `/stages/${second.id}/triggers`,
      'POST',
      { event: 'enter', action: 'tag', config: { tags: 'в работе' } },
      201,
    );
    await request(
      `/stages/${second.id}/triggers`,
      'POST',
      { event: 'enter', action: 'task', config: { title: '' } },
      400,
    );
    assert.equal((await request(`/pipelines/${pipeline.id}/triggers`)).filter(t => t.stage_id === second.id).length, 2);
    const contact = await request('/contacts', 'POST', { name: 'Ирина' }, 201);
    const deal = await request('/deals', 'POST', { name: 'Сделка', stage_id: first.id, contact_id: contact.id }, 201);
    await request(`/deals/${deal.id}`, 'PATCH', { stage_id: second.id });
    const task = db.prepare("SELECT * FROM tasks WHERE deal_id=? AND task_type='пинг'").get(deal.id);
    assert.equal(task.title, 'Пингануть Ирина');
    assert.equal(task.important, 1);
    assert.equal(task.owner_id, admin.id);
    assert.match(db.prepare('SELECT tags FROM deals WHERE id=?').get(deal.id).tags, /в работе/);
    // триггер «перенести в этап» запускает триггеры следующего этапа
    await request(
      `/stages/${third.id}/triggers`,
      'POST',
      { event: 'enter', action: 'tag', config: { tags: 'дошли' } },
      201,
    );
    const mover = await request(
      `/stages/${first.id}/triggers`,
      'POST',
      { event: 'enter', action: 'stage', config: { stage_id: third.id } },
      201,
    );
    // в «Закрыто и не реализовано» триггер переводить не может: нужна причина отказа
    const lost = (await request(`/stages?pipeline_id=${pipeline.id}`)).find(s => s.kind === 'lost');
    await request(
      `/stages/${first.id}/triggers`,
      'POST',
      { event: 'enter', action: 'stage', config: { stage_id: lost.id } },
      400,
    );
    const auto = await request('/deals', 'POST', { name: 'Авто', stage_id: first.id }, 201);
    const moved = db.prepare('SELECT stage_id,tags FROM deals WHERE id=?').get(auto.id);
    assert.equal(moved.stage_id, third.id);
    assert.match(moved.tags, /дошли/);
    await request(`/triggers/${mover.id}`, 'DELETE');
    // без движения 3 дня: задача ставится один раз
    const idle = await request(
      `/stages/${third.id}/triggers`,
      'POST',
      {
        event: 'idle',
        idle_days: 3,
        action: 'task',
        config: { title: 'Тишина — пингануть', task_type: 'пинг', due_days: 0 },
      },
      201,
    );
    const silent = () =>
      db.prepare("SELECT COUNT(*) n FROM tasks WHERE deal_id=? AND title='Тишина — пингануть'").get(auto.id).n;
    await sleep(300);
    assert.equal(silent(), 0, 'сделка только что двигалась');
    // сделка стоит на этапе четвёртый день
    db.exec(`UPDATE deals SET created_at=datetime('now','-4 days'),updated_at=datetime('now','-4 days') WHERE id=${auto.id};
      UPDATE deal_stage_history SET created_at=datetime('now','-4 days') WHERE deal_id=${auto.id};
      UPDATE tasks SET created_at=datetime('now','-4 days') WHERE deal_id=${auto.id}`);
    for (let i = 0; i < 100 && !silent(); i++) await sleep(50);
    assert.equal(silent(), 1);
    await sleep(300);
    assert.equal(silent(), 1, 'повторно не срабатывает, пока открыта задача');
    // применить к текущим
    const result = await request(`/triggers/${idle.id}/apply`, 'POST');
    assert.equal(result.total, 1);
    // старые маршруты одного правила работают поверх триггеров
    await request(`/stages/${first.id}/automation`, 'PUT', { task_title: 'Позвонить', due_days: 1 });
    assert.ok(
      (await request(`/pipelines/${pipeline.id}/automations`)).some(
        r => r.stage_id === first.id && r.task_title === 'Позвонить',
      ),
    );
  } finally {
    await close();
  }
});
