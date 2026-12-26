// Сохраняем команду запуска для существующих установок.
import { fileURLToPath } from 'node:url';
import { loadTelegram } from './runtime.mjs';

const { cloud } = await loadTelegram('cloud');

if (process.argv[1] === fileURLToPath(import.meta.url))
  cloud().catch(() => {
    console.error('Мост Telegram не запущен. Проверьте каталог сокетов, базу, ключи и порт событий.');
    process.exit(1);
  });
