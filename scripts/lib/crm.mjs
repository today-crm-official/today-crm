// Программа CRM для скриптов: где она лежит, как подготовить базу и как запустить сервер на своём порту.
import { spawn, spawnSync } from 'node:child_process';
import { existsSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import Database from './sqlite.mjs';
import { registerDuplicateFunctions } from './duplicate-keys.mjs';

const built = fileURLToPath(new URL('../../rust/target/release/today-crm-server', import.meta.url));

// TODAY_CRM_SERVER — свой путь; в образе программа лежит в PATH; у разработчика — собранная cargo
export function serverBinary() {
  if (process.env.TODAY_CRM_SERVER) return process.env.TODAY_CRM_SERVER;
  if (existsSync(built)) return built;
  if (spawnSync('today-crm-server', ['help'], { stdio: 'ignore' }).status === 0) return 'today-crm-server';
  console.error('Нет программы CRM. Соберите её: (cd rust && cargo build --release -p crm-server)');
  process.exit(1);
}

let actor = null;
// от чьего имени триггеры пишут историю: номер сотрудника или null
export const setActor = id => (actor = id ?? null);

// Открыть базу CRM для записи мимо сервера. Схему создаёт или обновляет сама программа: второй копии схемы нет
export function openCrm(path, { schema = true } = {}) {
  if (schema && path !== ':memory:') {
    const made = spawnSync(serverBinary(), ['--schema', path], { stdio: ['ignore', 'ignore', 'inherit'] });
    if (made.status !== 0) throw new Error('База не подготовлена: ' + path);
  }
  const db = new Database(path, { fileMustExist: true });
  db.pragma('foreign_keys = ON');
  registerDuplicateFunctions(db);
  db.function('crm_actor', () => actor);
  db.function('crm_quiet', () => 0);
  return db;
}

// Сервер CRM отдельным процессом. Ответ — { child, base, stop }, когда CRM уже отвечает
export async function startCrm({ database, uploads, port, env = {}, stdio = 'inherit' }) {
  const child = spawn(serverBinary(), [], {
    env: {
      ...process.env,
      DATABASE_PATH: database,
      UPLOAD_DIR: uploads,
      PORT: String(port),
      HOST: '127.0.0.1',
      ...env,
    },
    stdio: ['ignore', stdio, 'inherit'],
  });
  const base = `http://127.0.0.1:${port}`;
  const exited = new Promise(resolve => child.once('close', resolve));
  child.once('error', error => console.error('Сервер CRM не запустился:', error.message));
  const until = Date.now() + 30000;
  for (;;) {
    if (child.exitCode !== null || child.signalCode !== null) throw new Error('Сервер CRM остановился при запуске');
    const ready = await fetch(base + '/api/status').then(
      async response => (await response.text(), response.ok),
      () => false,
    );
    if (ready) break;
    if (Date.now() > until) {
      child.kill('SIGKILL');
      throw new Error('Сервер CRM не ответил за 30 с');
    }
    await new Promise(resolve => setTimeout(resolve, 50));
  }
  return {
    child,
    base,
    exited,
    stop: () => {
      child.kill('SIGTERM');
      return exited;
    },
  };
}
