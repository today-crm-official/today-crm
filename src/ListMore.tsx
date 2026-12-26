import type { ReactNode } from 'react';
// Конец списка, который сервер отдаёт страницами: «Показано N из M» и «Ещё»; следующая страница приходит и сама,
// заранее, пока до конца списка ещё листать. done — подпись, когда показано всё (без неё строка пропадает).
import { t, intlLocale } from './i18n.ts';
import { useEffect, useEffectEvent, useRef } from 'react';
import { LOAD_AHEAD, watchNearEnd } from './load-ahead.ts';

type Props = {
  shown: number;
  total: number;
  loading?: boolean;
  onMore: () => void;
  done?: ReactNode;
  className?: string;
  ahead?: number;
};

const fmtCount = (n: number) => new Intl.NumberFormat(intlLocale()).format(Number(n) || 0);

// ahead — за сколько пикселей до конца списка просить следующую страницу (src/load-ahead.ts)
export default function ListMore({
  shown,
  total,
  loading,
  onMore,
  done = null,
  className = 'list-more',
  ahead = LOAD_AHEAD,
}: Props) {
  const ref = useRef<HTMLDivElement>(null);
  const more = useEffectEvent(() => onMore());
  useEffect(() => {
    if (shown >= total || !ref.current) return;
    return watchNearEnd(ref.current, () => more(), ahead);
  }, [shown, total, ahead]);
  if (shown >= total && !done) return null;
  return (
    <div className={className} ref={ref} role="status">
      {shown < total ? (
        <>
          {t('Показано')} {fmtCount(shown)} {t('из')} {fmtCount(total)}{' '}
          <button type="button" className="btn btn-ghost btn-sm" disabled={loading} onClick={() => onMore()}>
            {loading ? t('Загружаем…') : t('Ещё')}
          </button>
        </>
      ) : (
        done
      )}
    </div>
  );
}
