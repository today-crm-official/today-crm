import { createHash } from 'node:crypto';
import { existsSync, readFileSync, readdirSync } from 'node:fs';

// В рабочей копии старый dist может пережить смену ветки. Время файлов после checkout ненадёжно.
export function sourceHash() {
  const sources = readdirSync(import.meta.dirname).filter(file => file.endsWith('.ts') || file === 'tsconfig.json');
  if (!sources.length) return null;
  const hash = createHash('sha256');
  for (const file of sources.sort()) {
    hash
      .update(file)
      .update('\0')
      .update(readFileSync(new URL(file, import.meta.url)))
      .update('\0');
  }
  return hash.digest('hex');
}

function compiled() {
  const output = new URL('./dist/', import.meta.url);
  if (!existsSync(output) && process.features.typescript) return false;
  const stamp = new URL('sources.sha256', output);
  // В образах есть только результат чистой сборки. Рядом с исходниками сверяем все модули сразу.
  const hash = sourceHash();
  if (!existsSync(stamp) || (hash && readFileSync(stamp, 'utf8') !== hash))
    throw Error('Сборка Telegram отсутствует или устарела. Выполните npm run build:telegram.');
  process.setSourceMapsEnabled(true);
  return true;
}

let built;
export function loadTelegram(name) {
  built ??= compiled();
  return built ? import(`./dist/${name}.js`) : import(`./${name}.ts`);
}
