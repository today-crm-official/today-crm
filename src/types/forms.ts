import type { ComponentPropsWithoutRef } from 'react';

// Поля с маской передают в форму уже обработанную строку.
export type TextInputProps = Omit<ComponentPropsWithoutRef<'input'>, 'value' | 'onChange'> & {
  value?: string;
  onChange: (value: string) => void;
};

export type Placement = 'up' | 'down' | 'auto';
