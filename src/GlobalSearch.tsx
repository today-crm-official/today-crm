// today CRM: общий поиск — окно по горячей клавише и по «Поиску» в меню. Ищет сделки, контакты и компании
// по названиям, телефонам, почте и связанным записям; стрелки выбирают, Enter открывает, ⌘/Ctrl+Enter — в новой
// вкладке. Из раздела (section) Enter без выбора ищет в самом разделе.
import type { KeyboardEvent, CSSProperties } from 'react';
import type { SearchItem, SearchResults, EntityKind, Records } from './types/api.ts';
import type { Api } from './api.ts';
import { useEffect, useEffectEvent, useMemo, useRef, useState } from 'react';
import { money } from './money.ts';
import { t } from './i18n.ts';
import { pathForDeal, pathForEntity } from './route.ts';
import { Company, Board, Search, Contact, Close } from './icons.tsx';
import './global-search.css';

type Props = {
  api: Api;
  initialQuery?: string;
  section?: string | null;
  anchor?: Pick<DOMRect, 'left' | 'top' | 'width'> | null;
  onSectionSearch: (query: string) => void;
  onClose: () => void;
  onOpenDeal: (id: number) => void;
  onOpenEntity: (kind: keyof Records, id: number) => void;
  onError: (error: unknown) => void;
};
type Target = { kind: EntityKind; id: number };
type Group = {
  key: keyof SearchResults['totals'];
  kind: EntityKind;
  title: () => string;
  Icon: typeof Board;
  sub: (row: SearchItem) => string;
};

const MIN_QUERY = 2;
const PAUSE_MS = 180;
const NOTHING: Omit<SearchResults, 'totals'> = { deals: [], contacts: [], companies: [] };
const joined = (parts: (string | null | undefined)[]) => parts.filter(Boolean).join(' · ');
// группы выдачи: ключ в ответе сервера, вид записи, заголовок, значок, вторая строка
const GROUPS: Group[] = [
  {
    key: 'deals',
    kind: 'deal',
    title: () => t('Сделки'),
    Icon: Board,
    sub: d => joined([d.contact_name || d.company_name, d.pipeline_name, d.stage_name]),
  },
  {
    key: 'contacts',
    kind: 'contact',
    title: () => t('Контакты'),
    Icon: Contact,
    sub: c => joined([c.company_name, c.position, c.phone || c.email]),
  },
  {
    key: 'companies',
    kind: 'company',
    title: () => t('Компании'),
    Icon: Company,
    sub: c => c.phone || c.email || c.website || t('Компания'),
  },
];

// поиск с паузой после набора; короче MIN_QUERY символов — не ищем
function useSearch(api: Api, query: string, onError: Props['onError']) {
  const [found, setFound] = useState(NOTHING),
    [loading, setLoading] = useState(false);
  const failed = useEffectEvent((error: unknown) => onError(error));
  useEffect(() => {
    const text = query.trim();
    setFound(NOTHING);
    setLoading(text.length >= MIN_QUERY);
    if (text.length < MIN_QUERY) return undefined;
    let stale = false;
    const ifFresh =
      <T,>(fn: (value: T) => void) =>
      (value: T) => {
        if (!stale) fn(value);
      };
    const timer = window.setTimeout(() => {
      api<SearchResults>(`/search?q=${encodeURIComponent(text)}`)
        .then(ifFresh(setFound))
        .catch(ifFresh(failed))
        .finally(ifFresh<void>(() => setLoading(false)));
    }, PAUSE_MS);
    return () => {
      stale = true;
      window.clearTimeout(timer);
    };
  }, [api, query]);
  return { found, loading };
}

export default function GlobalSearch({
  api,
  initialQuery = '',
  section = null,
  anchor,
  onSectionSearch,
  onClose,
  onOpenDeal,
  onOpenEntity,
  onError,
}: Props) {
  const first = section ? -1 : 0; // из раздела ничего не выбрано: Enter ищет в разделе
  const [query, setQuery] = useState(initialQuery),
    [active, setActive] = useState(first);
  const { found, loading } = useSearch(api, query, onError);
  const inputRef = useRef<HTMLInputElement>(null);
  useEffect(() => inputRef.current?.focus(), []);
  useEffect(() => setActive(first), [query, first]);

  // все найденные записи подряд, с видом и порядковым номером для выбора стрелками
  const items = useMemo(
    () => GROUPS.flatMap(group => (found[group.key] || []).map(record => ({ ...record, kind: group.kind }))),
    [found],
  );
  function open(item: Target) {
    onClose();
    if (item.kind !== 'deal') return onOpenEntity(item.kind, item.id);
    return onOpenDeal(item.id);
  }
  function openInNewTab(item: Target) {
    const url = item.kind === 'deal' ? pathForDeal(item.id) : pathForEntity(item.kind, item.id);
    window.open(url, '_blank', 'noopener');
    onClose();
  }
  const keys: Record<string, (event: KeyboardEvent<HTMLInputElement>) => void> = {
    Escape: () => onClose(),
    ArrowDown: () => setActive(index => Math.min(index + 1, items.length - 1)),
    ArrowUp: () => setActive(index => Math.max(index - 1, first)),
    Enter: event => {
      const item = items[active];
      if (!(active >= 0 && item)) {
        if (section) onSectionSearch(query);
        return;
      }
      const newTab = event.ctrlKey || event.metaKey;
      (newTab ? openInNewTab : open)(item);
    },
  };
  function onKeyDown(event: KeyboardEvent<HTMLInputElement>) {
    const handler = keys[event.key];
    if (!handler) return;
    if (event.key !== 'Escape') event.preventDefault();
    handler(event);
  }

  const short = query.trim().length < MIN_QUERY;
  let position = 0;
  const groups = GROUPS.map(group => {
    const records: SearchItem[] = found[group.key] || [];
    const start = position;
    position += records.length;
    return { ...group, records, start };
  }).filter(group => group.records.length);
  const place = anchor && {
    '--search-left': anchor.left + 'px',
    '--search-top': anchor.top + 'px',
    '--search-width': anchor.width + 'px',
  };
  return (
    <>
      <button
        className={'global-search-scrim' + (anchor ? ' inline' : '')}
        aria-label={t('Закрыть общий поиск')}
        onPointerDown={onClose}
      />
      <section
        className={'global-search-panel' + (anchor ? ' inline' : '')}
        style={(place || undefined) as CSSProperties | undefined}
        role="dialog"
        aria-modal="true"
        aria-label={t('Общий поиск')}
      >
        <header>
          <Search size="md" />
          <input
            ref={inputRef}
            aria-label={t('Поиск по CRM')}
            placeholder={t('Найти сделку, контакт или компанию')}
            value={query}
            onChange={event => setQuery(event.target.value)}
            onKeyDown={onKeyDown}
          />
          <button aria-label={t('Закрыть')} onClick={onClose}>
            <Close size="md" />
          </button>
        </header>
        <div className="global-search-results">
          {short && (
            <p className="global-search-hint">
              {t('Введите минимум два символа. Поиск работает по названиям, контактным данным и связанным сделкам.')}
            </p>
          )}
          {!short && loading && <p className="global-search-hint">{t('Ищем…')}</p>}
          {!short && !loading && !items.length && <p className="global-search-hint">{t('Ничего не найдено')}</p>}
          {!short && !loading && items.length > 0 && found.fuzzy && (
            <p className="global-search-hint">{t('Точных совпадений нет, похожие:')}</p>
          )}
          {!short &&
            !loading &&
            groups.map(({ key, kind, title, Icon, sub, records, start }) => (
              <div className="global-search-group" key={key}>
                <h3>
                  {title()} <span>{records.length}</span>
                </h3>
                {records.map((record, index) => (
                  <button
                    key={key + record.id}
                    className={active === start + index ? 'selected' : ''}
                    onMouseEnter={() => setActive(start + index)}
                    onClick={() => open({ ...record, kind })}
                  >
                    <Icon size="md" />
                    <span>
                      <strong>{record.name}</strong>
                      <small>{sub(record)}</small>
                    </span>
                    {kind === 'deal' && <em>{money(record.price)}</em>}
                  </button>
                ))}
              </div>
            ))}
        </div>
        <footer>
          {t('↑ ↓ выбрать')} <span>{section ? t('Enter искать в разделе') : t('Enter открыть')}</span>
          <span>{t('⌘/Ctrl+Enter новая вкладка')}</span>
          <span>{t('Esc закрыть')}</span>
        </footer>
      </section>
    </>
  );
}
