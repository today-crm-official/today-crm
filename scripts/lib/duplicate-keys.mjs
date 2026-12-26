// Ключи защиты от дублей для скриптов и тестов, которые пишут в базу CRM мимо сервера. Триггеры базы вызывают функции
// dup_*, и без них запись контакта или компании падает «no such function». Правила те же, что в сервере:
// rust/crates/crm-core/src/sql/duplicates.rs.

const LEGAL = [
  'ооо',
  'оао',
  'зао',
  'пао',
  'нао',
  'ао',
  'ип',
  'чп',
  'тоо',
  'нко',
  'ано',
  'фгуп',
  'гуп',
  'муп',
  'гк',
  'llc',
  'ltd',
  'inc',
  'gmbh',
  'llp',
  'plc',
  'corp',
  'co',
];
const legalWord = new RegExp(`(^|\\s)(${LEGAL.join('|')})(?=\\s|$)`, 'g');
const fold = text =>
  String(text || '')
    .toLocaleLowerCase('ru')
    .replaceAll('ё', 'е');

// добавочный в конце номера — как splitExt в src/phone-mask: скрипты в образе демо живут без src/
const EXT = /\s*[,;]?\s*(?:доб(?:авочный)?|вн(?:утр(?:енний)?)?|ext|x)\.?\s*:?\s*\d{1,6}\s*$/i;

export const phoneKeys = raw =>
  String(raw || '')
    .split(/[,;/\n]+/)
    .map(part => {
      // добавочный («доб. 12») к номеру не относится
      let digits = part.trim().replace(EXT, '').replace(/\D/g, '');
      if (digits.length === 11 && digits[0] === '8') digits = '7' + digits.slice(1);
      if (digits.length === 10 && digits[0] === '9') digits = '7' + digits;
      return digits.length >= 7 ? digits : '';
    })
    .filter(Boolean);
export const emailKeys = raw =>
  String(raw || '')
    .split(/[\s,;]+/)
    .map(part => part.trim().toLowerCase())
    .filter(part => /^[^@\s]+@[^@\s]+\.[^@\s]+$/.test(part));
export const companyKey = name => {
  const key = fold(name)
    .replace(/[«»"'„“”`’]/g, ' ')
    .replace(/[^\p{L}\p{N}]+/gu, ' ')
    .replace(legalWord, ' ')
    .replace(/\s+/g, ' ')
    .trim();
  return key.length >= 2 ? key : '';
};
export const personKey = name => {
  const words = fold(name)
    .replace(/[^\p{L}\p{N}]+/gu, ' ')
    .trim()
    .split(/\s+/)
    .filter(Boolean);
  return words.length ? words.sort().join(' ') : '';
};
export const innKey = raw => {
  const digits = String(raw || '').replace(/\D/g, '');
  return digits.length === 10 || digits.length === 12 ? digits : '';
};
export const siteKey = raw => {
  const text = String(raw || '')
    .trim()
    .toLowerCase();
  if (!text) return '';
  try {
    const host = new URL(/^[a-z]+:\/\//.test(text) ? text : 'http://' + text).hostname.replace(/^www\./, '');
    return host.includes('.') ? host : '';
  } catch {
    return '';
  }
};

// «ИНН» отдельным словом в названии поля: «ИНН», «ИНН компании», «инн/кпп»; «Длинна» — нет
const INN_WORD = /(^|[^0-9a-zа-яё])инн([^0-9a-zа-яё]|$)/;
export const isInnField = name => (INN_WORD.test(String(name || '').toLocaleLowerCase('ru')) ? 1 : 0);

// ключи записи строками «вид:значение»: у контакта телефоны и почта, у компании ещё сайт
export function dupKeys(kind, phone, workPhone, email, website) {
  const keys = new Set([
    ...[phone, workPhone].flatMap(phoneKeys).map(key => 'phone:' + key),
    ...emailKeys(email).map(key => 'email:' + key),
  ]);
  if (kind === 'company' && siteKey(website)) keys.add('site:' + siteKey(website));
  return [...keys];
}

let allowing = 0;
// запись, которой дубль разрешён намеренно: триггеры на это время молчат
export function allowingDuplicates(write) {
  allowing++;
  try {
    return write();
  } finally {
    allowing--;
  }
}

export function registerDuplicateFunctions(db) {
  const pure = { deterministic: true };
  db.function('dup_keys', pure, (kind, phone, workPhone, email, website) =>
    JSON.stringify(dupKeys(kind, phone, workPhone, email, website)),
  );
  db.function('dup_person', pure, personKey);
  db.function('dup_inn', pure, innKey);
  db.function('dup_inn_field', pure, isInnField);
  db.function('dup_company', pure, companyKey);
  db.function('dup_allowed', () => (allowing ? 1 : 0));
}
