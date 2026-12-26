// today CRM: плашки свёрнутых переписок справа внизу, часть ленивого
// куска src/ChatRoot.tsx. Плашка: инициалы, имя · сделка, канал и последнее сообщение («Вы: …»),
// счётчик новых, «×». Щелчок — окно снова. Счётчики обновляются при показе и по событиям переписки (ждущий запрос,
// src/comms-live.ts). Стили — src/chat-dock.css (главный набор)
import type { DockItem } from './chat-store.ts';
import type { Conversation, DealConversations } from './types/api.ts';
import { useEffect } from 'react';
import { t } from './i18n.ts';
import { api } from './api.ts';
import { quiet } from './quiet.ts';
import { chatStore } from './chat-store.ts';
import { onCommsEvents } from './comms-live.ts';
import { Close } from './icons.tsx';
import ChatBrand from './ChatBrand.tsx';

const initials = (name: string) =>
  String(name || '')
    .split(/\s+/)
    .filter(Boolean)
    .slice(0, 2)
    .map(word => word[0].toUpperCase())
    .join('') || '…';

// разговор плашки в ответе GET /deals/:id/conversations
const findConversation = (list: Conversation[], item: DockItem) =>
  list.find(conv =>
    item.thread ? conv.thread === item.thread : conv.contact_id === item.contact_id && conv.channel === item.channel,
  );

async function refreshDocked(items: DockItem[]) {
  for (const item of items) {
    try {
      const info = await api<DealConversations>(`/deals/${item.deal_id}/conversations`);
      const conv = findConversation(info.conversations, item);
      chatStore.updateDock(item.key, {
        deal_name: info.deal?.name || item.deal_name,
        ...(conv
          ? {
              title: conv.contact_name || conv.peer || item.title,
              last_text: conv.last_text || '',
              last_direction: conv.last_direction || '',
              unseen: conv.unseen || 0,
            }
          : {}),
      });
    } catch (error) {
      // сделку закрыли от сотрудника или удалили — плашка больше не нужна
      if ((error as { status?: number } | null)?.status === 404) chatStore.dismiss(item.key);
    }
  }
}

export default function ChatPlaques({ dock, beside }: { dock: DockItem[]; beside: boolean }) {
  // счётчики плашек: при показе и по событиям переписки их сделок
  const dockKeys = dock.map(item => item.key).join(',');
  useEffect(() => {
    if (!dockKeys) return undefined;
    refreshDocked(chatStore.get().dock).catch(quiet('плашки чата'));
    return onCommsEvents(({ reset, events }) => {
      const dock = chatStore.get().dock;
      const deals = new Set(events.map(event => Number(event.deal_id)));
      const touched = reset ? dock : dock.filter(item => deals.has(Number(item.deal_id)));
      if (touched.length) refreshDocked(touched).catch(quiet('плашки чата'));
    });
  }, [dockKeys]);

  return (
    <ul className={'chat-dock' + (beside ? ' is-beside' : '')} aria-label={t('Свёрнутые переписки')}>
      {dock.map(item => (
        <li key={item.key} className="chat-plaque">
          <button
            type="button"
            className="chat-plaque-open"
            onClick={() => chatStore.open(item)}
            aria-label={t('Открыть переписку: {0}', { 0: item.title || item.deal_name })}
          >
            <span className="chat-avatar" aria-hidden="true">
              {initials(item.title)}
            </span>
            <span className="chat-plaque-text">
              <span className="chat-plaque-title">
                <b>{item.title || t('Переписка')}</b>
                {item.deal_name ? ` · ${item.deal_name}` : ''}
              </span>
              <span className="chat-plaque-last">
                <ChatBrand channel={item.channel} />
                <span>
                  {item.last_direction === 'outgoing' && item.last_text ? t('Вы: ') : ''}
                  {item.last_text || t('Новая переписка')}
                </span>
              </span>
            </span>
            {item.unseen > 0 && <span className="chat-plaque-count">{item.unseen}</span>}
          </button>
          <button
            type="button"
            className="btn btn-ghost btn-icon btn-sm"
            aria-label={t('Закрыть плашку')}
            title={t('Закрыть')}
            onClick={() => chatStore.dismiss(item.key)}
          >
            <Close size="sm" />
          </button>
        </li>
      ))}
    </ul>
  );
}
