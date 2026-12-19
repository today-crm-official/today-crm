import { relative } from 'node:path';
import { fileURLToPath, URL } from 'node:url';

export const root = fileURLToPath(new URL('..', import.meta.url));
// Для сравнений со списками исключений. Файловые операции используют системный путь.
export const repoPath = file => relative(root, file).replaceAll('\\', '/');
