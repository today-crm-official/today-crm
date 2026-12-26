import type { ChatTarget } from './chat-open.ts';
import type { CurrentUser } from './types/api.ts';
// today CRM: окно чата в главном наборе. Здесь только приём openChat (src/chat-open.ts): само окно,
// плашки и их состояние — ленивый кусок src/ChatRoot.tsx. Он грузится при первом открытии чата или сразу, если
// в браузере сохранены свёрнутые плашки. Стили плашек и значка канала — src/chat-dock.css, главный набор
import React, { useEffect, useState } from 'react';
import { OPEN_CHAT_EVENT, chatInbox } from './chat-open.ts';
import { ChatRoot } from './screens.tsx';
import './chat-dock.css';

// плашки с прошлого раза (ключ — src/chat-store.ts)
const hasDock = (): boolean => {
  try {
    return JSON.parse(localStorage.getItem('today-crm:chat') || '{}').dock?.length > 0;
  } catch {
    return false;
  }
};

type Props = {
  auth: CurrentUser;
  phone?: boolean;
  quickOpen?: boolean;
  onOpenDeal: (id: number) => void;
  onError: (error: unknown) => void;
  onOpenChange: (open: boolean) => void;
};

export default function ChatDock(props: Props) {
  const [on, setOn] = useState(hasDock);
  useEffect(() => {
    const listen = (event: Event) => {
      if (!chatInbox.ready) chatInbox.queue.push((event as CustomEvent<ChatTarget>).detail || {});
      setOn(true);
    };
    window.addEventListener(OPEN_CHAT_EVENT, listen);
    return () => window.removeEventListener(OPEN_CHAT_EVENT, listen);
  }, []);
  return (
    on && (
      <React.Suspense fallback={null}>
        <ChatRoot {...props} />
      </React.Suspense>
    )
  );
}
