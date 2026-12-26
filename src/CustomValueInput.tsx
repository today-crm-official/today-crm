import type { CustomField } from './types/api.ts';
import type { KeyboardEventHandler } from 'react';
import { parseJsonList } from './json.ts';
import Select from './Select.tsx';

type Field = Pick<CustomField, 'field_type' | 'options_json'>;
type Props = {
  field: Field | null | undefined;
  value: string | number;
  onChange: (value: string) => void;
  onKeyDown?: KeyboardEventHandler<HTMLInputElement | HTMLButtonElement>;
  autoFocus?: boolean;
};

export const fieldChoices = (field: Field | null | undefined): string[] => parseJsonList(field?.options_json);

export default function CustomValueInput({ field, value, onChange, onKeyDown, autoFocus = false }: Props) {
  if (field?.field_type === 'select')
    return (
      <Select
        className="field"
        autoFocus={autoFocus}
        value={value}
        onChange={event => onChange(event.target.value)}
        onKeyDown={onKeyDown}
      >
        <option value="">—</option>
        {fieldChoices(field).map(option => (
          <option key={option} value={option}>
            {option}
          </option>
        ))}
      </Select>
    );
  return (
    <input
      autoFocus={autoFocus}
      type={
        field?.field_type === 'number'
          ? 'number'
          : field?.field_type === 'date'
            ? 'date'
            : field?.field_type === 'url'
              ? 'url'
              : 'text'
      }
      maxLength={1000}
      value={value}
      onChange={event => onChange(event.target.value)}
      onKeyDown={onKeyDown}
    />
  );
}
