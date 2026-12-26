import { useEffect, useEffectEvent, useRef } from 'react';
import { watchNearEnd } from './load-ahead.ts';
import { t as tr } from './i18n.ts';
import { formatCount } from './count.ts';

type Props = { shown: number; total: number; onMore: () => void };

// конец колонки доски: следующие карточки подгружаются заранее, пока до конца колонки ещё листать (load-ahead.ts)
export default function ColumnMore({ shown, total, onMore }: Props) {
  const ref = useRef<HTMLButtonElement>(null);
  const more = useEffectEvent(() => onMore());
  useEffect(() => {
    if (!ref.current) return;
    return watchNearEnd(ref.current, () => more());
  }, [shown]);
  return (
    <button type="button" className="column-more" ref={ref} onClick={() => onMore()}>
      {tr('Показаны')} {formatCount(shown)} {tr('из')} {formatCount(total)}
      {tr(', загрузить следующие')}
    </button>
  );
}
