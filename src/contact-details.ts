// today CRM: какие свои поля контакта и компании — мессенджеры. Одно правило для браузера (кнопка «Написать»,
// src/PhoneDealParts.tsx) и сервера: роль без права видеть контактные данные не получает их значений
// (rust/crates/crm-core/src/access.rs, hidden_fields)
export const TELEGRAM_FIELD = /telegram|телеграм|^tg$/i;
export const WHATSAPP_FIELD = /whats ?app|ватсап|вотсап/i;
// любое поле-мессенджер
export const MESSENGER_FIELD = new RegExp(`${TELEGRAM_FIELD.source}|${WHATSAPP_FIELD.source}`, 'i');

// почты и телефоны в свободном тексте и в имени записи (контакт без имени называется телефоном или почтой) — для роли
// без права видеть контактные данные. Одно правило для ответа сервера (rust/crates/crm-core/src/access/present.rs) и поискового индекса
// (rust/crates/crm-core/src/sql/search/index.rs): имя, которое роль видит как «скрыто», по своей почте не находится
export const HIDDEN = 'скрыто';

const EMAIL = /[^\s@<>()[\]",;:]+@[^\s@<>()[\]",;:]+\.[^\s@<>()[\]",;:.]+/gu;
// дата ISO (с временем) идёт первой: «2026-12-03 10:00» — не телефон. Телефон — цифры через пробел, табуляцию, скобки,
// дефис и «+», от 7 цифр. Неразрывные пробелы суммы (Intl: «1 500 000 ₽») телефоном не считаются: суммы истории
// бюджета видны. Сумма, набранная руками через обычные пробелы, от 7 цифр скроется — так безопаснее
const PHONE_OR_DATE = /(\d{4}-\d{2}-\d{2}(?:[ T]\d{1,2}:\d{2}(?::\d{2})?)?)|(\+?\(?\d[\d \t()-]*\d\)?)/g;
const digitCount = (text: string) => {
  let n = 0;
  for (let i = 0; i < text.length; i++) {
    const code = text.charCodeAt(i);
    if (code >= 48 && code <= 57) n++;
  }
  return n;
};

// почты и телефоны (от 7 цифр) в тексте → «скрыто»; даты, время и короткие числа остаются. Не строка — как есть.
// Скорость: строка списка без «@» и без 7 цифр регулярки не проходит (3 000 строк задач — ~1 мс вместо ~9 мс)
export function maskDetails<T>(text: T): T | string {
  if (typeof text !== 'string' || !text) return text;
  let out = text.includes('@') ? text.replace(EMAIL, HIDDEN) : text;
  if (digitCount(out) >= 7)
    out = out.replace(PHONE_OR_DATE, (match, date) => (date || digitCount(match) < 7 ? match : HIDDEN));
  return out;
}
