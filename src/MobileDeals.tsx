// today CRM, телефон: сделки списком вместо доски. Над списком — выбор воронки, крупный поиск,
// кнопка остальных фильтров и этапы с мультивыбором: касание
// включает и выключает этап, «Все этапы» сбрасывает. Порядок — как на доске: по этапам, закрытые в конце. У сделки — цвет этапа полосой, бюджет и плашки задач как на доске.
import type { CSSProperties, ReactNode } from 'react';
import type { Pipeline, PipelineGroup, Stage, Deal } from './types/api.ts';
import { useMemo } from 'react';
import { t, tn } from './i18n.ts';
import { money } from './money.ts';
import { dealParams } from './deal-query.ts';
import { useDealBoard } from './deal-data.ts';
import { usePagedList } from './paged-list.ts';
import { taskCounters } from './DealCard.tsx';
import PipelinePicker from './PipelinePicker.tsx';
import ListMore from './ListMore.tsx';
import { Add, Check, Sliders } from './icons.tsx';
import { FindBar, MobileTop } from './MobileParts.tsx';

type Props<T> = {
  pipelines: Pipeline[];
  pipelineGroups: PipelineGroup[];
  pipelineFavorites: number[];
  pipeline: number | null;
  allMode: boolean;
  stages: Stage[];
  filter: T;
  onFilter: (filter: T) => void;
  filterCount: number;
  filterPanel: ReactNode;
  onOpenFilter: () => void;
  count: number;
  amount: number;
  revision: number;
  onMenu: () => void;
  onSearch: (() => void) | null;
  onPipeline: (id: number) => void;
  onAll: () => void;
  onNewDeal?: (() => void) | null;
  onOpenDeal: (id: number) => void;
};

const COUNTER_CLASS = { upcoming: 'is-today', overdue: 'is-overdue', none: 'is-none' };

export default function MobileDeals<T extends { stageIds?: number[] }>({
  pipelines,
  pipelineGroups,
  pipelineFavorites,
  pipeline,
  allMode,
  stages,
  filter,
  onFilter,
  filterCount,
  filterPanel,
  onOpenFilter,
  count,
  amount,
  revision,
  onMenu,
  onSearch,
  onPipeline,
  onAll,
  onNewDeal,
  onOpenDeal,
}: Props<T>) {
  const target = allMode ? null : pipeline;
  const picked = filter.stageIds || [];
  // числа этапов — без выбора этапов, чтобы у невыбранных оставались свои числа
  const countsQuery = useMemo(
    () =>
      dealParams({
        pipeline: target,
        filter: { ...filter, stageIds: [] },
      }).toString(),
    [target, filter],
  );
  const stageCounts = useDealBoard(countsQuery, { per: 0, revision, enabled: allMode || !!pipeline });
  const listPath = useMemo(
    () => `/deals?${dealParams({ pipeline: target, filter }).toString()}&sort=funnel`,
    [target, filter],
  );
  const list = usePagedList<Deal>(listPath, { pageSize: 50, revision, enabled: allMode || !!pipeline });
  const shownStages = allMode ? [] : stages;
  const toggle = (id: number) =>
    onFilter({ ...filter, stageIds: picked.includes(id) ? picked.filter(x => x !== id) : [...picked, id] });
  // этапы считаются кнопками ленты, у кнопки фильтра — только остальные условия
  const otherFilters = Math.max(0, (filterCount || 0) - (picked.length ? 1 : 0));
  return (
    <div className="m-screen m-deals">
      <MobileTop title="" onMenu={onMenu}>
        <div className="m-pipeline">
          <PipelinePicker
            pipelines={pipelines}
            pipelineGroups={pipelineGroups}
            favorites={pipelineFavorites}
            pipeline={pipeline}
            allMode={allMode}
            onSelect={onPipeline}
            onAll={onAll}
          />
        </div>
        {/* без права создавать сделки (гость) кнопки нет, без поиска (гость) — строки поиска */}
        {onNewDeal && (
          <button type="button" className="m-icon m-icon-line" aria-label={t('Новая сделка')} onClick={onNewDeal}>
            <Add size="md" />
          </button>
        )}
      </MobileTop>
      {onSearch && <FindBar onOpen={onSearch} />}
      <div className="m-chips m-chips-scroll">
        <button
          type="button"
          className={'m-chip m-chip-filter' + (otherFilters ? ' on' : '')}
          aria-label={t('Фильтры сделок')}
          onClick={onOpenFilter}
        >
          <Sliders size="md" />
          {otherFilters > 0 && <b className="m-count is-today">{otherFilters}</b>}
        </button>
        {!allMode && (
          <button
            type="button"
            className={'m-chip' + (picked.length ? '' : ' on')}
            aria-pressed={!picked.length}
            onClick={() => onFilter({ ...filter, stageIds: [] })}
          >
            {t('Все этапы')}
          </button>
        )}
        {shownStages.map(stage => {
          const on = picked.includes(stage.id);
          const n = stageCounts.stages[stage.id]?.count;
          return (
            <button
              key={stage.id}
              type="button"
              className={'m-chip' + (on ? ' on' : '')}
              aria-pressed={on}
              onClick={() => toggle(stage.id)}
            >
              {on && <Check size="sm" />}
              {stage.name}
              {n != null && <b className="m-count is-plain">{n}</b>}
            </button>
          );
        })}
      </div>
      <p className="m-sum">
        {count} {tn(count, 'сделка', 'сделки', 'сделок')} · {money(amount)}
      </p>
      {filterPanel && <div className="m-filter-panel">{filterPanel}</div>}
      <div className="m-scroll">
        {list.ready && !list.items.length && <p className="m-empty">{t('Сделок по этим условиям нет.')}</p>}
        {list.items.map(deal => (
          <button
            key={deal.id}
            data-deal={deal.id}
            type="button"
            className="m-deal"
            style={{ '--stage': deal.stage_color || undefined } as CSSProperties}
            onClick={() => onOpenDeal(deal.id)}
          >
            <span className="m-deal-body">
              <b>{deal.name}</b>
              <small>{[deal.stage_name, deal.contact_name || deal.company_name].filter(Boolean).join(' · ')}</small>
            </span>
            <span className="m-deal-side">
              <b>{money(deal.price)}</b>
              <span className="m-deal-counters">
                {taskCounters(deal).map(c => (
                  <span key={c.kind} className={'m-count ' + COUNTER_CLASS[c.kind]} title={c.title}>
                    {c.label}
                  </span>
                ))}
              </span>
            </span>
          </button>
        ))}
        <ListMore shown={list.items.length} total={list.total} loading={list.loading} onMore={list.more} />
      </div>
    </div>
  );
}
