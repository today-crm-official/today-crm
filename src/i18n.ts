// today CRM: языки интерфейса — русский, английский, сербский (латиница с č ć ž š đ).
// Ключ перевода — сама русская строка: t('Новая сделка'). Нет перевода — показывается русский текст, поэтому экран
// переводится по частям и ничего не ломается. Подстановки — {имя}: t('Показано {n} из {total}', { n, total }).
// Числа с падежами — tn(n, 'сделка', 'сделки', 'сделок'): для английского и сербского формы берутся из словаря.
// Язык выбирается до первого кадра (public/theme-boot.js кладёт его в <html lang>); смена языка перезагружает страницу.
// Словари — отдельными файлами (~270 КБ, треть главного файла): браузер грузит только словарь своего
// языка (src/boot.ts), русскому не нужен ни один; оба сразу подключают только проверки (src/i18n-dicts.ts).
import type { Language } from './types/api.ts';
import { readLocal, writeLocal } from './storage.ts';

type Params = Record<string, string | number | null | undefined>;
type Dictionary = Record<string, string>;
// счётчик, который ещё не пришёл, считается нулём
type Count = number | null | undefined;

export const LANGS: [Language, string][] = [
  ['ru', 'Русский'],
  ['en', 'English'],
  ['sr', 'Srpski'],
];
export const LANG_KEY = 'today-crm-lang';
const DICTS: Partial<Record<string, Dictionary>> = {};
const LOADERS: Partial<Record<Language, () => Promise<{ default: Dictionary }>>> = {
  en: () => import('./i18n/en.ts'),
  sr: () => import('./i18n/sr.ts'),
};
export const addDict = (code: Language, dict: Dictionary) => {
  DICTS[code] = dict;
};
const INTL: Partial<Record<string, string>> = { ru: 'ru-RU', en: 'en-US', sr: 'sr-Latn-RS' };

const isLang = (code: unknown): code is Language => LANGS.some(([k]) => k === code);
const readLang = (): Language => {
  const stored = readLocal(LANG_KEY);
  if (isLang(stored)) return stored;
  const html = typeof document !== 'undefined' ? document.documentElement.lang : '';
  return isLang(html) ? html : 'ru';
};
let current = readLang();
// словарь своего языка; src/boot.ts ждёт его до загрузки остальных модулей — t() на уровне модуля тоже получает
// перевод. Словарь не загрузился (нет сети) — интерфейс на русском, работа не останавливается
export const loadLang = () => {
  const load = LOADERS[current];
  return load && !DICTS[current]
    ? load()
        .then(m => addDict(current, m.default))
        .catch(() => {})
    : Promise.resolve();
};
export const lang = () => current;
// язык только для этой страницы, без записи в браузер: окно отчётов на промо-сайте повторяет язык сайта (?lang=…).
// Звать до загрузки словаря и экранов: подписи, собранные раньше, остаются на прежнем языке
export function pinLang(code: string) {
  if (isLang(code)) current = code;
}
export const intlLocale = () => INTL[current] || 'ru-RU';

// язык, пришедший в адресе (?lang) в этой вкладке: его кладёт public/theme-boot.js; null — не было
export const URL_LANG_KEY = 'today-crm-lang-url';
export function urlLang() {
  try {
    const code = sessionStorage.getItem(URL_LANG_KEY);
    return isLang(code) ? code : null;
  } catch {
    return null;
  }
}

// сменить язык: запомнить в этом браузере и перезагрузить, чтобы все экраны собрались заново
export function setLang(next: string, { reload = true } = {}) {
  if (!isLang(next) || next === current) return false;
  writeLocal(LANG_KEY, next);
  // при перезагрузке язык страницы до неё прежний: иначе кадр, отрисованный в ожидании перезагрузки, выходит
  // наполовину на новом языке (и тест i18n.spec.js уходил со страницы раньше перезагрузки)
  if (reload && typeof window !== 'undefined') window.location.reload();
  else current = next;
  return true;
}

const fill = (text: string, params?: Params) =>
  params ? text.replace(/\{(\w+)\}/g, (all, k) => (params[k] == null ? all : String(params[k]))) : text;

// перевод на заданный язык — для сервера (язык приходит в заголовке X-Lang) и t()
export function translate(code: string, ru: string, params?: Params) {
  const dict = DICTS[code];
  return fill((dict && dict[ru]) || ru, params);
}
export const t = (ru: string, params?: Params) => translate(current, ru, params);
export const langCode = (code: unknown): Language => (isLang(code) ? code : 'ru');

// падежи: ru — три формы (1, 2–4, 5+); перевод — по правилам языка (Intl.PluralRules), формы — в словаре под ключом
// «одна|две|пять»: en — «one|other», sr — «one|few|other»
const rules: Partial<Record<string, Intl.PluralRules>> = {};
export const tn = (n: Count, one: string, few: string, many: string) => pluralFor(current, n, one, few, many);
// падеж на заданный язык — для сервера
export function pluralFor(code: string, n: Count, one: string, few: string, many: string): string {
  const value = Math.abs(Number(n) || 0);
  const dict = DICTS[code];
  if (code === 'ru' || !dict) {
    const mod10 = value % 10,
      mod100 = value % 100;
    return mod10 === 1 && mod100 !== 11 ? one : mod10 >= 2 && mod10 <= 4 && (mod100 < 12 || mod100 > 14) ? few : many;
  }
  const forms = dict[`${one}|${few}|${many}`];
  if (!forms) return pluralFor('ru', value, one, few, many);
  const list = forms.split('|');
  rules[code] ||= new Intl.PluralRules(INTL[code]);
  const kind = rules[code].select(value);
  const order = code === 'en' ? ['one', 'other'] : ['one', 'few', 'other'];
  return list[order.indexOf(kind)] ?? list[list.length - 1];
}
export const intlFor = (code: string) => INTL[code] || 'ru-RU';

// числа и даты по языку
type DateInput = string | number | Date;
export const fmtNumber = (n: number, options?: Intl.NumberFormatOptions) =>
  new Intl.NumberFormat(intlLocale(), options).format(n);
export const fmtDate = (d: DateInput, options?: Intl.DateTimeFormatOptions) =>
  new Date(d).toLocaleDateString(intlLocale(), options);
export const fmtTime = (d: DateInput, options?: Intl.DateTimeFormatOptions) =>
  new Date(d).toLocaleTimeString(intlLocale(), options);
export const fmtDateTime = (d: DateInput, options?: Intl.DateTimeFormatOptions) =>
  new Date(d).toLocaleString(intlLocale(), options);
