// today CRM: звонки и переписка из подключений на экране. Здесь только расчёты
// без React: какие записи ленты собираются в окно переписки, подписи звонков, время, галочки. Вёрстка —
// src/CommsCall.tsx и src/CommsThread.tsx. Сторож — tests/comms-view.test.js
import type { Communication } from './types/api.ts';
import { parseStamp } from './deal-feed.ts';
import { t, intlLocale } from './i18n.ts';
import { channelBrand, channelName } from './channel-brand.ts';

type CommsRow = { kind?: string; source?: string; channel?: string | null } | null | undefined;
type Thread = { thread?: string; channel?: string | null; peer?: string } & Partial<
  Pick<Communication, 'integration_id' | 'contact_id'>
>;
type Message = { type: 'communication'; id: number } & Thread;
type ConversationEntry<T> = { type: 'conversation'; id: number; key: string; items: T[]; sort_at: string };
type Seconds = string | number | null | undefined;

// названия каналов, если подключение их не назвало (в /api/me — comms.channels с названиями)
const CHANNEL_TITLES: Partial<Record<string, string>> = {
  whatsapp: 'WhatsApp',
  telegram: 'Telegram',
  max: 'MAX',
  vk: 'VK',
  viber: 'Viber',
  sms: 'SMS',
};
// название канала: каким его назвало подключение (аккаунт мессенджера), иначе по мессенджеру, иначе сам код
export const channelTitle = (code: string | null | undefined) => {
  if (!code) return '';
  if (code === 'email') return t('Почта');
  return channelName(code) || CHANNEL_TITLES[code] || CHANNEL_TITLES[channelBrand(code) || ''] || code;
};
// значок канала: фирменные — у WhatsApp и Telegram, у остальных общий
export const BRANDED = new Set(['whatsapp', 'telegram']);

// запись пришла через подключение: звонок сервиса или сообщение мессенджера (записанное руками остаётся прежней строкой)
export const isServiceCall = (row: CommsRow) => row?.kind === 'call' && row.source === 'integration';
export const isServiceMessage = (row: CommsRow) =>
  row?.kind === 'message' && row.source === 'integration' && !!row.channel;

// у записи есть значок канала (колонка даты, начало строки на телефоне)
export const hasCommsIcon = (item: ({ type: string } & NonNullable<CommsRow>) | null | undefined) =>
  item?.type === 'conversation' ||
  (item?.type === 'communication' &&
    item.source === 'integration' &&
    (isServiceCall(item) || isServiceMessage(item) || item.kind === 'email'));

// разговор: одно подключение, один канал, один собеседник — непрозрачный ключ сервера thread (номер или ник
// сотруднику может прийти как «скрыто»); без ключа — по показанным полям
export const threadKey = (row: Thread) =>
  row.thread ||
  `${row.integration_id ?? ''}|${row.channel}|${row.contact_id ? 'c' + row.contact_id : 'p' + (row.peer || '')}`;

// пропущенный: входящий без ответа; у исходящего — «без ответа»
const UNANSWERED = new Set(['missed', 'busy', 'failed']);
export const callMissed = (row: Partial<Pick<Communication, 'status'>> | null | undefined) =>
  UNANSWERED.has(row?.status || '');
export function callTitle(row: Pick<Communication, 'direction' | 'status'>) {
  if (row.direction === 'incoming') return callMissed(row) ? t('Пропущенный звонок') : t('Входящий звонок');
  return callMissed(row) ? t('Исходящий без ответа') : t('Исходящий звонок');
}
// значок направления: класс для колонки даты и строки звонка
export const callIcon = (row: Pick<Communication, 'direction' | 'status'>) =>
  callMissed(row) ? 'missed' : row.direction === 'incoming' ? 'in' : 'out';

// длительность словами: «2 мин 37 с», «45 с», «1 ч 5 мин»
export function durationText(sec: Seconds) {
  const s = Math.max(0, Math.round(Number(sec) || 0));
  const h = Math.floor(s / 3600),
    m = Math.floor((s % 3600) / 60),
    r = s % 60;
  if (h) return m ? t('{0} ч {1} мин', { 0: h, 1: m }) : t('{0} ч', { 0: h });
  if (m) return r ? t('{0} мин {1} с', { 0: m, 1: r }) : t('{0} мин', { 0: m });
  return t('{0} с', { 0: r });
}
// часы плеера: «2:37», «1:02:05»
export function clockText(sec: Seconds) {
  const s = Math.max(0, Math.floor(Number(sec) || 0));
  const h = Math.floor(s / 3600),
    m = Math.floor((s % 3600) / 60),
    r = String(s % 60).padStart(2, '0');
  return h ? `${h}:${String(m).padStart(2, '0')}:${r}` : `${m}:${r}`;
}
// время записи «10:05» и день «05.12» — по часам браузера
export const timeOf = (stamp: string | null | undefined) =>
  parseStamp(stamp)?.toLocaleTimeString(intlLocale(), { hour: '2-digit', minute: '2-digit' }) || '';
export const dayOf = (stamp: string | null | undefined) => parseStamp(stamp)?.toDateString() || '';
export function dayLabel(stamp: string | null | undefined, now = new Date()) {
  const date = parseStamp(stamp);
  if (!date) return '';
  if (date.toDateString() === now.toDateString()) return t('Сегодня');
  const yesterday = new Date(now);
  yesterday.setDate(now.getDate() - 1);
  if (date.toDateString() === yesterday.toDateString()) return t('Вчера');
  return date.toLocaleDateString(intlLocale(), { day: '2-digit', month: '2-digit' });
}

// галочки исходящего: слово — в подсказке (образец — Telegram)
type Tick = 'pending' | 'sent' | 'delivered' | 'read' | 'failed';
const TICKS: Record<Tick, () => [title: string, mark: string]> = {
  pending: () => [t('Отправляется'), '✓'],
  sent: () => [t('Отправлено'), '✓'],
  delivered: () => [t('Доставлено'), '✓✓'],
  read: () => [t('Прочитано'), '✓✓'],
  failed: () => [t('Не доставлено'), '!'],
};
const isTick = (status: string): status is Tick => Object.hasOwn(TICKS, status);
export function tickOf(status: string | null | undefined) {
  const known = status && isTick(status) ? status : 'sent';
  const [title, mark] = TICKS[known]();
  return { title, mark, status: known };
}

// лента по порядку (старые сверху) → сообщения одного разговора, идущие подряд среди звонков и переписки, собраны
// в одну запись { type: 'conversation', id, items, sort_at, key }. Изменения, задачи и примечания между ними разговор
// не рвут: окно стоит в ленте на месте последнего сообщения, внутри — свои даты. Рвёт его другая переписка или звонок
const isMessage = <T extends { type: string }>(item: T): item is T & Message => item.type === 'communication';
export function groupConversations<T extends { type: string; sort_at: string }>(timeline: T[]) {
  type Entry = ConversationEntry<T & Message>;
  const out: (T | Entry)[] = [];
  let open: { item: Entry; key: string } | null = null; // окно, в которое ещё могут лечь сообщения
  for (const item of timeline) {
    if (!isMessage(item)) {
      out.push(item);
      continue;
    }
    if (!isServiceMessage(item)) {
      open = null;
      out.push(item);
      continue;
    }
    const key = threadKey(item);
    if (open && open.key === key) {
      const index = out.indexOf(open.item);
      const next: Entry = { ...open.item, items: [...open.item.items, item], sort_at: item.sort_at };
      out.splice(index, 1);
      out.push(next);
      open = { item: next, key };
      continue;
    }
    const conversation: Entry = { type: 'conversation', id: item.id, key, items: [item], sort_at: item.sort_at };
    out.push(conversation);
    open = { item: conversation, key };
  }
  return out;
}

// сколько сообщений окна выше видимых последних: «↑ ещё N раньше», не больше «99+» (план, «Нагрузка и скорость», п. 1)
export const WINDOW_LAST = 5;
export const earlierCount = (total: number) => {
  const n = Math.max(0, total - WINDOW_LAST);
  return n > 99 ? '99+' : n ? String(n) : '';
};

// одна строка «последнее» для быстрого окна: самый свежий звонок или сообщение из подключения
export const lastTouch = (rows: Communication[] | null | undefined) =>
  (rows || []).filter(row => isServiceCall(row) || isServiceMessage(row)).sort((a, b) => b.id - a.id)[0] || null;

// новые входящие сообщения по «контакт|канал»: счётчик на значке канала у телефона контакта
export function unseenByContact(rows: Communication[] | null | undefined) {
  const out = new Map<string, number>();
  for (const row of rows || [])
    if (
      (isServiceMessage(row) || (row?.kind === 'email' && row.source === 'integration')) &&
      row.direction === 'incoming' &&
      !row.seen_at &&
      row.contact_id
    ) {
      const key = `${row.contact_id}|${row.channel}`;
      out.set(key, (out.get(key) || 0) + 1);
    }
  return out;
}
