import type { RefObject } from 'react';
import { useEffect, useRef } from 'react';
import { api } from './api.ts';

// Простая загрузка списка, фоновая вкладка и скрытая карточка заявки не означают прочтение.
// Повторный ответ не должен гасить счётчик у более свежей строки того же разговора.
type Receipt = { place: string; thread: string; through: number };
export function useInboxSeen(
  body: RefObject<Element | null>,
  place: string | null | undefined,
  thread: string | undefined,
  through: number,
  onSeen?: (place: string, thread: string, through: number) => void,
) {
  const confirmed = useRef<Receipt | null>(null);
  useEffect(() => {
    if (!place || !thread || !through || !body.current || import.meta.env.VITE_PUBLIC_DEMO === '1') return;
    let visible = false,
      disposed = false,
      pending = false,
      timer: number | undefined;
    const mark = async () => {
      if (disposed || pending || !visible || document.visibilityState !== 'visible') return;
      if (
        confirmed.current?.place === place &&
        confirmed.current.thread === thread &&
        confirmed.current.through >= through
      ) {
        onSeen?.(place, thread, through);
        return;
      }
      pending = true;
      try {
        await api<{ ok: true; seen: number }>(place + '/conversations/' + encodeURIComponent(thread) + '/seen', {
          method: 'POST',
          body: { through_id: through },
        });
        if (disposed) return;
        confirmed.current = { place, thread, through };
        onSeen?.(place, thread, through);
      } catch {
        // Если заявка уже принята или пропала связь, счётчик остаётся до обновления или следующего открытия.
      } finally {
        pending = false;
      }
    };
    const schedule = () => {
      clearTimeout(timer);
      if (visible && document.visibilityState === 'visible') timer = setTimeout(mark, 150);
    };
    const observer = new IntersectionObserver(entries => {
      visible = entries.at(-1)!.isIntersecting;
      schedule();
    });
    observer.observe(body.current);
    document.addEventListener('visibilitychange', schedule);
    return () => {
      disposed = true;
      clearTimeout(timer);
      observer.disconnect();
      document.removeEventListener('visibilitychange', schedule);
    };
  }, [body, place, thread, through, onSeen]);
}
