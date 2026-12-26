// today CRM: данные заранее («обязательно делай»). Курсор задержался на сделке или по ней нажали —
// её карточка уже грузится и открывается сразу; свежая версия дочитывается после открытия (main.tsx openDeal).
// Запас свежий не дольше PREFETCH_MS, держит не больше PREFETCH_MAX записей; любая запись в CRM (запрос не GET,
// api.ts) сбрасывает весь запас — после своей правки человек видит только новые данные.
export const PREFETCH_MS = 20000;
const PREFETCH_MAX = 30;
const stock = new Map<string, { at: number; promise: Promise<unknown> }>();

// вернуть — обещание данных (null при ошибке): по ним можно заранее загрузить следующее (этапы воронки сделки)
export function prefetch<T>(path: string, load: (path: string) => T | Promise<T>, now = Date.now): Promise<T | null> {
  const hit = stock.get(path);
  // по одному пути всегда приходит один вид данных, поэтому запас отдаём с типом вызвавшего
  if (hit && now() - hit.at < PREFETCH_MS) return hit.promise as Promise<T | null>;
  stock.delete(path);
  const promise = new Promise<T>(resolve => resolve(load(path))).catch(() => null);
  stock.set(path, { at: now(), promise });
  if (stock.size > PREFETCH_MAX) stock.delete(stock.keys().next().value!);
  return promise;
}

// заранее загруженное, если оно ещё свежее, иначе null; взятое из запаса уходит из него
export async function takePrefetched<T>(path: string, now = Date.now): Promise<T | null> {
  const hit = stock.get(path);
  stock.delete(path);
  if (!hit || now() - hit.at >= PREFETCH_MS) return null;
  return hit.promise as Promise<T | null>;
}

export const forgetPrefetched = () => stock.clear();
