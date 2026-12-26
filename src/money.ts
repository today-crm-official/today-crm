import type { Currency, Language } from './types/api.ts';
// today CRM: валюта бюджета — настройка установки: ₽, $, €, RSD. Формат — по языку интерфейса:
// «1 234 ₽», «$1,234», «1.234 RSD». Валюта запоминается в браузере, чтобы суммы были верными с первого кадра.
import { intlLocale, lang } from './i18n.ts';
import { readLocal, writeLocal } from './storage.ts';

export const CURRENCIES = [
  ['RUB', '₽'],
  ['USD', '$'],
  ['EUR', '€'],
  ['RSD', 'RSD'],
];
const DEFAULT_BY_LANG: Record<Language, Currency> = { ru: 'RUB', en: 'USD', sr: 'RSD' };
const KEY = 'today-crm-currency';
let current: Currency = (() => {
  const v = readLocal(KEY);
  return CURRENCIES.some(([k]) => k === v) ? (v as Currency) : DEFAULT_BY_LANG[lang() as Language] || 'RUB';
})();
export const currency = () => current;
export function setCurrency(code: Currency) {
  if (!CURRENCIES.some(([k]) => k === code)) return;
  current = code;
  writeLocal(KEY, code);
}
// неразрывные пробелы Intl (обычный и узкий) — обычным: суммы копируются и сравниваются как текст
const NBSP = new RegExp('[\\u00a0\\u202f]', 'g');
export const currencySign = () => CURRENCIES.find(([k]) => k === current)?.[1] || current;
// сумма с валютой, без копеек
export const money = (n: number | string | null | undefined) =>
  new Intl.NumberFormat(intlLocale(), {
    style: 'currency',
    currency: current,
    maximumFractionDigits: 0,
    minimumFractionDigits: 0,
  })
    .format(Number(n) || 0)
    .replace(NBSP, ' ');
// только число группами — для полей ввода
export const moneyNumber = (n: number | string | null | undefined) =>
  new Intl.NumberFormat(intlLocale(), { maximumFractionDigits: 0 }).format(Number(n) || 0);
