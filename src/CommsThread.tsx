import type { Communication, Contact } from './types/api.ts';
type Person = Pick<Contact, 'id' | 'name'>;
type Props = {
  conversation: { items: Communication[] };
  dealId?: number | null;
  contacts?: Person[];
  rows?: Communication[];
  owner?: string | null;
  edit?: boolean;
  inbox?: boolean;
  markLead?: string | null;
  onSeen?: Parameters<typeof useInboxSeen>[4];
  expanded?: boolean;
  chat?: boolean;
  onChanged?: () => void;
  onError?: (e: unknown) => void;
  onOlder?: (() => void) | null;
};
// today CRM: окно переписки в ленте: сообщения одного разговора подряд — одно окно
// с рамкой и шапкой (канал, собеседник, номер или ник, «↑ ещё N раньше»). Внутри своя прокрутка, окно открыто
// на последних сообщениях, по дням — разделители. Пузыри по эталону Telegram: без рамки, время и галочки в конце
// текста. Ответа в ленте нет: «Открыть чат» зовёт окно чата (src/chat-open.ts)
import { Fragment, useLayoutEffect, useRef, useState } from 'react';
import { t } from './i18n.ts';
import { api } from './api.ts';
import { appPath } from './app-base.ts';
import { useInboxSeen } from './use-inbox-seen.ts';
import { useDismiss } from './use-dismiss.ts';
import { openChat } from './chat-open.ts';
import { channelTitle, dayLabel, dayOf, earlierCount, tickOf, timeOf } from './comms-view.ts';
import { ChannelIcon } from './CommsParts.tsx';
import AttachmentThumbs from './AttachmentThumbs.tsx';
import { Chat, Refresh } from './icons.tsx';
import './comms.css';

const QUOTE_CHARS = 80;
const isImage = (mime: string) => /^image\/(png|jpeg|gif|webp)$/.test(mime || '');

// файлы, которые прислал собеседник: лежат у сервиса, CRM отдаёт их своим маршрутом (картинки — уменьшенными)
function ServiceFiles({ row }: { row: Communication }) {
  const files = row.external_files || [];
  if (!files.length) return null;
  return (
    <span className="comms-files">
      {files.map(file => {
        const href = appPath(`/api/communications/${row.id}/files/${file.n}`);
        return (
          <a key={file.n} href={href} target="_blank" rel="noreferrer" className="comms-file">
            {isImage(file.mime) ? (
              <img src={`${href}/preview`} alt={file.name || ''} loading="lazy" />
            ) : (
              file.name || t('Файл')
            )}
          </a>
        );
      })}
    </span>
  );
}

// пузырь сообщения: окно переписки в ленте и окно чата (src/ChatWindow.tsx)
export function Bubble({
  row,
  quote,
  who,
  onRetry,
  retrying,
}: {
  row: Communication;
  quote?: { name: string; text: string } | null;
  who?: string | null;
  onRetry?: ((row: Communication) => void) | null;
  retrying?: boolean;
}) {
  const out = row.direction === 'outgoing';
  const failed = out && row.status === 'failed';
  const tick = out ? tickOf(row.status) : null;
  return (
    <>
      <div className={'comms-bubble ' + (out ? 'is-out' : 'is-in') + (failed ? ' is-failed' : '')}>
        {out && !row.user_id && row.subject === 'autoreply' && <span className="comms-who">{t('Автоответ')}</span>}
        {out && row.subject === 'mailing' && <span className="comms-who">{t('Рассылка')}</span>}
        {who && <span className="comms-who">{who}</span>}
        {quote && (
          <span className="comms-quote">
            <b>{quote.name}</b>
            <span>{quote.text}</span>
          </span>
        )}
        <span className="comms-text">{row.body}</span>
        <ServiceFiles row={row} />
        <AttachmentThumbs files={row.attachments || []} />
        <span className="comms-meta">
          {timeOf(row.created_at)}
          {tick && (
            <span className={'comms-tick is-' + tick.status} title={tick.title} aria-label={tick.title}>
              {tick.mark}
            </span>
          )}
        </span>
      </div>
      {failed && (
        <div className="comms-fail">
          <span>{t('не отправлено: {0}', { 0: row.error_text || t('ошибка сервиса') })}</span>
          {onRetry && (
            <button type="button" className="btn btn-sm" disabled={retrying} onClick={() => onRetry(row)}>
              <Refresh size="sm" /> {t('Повторить')}
            </button>
          )}
        </div>
      )}
    </>
  );
}

// conversation — запись ленты { items } (src/comms-view.ts, groupConversations). contacts — контакты сделки,
// rows — все записи ленты (для цитат), owner — имя ответственного: имя над пузырём — только у чужих исходящих.
// edit — «Повторить» и «Привязать к контакту» (deals.edit); inbox — окно в заявке «Входящих»: только чтение
export default function ConversationWindow({
  conversation,
  dealId = null,
  contacts = [],
  rows = [],
  owner = '',
  edit = false,
  inbox = false,
  markLead = null,
  onSeen,
  expanded = false,
  chat = false,
  onChanged,
  onError,
  onOlder,
}: Props) {
  const [fixed, setFixed] = useState<Record<number, Communication>>({}), // строки после «Повторить» — до перечитывания карточки
    [retrying, setRetrying] = useState<number | null>(null),
    [linkOpen, setLinkOpen] = useState(false),
    [linked, setLinked] = useState<Person | null>(null);
  const bodyRef = useRef<HTMLDivElement>(null),
    linkRef = useRef<HTMLSpanElement>(null);
  useDismiss(linkOpen, () => setLinkOpen(false), [linkRef], { escapeFirst: true });
  const items = conversation.items.map(row => fixed[row.id] || row);
  const first = items[0],
    last = items.at(-1)!;
  useInboxSeen(bodyRef, markLead, last.thread, last.id, onSeen);
  // окно открыто на последних сообщениях и спускается к новому; дочитанные раньше встают сверху, не сдвигая
  // то, что человек читает
  const seen = useRef<{ first: number | null; last: number | null; height: number }>({
      first: null,
      last: null,
      height: 0,
    }),
    asked = useRef<number | null>(null);
  useLayoutEffect(() => {
    const el = bodyRef.current;
    if (!el) return;
    const was = seen.current;
    if (was.last === last.id && was.first !== first.id) el.scrollTop += el.scrollHeight - was.height;
    else if (was.last !== last.id) el.scrollTop = el.scrollHeight;
    seen.current = { first: first.id, last: last.id, height: el.scrollHeight };
  }, [first.id, last.id]);
  // следующая страница ленты: у верха окна прокруткой (один раз на страницу) или кнопкой
  const older = () => {
    asked.current = first.id;
    onOlder?.();
  };
  const onScroll = (event: React.UIEvent<HTMLDivElement>) => {
    const el = event.currentTarget;
    seen.current = { ...seen.current, height: el.scrollHeight };
    if (onOlder && el.scrollTop <= 0 && asked.current !== first.id) older();
  };
  const contactId = linked?.id || items.find(row => row.contact_id)?.contact_id || null;
  const contact = linked || contacts.find(item => item.id === contactId) || null;
  const peer = items.find(row => row.direction === 'incoming')?.peer || first.peer || '';
  const earlier = earlierCount(items.length);
  const byId = new Map(rows.map(row => [row.id, row]));
  const nameOf = (row: Communication) =>
    row.direction === 'incoming' ? contact?.name || row.peer || '' : row.author || t('Сотрудник');
  const quoteOf = (row: Communication) => {
    const quoted = row.reply_to_id && byId.get(row.reply_to_id);
    if (!quoted) return null;
    const text = String(quoted.body || '');
    return { name: nameOf(quoted), text: text.length > QUOTE_CHARS ? text.slice(0, QUOTE_CHARS) + '…' : text };
  };
  const retry = async (row: Communication) => {
    setRetrying(row.id);
    try {
      const next = await api<Communication>(`/deals/${dealId}/communications/${row.id}/retry`, { method: 'POST' });
      setFixed(map => ({ ...map, [row.id]: { ...row, ...next } }));
      await onChanged?.();
    } catch (error) {
      onError?.(error);
    } finally {
      setRetrying(null);
    }
  };
  const link = async (person: Person) => {
    setLinkOpen(false);
    try {
      await api(`/deals/${dealId}/conversations/${encodeURIComponent(last.thread!)}/link-contact`, {
        method: 'POST',
        body: { contact_id: person.id },
      });
      setLinked(person);
      await onChanged?.();
    } catch (error) {
      onError?.(error);
    }
  };
  const toTop = () => {
    const el = bodyRef.current;
    if (el && el.scrollTop > 0) el.scrollTop = 0;
    else if (onOlder) older();
  };
  return (
    <div className="comms-window">
      {!expanded && (
        <div className="comms-window-head">
          <span className="comms-window-who">
            <ChannelIcon code={first.channel} />
            <strong>{channelTitle(first.channel)}</strong>
            {contact && <span className="comms-window-part">{contact.name}</span>}
            {peer && <span className="comms-window-part">{peer}</span>}
          </span>
          <span className="comms-window-actions">
            {earlier ? (
              <button type="button" className="btn btn-ghost btn-sm" onClick={toTop}>
                {t('↑ ещё {0} раньше, с {1}', { 0: earlier, 1: dayLabel(first.created_at) })}
              </button>
            ) : (
              onOlder && (
                <button type="button" className="btn btn-ghost btn-sm" onClick={older}>
                  {t('↑ раньше')}
                </button>
              )
            )}
            {!inbox && edit && !contact && last.thread && contacts.length > 0 && (
              <span className="comms-link-pick" ref={linkRef}>
                <button
                  type="button"
                  className="btn btn-sm"
                  aria-haspopup="menu"
                  aria-expanded={linkOpen}
                  onClick={() => setLinkOpen(open => !open)}
                >
                  {t('Привязать к контакту')}
                </button>
                {linkOpen && (
                  <span className="menu-panel comms-link-menu" role="menu" aria-label={t('Привязать к контакту')}>
                    {contacts.map(person => (
                      <button key={person.id} type="button" role="menuitem" onClick={() => link(person)}>
                        {person.name}
                      </button>
                    ))}
                  </span>
                )}
              </span>
            )}
            {!inbox && chat && (
              <button
                type="button"
                className="btn btn-sm"
                onClick={() =>
                  openChat({
                    deal_id: dealId,
                    contact_id: contactId,
                    channel: first.channel,
                    thread: last.thread || null,
                  })
                }
              >
                <Chat size="sm" /> {t('Открыть чат')}
              </button>
            )}
          </span>
        </div>
      )}
      <div className="comms-window-body" ref={bodyRef} onScroll={onScroll}>
        {items.map((row, index) => {
          const prev = items[index - 1];
          const newDay = !prev || dayOf(prev.created_at) !== dayOf(row.created_at);
          const who = row.direction === 'outgoing' && row.author && row.author !== owner ? row.author : '';
          return (
            <Fragment key={row.id}>
              {newDay && (
                <div className="comms-day" role="separator">
                  <span>{dayLabel(row.created_at)}</span>
                </div>
              )}
              <Bubble
                row={row}
                quote={quoteOf(row)}
                who={who}
                onRetry={edit && !inbox ? retry : null}
                retrying={retrying === row.id}
              />
            </Fragment>
          );
        })}
      </div>
    </div>
  );
}
