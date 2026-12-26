import type { AccountSettings } from './types/api.ts';
import { t } from './i18n.ts';

// Одна строка подключения: CRM сама отвечает как MCP-сервер на /api/mcp.
// Адрес — «Публичный адрес CRM» из настроек, пусто — адрес из адресной строки браузера.
export const crmBase = (settings: Partial<Pick<AccountSettings, 'public_url'>> | null | undefined, origin: string) =>
  settings?.public_url || origin;
export const mcpUrl = (base: string) => `${base}/api/mcp`;
// Строка для любого агента: вставляется в его чат как есть, без названий программ. Слова — на языке интерфейса
// сотрудника (его агент читает тот же язык), адрес и ключ подставляются как есть.
export const agentLine = (url: string, key: string) =>
  t('Подключи MCP-сервер today CRM. Адрес: {url}. Заголовок: Authorization: Bearer {key}', { url, key });

// Автоматическое имя ключа «Агент ДД.ММ.ГГГГ» (местная дата); занято — добавляем « (2)», « (3)»…
export const autoKeyName = (date: Date, taken: Iterable<string>) => {
  const pad = (n: number) => String(n).padStart(2, '0');
  const base = `Агент ${pad(date.getDate())}.${pad(date.getMonth() + 1)}.${date.getFullYear()}`;
  const used = new Set(taken);
  let name = base;
  for (let n = 2; used.has(name); n++) name = `${base} (${n})`;
  return name;
};
