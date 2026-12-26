// today CRM: «ждёт ответа N мин» на карточке воронки (окно чата). Отдельный маленький модуль: карточка
// в главном наборе, а остальные расчёты окна (src/chat-view.ts) грузятся вместе с окном
import { t } from './i18n.ts';

const MINUTE = 60_000;
// метка базы — UTC без пояса
const timeOf = (stamp: string | null): number => {
  if (!stamp) return NaN;
  const text = String(stamp);
  return new Date(text.includes('T') ? text : text.replace(' ', 'T') + 'Z').getTime();
};

// сколько клиент ждёт ответа: от самого раннего нового входящего — «4 мин», «2 ч», «3 дн»
export function waitText(oldest: string | null, now = Date.now()): string {
  const at = timeOf(oldest);
  if (!Number.isFinite(at)) return '';
  const minutes = Math.max(1, Math.floor((now - at) / MINUTE));
  if (minutes < 60) return t('{0} мин', { 0: minutes });
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return t('{0} ч', { 0: hours });
  return t('{0} дн', { 0: Math.floor(hours / 24) });
}
