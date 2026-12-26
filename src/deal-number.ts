import { quiet } from './quiet.ts';
import { useEffect, useState } from 'react';
import { api } from './api.ts';

// today CRM: название сделки по умолчанию — её номер из ссылки, «#4578». В пустом поле названия
// он виден серой подсказкой; не вписали своё — сервер так и назовёт сделку (rust/crates/crm-core/src/records/deal.rs).
export const dealNumberName = (id: number) => `#${id}`;

// подсказка для новой сделки: номер, который она получит
export function useNextDealName() {
  const [name, setName] = useState('');
  useEffect(() => {
    let alive = true;
    api<{ number: number }>('/deals/next-number')
      .then(({ number }) => alive && number && setName(dealNumberName(number)))
      .catch(quiet('номер новой сделки'));
    return () => {
      alive = false;
    };
  }, []);
  return name;
}
