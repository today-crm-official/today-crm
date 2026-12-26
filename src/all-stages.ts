// Этапы всех рабочих воронок для фильтра «Все сделки». Грузятся по требованию — когда открыли
// «Все сделки» — одним запросом (этапов немного, это не растущая таблица) и запоминаются до перезагрузки страницы.
// Запись в воронки или этапы стирает запомненное (src/api.ts зовёт forgetStagesOnWrite), а смена списка воронок
// (pipelines после refresh) перечитывает его.
import { useEffect, useState } from 'react';
import type { Api } from './api.ts';
import type { Stage } from './types/api.ts';

let cache: Promise<Stage[]> | null = null;
export const forgetAllStages = () => {
  cache = null;
};

// правка воронок, их порядка, этапов или возврат удалённого — этапы для «Все сделки» устарели
export const STAGE_WRITES = /^\/(pipelines|pipeline-order|stages|undo)(\/|\?|$)/;
export const forgetStagesOnWrite = (path: string) => {
  if (STAGE_WRITES.test(path)) forgetAllStages();
};

export function useAllStages(api: Api | undefined, enabled: boolean, revision?: unknown) {
  const [stages, setStages] = useState<Stage[] | null>(null);
  useEffect(() => {
    if (!enabled || !api) return undefined;
    let live = true;
    cache ||= api<Stage[]>('/stages?pipeline_id=all').catch(error => {
      cache = null;
      throw error;
    });
    cache.then(list => live && setStages(list)).catch(() => live && setStages([]));
    return () => {
      live = false;
    };
  }, [api, enabled, revision]);
  return enabled ? stages : null;
}
