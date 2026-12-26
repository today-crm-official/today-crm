import type { MessageTemplate, Page } from './types/api.ts';
import { useEffect, useRef, useState } from 'react';
import { t } from './i18n.ts';
import { apiPage } from './api.ts';
import { useDismiss } from './use-dismiss.ts';
import { fillMessageTemplate } from './message-template.ts';
import './message-templates.css';

type Common = {
  onError?: (error: unknown) => void;
  values?: { contact: string | undefined; manager: string; deal: string | undefined };
};

const PAGE_SIZE = 20;
export function TemplateList({
  path,
  onPick,
  onError,
  values,
}: Common & { path: string; onPick: (template: MessageTemplate, text: string) => void }) {
  const [offset, setOffset] = useState(0);
  const [page, setPage] = useState<Page<MessageTemplate> | null>(null);
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    let live = true;
    apiPage<MessageTemplate>(`${path}?offset=${offset}&limit=${PAGE_SIZE}`)
      .then(result => {
        if (live) setPage(result);
      })
      .catch(error => {
        if (live) {
          setFailed(true);
          onError?.(error);
        }
      });
    return () => {
      live = false;
    };
  }, [path, offset, onError]);
  if (failed) return <p role="alert">{t('Не удалось загрузить шаблоны')}</p>;
  if (!page) return <p role="status">{t('Загрузка…')}</p>;
  if (!page.total) return <p>{t('Шаблонов пока нет')}</p>;
  const move = (next: number) => {
    setPage(null);
    setOffset(next);
  };
  return (
    <>
      {page.items.map(row => {
        const text = values ? fillMessageTemplate(row.text, values) : row.text;
        return (
          <button type="button" className="template-choice" key={row.id} onClick={() => onPick(row, text)}>
            <b>{row.name}</b>
            <span>{text}</span>
          </button>
        );
      })}
      {(offset > 0 || page.next != null) && (
        <div className="template-actions">
          <button
            type="button"
            className="btn btn-sm"
            disabled={!offset}
            onClick={() => move(Math.max(0, offset - PAGE_SIZE))}
          >
            {t('Назад')}
          </button>
          <button type="button" className="btn btn-sm" disabled={page.next == null} onClick={() => move(page.next!)}>
            {t('Далее')}
          </button>
        </div>
      )}
    </>
  );
}

export default function MessageTemplates({
  values,
  onInsert,
  onError,
  disabled,
}: Common & { onInsert: (text: string) => void; disabled?: boolean }) {
  const [open, setOpen] = useState(false);
  const box = useRef<HTMLDivElement>(null);
  useDismiss(open, () => setOpen(false), box, { escapeFirst: true });
  return (
    <div className="chat-templates" ref={box}>
      <button
        type="button"
        className="btn btn-sm"
        aria-haspopup="dialog"
        aria-expanded={open}
        disabled={disabled}
        onClick={() => setOpen(value => !value)}
      >
        {t('Шаблоны')}
      </button>
      {open && (
        <div className="menu-panel template-list" role="dialog" aria-label={t('Шаблоны сообщений')}>
          <TemplateList
            path="/message-templates"
            values={values}
            onError={onError}
            onPick={(_, text) => {
              setOpen(false);
              onInsert(text);
            }}
          />
        </div>
      )}
    </div>
  );
}
