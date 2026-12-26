import type { CSSProperties } from 'react';
import type { Api } from './api.ts';
// today CRM: цвета тегов в браузере. Загружаются один раз после входа (main.tsx), меняются
// из палитры в карточке сделки и в «Управлении тегами». Тег показывается с цветной полоской слева (вариант В);
// серый цвет — «неактуальный», тег приглушён.
import { useSyncExternalStore } from 'react';
import { isMutedColor } from './color-palette.ts';

type TagColors = Record<string, string>;
let colors: TagColors = {};
const listeners = new Set<() => void>();
const emit = () => listeners.forEach(fn => fn());
export const tagKey = (tag: string) =>
  String(tag || '')
    .trim()
    .toLocaleLowerCase('ru-RU');

export async function loadTagColors(api: Api) {
  try {
    colors = (await api<TagColors>('/tag-colors')) || {};
    emit();
  } catch {
    // без цветов теги просто белые
  }
}
// новый цвет виден сразу; сервер не сохранил — прежние цвета возвращаются, ошибка уходит вызвавшему
export async function saveTagColor(api: Api, tag: string, color: string | null) {
  const before = colors;
  colors = { ...colors };
  if (color) colors[tagKey(tag)] = color;
  else delete colors[tagKey(tag)];
  emit();
  try {
    colors = (await api<TagColors>('/tag-colors', { method: 'PUT', body: { tag, color: color || '' } })) || colors;
  } catch (error) {
    colors = before;
    throw error;
  } finally {
    emit();
  }
}
const subscribe = (fn: () => void) => {
  listeners.add(fn);
  return () => listeners.delete(fn);
};
export const useTagColors = () => useSyncExternalStore(subscribe, () => colors);
// класс и стиль тега: полоска цвета слева, серый — приглушённый
export const tagLook = (map: TagColors, tag: string) => {
  const color = map[tagKey(tag)];
  return color
    ? {
        className: ' has-color' + (isMutedColor(color) ? ' is-muted' : ''),
        style: { '--tag-color': color } as CSSProperties,
      }
    : { className: '', style: undefined };
};
