// today CRM: проверка скина. Скин — только данные: значения токенов из закрытого
// списка, шрифт из нашего списка, наши эффекты с параметрами. Своего CSS, селекторов и кода нет. Одни правила для
// всех скинов: наши четыре проходят ту же проверку, что и загруженные сотрудником.
import type { Skin, SkinEffect } from '../types/api.ts';

type CheckedSkin = { ok: true; skin: Skin; errors: string[] } | { ok: false; skin: null; errors: string[] };
const isRecord = (value: unknown): value is Record<string, unknown> =>
  !!value && typeof value === 'object' && !Array.isArray(value);
const oneOf = <T extends string>(list: readonly T[], value: unknown): value is T => list.some(item => item === value);

// цвета, которые скин может менять (роли из src/tokens.css)
export const COLOR_TOKENS = [
  '--text',
  '--muted',
  '--text-inverse',
  '--accent',
  '--accent-hover',
  '--accent-line',
  '--accent-soft',
  '--success',
  '--success-hover',
  '--success-line',
  '--success-soft',
  '--danger',
  '--danger-line',
  '--danger-soft',
  '--warning',
  '--warning-strong',
  '--warning-line',
  '--warning-soft',
  '--brand',
  '--today',
  '--surface',
  '--line',
  '--bg-soft',
  '--page-bg',
  '--overlay',
  '--overlay-strong',
  '--dark-side',
  '--dark-hero',
  '--dark-line',
  '--dark-text',
  '--dark-muted',
  '--inverse-soft',
  ...Array.from({ length: 10 }, (_, i) => `--chart-${i + 1}`),
  '--badge-ok',
  '--badge-late',
  '--badge-none',
  '--badge-text',
  '--badge-none-text',
];
// тени и «объём» (новые токены для скинов разрешены: выпуклые кнопки Win-98)
export const SHADOW_TOKENS = [
  '--shadow-sm',
  '--shadow-md',
  '--shadow-lg',
  '--bevel-out',
  '--bevel-in',
  '--glow',
  '--badge-glow',
];
// градиенты: скин задаёт угол и 2–4 цвета, строку linear-gradient собирает наш код
export const GRADIENT_TOKENS = ['--select-fill'];
export const LENGTH_TOKENS = ['--radius'];
export const SKIN_TOKENS = [...COLOR_TOKENS, ...SHADOW_TOKENS, ...LENGTH_TOKENS, ...GRADIENT_TOKENS];

// шрифты: только наборы, которые не грузятся из сети (системные) — через шрифт нельзя следить или вытащить данные
export const FONTS: Record<Skin['font'], string | null> = {
  default: null,
  tahoma: "Tahoma, Verdana, 'Segoe UI', sans-serif",
  mono: "ui-monospace, Menlo, Consolas, 'Courier New', monospace",
  rounded: "ui-rounded, 'SF Pro Rounded', 'Arial Rounded MT Bold', 'PT Sans', sans-serif",
  serif: "Georgia, 'PT Serif', 'Times New Roman', serif",
  condensed: "'Arial Narrow', 'PT Sans Narrow', 'Helvetica Neue', 'PT Sans', sans-serif",
};
// ключ сверяется как в JavaScript: ["mono"] — тоже 'mono'; сервер на Rust принимает так же
const isFont = (value: unknown): value is Skin['font'] => Object.hasOwn(FONTS, value as PropertyKey);

// логотип («дадим людям возможность менять логотип в скинах») — картинка из папки скина;
// на странице входа всегда наш логотип. Только PNG, для всех скинов, и наших тоже
export const isImageName = (value: unknown): value is string =>
  typeof value === 'string' && /^[a-z0-9-]{1,40}\.png$/.test(value);
// подложка на все экраны — фото JPEG из папки скина: в PNG фото весит в 10 раз больше
export const isBackdropName = (value: unknown): value is string =>
  typeof value === 'string' && /^[a-z0-9-]{1,40}\.jpg$/.test(value);

// значки бокового меню — картинки PNG из папки скина, только для этих разделов
export const NAV_ICONS = ['deals', 'tasks', 'search', 'lists', 'reports', 'settings'];

export const EFFECT_TYPES: SkinEffect['type'][] = ['fall', 'sparkle'];
export const SHAPES: SkinEffect['shape'][] = ['snow', 'heart', 'bill', 'star', 'dot'];

const HEX = /^#(?:[0-9a-f]{3}|[0-9a-f]{4}|[0-9a-f]{6}|[0-9a-f]{8})$/i;
const PX = '(?:0|-?\\d{1,2}px)';
// одна тень: [inset] x y [размытие [растяжение]] #цвет; до четырёх через запятую
const SHADOW_PART = new RegExp(
  `^(?:inset )?${PX} ${PX}(?: ${PX}(?: ${PX})?)? #(?:[0-9a-f]{3,4}|[0-9a-f]{6}|[0-9a-f]{8})$`,
  'i',
);

export const isColor = (value: unknown): value is string => typeof value === 'string' && HEX.test(value);
export const isShadow = (value: unknown): value is string =>
  value === 'none' ||
  (typeof value === 'string' &&
    value.length <= 200 &&
    value.split(',').length <= 4 &&
    value.split(',').every(part => SHADOW_PART.test(part.trim())));
// градиент — объект { angle: 0…360, stops: [2–4 цвета] } → linear-gradient(…); null — неверный
export const gradient = (value: unknown) =>
  isRecord(value) &&
  typeof value.angle === 'number' &&
  Number.isInteger(value.angle) &&
  value.angle >= 0 &&
  value.angle <= 360 &&
  Array.isArray(value.stops) &&
  value.stops.length >= 2 &&
  value.stops.length <= 4 &&
  value.stops.every(isColor)
    ? `linear-gradient(${value.angle}deg, ${value.stops.join(', ')})`
    : null;
export const isRadius = (value: unknown): value is string =>
  typeof value === 'string' && /^(?:\d|1[0-2])px$/.test(value);

// строка не длиннее max; длиннее — пусто, и проверка скажет, что поля нет
const text = (value: unknown, max: number) =>
  typeof value === 'string' && value.trim().length <= max ? value.trim() : '';
const num = (value: unknown, min: number, max: number): value is number =>
  typeof value === 'number' && Number.isFinite(value) && value >= min && value <= max;

// контраст по WCAG: светлота цвета #rgb/#rrggbb (прозрачность не учитываем)
const luminance = (hex: string) => {
  let h = hex.slice(1);
  if (h.length <= 4) h = [...h.slice(0, 3)].map(c => c + c).join('');
  const [r, g, b] = [0, 2, 4].map(i => {
    const c = parseInt(h.slice(i, i + 2), 16) / 255;
    return c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
};
export const contrast = (a: string, b: string) => {
  const [x, y] = [luminance(a), luminance(b)].sort((m, n) => n - m);
  return (x + 0.05) / (y + 0.05);
};
// пары «текст на фоне», которые должны читаться; меньше 3:1 — скин не принимаем
const READABLE = [
  ['--text', '--surface'],
  ['--text', '--page-bg'],
  ['--dark-text', '--dark-side'],
  ['--dark-text', '--dark-hero'],
  ['--text-inverse', '--accent'],
];

export const authorLink = (value: unknown) => {
  if (typeof value !== 'string' || value.length > 200) return '';
  try {
    const url = new URL(value.trim());
    return url.protocol === 'https:' && !url.username && !url.password && url.hostname.includes('.') ? url.href : '';
  } catch {
    return '';
  }
};

// может ли токен взять это значение (градиент проверяет gradient)
const isTokenValue = (key: string, value: unknown): value is string =>
  COLOR_TOKENS.includes(key)
    ? isColor(value)
    : SHADOW_TOKENS.includes(key)
      ? isShadow(value) && !(key === '--glow' && /inset/.test(value))
      : isRadius(value);

// skin — разобранный JSON. Ответ: { ok, skin, errors }; skin — только проверенные поля
export function checkSkin(raw: unknown): CheckedSkin {
  const errors: string[] = [];
  if (!isRecord(raw)) return { ok: false, skin: null, errors: ['Не скин'] };
  if (raw.format !== 1) errors.push('Формат скина: нужен 1');
  const name = text(raw.name, 40);
  if (!name) errors.push('Нет названия');
  const skin: Skin = {
    format: 1,
    name,
    author: text(raw.author, 60),
    authorUrl: '',
    base: raw.base === 'dark' ? 'dark' : 'light',
    tokens: {},
    font: 'default',
    logo: '',
    backdrop: '',
    icons: {},
    secret: null,
    effects: [],
  };
  const tokens = isRecord(raw.tokens) ? raw.tokens : {};
  for (const [key, value] of Object.entries(tokens)) {
    if (!SKIN_TOKENS.includes(key)) {
      errors.push(`Токен ${String(key).length > 40 ? 'с длинным именем' : key} скину менять нельзя`);
      continue;
    }
    if (GRADIENT_TOKENS.includes(key)) {
      const css = gradient(value);
      if (css) skin.tokens[key] = css;
      else errors.push(`Неверное значение ${key}`);
      continue;
    }
    if (!isTokenValue(key, value)) errors.push(`Неверное значение ${key}`);
    else skin.tokens[key] = value;
  }
  // ссылка на сайт или соцсеть автора (каталог скинов «с упоминанием автора… и гипер-ссылкой»):
  // только https, без логина и пароля в адресе; выводится ссылкой, не кодом
  if (raw.authorUrl != null && raw.authorUrl !== '') {
    const url = authorLink(raw.authorUrl);
    if (url) skin.authorUrl = url;
    else errors.push('Ссылка автора: адрес https:// до 200 знаков');
  }
  if (raw.logo != null) {
    if (isImageName(raw.logo)) skin.logo = raw.logo;
    else errors.push('Логотип: картинка PNG из папки скина');
  }
  // пасхалка: на N-е наведение на логотип — подсказка с текстом; текст выводится как текст
  if (raw.secret != null) {
    const secret = isRecord(raw.secret) ? raw.secret : {};
    const text = typeof secret.text === 'string' ? secret.text.trim() : '';
    if (num(secret.hovers, 2, 50) && Number.isInteger(secret.hovers) && text && text.length <= 80)
      skin.secret = { hovers: secret.hovers, text };
    else errors.push('Пасхалка: от 2 до 50 наведений и текст до 80 знаков');
  }
  if (raw.icons != null) {
    const icons = isRecord(raw.icons) ? raw.icons : null;
    if (!icons) errors.push('Значки: список «раздел → картинка»');
    else
      for (const [key, file] of Object.entries(icons)) {
        if (NAV_ICONS.includes(key) && isImageName(file)) skin.icons[key] = file;
        else
          errors.push(`Значок ${NAV_ICONS.includes(key) ? key : 'неизвестного раздела'}: картинка PNG из папки скина`);
      }
  }
  if (raw.backdrop != null) {
    if (isBackdropName(raw.backdrop)) skin.backdrop = raw.backdrop;
    else errors.push('Подложка: фото JPEG из папки скина');
  }
  if (raw.font != null) {
    if (isFont(raw.font)) skin.font = raw.font;
    else errors.push('Шрифт не из списка');
  }
  const effects: unknown[] = Array.isArray(raw.effects) ? raw.effects : [];
  if (effects.length > 2) errors.push('Эффектов больше двух');
  for (const effect of effects.slice(0, 2)) {
    const {
      type,
      shape,
      count,
      speed,
      size,
      wind,
      colors: list,
    }: Record<string, unknown> = isRecord(effect) ? effect : {};
    const colors: unknown[] = Array.isArray(list) ? list : [];
    if (
      oneOf(EFFECT_TYPES, type) &&
      oneOf(SHAPES, shape) &&
      num(count, 1, 80) &&
      num(speed, 0.2, 3) &&
      num(size, 4, 40) &&
      (wind == null || num(wind, -1, 1)) &&
      colors.length >= 1 &&
      colors.length <= 4 &&
      colors.every(isColor)
    )
      skin.effects.push({ type, shape, count: Math.round(count), speed, size, wind: wind ?? 0, colors });
    else errors.push('Неверный эффект');
  }
  for (const [fg, bg] of READABLE) {
    const a = skin.tokens[fg],
      b = skin.tokens[bg];
    if (a && b && a.length <= 7 && b.length <= 7 && contrast(a, b) < 3) errors.push(`Не читается: ${fg} на ${bg}`);
  }
  return errors.length ? { ok: false, skin: null, errors } : { ok: true, skin, errors };
}
