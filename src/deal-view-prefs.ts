// today CRM: последняя воронка и вид сделок (доска или список) — у каждого сотрудника в памяти браузера.
// До переименования ключи назывались opencrm.* — их ещё читаем, чтобы у команды не сбросился выбор.
import { readLocal, writeLocal } from './storage.ts';

type DealMode = 'board' | 'list' | 'all';
const read = (name: 'dealMode' | 'pipeline', userId: number | undefined): string | null =>
  readLocal(`today.${name}.${userId}`) ?? readLocal(`opencrm.${name}.${userId}`);

export const storedDealMode = (userId: number | undefined): 'list' | 'board' =>
  read('dealMode', userId) === 'list' ? 'list' : 'board';
export const storedPipeline = (userId: number): number | null => {
  const id = Number(read('pipeline', userId));
  return Number.isInteger(id) && id > 0 ? id : null;
};
export function saveDealView(userId: number, pipeline: number | null, dealMode: DealMode): void {
  if (pipeline) writeLocal(`today.pipeline.${userId}`, pipeline);
  if (dealMode === 'board' || dealMode === 'list') writeLocal(`today.dealMode.${userId}`, dealMode);
}
