// today CRM: общий мультивыбор для фильтров задач и отчётов.
// [] — отмечено всё (фильтра нет); ['∅'] — снято всё; иначе — отмеченные пункты.
// Лишний '∅' рядом с пунктами (остался от старых версий) не считается.
const NONE = '∅';
type Selected = (string | number)[] | null | undefined;

export function pickState(ids: string[], selected: Selected) {
  const raw = (selected || []).map(String),
    picked = raw.filter(v => v !== NONE);
  const none = raw.length > 0 && !picked.length;
  const all = !none && (!picked.length || ids.every(id => picked.includes(id)));
  const isOn = (id: string | number) => all || (!none && picked.includes(String(id)));
  return { all, none, picked, isOn, count: all ? ids.length : none ? 0 : ids.filter(id => picked.includes(id)).length };
}

export function pickToggle(ids: string[], selected: Selected, id: string | number) {
  const { all, none, picked } = pickState(ids, selected),
    key = String(id);
  const base = all ? ids : none ? [] : picked;
  const next = base.includes(key) ? base.filter(v => v !== key) : [...base, key];
  return !next.length ? [NONE] : ids.every(v => next.includes(v)) ? [] : next;
}

// строка «Выбрать всё / Снять всё»
export const pickAll = (ids: string[], selected: Selected) => (pickState(ids, selected).all ? [NONE] : []);

// поиск по имени в длинных списках (больше 8): без учёта регистра, «е» и «ё» не различаются
export const SEARCH_MIN = 8;
const normName = (v: string | null | undefined) =>
  String(v ?? '')
    .toLocaleLowerCase('ru-RU')
    .replace(/ё/g, 'е')
    .trim();
export const matchesQuery = (text: string | null | undefined, query: string) =>
  !normName(query) || normName(text).includes(normName(query));

// отметить или снять разом несколько пунктов (группа воронок, избранное, архив в выборе воронок отчётов)
export function pickSet(ids: string[], selected: Selected, some: (string | number)[], on: boolean) {
  const { all, none, picked } = pickState(ids, selected),
    keys = some.map(String);
  const base = all ? ids : none ? [] : picked;
  const next = on ? [...base, ...keys.filter(k => !base.includes(k))] : base.filter(v => !keys.includes(v));
  return !next.length ? [NONE] : ids.every(v => next.includes(v)) ? [] : next;
}

// состояние части списка: все отмечены, ни одного или часть (для галочки над группой)
export function pickPart(ids: string[], selected: Selected, some: (string | number)[]) {
  const { isOn } = pickState(ids, selected),
    on = some.filter(id => isOn(String(id))).length;
  return { allOn: some.length > 0 && on === some.length, someOn: on > 0 && on < some.length, on };
}
