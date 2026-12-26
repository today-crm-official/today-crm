// Сохраняем команду запуска для существующих установок.
import { fileURLToPath } from 'node:url';
import { loadTelegram } from './runtime.mjs';

const { main } = await loadTelegram('serve');

if (process.argv[1] === fileURLToPath(import.meta.url))
  main().catch(error => {
    console.error('Коннектор Telegram не запустился: ' + error.message);
    process.exit(1);
  });
