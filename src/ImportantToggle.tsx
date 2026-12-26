import { t } from './i18n.ts';
import { Important } from './icons.tsx';

type Props = {
  value: boolean | 0 | 1;
  onChange: (important: boolean) => void;
  disabled?: boolean;
  size?: 'sm';
  label?: string;
  hint?: string;
};

// today CRM: отметка «важная задача». Важная задача в день срока стоит первой в списке задач и лежит на розовой подложке.
// size="sm" — в строке инструментов формы рядом с «Ж» и «список»
export default function ImportantToggle({ value, onChange, disabled, size, label = t('Важная задача'), hint }: Props) {
  return (
    <button
      type="button"
      className={'important-toggle btn' + (value ? ' btn-success' : '') + (size === 'sm' ? ' btn-sm' : '')}
      aria-pressed={!!value}
      disabled={disabled}
      title={value ? t('Снять отметку') : hint || t('Важная задача: в день срока будет первой в списке задач')}
      onMouseDown={e => e.preventDefault()}
      onClick={() => onChange(!value)}
    >
      <Important size="sm" fill={value ? 'currentColor' : 'none'} />
      {label}
    </button>
  );
}
