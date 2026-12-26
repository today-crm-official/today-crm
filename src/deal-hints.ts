// today CRM: что браузер уже знает о сделке из карточки доски или строки списка (src/deal-data.ts). Нужно скелету
// сделки (src/DealSkeleton.tsx): страница открывается сразу с этими данными, пока сервер отдаёт карточку целиком.
// Держит только поля для шапки и не больше HINTS_MAX сделок; самые давние уходят первыми.
import type { Deal, DealDetails } from './types/api.ts';

const HINTS_MAX = 3000;
const FIELDS = [
  'id',
  'name',
  'price',
  'stage_id',
  'stage_name',
  'pipeline_id',
  'pipeline_name',
  'owner_name',
  'company_name',
  'contact_name',
  'stage_since',
  'created_at',
] as const;
type HintField = (typeof FIELDS)[number];
type Source = Pick<Deal, 'id' | 'name'> & { [K in HintField]?: DealDetails[K] | null };
export type DealHint = Pick<Deal, 'id' | 'name'> & { [K in HintField]: DealDetails[K] | null };
const hints = new Map<number, DealHint>();

export function rememberDeals(items: Source[] | null | undefined) {
  for (const deal of items || []) {
    if (!(deal?.id > 0) || deal.name == null) continue;
    hints.delete(deal.id);
    hints.set(deal.id, Object.fromEntries(FIELDS.map(key => [key, deal[key] ?? null])) as DealHint);
  }
  while (hints.size > HINTS_MAX) hints.delete(hints.keys().next().value!);
}

export const dealHint = (id: string | number | null | undefined) => hints.get(Number(id)) || null;
export const forgetDealHints = () => hints.clear();
