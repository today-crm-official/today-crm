import type { Records, Task } from './types/api.ts';
import { appBase, appPath } from './app-base.ts';

export type Route =
  | { kind: 'deal'; id: number }
  | { kind: 'entity'; id: number; entityKind: keyof Records }
  | { kind: 'allDeals' | 'unknown' }
  | { kind: 'view'; view: string; pipelineId?: number | null };

const sectionPaths: Partial<Record<string, string>> = {
  deals: '/deals',
  tasks: '/tasks',
  contacts: '/contacts',
  companies: '/companies',
  all: '/lists/all',
  files: '/files',
  reports: '/reports',
  // «Мой день» на телефоне; на компьютере адрес ведёт на вкладку «Мой день» в «Отчётах»
  today: '/today',
  settings: '/settings',
  search: '/search',
  inbox: '/inbox',
  chats: '/chats',
  'pipeline-settings': '/pipelines/settings',
};

export function pathForView(view: string) {
  return appPath(sectionPaths[view] || '/deals');
}
export function pathForDeal(id: string | number) {
  return appPath('/deals/' + Number(id));
}
export function pathForEntity(kind: string, id: string | number) {
  const folder = kind === 'contact' ? 'contacts' : 'companies';
  return appPath(`/${folder}/${Number(id)}`);
}

// куда ведёт задача в новой вкладке: своего адреса у задачи нет, открывается то, к чему она
// привязана, — сделка, иначе компания, иначе контакт, как щелчок по «Объекту» в списке задач. null — задача ни к чему
// не привязана, пункта «Открыть в новой вкладке» у неё нет
export function pathForTask(task: Partial<Pick<Task, 'deal_id' | 'company_id' | 'contact_id'>> | null | undefined) {
  if (task?.deal_id) return pathForDeal(task.deal_id);
  if (task?.company_id) return pathForEntity('company', task.company_id);
  if (task?.contact_id) return pathForEntity('contact', task.contact_id);
  return null;
}

function stripBase(pathname: string) {
  const inside = appBase && (pathname === appBase || pathname.startsWith(appBase + '/'));
  const local = inside ? pathname.slice(appBase.length) : pathname;
  return local.replace(/\/+$/, '') || '/';
}

export function parseRoute(pathname: string, search = ''): Route {
  const path = stripBase(pathname);
  const dealMatch = /^\/deals\/([1-9]\d*)$/.exec(path);
  if (dealMatch) return { kind: 'deal', id: Number(dealMatch[1]) };
  const entityMatch = /^\/(contacts|companies)\/([1-9]\d*)$/.exec(path);
  if (entityMatch) {
    const [, folder, id] = entityMatch;
    return { kind: 'entity', entityKind: folder === 'contacts' ? 'contact' : 'company', id: Number(id) };
  }
  if (path === '/deals/all') return { kind: 'allDeals' };
  if (path === '/' || path === '/deals') {
    const pipelineId = Number(new URLSearchParams(search).get('pipeline')) || null;
    return { kind: 'view', view: 'deals', pipelineId };
  }
  for (const [view, sectionPath] of Object.entries(sectionPaths)) {
    if (sectionPath === path) return { kind: 'view', view };
  }
  return { kind: 'unknown' };
}
