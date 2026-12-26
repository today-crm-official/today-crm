import type { LossReason } from './types/api.ts';
import type { Api } from './api.ts';
import { quiet } from './quiet.ts';
import { useEffect, useState } from 'react';

// today CRM: причины отказа — справочник на сервере (/api/loss-reasons), правят администраторы.
// Закрыть сделку как нереализованную без причины нельзя. «Без причины» — только подпись у старых сделок.
export const NO_REASON = 'Без причины';

let cache: LossReason[] | null = null,
  loading: Promise<LossReason[]> | null = null;
const listeners = new Set<(rows: LossReason[]) => void>();

export function loadLossReasons(api: Api, force = false) {
  if (!force && cache) return Promise.resolve(cache);
  if (!force && loading) return loading;
  loading = api<LossReason[]>('/loss-reasons')
    .then(rows => {
      cache = rows;
      loading = null;
      listeners.forEach(listener => listener(rows));
      return rows;
    })
    .catch(error => {
      loading = null;
      throw error;
    });
  return loading;
}

// список причин для выбора; все компоненты видят одно и то же и обновляются вместе
export function useLossReasons(api: Api | undefined) {
  const [rows, setRows] = useState(cache || []);
  useEffect(() => {
    listeners.add(setRows);
    if (api) loadLossReasons(api).catch(quiet('причины отказа'));
    return () => {
      listeners.delete(setRows);
    };
  }, [api]);
  return rows;
}

export const activeReasonNames = (rows: LossReason[]) => rows.filter(row => !row.hidden).map(row => row.name);

export async function addLossReason(api: Api, name: string) {
  const row = await api<LossReason>('/loss-reasons', { method: 'POST', body: { name } });
  await loadLossReasons(api, true);
  return row;
}

export const refreshLossReasons = (api: Api) => loadLossReasons(api, true);
