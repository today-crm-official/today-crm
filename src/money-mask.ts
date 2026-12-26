// today CRM: маска бюджета: цифры группами по три через пробел — «1 234 567», до 13 цифр
// (x xxx xxx xxx xxx), без копеек; ноль в поле не показываем — пустое поле значит «бюджета нет».
import { lang } from './i18n.ts';

export const MONEY_DIGITS = 13;

type MoneyInput = string | number | null | undefined;

// разделитель групп по языку: «1 234 567», «1,234,567», «1.234.567»
const GROUP_SEP: Partial<Record<string, string>> = { en: ',', sr: '.' };
// readLang отбрасывает null из хранилища и возвращает 'ru', если язык не задан.
const groupSep = (): string => GROUP_SEP[lang()!] || ' ';

export const moneyDigits = (raw: MoneyInput): string =>
  String(raw ?? '')
    .replace(/\D/g, '')
    .replace(/^0+/, '')
    .slice(0, MONEY_DIGITS);

export const formatMoneyInput = (raw: MoneyInput): string =>
  moneyDigits(raw).replace(/\B(?=(\d{3})+(?!\d))/g, groupSep());

// значение для сервера: целое число, пустое поле — 0
export const moneyValue = (raw: MoneyInput): number => Number(moneyDigits(raw)) || 0;
