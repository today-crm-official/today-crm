// today CRM: свои поля в карточке сделки, контакта и компании. Щелчок по значению — правка на месте: Enter сохраняет,
// Esc отменяет. Поле «только из API» видно, но в интерфейсе не правится.
import type { FieldValue } from './types/api.ts';
import { useEffect, useState } from 'react';
import { t } from './i18n.ts';
import { Check, Close } from './icons.tsx';
import CustomValueInput from './CustomValueInput.tsx';
import CopyButton from './CopyButton.tsx';
import './custom-fields.css';

type Save = (field: FieldValue, value: string) => Promise<boolean>;

const EMPTY = '···';

function FieldEditor({ field, onSave, onDone }: { field: FieldValue; onSave: Save; onDone: () => void }) {
  const [value, setValue] = useState(field.value || '');
  const [busy, setBusy] = useState(false);
  async function save() {
    setBusy(true);
    const saved = await onSave(field, value);
    setBusy(false);
    if (saved) onDone();
  }
  const keys: Partial<Record<string, () => void>> = { Enter: save, Escape: onDone };
  return (
    <div className="custom-editor">
      <CustomValueInput
        field={field}
        value={value}
        autoFocus
        onChange={setValue}
        onKeyDown={event => {
          const run = keys[event.key];
          if (!run) return;
          if (event.key === 'Enter') event.preventDefault();
          run();
        }}
      />
      <button title={t('Сохранить')} disabled={busy} onClick={save}>
        <Check size="sm" />
      </button>
      <button title={t('Отмена')} onClick={onDone}>
        <Close size="sm" />
      </button>
    </div>
  );
}

// editable=false: значения только для чтения (нет права маршрута PUT /custom-fields/:id/values/…)
export default function CustomFields({
  fields = [],
  onSave,
  editable = true,
}: {
  fields?: FieldValue[];
  onSave: Save;
  editable?: boolean;
}) {
  const [editing, setEditing] = useState<number | null>(null);
  // другая запись в карточке — правка закрывается
  const record = `${fields[0]?.entity_type}:${fields[0]?.id}`;
  useEffect(() => {
    setEditing(null);
  }, [record]);
  return (
    <div className="custom-fields">
      {fields.map(field => (
        <div className="field-row custom-field-row" key={field.id}>
          <span>{field.name}</span>
          {field.api_only || !editable ? (
            <div className="custom-field-display">
              <span
                className={'custom-field-value ' + (field.api_only ? 'custom-field-api' : 'is-readonly')}
                title={field.api_only ? t('Заполняется только через API') : undefined}
              >
                {field.value || EMPTY}
              </span>
            </div>
          ) : editing === field.id ? (
            <FieldEditor field={field} onSave={onSave} onDone={() => setEditing(null)} />
          ) : (
            <div className="custom-field-display">
              <button className="custom-field-value" title={t('Изменить поле')} onClick={() => setEditing(field.id)}>
                {field.value || EMPTY}
              </button>
              <CopyButton value={field.value} label={field.name} />
            </div>
          )}
        </div>
      ))}
    </div>
  );
}
