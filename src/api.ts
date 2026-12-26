import type { Duplicate, Page, UndoAction } from './types/api.ts';
// today CRM: запросы к серверу. api — один запрос; apiPage — страница списка с общим числом записей.
import { lang, t } from './i18n.ts';
import { appPath } from './app-base.ts';
import { UNDO_EVENT } from './UndoToast.tsx';
import { errorText } from './api-error.ts';
import { forgetPrefetched, prefetch } from './prefetch.ts';
import { forgetStagesOnWrite } from './all-stages.ts';

type Options = Omit<RequestInit, 'body'> & { body?: unknown };
type Failure = { error?: string; duplicate?: Duplicate };
export type Api = typeof api;

// сервер занят (429, 503 с Retry-After): запрос до него не дошёл, поэтому повторить можно любой — ждём и повторяем
// до трёх раз, дальше показываем ошибку сервера («Повторите через N с»). Отказ очереди отчётов (X-Queue) повторяем,
// пока не дождёмся: место в очереди сервер держит за человеком (rust/crates/crm-server/src/queue.rs)
const pause = (ms: number) => new Promise<void>(resolve => setTimeout(resolve, ms));
// идёт ли запись потока (загрузка таблицы '1' или копирование сделок 'copy'): ответы сервера на это время несут
// X-Writing (rust/crates/crm-server/src/gate.rs)
let writing: false | string = false;
const retryText = (response: Response) => Number(response.headers.get('Retry-After')) || 10;
// уведомление без кнопки «Отменить» в готовом компоненте UndoToast
const notice = (label: string) =>
  window.dispatchEvent(new CustomEvent(UNDO_EVENT, { detail: { label, token: 'notice-' + Date.now(), note: true } }));
const WRITE_WAIT_MS = 3000;
const REPORT_WAIT_MS = 10000;
const TAB = Math.random().toString(36).slice(2, 12) || 'tab';
async function send(path: string, options: Options): Promise<Response> {
  for (let refusals = 0; ;) {
    const response = await fetch(appPath('/api' + path), {
      credentials: 'same-origin',
      // язык интерфейса — серверу: тексты отчётов «Директору» и т. п. он собирает на этом языке
      // X-Tab — номер вкладки: поиск в одной вкладке не вытесняет поиск в другой и поиск агента (rust/crates/crm-server/src/search_worker.rs)
      headers: { 'Content-Type': 'application/json', 'X-Lang': lang()!, 'X-Tab': TAB },
      ...options,
      body: options.body ? JSON.stringify(options.body) : undefined,
    });
    // '1' — идёт загрузка таблицы, 'copy' — копирование сделок (rust/crates/crm-server/src/gate.rs)
    writing = (['1', 'copy'] as (string | null)[]).includes(response.headers.get('X-Writing'))
      ? response.headers.get('X-Writing')!
      : false;
    const retryAfter = Number(response.headers.get('Retry-After'));
    const queued = response.headers.get('X-Queue') === '1';
    if (![429, 503].includes(response.status) || !(retryAfter > 0) || retryAfter > 10) return response;
    if (!queued && ++refusals > 3) return response;
    // отказ дочитываем: иначе Chrome считает запрос незаконченным и держит занятым одно из шести соединений с CRM
    response.text().catch(() => {});
    await pause(retryAfter * 1000);
  }
}

async function request(path: string, options: Options = {}): Promise<Response> {
  // запись в CRM — заранее загруженные карточки устарели (src/prefetch.ts)
  const write = (options.method || 'GET').toUpperCase() !== 'GET';
  if (write) forgetPrefetched();
  let response: Response;
  // запись ждёт ворот загрузки дольше 3 с: сказать, чего ждём, а не оставлять человека без ответа
  const slow = write
    ? setTimeout(
        () =>
          writing &&
          notice(
            writing === 'copy'
              ? t('Сохранение ждёт окончания копирования сделок')
              : t('Сохранение ждёт окончания загрузки таблицы'),
          ),
        WRITE_WAIT_MS,
      )
    : /^\/(reports|export)\b/.test(path)
      ? setTimeout(
          () =>
            notice(
              path.startsWith('/export')
                ? t('Файл готовится и скачается сам, повторять не нужно')
                : t('Отчёт готовится и откроется сам, повторять не нужно'),
            ),
          REPORT_WAIT_MS,
        )
      : 0;
  try {
    response = await send(path, options);
  } finally {
    clearTimeout(slow);
  }
  // ворота записи отказали (503 с X-Writing): понятное сообщение вместо общей ошибки
  if (write && response.status === 503 && writing)
    notice(
      writing === 'copy'
        ? t('Идёт копирование сделок, сохраните ещё раз через {0} с', { 0: retryText(response) })
        : t('Идёт загрузка таблицы, сохраните ещё раз через {0} с', { 0: retryText(response) }),
    );
  // после записи: этапы для «Все сделки» перечитать (чтение, начатое до ответа, могло получить старые)
  if (write) forgetStagesOnWrite(path);
  if (!response.ok) {
    const data: Failure = await response.json().catch(() => ({}));
    // 409 «Такой контакт уже есть»: найденная запись идёт с ошибкой, форма предлагает выбор (src/duplicate-ask.ts)
    throw Object.assign(new Error(errorText(response.status, data)), {
      status: response.status,
      duplicate: data.duplicate || null,
    });
  }
  return response;
}

export async function api<T = unknown>(path: string, options: Options = {}): Promise<T> {
  const data: T & { undo?: UndoAction } = await (await request(path, options)).json();
  // действие, которое можно вернуть (удаление, перенос, массовое): сервер прислал отметку — показываем «Отменить»
  if (data?.undo) window.dispatchEvent(new CustomEvent(UNDO_EVENT, { detail: data.undo }));
  return data;
}

// страница списка: { items, total, next } — next есть, пока сервер не отдал всё
export async function apiPage<T = unknown>(path: string, options: Options = {}): Promise<Page<T>> {
  const response = await request(path, options);
  const items: T[] = await response.json();
  const total = Number(response.headers.get('X-Total-Count'));
  const next = response.headers.get('X-Next-Offset');
  // before — курсор следующей страницы по ключу (переписка сделки, X-Next-Before); нет — раньше ничего
  const before = response.headers.get('X-Next-Before');
  return {
    items,
    total: Number.isFinite(total) ? total : items.length,
    next: next == null ? null : Number(next),
    before: before == null ? null : Number(before),
  };
}

// выгрузка CSV: файл собираем здесь, а не переходом по адресу. Переход показал бы отказ очереди страницей с ошибкой
const downloads = new Set<string>();
export async function download(path: string): Promise<void> {
  if (downloads.has(path)) return;
  downloads.add(path);
  try {
    const response = await request(path);
    const url = URL.createObjectURL(await response.blob());
    const link = document.createElement('a');
    link.href = url;
    link.download = path.split('/').pop()!;
    link.click();
    setTimeout(() => URL.revokeObjectURL(url), 60000);
  } finally {
    downloads.delete(path);
  }
}

// заранее загрузить ответ на GET path (курсор задержался на сделке): src/prefetch.ts
export const prefetchApi = <T = unknown>(path: string): Promise<T | null> => prefetch(path, api<T>);
