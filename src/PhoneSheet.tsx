// today CRM, телефон: панель снизу экрана (красиво раскрывает поле
// результата). Встаёт над клавиатурой: на iPhone клавиатура закрывает низ окна, сдвиг берём из visualViewport.
import type { ReactNode } from 'react';
import { useEffect, useState } from 'react';
import { t } from './i18n.ts';
import { Close } from './icons.tsx';

function useKeyboardInset(): number {
  const [inset, setInset] = useState(0);
  useEffect(() => {
    const view = window.visualViewport;
    if (!view) return undefined;
    const update = () => setInset(Math.max(0, window.innerHeight - view.height - view.offsetTop));
    update();
    view.addEventListener('resize', update);
    view.addEventListener('scroll', update);
    return () => {
      view.removeEventListener('resize', update);
      view.removeEventListener('scroll', update);
    };
  }, []);
  return inset;
}

type Props = { title: string; onClose: () => void; children: ReactNode };

export default function PhoneSheet({ title, onClose, children }: Props) {
  const inset = useKeyboardInset();
  return (
    <div className="phone-sheet-backdrop" onClick={onClose}>
      <div
        className="phone-sheet"
        role="dialog"
        aria-modal="true"
        aria-label={title}
        style={inset ? { marginBottom: inset } : undefined}
        onClick={event => event.stopPropagation()}
      >
        <div className="phone-sheet-head">
          <b>{title}</b>
          <button type="button" aria-label={t('Закрыть')} onClick={onClose}>
            <Close size="md" />
          </button>
        </div>
        {children}
      </div>
    </div>
  );
}
