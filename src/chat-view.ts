import type { Communication } from './types/api.ts';
// today CRM: расчёты окна чата без React: разделитель «N новых», подпись вкладки, какие сообщения держать
// в разметке длинной истории. Модуль ленивый (его берёт только src/ChatWindow.tsx); «ждёт ответа» карточки воронки —
// в главном наборе, src/chat-wait.ts

type Message = Pick<Communication, 'id' | 'direction' | 'seen_at'>;

type Conversation = { contact_name?: string | null; peer?: string | null };
type Viewport = { scrollTop: number; viewHeight: number; buffer?: number; estimate?: number };

// первое новое входящее (окно открывается на разделителе «N новых» над ним) и их число
export function unseenStart(rows: readonly Message[]) {
  const unseen = rows.filter(row => row.direction === 'incoming' && !row.seen_at);
  return unseen.length ? { id: unseen[0].id, count: unseen.length } : null;
}

// подпись вкладки: имя контакта (первое слово), иначе собеседник, иначе канал
export const tabName = (conversation: Conversation, fallback = ''): string =>
  String(conversation.contact_name || '').split(/\s+/)[0] || conversation.peer || fallback;

// длинная история (больше VIRTUAL_FROM загруженных): в разметке только видимые и запас сверху и снизу. heights —
// высоты по номеру (измеренные), estimate — для ещё не показанных. Ответ: { start, end, top, bottom } — индексы
// [start, end) и высота пустого места над и под ними
export const VIRTUAL_FROM = 200;
export function virtualRange(
  ids: readonly number[],
  heights: ReadonlyMap<number, number>,
  { scrollTop, viewHeight, buffer = 600, estimate = 64 }: Viewport,
) {
  const height = (id: number) => heights.get(id) ?? estimate;
  const from = Math.max(0, scrollTop - buffer),
    to = scrollTop + viewHeight + buffer;
  let y = 0,
    start = 0;
  while (start < ids.length && y + height(ids[start]) <= from) y += height(ids[start++]);
  const top = y;
  let end = start;
  while (end < ids.length && y < to) y += height(ids[end++]);
  let bottom = 0;
  for (let i = end; i < ids.length; i++) bottom += height(ids[i]);
  return { start, end, top, bottom };
}
