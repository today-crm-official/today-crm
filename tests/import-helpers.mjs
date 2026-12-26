// Помощники тестов загрузки: сервер на временной базе, вымышленные поля и воронка «Образец», план и применение
// личным ключом MCP выбранного сотрудника — тем же путём, каким таблицу загружает агент.
import assert from 'node:assert/strict';
import { startServer } from './access-helpers.mjs';
import { personalKey } from './crm-kit.mjs';

// План и применение таблицы ключом MCP: call — запросы к /api, по умолчанию загружает сотрудник adminId.
export function importRuns(db, call, adminId) {
  const keys = new Map();
  const keyOf = user => {
    if (!keys.has(user)) {
      keys.set(user, personalKey(db, user, 'mcp'));
    }
    return keys.get(user);
  };

  // kind, settings, rows; opts: user (id сотрудника с правом api.mcp, по умолчанию админ), apply.
  // Ответ — итог расчёта: { summary, problems, problemTotal, warnings, samples, planId, blocked, committed }
  return async (kind, settings, rows, { user = adminId, apply = false } = {}) => {
    const send = (path, body) => call('', 'POST', '/import/plans' + path, body, keyOf(user));
    const planned = await send('', { kind, settings, rows, done: true });
    assert.equal(planned.status, 200, JSON.stringify(planned.body));
    const plan = planned.body;
    const { plan_id: planId, summary, samples, problems, problems_total: problemTotal, warnings } = plan;
    const result = { planId, summary, samples, problems, problemTotal, warnings };
    const blocked = plan.status === 'blocked';
    if (!blocked) assert.equal(plan.status, 'ready', JSON.stringify(plan));
    if (blocked || !apply) {
      // незакрытых планов у сотрудника не больше пяти
      assert.equal((await send(`/${planId}/cancel`, {})).status, 200);
      return { ...result, blocked, committed: false };
    }
    const applied = await send(`/${planId}/apply`, {});
    assert.equal(applied.status, 200, JSON.stringify(applied.body));
    assert.equal(applied.body.status, 'applied', JSON.stringify(applied.body));
    const { result: done, samples: written, warnings: said } = applied.body;
    return { ...result, summary: done.summary, samples: written, warnings: said, blocked: false, committed: true };
  };
}

export async function setupImport(prefix = 'import-engine', env = {}) {
  const ctx = await startServer(prefix, { IMPORT_WAIT_COMPUTE_MS: '15000', ...env });
  const { db, call } = ctx;
  const adminId = db.prepare("SELECT id FROM users WHERE email='admin@example.test'").pluck().get();
  const field = (entity, name, type = 'text', api = 0) =>
    Number(
      db
        .prepare("INSERT INTO custom_fields (entity_type,name,field_type,options_json,api_only) VALUES (?,?,?,'[]',?)")
        .run(entity, name, type, api).lastInsertRowid,
    );
  const pipeline = (name, extra = []) => {
    const pid = Number(
      db.prepare('INSERT INTO pipelines (name,sort_order) VALUES (?,(SELECT COUNT(*) FROM pipelines))').run(name)
        .lastInsertRowid,
    );
    [...extra, ['Успешно реализовано', 'won'], ['Закрыто и не реализовано', 'lost']].forEach(
      ([n, kind = 'active'], i) =>
        db
          .prepare('INSERT INTO stages (pipeline_id,name,color,sort_order,kind) VALUES (?,?,?,?,?)')
          .run(pid, n, '#abcdef', i, kind),
    );
    return pid;
  };
  const run = importRuns(db, call, adminId);
  const count = table => db.prepare(`SELECT COUNT(*) FROM ${table}`).pluck().get();
  return { ...ctx, adminId, field, pipeline, run, count };
}
