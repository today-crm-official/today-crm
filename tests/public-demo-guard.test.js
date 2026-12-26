import test from 'node:test';
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { readFileSync, readdirSync } from 'node:fs';

// условие проверки безопасности: гость-администратор живёт только в образе демо
test('today CRM: публичное демо не запускается вне образа демо', () => {
  const env = { ...process.env };
  delete env.VITE_PUBLIC_DEMO;
  const run = spawnSync(process.execPath, ['scripts/public-demo.mjs'], {
    env: { ...env, DEMO_DIR: '/nonexistent-today-demo' },
    encoding: 'utf8',
    timeout: 10000,
  });
  assert.equal(run.status, 1);
  assert.match(run.stderr, /только в образе демо/);
});
test('today CRM: гость демо создаётся только скриптом демо, не сервером', () => {
  const files = readdirSync('rust/crates', { recursive: true }).filter(f => f.endsWith('.rs'));
  assert.ok(
    files.some(f => f.startsWith('crm-core/src/auth')),
    'вход и сотрудники проверяются тоже',
  );
  for (const f of files) assert.ok(!readFileSync(`rust/crates/${f}`, 'utf8').includes('Гость демо'), f);
  const demo = readFileSync('scripts/public-demo.mjs', 'utf8');
  assert.ok(
    demo.indexOf("process.env.VITE_PUBLIC_DEMO !== '1'") < demo.indexOf("'Гость демо'"),
    'проверка образа стоит до создания гостя',
  );
});

test('today CRM: признак образа демо есть в образе со скриптом демо и в образе CRM, иначе демо не стартует', () => {
  const stages = readFileSync('Dockerfile', 'utf8').split(/^FROM /m);
  const stage = stages.find(text => text.split('\n')[0].endsWith(' AS crm'));
  assert.match(stage, /ARG VITE_PUBLIC_DEMO=0/);
  assert.match(stage, /ENV VITE_PUBLIC_DEMO=\$\{VITE_PUBLIC_DEMO\}/);
  // образ демо собирается поверх образа CRM и наследует признак
  assert.ok(stages.some(text => text.startsWith('crm AS demo\n')));
});
