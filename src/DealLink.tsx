import type { ComponentPropsWithoutRef, MouseEvent } from 'react';
import { pathForDeal } from './route.ts';

// ссылка на сделку в отчётах: настоящий <a href>, чтобы работали контекстное меню («Открыть ссылку
// в новой вкладке», щелчок двумя пальцами на тачпаде), Cmd/Ctrl/Shift-щелчок и средняя кнопка. Обычный щелчок
// открывает сделку внутри приложения без перезагрузки
export const plainClick = (event: MouseEvent) =>
  !(event.metaKey || event.ctrlKey || event.shiftKey || event.altKey || event.button !== 0);

type Props = Omit<ComponentPropsWithoutRef<'a'>, 'id' | 'href' | 'onClick'> & {
  id: number;
  onOpen: (id: number) => void;
};

export default function DealLink({ id, onOpen, children, ...rest }: Props) {
  return (
    <a
      {...rest}
      href={pathForDeal(id)}
      data-deal={id}
      onClick={event => {
        if (!plainClick(event)) return;
        event.preventDefault();
        onOpen(id);
      }}
    >
      {children}
    </a>
  );
}
