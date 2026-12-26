import { t } from './i18n.ts';
import DateField from './DateField.tsx';
import TimeField from './TimeField.tsx';
import { toKey } from './floating-panel.ts';

type Props = {
  value: string;
  onChange: (value: string) => void;
  ariaLabel?: string;
  required?: boolean;
  clearable?: boolean;
  withTime?: boolean;
  defaultTime?: string;
};

// Дата и время вместо <input type="datetime-local">: value и onChange — ГГГГ-ММ-ДДTЧЧ:ММ ('' — пусто).
// withTime={false} — только дата (весь день), время в значении сохраняется прежним.
export default function DateTimeField({
  value,
  onChange,
  ariaLabel = t('Срок'),
  required = false,
  clearable = false,
  withTime = true,
  defaultTime = '10:00',
}: Props) {
  const date = value?.slice(0, 10) || '',
    time = value?.slice(11, 16) || '';
  return (
    <span className="date-time-field">
      <DateField
        value={date}
        required={required}
        clearable={clearable}
        ariaLabel={ariaLabel}
        onChange={next => onChange(next ? `${next}T${time || defaultTime}` : '')}
      />
      {withTime && (
        <TimeField
          value={time}
          required={required}
          ariaLabel={t('{0}, время', { 0: ariaLabel })}
          onChange={next => onChange(`${date || toKey(new Date())}T${next}`)}
        />
      )}
    </span>
  );
}
