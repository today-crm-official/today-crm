import { test as run } from 'node:test';
import { setTimeout as realTimeout } from 'node:timers';

// Тайм-аут node:test отменяет тест, но открытый сервер или зависший after
// всё ещё удерживает процесс файла. Сторож не зависит от подмены часов в тестах.
const limit = process.argv[1]?.endsWith('cloud-telegram-rust.test.mjs') ? 180 : 90;
let last = 'запуск';
realTimeout(() => {
  console.error('Telegram: файл не завершился за ' + limit + ' с. Последний этап — ' + last);
  process.exit(1);
}, limit * 1000).unref();

export function test(name, fn, options) {
  return run(name, { timeout: 30000, ...options }, t => {
    last = name;
    return fn(t);
  });
}
