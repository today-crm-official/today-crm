import type { Api } from './api.ts';

// today CRM: подсказки результата задачи. Сервер отдаёт до трёх самых частых своих ответов
// менеджера для типа задачи (GET /api/tasks/result-hints); в поле серым стоит лучший, начинающийся с набранного.

// лучший ответ для набранного текста: первый (самый частый), начинающийся с него; набрано целиком или
// несколько строк — подсказки нет
export function matchHint(hints: string[] | null | undefined, typed: string | null | undefined) {
  const text = String(typed || '');
  if (text.includes('\n')) return null;
  const head = text.toLocaleLowerCase('ru');
  return (
    (hints || []).find(hint => {
      const low = hint.toLocaleLowerCase('ru');
      return low.startsWith(head) && low.length > head.length;
    }) || null
  );
}

// серый хвост: часть подсказки после набранного
export const ghostTail = (hint: string | null | undefined, typed: string | null | undefined) =>
  hint ? hint.slice(String(typed || '').length) : '';

// ответы с сервера кешируются на время работы страницы; после выполнения задачи кеш этого типа сбрасывается
const cache = new Map<string, Promise<string[]>>();
export function loadHints(api: Api, type: string | null | undefined) {
  const key = type || 'Связаться';
  let hints = cache.get(key);
  if (!hints) {
    hints = api<{ hints?: string[] }>('/tasks/result-hints?type=' + encodeURIComponent(key))
      .then(answer => (Array.isArray(answer?.hints) ? answer.hints : []))
      .catch(() => {
        cache.delete(key);
        return [];
      });
    cache.set(key, hints);
  }
  return hints;
}
export const forgetHints = (type: string | null | undefined) => cache.delete(type || 'Связаться');
