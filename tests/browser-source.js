import { readdirSync } from 'node:fs';
import { join, extname } from 'node:path';
import { fileURLToPath } from 'node:url';

const src = fileURLToPath(new URL('../src/', import.meta.url));
export const browserFiles = readdirSync(src, { recursive: true })
  .filter(name => /\.([jt]sx?|mjs)$/.test(name))
  .map(name => join(src, name));

// При переименовании модуля сторож должен читать тот же исходник. Две версии рядом — ошибка.
export function browserSource(name) {
  const matches = browserFiles.filter(file => file.slice(0, -extname(file).length) === join(src, name));
  if (matches.length !== 1) throw new Error(`Ожидался один модуль src/${name}, найдено ${matches.length}`);
  return matches[0];
}
