import { t } from './i18n.ts';
import { useRef, useState } from 'react';
import { Check, ChevronDown } from './icons.tsx';
import { useDismiss } from './use-dismiss.ts';

// today CRM: фильтр истории карточки сделки, контакта и компании (п. 4 замечаний, вариант А):
// кнопка с рамкой показывает текущий выбор и стрелку («Все события ▾»), меню — общее .menu-panel, как «…» карточки.
// Esc или щелчок мимо закрывают меню.
type Props<Key extends string> = {
  options: readonly (readonly [Key, string])[];
  value: Key;
  onChange: (value: Key) => void;
};

export default function HistoryFilter<Key extends string>({ options, value, onChange }: Props<Key>) {
  const [open, setOpen] = useState(false),
    box = useRef<HTMLSpanElement>(null);
  useDismiss(open, () => setOpen(false), box);
  const current = options.find(([key]) => key === value)?.[1] || options[0][1];
  return (
    <span className="history-filter" ref={box}>
      <button
        type="button"
        className={'btn btn-sm btn-menu' + (value !== options[0][0] ? ' selected' : '')}
        aria-label={t('Фильтр истории')}
        aria-haspopup="menu"
        aria-expanded={open}
        onClick={() => setOpen(v => !v)}
      >
        {current}
        <ChevronDown size="sm" />
      </button>
      {open && (
        <div className="deal-timeline-filter menu-panel" role="menu">
          {options.map(([key, label]) => (
            <button
              key={key}
              type="button"
              role="menuitemradio"
              aria-checked={key === value}
              className={key === value ? 'selected' : ''}
              onClick={() => {
                onChange(key);
                setOpen(false);
              }}
            >
              {label}
              {key === value && <Check size="sm" />}
            </button>
          ))}
        </div>
      )}
    </span>
  );
}
