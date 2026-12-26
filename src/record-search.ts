import type { ListPage, Records } from './types/api.ts';
// today CRM: поиск контактов и компаний по всей базе на сервере, постранично.
// В браузер больше не грузится «весь список»: на десятках тысяч записей он не помещался, и сервер отдавал 500 последних.
import { intlLocale } from './i18n.ts';
import { useEffect, useEffectEvent, useRef, useState } from 'react';
import { apiPage } from './api.ts';

export const RECORD_PAGE = 30;
export const recordPaths = { contact: '/contacts', company: '/companies' };
export const formatCount = (n: number) => new Intl.NumberFormat(intlLocale()).format(n);

// active — искать ли сейчас (меню открыто); пустой запрос — последние записи
export function useRecordSearch<K extends keyof Records>(kind: K, query: string, active = true) {
  const [result, setResult] = useState<ListPage<Records[K]>>({ items: [], total: 0, next: null }),
    [loading, setLoading] = useState(false),
    [error, setError] = useState(''),
    seq = useRef(0);
  const load = async (q: string, offset = 0) => {
    const mine = ++seq.current;
    setLoading(true);
    setError('');
    try {
      const text = q.trim();
      const page = await apiPage<Records[K]>(
        `${recordPaths[kind]}?limit=${RECORD_PAGE}&offset=${offset}${text ? '&q=' + encodeURIComponent(text) : ''}`,
      );
      if (mine !== seq.current) return;
      setResult(prev => (offset ? { ...page, items: [...prev.items, ...page.items] } : page));
    } catch (e) {
      if (mine === seq.current) setError((e as Error).message);
    } finally {
      if (mine === seq.current) setLoading(false);
    }
  };
  const search = useEffectEvent((q: string) => load(q));
  useEffect(() => {
    if (!active) {
      seq.current++;
      return;
    }
    const timer = setTimeout(() => search(query), query ? 200 : 0);
    return () => clearTimeout(timer);
  }, [active, query]);
  return { ...result, loading, error, more: () => result.next != null && load(query, result.next) };
}
