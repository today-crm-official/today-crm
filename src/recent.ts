import { readLocalJson, writeLocalJson } from './storage.ts';
// today CRM: недавно открытые сделки, контакты и компании — для подменю «Поиск».
// Хранятся в этом браузере, у каждого пользователя свои; последние сверху, не больше восьми, повторы схлопываются.
const LIMIT = 8;
type Recent = { kind: 'deal' | 'contact' | 'company'; id: number; name: string };
const keyFor = (userId: number | undefined) => `today.recent.${userId}`;

export function readRecent(userId: number | undefined): Recent[] {
  const list: Recent[] = readLocalJson(keyFor(userId), []);
  return Array.isArray(list) ? list.filter(item => item && item.kind && item.id) : [];
}

export function rememberRecent(userId: number | undefined, kind: Recent['kind'], id: number | string, name: string) {
  if (!userId || !id) return;
  const next = [
    { kind, id: Number(id), name: String(name || '').substring(0, 120) },
    ...readRecent(userId).filter(item => !(item.kind === kind && item.id === Number(id))),
  ].slice(0, LIMIT);
  writeLocalJson(keyFor(userId), next);
}
