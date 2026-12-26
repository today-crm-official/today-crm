// Окно чата открывается отсюда: «Открыть чат» в шапке окна переписки, значки мессенджеров у контакта, «Написать»
// в быстром окне и на телефоне, плашка «ждёт ответа» на карточке воронки. Окно (src/ChatDock.tsx) слушает
// событие today-crm:open-chat на window: лента и карточки зовут только openChat и не знают, как устроено окно.
// thread — ключ разговора из строки ленты (окно откроется на нём); без него — разговор контакта в канале, новая
// переписка или самый свежий разговор сделки. back: 'quick' — окно встало на место быстрого окна («← Быстрое окно»)
export const OPEN_CHAT_EVENT = 'today-crm:open-chat';

export type ChatTarget = {
  deal_id?: number | null;
  contact_id?: number | null;
  channel?: string | null;
  thread?: string | null;
  back?: 'quick' | null;
  reply?: { id: number; all: boolean } | null;
};

// reply: { id, all } — «Ответить» и «Ответить всем» у письма в ленте: окно откроется с полем ответа на это письмо
export function openChat({
  deal_id = null,
  contact_id = null,
  channel = null,
  thread = null,
  back = null,
  reply = null,
}: ChatTarget = {}) {
  window.dispatchEvent(
    new CustomEvent(OPEN_CHAT_EVENT, { detail: { deal_id, contact_id, channel, thread, back, reply } }),
  );
}

// окно ещё грузится (src/ChatDock.tsx): разговоры ждут в очереди, src/ChatRoot.tsx забирает их при показе
export const chatInbox: { ready: boolean; queue: ChatTarget[] } = { ready: false, queue: [] };
