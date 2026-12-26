/* global process, performance */
// Дочерние процессы сервера тестов: загрузка таблиц (--import) и переезд (--migrate).
import { execFile, execFileSync } from 'node:child_process';
import { promisify } from 'node:util';
import { setTimeout as sleep } from 'node:timers/promises';

const run = promisify(execFile);

// Ждёт, пока check вернёт не пустое, и возвращает это значение.
export async function waitFor(check, limitMs = 15_000) {
  const end = performance.now() + limitMs;
  for (;;) {
    const value = await check();
    if (value) return value;
    if (performance.now() > end) throw new Error('Не дождались: ' + check);
    await sleep(10);
  }
}

// group — pid из openProcess: сервер теста — старший в своей группе процессов.
export function workers(group, mode) {
  try {
    const out = execFileSync('pgrep', ['-g', String(group), '-f', '--', mode], { encoding: 'utf8' });
    return out.trim().split('\n').map(Number);
  } catch (error) {
    // Код 1 — таких процессов нет.
    if (error.status === 1) return [];
    throw error;
  }
}

export async function killWorker(group, mode) {
  process.kill(await waitFor(() => workers(group, mode)[0]), 'SIGKILL');
}

// Наибольшая память дочерних процессов, МБ: замеры раз в 20 мс до вызова stop.
export function peakMemory(group, mode) {
  let peak = 0;
  let going = true;
  const loop = (async () => {
    while (going) {
      for (const pid of workers(group, mode)) {
        const { stdout } = await run('ps', ['-o', 'rss=', '-p', String(pid)]).catch(() => ({ stdout: '' }));
        peak = Math.max(peak, Math.round(Number(stdout) / 1024));
      }
      await sleep(20);
    }
  })();
  return {
    async stop() {
      going = false;
      await loop;
      return peak;
    },
  };
}
