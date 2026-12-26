import type { Activity, Communication } from './types/api.ts';
// today CRM: история изменений карточки (сделка, контакт, компания) страницами. Карточка приносит последние
// изменения и общее число (activity_total, rust/crates/crm-core/src/deals/card.rs); более ранние лента дозагружает по кнопке
// до самого раннего загруженного. Всё, что уже было на экране, остаётся: новые события сдвигают первую страницу
// карточки, но промежутка в ленте от этого не появляется.
import { useMemo, useState } from 'react';
import { apiPage } from './api.ts';
import { commsOnScreen, commsWithPage, mergeById as merge } from './comms-feed.ts';

export const ACTIVITY_PAGE = 100;

// path — «/deals/12/activity»; activity и total — из карточки
export function useActivityFeed(path: string, activity: Activity[] = [], total = activity.length) {
  const [kept, setKept] = useState<{ path: string; items: Activity[] }>({ path, items: [] }),
    [busy, setBusy] = useState(false),
    [error, setError] = useState('');
  const items = useMemo<Activity[]>(
    () => merge(activity, kept.path === path ? kept.items : []),
    [activity, kept, path],
  );
  const left = Math.max(0, (Number(total) || 0) - items.length);
  const more = async () => {
    if (busy || !left || !items.length) return;
    setBusy(true);
    setError('');
    try {
      const page = await apiPage<Activity>(`${path}?before=${items[items.length - 1].id}&limit=${ACTIVITY_PAGE}`);
      setKept({ path, items: merge(items, page.items) });
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  };
  return { items, total: Math.max(Number(total) || 0, items.length), left, more, busy, error };
}

// переписка сделки страницами: карточка несёт последние 30 записей
// и курсор communications_before, более ранние — по кнопке страницами GET /deals/:id/communications?before=
// (rust/crates/crm-core/src/records/deal.rs). Число записей не считается: кнопка есть, пока сервер даёт курсор
export function useCommsFeed(dealId: number, communications: Communication[] = [], before: number | null = null) {
  const [kept, setKept] = useState<{ dealId: number; items: Communication[]; before: number | null | undefined }>({
      dealId,
      items: [],
      before: undefined,
    }),
    [busy, setBusy] = useState(false),
    [error, setError] = useState('');
  const mine = kept.dealId === dealId;
  const items = useMemo<Communication[]>(
    () => commsOnScreen(communications, mine ? kept.items : []),
    [communications, kept, mine],
  );
  const cursor = mine && kept.before !== undefined ? kept.before : before;
  const more = async () => {
    if (busy || !cursor) return;
    setBusy(true);
    setError('');
    try {
      const page = await apiPage<Communication>(`/deals/${dealId}/communications?before=${cursor}`);
      // вместе со страницей — всё, что на экране, и записи карточки: её окно сдвигается с новыми сообщениями
      setKept({ dealId, ...commsWithPage(items, page) });
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  };
  return { items, left: !!cursor, more, busy, error };
}
