import type { FormEvent } from 'react';
import type { Communication, DialogTarget } from './types/api.ts';
import { useRef, useState } from 'react';
import { api } from './api.ts';
import { t } from './i18n.ts';
import { Send } from './icons.tsx';
import { chatStore } from './chat-store.ts';

type Props = {
  user: number;
  item: DialogTarget;
  account?: { status?: string } | null;
  last?: Communication | null;
  onSent: (row: Communication) => void;
};

// Адресата выбирает сервер по сохранённой строке. Черновики разделены по сотруднику, аккаунту и собеседнику.
export default function DialogReply({ user, item, account, last, onSent }: Props) {
  const key = 'dialog:' + user + ':' + item.thread;
  const [text, setText] = useState(() => chatStore.draft(key));
  const [sending, setSending] = useState(false);
  const [error, setError] = useState('');
  const input = useRef<HTMLTextAreaElement>(null);
  const update = (value: string) => {
    setText(value);
    chatStore.setDraft(key, value);
  };
  if (!account || !last || account.status === 'reauth' || import.meta.env.VITE_PUBLIC_DEMO === '1')
    return <footer className="dialogs-lead-footer">{t('Только для просмотра')}</footer>;
  const submit = async (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault();
    if (sending || !text.trim()) return;
    setSending(true);
    setError('');
    try {
      const row = await api<Communication>('/chats/' + encodeURIComponent(item.thread) + '/messages', {
        method: 'POST',
        body: {
          ...(item.chat_id ? { chat_id: item.chat_id } : { lead_id: item.lead_id }),
          message_id: last.id,
          text: text.trim(),
        },
      });
      if (chatStore.draft(key) === text) update('');
      onSent(row);
    } catch (err) {
      setError((err as Error).message);
    } finally {
      setSending(false);
      input.current?.focus();
    }
  };
  return (
    <form className="dialog-reply" onSubmit={submit}>
      {!!item.telegram_group && <strong>{t('Ответ увидят все участники группы.')}</strong>}
      {error && <span role="alert">{error}</span>}
      <textarea
        ref={input}
        rows={1}
        maxLength={4096}
        aria-label={t('Сообщение')}
        placeholder={t('Написать сообщение…')}
        value={text}
        readOnly={sending}
        onChange={e => update(e.target.value)}
        onKeyDown={e => {
          if (
            e.key === 'Enter' &&
            !e.shiftKey &&
            !e.nativeEvent.isComposing &&
            !window.matchMedia('(pointer: coarse)').matches
          ) {
            e.preventDefault();
            e.currentTarget.form!.requestSubmit();
          }
        }}
      />
      <button
        className="btn btn-primary"
        type="submit"
        disabled={!text.trim() || sending}
        aria-label={t('Отправить')}
        title={t('Отправить')}
      >
        <Send size="md" />
        <span>{sending ? t('Отправка…') : t('Отправить')}</span>
      </button>
    </form>
  );
}
