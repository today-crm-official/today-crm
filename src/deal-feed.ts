import type { Activity, Task } from './types/api.ts';
import { intlLocale, t, tn } from './i18n.ts';

type FeedEntry = { type: string; sort_at: string };
type ImportanceEdit = Activity & { type: 'activity'; sort_at: string };
type ImportanceGroup<T> = Omit<ImportanceEdit, 'type' | 'id'> & { type: 'group'; id: string; items: T[] };
type TaskDue = Pick<Task, 'due_at'> & { all_day?: Task['all_day'] | boolean; duration_minutes?: number };

export const parseStamp = (s: string | null | undefined) =>
  s ? new Date(s.includes('T') ? s : s.replace(' ', 'T') + 'Z') : null;

const IMPORTANCE = /^Задача (отмечена важной|больше не важная)$/;
const sameDay = (a: string, b: string) => parseStamp(a)!.toDateString() === parseStamp(b)!.toDateString();
const isImportance = <T extends { type: string; event?: string }>(item: T): item is T & ImportanceEdit =>
  item.type === 'activity' && IMPORTANCE.test(item.event || '');

// записи ленты по порядку (старые сверху) → те же записи, но две и больше подряд идущих правок важности за один день
// собраны в { type: 'group', items, …последняя правка }: в ленте одна строка с итогом и «показать»
export function groupImportance<T extends FeedEntry & { event?: string }>(items: T[]) {
  type Edit = T & ImportanceEdit;
  const out: (T | ImportanceGroup<Edit>)[] = [];
  let run: Edit[] = []; // правки важности, которыми сейчас кончается лента
  for (const item of items) {
    if (!isImportance(item)) {
      run = [];
      out.push(item);
      continue;
    }
    const last = run.at(-1);
    if (last && sameDay(last.sort_at, item.sort_at)) {
      run = [...run, item];
      out[out.length - 1] = { ...item, type: 'group', id: `g${run[0].id}`, items: run };
    } else {
      run = [item];
      out.push(item);
    }
  }
  return out;
}

// «Этап изменён: Отправили КП · Перенос в воронку «Партнёры» · Дорого» → { name, pipeline, note }
export function stageChange(event: string | null | undefined) {
  const match = /^Этап изменён(?: через API)?: (.+)$/.exec(event || '');
  if (!match) return null;
  const [name, ...rest] = match[1].split(' · ');
  let pipeline = '';
  const note = rest
    .filter(part => {
      const moved = /^Перенос в воронку «(.+)»$/.exec(part);
      if (moved) pipeline = moved[1];
      return !moved;
    })
    .join(' · ');
  return { name, pipeline, note };
}

// заголовок месяца: «Июль», в другом году — «Июль 2025»
export function monthLabel(stamp: string, now = new Date()) {
  const d = parseStamp(stamp)!;
  const month = d.toLocaleString(intlLocale(), { month: 'long' });
  const name = month.charAt(0).toLocaleUpperCase('ru-RU') + month.slice(1);
  return d.getFullYear() === now.getFullYear() ? name : `${name} ${d.getFullYear()}`;
}
export const monthKey = (stamp: string) => {
  const d = parseStamp(stamp)!;
  return d.getFullYear() * 12 + d.getMonth();
};

// Открытые задачи сделки — блоком коротких строк над формой (вариант А):
// «Сегодня 21:00–21:30», «Завтра», «20.02.2027 11:30–12:00»; ближайшая сверху, без срока — в конце.
const parseDue = (value: string | null | undefined) => (value ? new Date(String(value).replace(' ', 'T')) : null);
const dayStart = (date: Date) => new Date(date.getFullYear(), date.getMonth(), date.getDate()).getTime();

export function taskWhen(task: TaskDue, now = new Date()) {
  const due = parseDue(task.due_at);
  if (!due || !Number.isFinite(due.getTime())) return t('Без срока');
  const offset = Math.round((dayStart(due) - dayStart(now)) / 86400000);
  const label =
    offset === -1
      ? t('Вчера')
      : offset === 0
        ? t('Сегодня')
        : offset === 1
          ? t('Завтра')
          : due.toLocaleDateString(intlLocale(), { day: '2-digit', month: '2-digit', year: 'numeric' });
  if (task.all_day) return label;
  const clock = (date: Date) => date.toLocaleTimeString(intlLocale(), { hour: '2-digit', minute: '2-digit' });
  const minutes = Number(task.duration_minutes) || 0;
  return minutes > 0
    ? `${label} ${clock(due)}–${clock(new Date(due.getTime() + minutes * 60000))}`
    : `${label} ${clock(due)}`;
}

// короткий срок для строки быстрого окна: «Вчера», «Сегодня», «Завтра» или «25.11» (другой год — «25.11.25»);
// время и длительность — в полной подписи taskWhen
export function taskDay(task: TaskDue, now = new Date()) {
  const due = parseDue(task.due_at);
  if (!due || !Number.isFinite(due.getTime())) return t('Без срока');
  const offset = Math.round((dayStart(due) - dayStart(now)) / 86400000);
  if (offset === -1) return t('Вчера');
  if (offset === 0) return t('Сегодня');
  if (offset === 1) return t('Завтра');
  const sameYear = due.getFullYear() === now.getFullYear();
  return due.toLocaleDateString(intlLocale(), {
    day: '2-digit',
    month: '2-digit',
    ...(sameYear ? {} : { year: '2-digit' }),
  });
}

// overdue — срок прошёл (у задачи «на весь день» — прошёл день), today — сегодня, future — позже, none — без срока
export function taskState(task: TaskDue, now = new Date()) {
  const due = parseDue(task.due_at);
  if (!due || !Number.isFinite(due.getTime())) return 'none';
  const day = dayStart(due),
    today = dayStart(now);
  if (task.all_day ? day < today : due < now) return 'overdue';
  return day === today ? 'today' : 'future';
}

// на сколько дней просрочена задача, «(123 дня)»: подпись после срока или пусто —
// у непросроченной и просроченной сегодня
export function overdueLabel(task: TaskDue, now = new Date()) {
  if (taskState(task, now) !== 'overdue') return '';
  const days = Math.round((dayStart(now) - dayStart(parseDue(task.due_at)!)) / 86400000);
  return days > 0 ? `(${days} ${tn(days, 'день', 'дня', 'дней')})` : '';
}

export function openTasksOrder<T extends Pick<Task, 'id' | 'due_at' | 'completed_at'>>(tasks: T[]) {
  return tasks
    .filter(task => !task.completed_at)
    .sort((a, b) => {
      const da = parseDue(a.due_at)?.getTime() ?? Infinity,
        db = parseDue(b.due_at)?.getTime() ?? Infinity;
      return da - db || a.id - b.id;
    });
}
