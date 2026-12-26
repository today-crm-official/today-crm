import { useEffect, useState } from 'react';
import { t } from './i18n.ts';

type Props<Id> = {
  ids: readonly Id[];
  selection: ReadonlySet<Id>;
  setSelection: (selection: Set<Id>) => void;
  query: string;
  more: boolean;
  next: () => void;
  loading: boolean;
  disabled: boolean;
};

// При выборе всего списка сначала доходим до конца. До последней страницы или при ошибке выбор не меняется.
export default function TelegramSelectAll<Id extends string | number>({
  ids,
  selection,
  setSelection,
  query,
  more,
  next,
  loading,
  disabled,
}: Props<Id>) {
  const [pending, setPending] = useState(false);
  const all = !more && ids.length > 0 && ids.every(id => selection.has(id));
  const toggle = (checked: boolean) => {
    const result = new Set(selection);
    for (const id of ids) {
      if (checked) result.add(id);
      else result.delete(id);
    }
    setSelection(result);
  };
  useEffect(() => {
    if (!pending || loading) return;
    if (disabled) setPending(false);
    else if (more) next();
    else {
      const result = new Set(selection);
      for (const id of ids) result.add(id);
      setSelection(result);
      setPending(false);
    }
  }, [pending, loading, disabled, more, next, ids, selection, setSelection]);
  return (
    <label className="tg-check">
      <input
        type="checkbox"
        className="check"
        checked={pending || all}
        disabled={disabled || loading || pending || (!more && !ids.length)}
        onChange={event => {
          if (more) setPending(true);
          else toggle(event.target.checked);
        }}
      />
      {query.trim() ? t('Выбрать показанные') : t('Выбрать все')}
    </label>
  );
}
