// today CRM: параметры запроса сделок для сервера (rust/crates/crm-core/src/deals/query.rs) из воронки, фильтра доски и поиска.
// Даты фильтра («Сегодня», «Эта неделя», свои даты) переводятся здесь, по часам пользователя, в интервал UTC.
import type { DealFilterState } from './deal-filter-chips.ts';
import { emptyDealFilter } from './deal-filter-match.ts';

const dayStart = (day: string) => new Date(`${day}T00:00:00`).toISOString();
const dayEnd = (day: string) => new Date(new Date(`${day}T00:00:00`).getTime() + 86400000 - 1).toISOString();
const DAY = /^\d{4}-\d{2}-\d{2}$/;

// в запрос идут только условия, отличные от пустого фильтра: строка короче, а одинаковые фильтры дают одну строку
export function compactDealFilter(filter: Partial<DealFilterState> = {}) {
  const out: Record<string, unknown> = {};
  for (const [key, value] of Object.entries({ ...emptyDealFilter, ...filter })) {
    if (key === 'createdFrom' || key === 'createdTo') continue;
    if (key === 'dateField') continue;
    if (Array.isArray(value) ? !value.length : value === '' || value == null) continue;
    if (key === 'fields') {
      const fields = Object.fromEntries(
        Object.entries(value || {}).filter(([, q]) => (Array.isArray(q) ? q.length : String(q ?? '').trim())),
      );
      if (Object.keys(fields).length) out.fields = fields;
      continue;
    }
    out[key] = value;
  }
  if ((filter.createdFrom || filter.createdTo) && filter.dateField === 'updated') out.dateField = 'updated';
  return out;
}

// pipeline — номер воронки или null для «Все сделки»; extra — stage_id, sort, dir и т. п.
type Query = {
  pipeline?: number | null;
  filter?: Partial<DealFilterState>;
  search?: string;
  extra?: Record<string, string | number | null | undefined>;
};

export function dealParams({ pipeline = null, filter = {}, search = '', extra = {} }: Query = {}) {
  const p = new URLSearchParams();
  p.set('pipeline_id', pipeline ? String(pipeline) : 'all');
  const compact = compactDealFilter(filter);
  if (Object.keys(compact).length) p.set('filter', JSON.stringify(compact));
  const first = String(filter.createdFrom || ''),
    last = String(filter.createdTo || '');
  const from = DAY.test(first) ? dayStart(first) : '',
    to = DAY.test(last) ? dayEnd(last) : '';
  if (from || to) p.set('range', `${from}~${to}`);
  if (search.trim()) p.set('q', search.trim());
  for (const [key, value] of Object.entries(extra)) if (value !== '' && value != null) p.set(key, String(value));
  return p;
}
