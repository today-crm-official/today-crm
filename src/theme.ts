// today CRM: тема оформления: светлая, тёмная графитовая и «Авто» — как в системе,
// следит за её сменой. Выбор хранится у сотрудника на сервере (телефон берёт тот же выбор, что компьютер)
// и копией в браузере (localStorage) — до первой отрисовки тему ставит по копии public/theme-boot.js. По умолчанию «Авто».
// Цвета тёмной темы — в src/tokens.css под :root[data-theme='graphite'].
import { quiet } from './quiet.ts';
import { api } from './api.ts';
import { t } from './i18n.ts';
import { readLocal, removeLocal, writeLocal } from './storage.ts';
import { useSyncExternalStore } from 'react';

const KEY = 'today-crm-theme';
type Theme = 'graphite' | 'light' | 'auto';
export const THEMES: [Theme, string][] = [
  ['graphite', t('Тёмная')],
  ['light', t('Светлая')],
  ['auto', t('Авто')],
];
// щелчок по кнопке в меню: тёмная → светлая → авто → тёмная
export const nextTheme = (theme: Theme) => THEMES[(THEMES.findIndex(([k]) => k === theme) + 1) % THEMES.length][0];
export const themeLabel = (theme: Theme) => (THEMES.find(([k]) => k === theme) || THEMES[2])[1];

const listeners = new Set<() => void>();
const notify = () => listeners.forEach(fn => fn());
const media =
  typeof window !== 'undefined' && window.matchMedia ? window.matchMedia('(prefers-color-scheme: dark)') : null;

const stored = (): Theme => {
  const value = readLocal(KEY);
  return value === 'graphite' || value === 'light' ? value : 'auto';
};
let current: Theme = typeof window === 'undefined' ? 'auto' : stored();

// скин на экране задаёт свою базу — светлую или тёмную — поверх выбора темы
export function applyTheme() {
  const base = document.documentElement.dataset.skinBase;
  const dark = base ? base === 'dark' : current === 'graphite' || (current === 'auto' && !!media?.matches);
  if (dark) document.documentElement.dataset.theme = 'graphite';
  else delete document.documentElement.dataset.theme;
}

let signedIn = false;
const saveToServer = () =>
  api<{ theme: Theme }>('/me/theme', { method: 'PUT', body: { theme: current } }).catch(quiet('сохранение темы'));

export function setTheme(theme: string, { save = true } = {}) {
  current = theme === 'graphite' || theme === 'light' ? theme : 'auto';
  if (current === 'auto') removeLocal(KEY);
  else writeLocal(KEY, current);
  applyTheme();
  notify();
  if (save && signedIn) saveToServer();
}

// после входа: выбор с сервера главнее копии в браузере; на сервере пусто (человек выбирал только в браузере) — отправляем туда выбор этого браузера, «Авто» тоже
export function adoptTheme(serverTheme: string) {
  signedIn = true;
  if (!serverTheme) saveToServer();
  else if (serverTheme !== current) setTheme(serverTheme, { save: false });
}

// «Авто»: система сменила тему (вечером, по расписанию) — меняем и мы
media?.addEventListener?.('change', () => {
  if (current === 'auto') {
    applyTheme();
    notify();
  }
});

const subscribe = (fn: () => void) => {
  listeners.add(fn);
  return () => listeners.delete(fn);
};
// выбор человека: 'graphite' | 'light' | 'auto'
export const useTheme = () => useSyncExternalStore(subscribe, () => current);
