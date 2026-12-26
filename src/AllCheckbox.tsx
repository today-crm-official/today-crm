import { t } from './i18n.ts';
import { useEffect, useRef } from 'react';

type Props = {
  total: number;
  count: number;
  onAll: () => void;
  onNone: () => void;
  className?: string;
};

// today CRM: строка «Выбрать всё / Снять всё» над списком флажков.
// Отмечена — выбрано всё, чёрточка — выбрана часть; щелчок при «всё» снимает, иначе отмечает всё.
export default function AllCheckbox({ total, count, onAll, onNone, className = 'filter-checkbox' }: Props) {
  const ref = useRef<HTMLInputElement>(null),
    all = total > 0 && count >= total;
  useEffect(() => {
    if (ref.current) ref.current.indeterminate = count > 0 && !all;
  }, [count, all]);
  if (total < 2) return null;
  return (
    <label className={className + ' select-all-row'}>
      <input className="check" ref={ref} type="checkbox" checked={all} onChange={() => (all ? onNone() : onAll())} />
      {all ? t('Снять всё') : t('Выбрать всё')}
    </label>
  );
}
