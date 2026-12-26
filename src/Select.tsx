import type { Placement } from './types/forms.ts';
import React from 'react';
import { PickMenu } from './PickMenu.tsx';

// Список выбора в формах: записывается как <select> с <option> внутри, а рисуется нашим меню PickMenu в виде поля.
// Системный список браузера в CRM не используется: он выглядит по-разному в каждом браузере и не берёт наши стили.
// onChange получает объект с target.value, как у <select>, поэтому обработчики вида e => set(e.target.value) не меняются.
// inline — без рамки поля: значение синим внутри кнопки-фильтра («Брошенный после 7 дн»).
type Value = string | number;
type Option = { value: Value; label: string; disabled: boolean };
type Props = {
  value: Value | null | undefined;
  onChange?: (event: { target: { value: string } }) => void;
  children: React.ReactNode;
  className?: string;
  inline?: boolean;
  disabled?: boolean;
  autoFocus?: boolean;
  onKeyDown?: React.KeyboardEventHandler<HTMLButtonElement>;
  placement?: Placement;
  'aria-label'?: string;
  title?: string;
  required?: boolean;
};

const optionsOf = (children: React.ReactNode): Option[] =>
  React.Children.toArray(children).flatMap(child => {
    if (!React.isValidElement<{ value?: Value; children?: React.ReactNode; disabled?: boolean }>(child)) return [];
    if (child.type === React.Fragment) return optionsOf(child.props.children);
    if (child.type !== 'option') return [];
    const text = React.Children.toArray(child.props.children).join('');
    return [{ value: child.props.value ?? text, label: text, disabled: !!child.props.disabled }];
  });

export default function Select({
  value,
  onChange,
  children,
  className = '',
  inline = false,
  disabled = false,
  autoFocus = false,
  onKeyDown,
  placement = 'auto',
  'aria-label': ariaLabel,
  title,
  required = false,
}: Props) {
  const own = className
    .split(' ')
    .filter(name => name && name !== 'field')
    .join(' ');
  const options = optionsOf(children).filter(option => !option.disabled || String(option.value) === String(value));
  return (
    <PickMenu
      field={!inline}
      label={ariaLabel || title || ''}
      value={value}
      options={options}
      placement={placement}
      // обязательный список без выбора — розовая рамка и подсказка, как у обязательных полей
      className={('select ' + own + (required && String(value ?? '') === '' ? ' is-required-empty' : '')).trim()}
      disabled={disabled}
      autoFocus={autoFocus}
      onKeyDown={onKeyDown}
      placeholder={options.find(option => option.value === '')?.label || '—'}
      onChange={next => !disabled && onChange?.({ target: { value: String(next) } })}
    />
  );
}
