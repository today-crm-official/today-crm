// Меню воронок с группами: чистые функции без React и сети.
// Порядок — по sort_order, как на сервере (rust/crates/crm-core/src/shared/dictionaries.rs): при равенстве группа раньше воронки.
// MenuItem: { type: 'pipeline', pipeline } | { type: 'group', group, pipelines: [рабочие воронки группы] }

import type { Pipeline, PipelineGroup } from './types/api.ts';

export type PipelineItem = { type: 'pipeline'; pipeline: Pipeline };
export type GroupItem = { type: 'group'; group: PipelineGroup; pipelines: Pipeline[] };
export type MenuItem = GroupItem | PipelineItem;
export type PickerSection = { group: PipelineGroup | null; favorites?: boolean; pipelines: Pipeline[] };
export type ReportSection = { key: string; pipelines: Pipeline[] } & (
  { kind: 'favorites' | 'pipelines' | 'archive' } | { kind: 'group'; group: PipelineGroup }
);

const byOrder = (a: Pipeline, b: Pipeline) => a.sort_order - b.sort_order || a.id - b.id;

export function buildMenu(
  pipelines: Pipeline[],
  pipelineGroups: PipelineGroup[] = [],
  { canEditPipelines = false } = {},
): { items: MenuItem[]; archived: Pipeline[] } {
  const groupIds = new Set(pipelineGroups.map(g => g.id));
  const active = pipelines.filter(p => !p.archived_at);
  const top: { key: number; kind: number; id: number; item: MenuItem }[] = [
    ...pipelineGroups.map(group => ({
      key: group.sort_order,
      kind: 0,
      id: group.id,
      item: { type: 'group' as const, group, pipelines: active.filter(p => p.group_id === group.id).sort(byOrder) },
    })),
    ...active
      .filter(p => p.group_id == null || !groupIds.has(p.group_id))
      .map(pipeline => ({
        key: pipeline.sort_order,
        kind: 1,
        id: pipeline.id,
        item: { type: 'pipeline' as const, pipeline },
      })),
  ];
  top.sort((a, b) => a.key - b.key || a.kind - b.kind || a.id - b.id);
  return {
    items: top.map(x => x.item).filter(item => item.type === 'pipeline' || canEditPipelines || item.pipelines.length),
    archived: pipelines.filter(p => p.archived_at).sort(byOrder),
  };
}

export const toOrderItems = (items: MenuItem[]) =>
  items.map(item =>
    item.type === 'group'
      ? { group: item.group.id, pipelines: item.pipelines.map(p => p.id) }
      : { pipeline: item.pipeline.id },
  );

export const sameOrder = (a: MenuItem[], b: MenuItem[]) =>
  JSON.stringify(toOrderItems(a)) === JSON.stringify(toOrderItems(b));

// index — место в целевом списке, как он виден до броска (перетаскиваемая ещё на старом месте)
export function movePipeline(
  items: MenuItem[],
  pipelineId: number,
  { groupId = null, index }: { groupId?: number | null; index: number },
): MenuItem[] {
  let moved: Pipeline | undefined, from: { groupId: number | null; index: number } | undefined;
  const stripped: MenuItem[] = [];
  for (const [i, item] of items.entries()) {
    if (item.type === 'pipeline') {
      if (item.pipeline.id !== pipelineId) {
        stripped.push(item);
        continue;
      }
      moved = item.pipeline;
      from = { groupId: null, index: i };
      continue;
    }
    const at = item.pipelines.findIndex(p => p.id === pipelineId);
    if (at < 0) {
      stripped.push(item);
      continue;
    }
    moved = item.pipelines[at];
    from = { groupId: item.group.id, index: at };
    stripped.push({ ...item, pipelines: item.pipelines.filter(p => p.id !== pipelineId) });
  }
  if (!moved || !from) return items;
  const pipeline = moved,
    shift = from.groupId === groupId && from.index < index ? 1 : 0;
  const at = Math.max(0, index - shift);
  if (groupId == null) {
    const next = [...stripped];
    next.splice(Math.min(at, next.length), 0, { type: 'pipeline', pipeline });
    return next;
  }
  return stripped.map(item => {
    if (item.type !== 'group' || item.group.id !== groupId) return item;
    const list = [...item.pipelines];
    list.splice(Math.min(at, list.length), 0, pipeline);
    return { ...item, pipelines: list };
  });
}

export function moveGroup(items: MenuItem[], groupId: number, index: number) {
  const from = items.findIndex(item => item.type === 'group' && item.group.id === groupId);
  if (from < 0) return items;
  const next = items.filter((_, i) => i !== from);
  next.splice(Math.min(Math.max(0, from < index ? index - 1 : index), next.length), 0, items[from]);
  return next;
}

// выбор воронки в шапке и на телефоне: разделы подряд, архивная текущая — последней;
// withArchived — все архивные в конце (выбор в настройках воронки, как до групп)
export function pickerSections(
  pipelines: Pipeline[],
  pipelineGroups: PipelineGroup[] = [],
  currentId: number | null = null,
  { withArchived = false, favorites = [] }: { withArchived?: boolean; favorites?: number[] } = {},
) {
  const { items, archived } = buildMenu(pipelines, pipelineGroups);
  const sections: PickerSection[] = [];
  const starred = favoriteList(pipelines, favorites);
  if (starred.length) sections.push({ group: null, favorites: true, pipelines: starred });
  for (const item of items) {
    const last = sections.at(-1);
    if (item.type === 'group') sections.push({ group: item.group, pipelines: item.pipelines });
    else if (last && !last.group && !last.favorites) last.pipelines.push(item.pipeline);
    else sections.push({ group: null, pipelines: [item.pipeline] });
  }
  const tail = withArchived ? archived : archived.filter(p => p.id === currentId);
  if (tail.length) sections.push({ group: null, pipelines: tail });
  return sections;
}

// место броска по соседу (ключ строки-цели: 'p:<воронка>', 'g:<группа>', 'inbox' — конец списка, 'empty' — пустая
// группа) в списке groupId (null — общий): номер считается заново на свежем списке, когда ход повторяют. -1 — соседа нет
export function anchorIndex(items: MenuItem[], groupId: number | null | undefined, key: string) {
  const inGroup =
    groupId == null
      ? null
      : items.find((item): item is GroupItem => item.type === 'group' && item.group.id === groupId)?.pipelines;
  const list = groupId == null ? items : inGroup;
  if (!list) return -1;
  if (key === 'inbox') return list.length;
  if (key === 'empty') return 0;
  const [kind, raw] = key.split(':'),
    id = Number(raw);
  if (inGroup) return inGroup.findIndex(item => kind === 'p' && item.id === id);
  return items.findIndex(item =>
    kind === 'g' ? item.type === 'group' && item.group.id === id : item.type === 'pipeline' && item.pipeline.id === id,
  );
}

// избранные воронки сотрудника: рабочие, в его порядке; архивные и удалённые не показываются
export function favoriteList(pipelines: Pipeline[], favoriteIds: number[] = []) {
  const byId = new Map(pipelines.filter(p => !p.archived_at).map(p => [p.id, p]));
  return favoriteIds.map(id => byId.get(id)).filter(p => !!p);
}

// переставить номер в списке: index — место, как список виден до броска
export function moveId(ids: number[], id: number, index: number) {
  const from = ids.indexOf(id);
  if (from < 0) return ids;
  const next = ids.filter(x => x !== id);
  next.splice(Math.min(Math.max(0, from < index ? index - 1 : index), next.length), 0, id);
  return next;
}

// выбор воронок в «Отчётах»: избранное сверху, дальше воронки
// и группы в порядке меню, архив — последним разделом. order — все воронки подряд в этом порядке, без повторов.
// Раздел: { key, kind: 'favorites' | 'pipelines' | 'group' | 'archive', group?, pipelines }
export function reportPickSections(
  pipelines: Pipeline[],
  pipelineGroups: PipelineGroup[] = [],
  favorites: number[] = [],
) {
  const { items, archived } = buildMenu(pipelines, pipelineGroups);
  const sections: ReportSection[] = [];
  const starred = favoriteList(pipelines, favorites);
  if (starred.length) sections.push({ key: 'favorites', kind: 'favorites', pipelines: starred });
  for (const item of items) {
    const last = sections.at(-1);
    if (item.type === 'group') {
      if (item.pipelines.length)
        sections.push({ key: 'g' + item.group.id, kind: 'group', group: item.group, pipelines: item.pipelines });
    } else if (last?.kind === 'pipelines') last.pipelines.push(item.pipeline);
    else sections.push({ key: 'p' + sections.length, kind: 'pipelines', pipelines: [item.pipeline] });
  }
  if (archived.length) sections.push({ key: 'archive', kind: 'archive', pipelines: archived });
  const seen = new Set<number>(),
    order: Pipeline[] = [];
  for (const s of sections)
    for (const p of s.pipelines)
      if (!seen.has(p.id)) {
        seen.add(p.id);
        order.push(p);
      }
  // воронка вне меню (группа не пришла) не теряется
  for (const p of pipelines) if (!seen.has(p.id)) order.push(p);
  return { sections, order };
}
