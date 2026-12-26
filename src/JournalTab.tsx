import type {
  JournalEntry,
  JournalUser,
  JournalSummary,
  StaffMember,
  CurrentUser,
  Pipeline,
  PipelineGroup,
  Records,
} from './types/api.ts';
import type { Api } from './api.ts';
export type JournalFilters = {
  people?: string[];
  period?: string;
  from?: string;
  to?: string;
  timeFrom?: string;
  timeTo?: string;
  pipes?: string[];
  types?: string[];
  humans?: boolean;
  q?: string;
};
type Props = {
  api: Api;
  pipelines: Pipeline[];
  pipelineGroups?: PipelineGroup[];
  pipelineFavorites?: number[];
  users: StaffMember[];
  auth: CurrentUser;
  initial?: JournalFilters | null;
  onChange?: (filters: JournalFilters) => void;
  onDeal: (id: number) => void;
  onEntity: (kind: keyof Records, id: number) => void;
  onError: (error: unknown) => void;
};
// today CRM: «Отчёты → Журнал действий»: кто что делал в CRM, когда и сколько времени провёл
// в системе. Фильтры: сотрудники, период, время суток, воронка, тип действия, «Только люди», поиск. Сверху сводка:
// один сотрудник за один день — карточка дня с лентой по часам, иначе таблица по сотрудникам. Ниже — сами действия.
// Сервер: rust/crates/crm-server/src/heavy/report/journal.rs, маршруты /api/reports/journal и /api/reports/journal/summary.
import { eventText } from './event-text.ts';
import { authorLabel } from './journal-author.ts';
import { t as tr, intlLocale } from './i18n.ts';
import { useEffect, useEffectEvent, useState } from 'react';
import Pick, { PipelinePick } from './ReportPick.tsx';
import DateField from './DateField.tsx';
import TimeField from './TimeField.tsx';
import ListMore from './ListMore.tsx';
import { usePagedList } from './paged-list.ts';
import { can } from './access.ts';
import { pickAll, pickState, pickToggle } from './pick-select.ts';
import './journal.css';
import { pathForDeal, pathForEntity } from './route.ts';
import { plainClick } from './DealLink.tsx';

const pad = (n: number) => String(n).padStart(2, '0'),
  dayKey = (d: Date) => `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`;
const daysAgo = (n: number) => {
  const d = new Date();
  d.setDate(d.getDate() - n);
  return dayKey(d);
};
const PERIODS: [string, string, number, number][] = [
  ['today', tr('Сегодня'), 0, 0],
  ['yesterday', tr('Вчера'), 1, 1],
  ['week', tr('7 дней'), 6, 0],
  ['month', tr('30 дней'), 29, 0],
];
const nf = new Intl.NumberFormat(intlLocale());
// время из базы — UTC без пояса
const stamp = (v: string | null) =>
  v ? new Date(String(v).includes('T') ? v : String(v).replace(' ', 'T') + 'Z') : null;
const time = (v: string | null) =>
  v ? stamp(v)!.toLocaleTimeString(intlLocale(), { hour: '2-digit', minute: '2-digit' }) : '—';
const dateTime = (v: string | null) =>
  v
    ? stamp(v)!.toLocaleString(intlLocale(), { day: '2-digit', month: '2-digit', hour: '2-digit', minute: '2-digit' })
    : '—';
const mins = (m: number) => {
  if (!m) return tr('0 мин');
  const h = Math.floor(m / 60),
    r = m % 60;
  return h ? tr('{0} ч{1}', { 0: h, 1: r ? ` ${r} мин` : '' }) : tr('{0} мин', { 0: r });
};
const shortDay = (d: string) =>
  new Date(d + 'T12:00:00').toLocaleDateString(intlLocale(), { day: 'numeric', month: 'long' });
// адрес записи для «Открыть в новой вкладке»; роли, сотрудники и приглашения своих страниц не имеют
const recordHref = (item: JournalEntry) =>
  item.entity_type === 'deal'
    ? pathForDeal(item.entity_id)
    : item.entity_type === 'contact' || item.entity_type === 'company'
      ? pathForEntity(item.entity_type, item.entity_id)
      : undefined;
const KIND: Record<string, string> = { deal: 'Сделка', contact: tr('Контакт'), company: tr('Компания') };

// initial — отбор, запомненный у пользователя или открытый из «Моих отчётов»; onChange — каждый новый отбор
export default function JournalTab({
  api,
  pipelines,
  pipelineGroups = [],
  pipelineFavorites = [],
  users,
  auth,
  initial,
  onChange,
  onDeal,
  onEntity,
  onError,
}: Props) {
  const stored = initial || {};
  const strings = (v: unknown) => (Array.isArray(v) ? v.map(String) : []);
  const DAY = /^\d{4}-\d{2}-\d{2}$/,
    HM = /^\d{2}:\d{2}$/;
  // выбор сотрудников — тем, кто сравнивает менеджеров (reports.compare), как прежнее «видит не только свои»
  const canAll = can(auth, 'reports.compare');
  const custom = stored.period === 'custom' && DAY.test(stored.from || '') && DAY.test(stored.to || '');
  const [people, setPeople] = useState(canAll ? strings(stored.people) : []),
    [period, setPeriod] = useState(
      custom ? 'custom' : PERIODS.some(([k]) => k === stored.period) ? stored.period! : 'today',
    ),
    [from, setFrom] = useState(custom ? stored.from! : daysAgo(0)),
    [to, setTo] = useState(custom ? stored.to! : daysAgo(0)),
    [timeFrom, setTimeFrom] = useState(HM.test(stored.timeFrom || '') ? stored.timeFrom! : ''),
    [timeTo, setTimeTo] = useState(HM.test(stored.timeTo || '') ? stored.timeTo! : ''),
    [pipes, setPipes] = useState(strings(stored.pipes)),
    [types, setTypes] = useState(strings(stored.types)),
    [humans, setHumans] = useState(stored.humans ?? true),
    [query, setQuery] = useState(typeof stored.q === 'string' ? stored.q : ''),
    [search, setSearch] = useState(typeof stored.q === 'string' ? stored.q.trim() : ''),
    [summary, setSummary] = useState<(JournalSummary & { _q: string }) | null>(null);
  const filters = {
    people,
    period,
    ...(period === 'custom' ? { from, to } : {}),
    timeFrom,
    timeTo,
    pipes,
    types,
    humans,
    q: search,
  };
  const filtersText = JSON.stringify(filters);
  const changed = useEffectEvent((text: string) => onChange?.(JSON.parse(text)));
  useEffect(() => changed(filtersText), [filtersText]);
  // период из кнопки: даты считаются при выборе, «Свои даты» оставляют последние
  const range =
    period === 'custom'
      ? [from, to]
      : (() => {
          const [, , back, end] = PERIODS.find(([k]) => k === period) || PERIODS[0];
          return [daysAgo(back), daysAgo(end)];
        })();
  const choose = (k: string) => {
    if (k === 'custom') {
      setFrom(range[0]);
      setTo(range[1]);
    }
    setPeriod(k);
  };
  // поиск — с паузой, чтобы не спрашивать сервер на каждую букву
  useEffect(() => {
    const t = setTimeout(() => setSearch(query.trim()), 300);
    return () => clearTimeout(t);
  }, [query]);
  const none = (list: string[]) => list.length > 0 && list.every(v => v === '∅');
  const chosen = (list: string[]) => list.filter(v => v !== '∅');
  const base = new URLSearchParams({
    from: range[0],
    to: range[1],
    ...(timeFrom ? { time_from: timeFrom } : {}),
    ...(timeTo ? { time_to: timeTo } : {}),
    ...(chosen(people).length ? { user_ids: chosen(people).join(',') } : {}),
    ...(humans ? { people: '1' } : {}),
  });
  const listParams = new URLSearchParams(base);
  // типы как галочки: [] — все, ['∅'] — сняты все (src/pick-select.ts)
  if (types.length)
    listParams.set('types', types.every(t => t === '∅') ? 'none' : types.filter(t => t !== '∅').join(','));
  if (chosen(pipes).length) listParams.set('pipeline_ids', chosen(pipes).join(','));
  if (search) listParams.set('q', search);
  const empty = none(people) || none(pipes);
  const list = usePagedList<JournalEntry>(`/reports/journal?${listParams}`, { enabled: !empty });
  const summaryQuery = base.toString();
  const failed = useEffectEvent((error: unknown) => onError(error));
  const nobody = none(people);
  useEffect(() => {
    if (nobody) return;
    let live = true;
    const gone = new AbortController();
    api<JournalSummary>(`/reports/journal/summary?${summaryQuery}`, { signal: gone.signal })
      .then(r => live && setSummary({ ...r, _q: summaryQuery }))
      .catch(error => live && failed(error));
    return () => {
      live = false;
      gone.abort();
    };
  }, [api, summaryQuery, nobody]);
  const typeNames = Object.fromEntries(summary?.types || []);
  const single = summary?._q === summaryQuery && range[0] === range[1] && summary.users.length === 1;
  const totals: Record<string, number> = {};
  for (const u of summary?.users || [])
    for (const [k, n] of Object.entries(u.by_type)) totals[k] = (totals[k] || 0) + n;
  const openRecord = (item: JournalEntry) =>
    item.entity_type === 'deal' ? onDeal(item.entity_id) : onEntity(item.entity_type as keyof Records, item.entity_id);
  return (
    <>
      <div className="rep-filters">
        {canAll && (
          <Pick
            label={tr('Сотрудники')}
            allLabel={tr('все')}
            items={users.map(u => [String(u.id), u.name])}
            selected={people}
            onChange={setPeople}
          />
        )}
        <div className="rep-seg btn-group" role="group" aria-label={tr('Период')}>
          {PERIODS.map(([k, n]) => (
            <button key={k} className={'btn' + (period === k ? ' active' : '')} onClick={() => choose(k)}>
              {n}
            </button>
          ))}
          <button className={'btn' + (period === 'custom' ? ' active' : '')} onClick={() => choose('custom')}>
            {tr('Свои даты')}
          </button>
        </div>
        {period === 'custom' && (
          <div className="rep-dates">
            <DateField value={from} max={to} ariaLabel={tr('Период с')} onChange={setFrom} />
            —
            <DateField value={to} min={from} ariaLabel={tr('Период по')} onChange={setTo} />
          </div>
        )}
        <div className="rep-dates jr-hours" role="group" aria-label={tr('Время суток')}>
          <TimeField
            value={timeFrom}
            onChange={setTimeFrom}
            ariaLabel={tr('Время с')}
            emptyLabel={tr('С начала дня')}
            placeholder={tr('с —:—')}
          />
          —
          <TimeField
            value={timeTo}
            min={timeFrom || undefined}
            onChange={setTimeTo}
            ariaLabel={tr('Время по')}
            emptyLabel={tr('До конца дня')}
            placeholder={tr('по —:—')}
          />
        </div>
        <PipelinePick
          label={tr('Воронка')}
          allLabel={tr('все')}
          noneLabel={tr('не выбрана')}
          pipelines={pipelines}
          pipelineGroups={pipelineGroups}
          favorites={pipelineFavorites}
          selected={pipes}
          onChange={setPipes}
        />
        <button
          type="button"
          aria-pressed={humans}
          className={'rep-btn rep-toggle btn' + (humans ? ' btn-primary' : '')}
          onClick={() => setHumans(v => !v)}
        >
          <span className="rep-check">{humans && '✓'}</span>
          {tr('Только люди')}
        </button>
        <input
          className="jr-search"
          type="search"
          placeholder={tr('Найти в событиях')}
          aria-label={tr('Найти в событиях')}
          value={query}
          onChange={e => setQuery(e.target.value)}
        />
      </div>
      <div className="rep-body">
        {empty ? (
          <p className="rep-muted rep-pad">{tr('Отметьте хотя бы одного сотрудника и одну воронку.')}</p>
        ) : (
          <>
            {summary?._q === summaryQuery &&
              (single ? (
                <DayCard user={summary.users[0]} day={range[0]} work={summary.work} typeNames={typeNames} />
              ) : (
                <TeamTable
                  rows={summary.users}
                  oneDay={range[0] === range[1]}
                  canPick={canAll}
                  onPick={id => setPeople([String(id)])}
                />
              ))}
            {summary && (
              <div className="jr-types" role="group" aria-label={tr('Тип действия')}>
                {(() => {
                  const shown = summary.types.filter(([k]) => k !== 'system' || !humans),
                    ids = shown.map(([k]) => k),
                    state = pickState(ids, types);
                  return (
                    <>
                      <button
                        type="button"
                        className={'jr-type-chip jr-type-all' + (!state.all && !state.none ? ' is-partial' : '')}
                        aria-pressed={state.all}
                        onClick={() => setTypes(pickAll(ids, types))}
                      >
                        <span className="rep-check" aria-hidden="true">
                          {state.all ? '✓' : state.none ? '' : '–'}
                        </span>
                        {tr('Все')}
                      </button>
                      {shown.map(([k, n]) => (
                        <button
                          key={k}
                          type="button"
                          className="jr-type-chip"
                          aria-pressed={state.isOn(k)}
                          onClick={() => setTypes(pickToggle(ids, types, k))}
                        >
                          <span className="rep-check" aria-hidden="true">
                            {state.isOn(k) && '✓'}
                          </span>
                          {tr(n)} <b>{totals[k] ?? '·'}</b>
                        </button>
                      ))}
                    </>
                  );
                })()}
              </div>
            )}
            <section className="jr-list" aria-label={tr('Действия')}>
              <div className="jr-head">
                <span>{tr('Время')}</span>
                <span>{tr('Сотрудник')}</span>
                <span>{tr('Тип')}</span>
                <span>{tr('Событие')}</span>
                <span>{tr('Запись')}</span>
              </div>
              {list.items.map(item => (
                <div className="jr-row" key={item.key}>
                  <time>{range[0] === range[1] ? time(item.created_at) : dateTime(item.created_at)}</time>
                  <span>{authorLabel(item)}</span>
                  <span className="jr-type">{typeNames[item.type] ? tr(typeNames[item.type]) : '—'}</span>
                  <span className="jr-event">{eventText(item.event)}</span>
                  <a
                    href={recordHref(item)}
                    role={recordHref(item) ? undefined : 'button'}
                    tabIndex={0}
                    onKeyDown={event => event.key === 'Enter' && !recordHref(item) && openRecord(item)}
                    onClick={event => {
                      if (recordHref(item) && !plainClick(event)) return;
                      event.preventDefault();
                      openRecord(item);
                    }}
                  >
                    <small>{KIND[item.entity_type]}</small>
                    {item.entity_name || '—'}
                  </a>
                </div>
              ))}
              <ListMore shown={list.items.length} total={list.total} loading={list.loading} onMore={list.more} />
              {list.ready && !list.items.length && (
                <p className="rep-muted jr-empty">{tr('За этот отбор действий нет')}</p>
              )}
              {list.error && <p className="rep-muted jr-empty">{list.error}</p>}
            </section>
            <p className="rep-muted jr-note">
              {tr(
                'Время в CRM — минуты, когда вкладка CRM открыта и человек работает в ней мышью или клавиатурой. Без действий — те из них, когда пять минут подряд в журнал ничего не попало: человек читал, искал или отвлёкся. Пауза — самый длинный промежуток без действий в рабочие часы из «Настройки отчётов».',
              )}
            </p>
          </>
        )}
      </div>
    </>
  );
}

// один сотрудник за один день
function DayCard({
  user: u,
  day,
  work,
  typeNames,
}: {
  user: JournalUser;
  day: string;
  work: JournalSummary['work'];
  typeNames: Record<string, string>;
}) {
  const hm = (s: string) => Number(String(s).split(':')[0]);
  const active = u.hours!.map((h, i) => (h.actions || h.presence ? i : null)).filter(i => i != null);
  const startH = Math.min(hm(work.start) - 1, ...active),
    endH = Math.max(hm(work.end), ...active.map(i => i + 1));
  const hours = u.hours!.slice(Math.max(0, startH), Math.min(24, endH + 1));
  const peak = Math.max(1, ...hours.map(h => h.actions));
  const inWork = (h: number) => h >= hm(work.start) && h < hm(work.end);
  const top = Object.entries(u.by_type)
    .filter(([, n]) => n)
    .sort((a, b) => b[1] - a[1]);
  const tiles = [
    [tr('Первое действие'), time(u.first_at)],
    [tr('Последнее'), time(u.last_at)],
    [tr('Действий'), nf.format(u.actions)],
    [tr('Часов с действиями'), u.active_hours],
    [
      tr('Самая длинная пауза'),
      u.longest_pause_min ? mins(u.longest_pause_min) : '—',
      u.longest_pause_from ? tr('с {0}', { 0: u.longest_pause_from }) : '',
    ],
    [
      tr('Время в CRM'),
      u.presence_min ? mins(u.presence_min) : '—',
      u.presence_min ? tr('без действий {0}', { 0: mins(u.idle_min) }) : tr('нет отметок'),
    ],
  ];
  return (
    <section className="jr-day" aria-label={tr('Сводка дня')}>
      <h2>
        {u.name}, {shortDay(day)}
      </h2>
      <div className="jr-tiles">
        {tiles.map(([label, value, hint]) => (
          <div className="jr-tile" key={label}>
            <span>{label}</span>
            <strong>{value}</strong>
            {hint && <small>{hint}</small>}
          </div>
        ))}
      </div>
      <div className="jr-timeline" role="img" aria-label={tr('Действия и время в CRM по часам')}>
        {hours.map(h => (
          <div className={'jr-hour' + (inWork(h.h) ? ' work' : '')} key={h.h}>
            <b>{h.actions || ''}</b>
            <div className="jr-bar">
              <i className="jr-seen" style={{ height: `${Math.round((h.presence / 60) * 100)}%` }} />
              <i className="jr-acts" style={{ height: `${Math.round((h.actions / peak) * 100)}%` }} />
            </div>
            <span>{pad(h.h)}</span>
          </div>
        ))}
      </div>
      <div className="jr-legend">
        <span>
          <i className="jr-acts" /> {tr('действия')}
        </span>
        <span>
          <i className="jr-seen" /> {tr('минуты в CRM')}
        </span>
        <span>
          <i className="jr-work" /> {tr('рабочие часы')} {work.start}–{work.end}
        </span>
      </div>
      {top.length > 0 && (
        <p className="jr-mix">
          {top.map(([k, n]) => (
            <span key={k}>
              {tr(typeNames[k])} <b>{n}</b>
            </span>
          ))}
        </p>
      )}
    </section>
  );
}

// сводка по сотрудникам за период
function TeamTable({
  rows,
  oneDay,
  canPick,
  onPick,
}: {
  rows: JournalUser[];
  oneDay: boolean;
  canPick: boolean;
  onPick: (id: number) => void;
}) {
  if (!rows.length) return <p className="rep-muted rep-pad">{tr('За этот период никто ничего не делал в CRM.')}</p>;
  const pick = (k: string, n: Record<string, number>) => n?.[k] || 0;
  return (
    <div className="rep-table-wrap jr-team">
      <table className="rep-table">
        <thead>
          <tr>
            <th>{tr('Сотрудник')}</th>
            <th>{tr('Действий')}</th>
            {!oneDay && <th>{tr('Дней')}</th>}
            <th>{tr('Первое')}</th>
            <th>{tr('Последнее')}</th>
            <th>{tr('Часов с действиями')}</th>
            <th>{tr('Самая длинная пауза')}</th>
            <th>{tr('Время в CRM')}</th>
            <th>{tr('Без действий')}</th>
            <th>{tr('Звонки и письма')}</th>
            <th>{tr('Задачи')}</th>
            <th>{tr('Этапы')}</th>
          </tr>
        </thead>
        <tbody>
          {rows.map(u => (
            <tr key={u.user_id}>
              <td>
                {canPick ? (
                  <button type="button" className="jr-name" onClick={() => onPick(u.user_id)}>
                    {u.name}
                  </button>
                ) : (
                  <span className="rep-name">{u.name}</span>
                )}
              </td>
              <td>{nf.format(u.actions)}</td>
              {!oneDay && <td>{u.days}</td>}
              <td>{oneDay ? time(u.first_at) : dateTime(u.first_at)}</td>
              <td>{oneDay ? time(u.last_at) : dateTime(u.last_at)}</td>
              <td>{u.active_hours}</td>
              <td>
                {u.longest_pause_min ? mins(u.longest_pause_min) : '—'}
                {u.longest_pause_from && (
                  <small className="jr-sub">
                    {oneDay ? '' : `${shortDay(u.longest_pause_day!)}, `}
                    {tr('с')} {u.longest_pause_from}
                  </small>
                )}
              </td>
              <td>{u.presence_min ? mins(u.presence_min) : '—'}</td>
              <td>{u.presence_min ? mins(u.idle_min) : '—'}</td>
              <td>{pick('call', u.by_type) + pick('message', u.by_type) + pick('email', u.by_type)}</td>
              <td>{pick('task_new', u.by_type) + pick('task_done', u.by_type) + pick('task_edit', u.by_type)}</td>
              <td>{pick('stage', u.by_type)}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}
