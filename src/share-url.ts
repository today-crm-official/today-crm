// Ссылки на экраны с фильтрами (отчёты, задачи, сделки: уникальные
// ссылки, чтобы пересылать их коллегам). Адрес обновляется на лету: в f — только изменённые условия
// фильтра (JSON), в q — строка поиска; открыв адрес, CRM ставит тот же фильтр.
const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);

export function encodeFilter<T extends object>(filter: Partial<T> | null | undefined, empty: T) {
  const changed = Object.fromEntries(
    Object.entries(filter || {}).filter(([key, value]) => key in empty && !same(value, empty[key as keyof T])),
  );
  return Object.keys(changed).length ? JSON.stringify(changed) : '';
}

// null — в ссылке нет фильтра или он испорчен; незнакомые ключи отбрасываются
export function decodeFilter<T extends object>(text: string | null | undefined, empty: T): T | null {
  if (!text) return null;
  try {
    const value = JSON.parse(text);
    if (!value || typeof value !== 'object' || Array.isArray(value)) return null;
    return { ...empty, ...Object.fromEntries(Object.entries(value).filter(([key]) => key in empty)) };
  } catch {
    return null;
  }
}

export function withQuery(path: string, params: Record<string, string | number | null | undefined>) {
  const query = new URLSearchParams(
    Object.entries(params).flatMap(([key, value]) => (value === '' || value == null ? [] : [[key, String(value)]])),
  ).toString();
  return query ? `${path}?${query}` : path;
}
