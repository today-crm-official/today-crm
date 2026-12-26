// today CRM: разбор JSON из базы и из памяти браузера. Испорченная или пустая строка даёт значение по умолчанию:
// настройка или поле, сохранённые с ошибкой, не должны ронять экран.
export function parseJson<T>(raw: string | null | undefined, fallback: T): T {
  if (raw == null || raw === '') return fallback;
  try {
    return JSON.parse(raw) ?? fallback;
  } catch {
    return fallback;
  }
}
// разобранный JSON нужного вида: объект ({}), список ([]) — иначе значение по умолчанию
export const parseJsonObject = <T extends object = Record<string, unknown>>(
  raw: string | null | undefined,
): Partial<T> => {
  const value = parseJson<Partial<T>>(raw, {});
  return value && typeof value === 'object' && !Array.isArray(value) ? value : {};
};
export const parseJsonList = <T>(raw: string | null | undefined): T[] => {
  const value = parseJson<T[]>(raw, []);
  return Array.isArray(value) ? value : [];
};
// значения своих полей сделки, контакта, компании (колонка custom_values)
export const customValuesOf = (item: { custom_values?: string | null } | null | undefined) =>
  parseJsonObject<Record<string, string>>(item?.custom_values);
