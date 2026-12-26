// Расписание напоминаний о задачах: чистые функции без браузера (проверяются в tests/reminders.test.js)
import type { Task } from './types/api.ts';

type ReminderTask = Pick<Task, 'owner_id' | 'completed_at' | 'deleted_at' | 'due_at' | 'all_day'>;

export const WINDOW_MS = 15 * 60000; // открыли CRM позже срока: напоминаем о задачах, срок которых прошёл не больше 15 минут назад

export const parse = (value: string | null | undefined) => {
  const date = value ? new Date(String(value).replace(' ', 'T')) : null;
  return date && Number.isFinite(date.getTime()) ? date : null;
};
export const dayKey = (date: Date) =>
  `${date.getFullYear()}-${String(date.getMonth() + 1).padStart(2, '0')}-${String(date.getDate()).padStart(2, '0')}`;
export const mine = <T extends ReminderTask>(tasks: T[], userId: number) =>
  tasks.filter(task => task.owner_id === userId && !task.completed_at && !task.deleted_at);

// задачи со временем, чей срок наступил за последние 15 минут (весь день — только в утренней сводке)
export const dueTasks = <T extends ReminderTask>(tasks: T[], userId: number, now: Date) =>
  mine(tasks, userId).filter(task => {
    const due = parse(task.due_at);
    return due && !task.all_day && due <= now && now.getTime() - due.getTime() < WINDOW_MS;
  });

// утренняя сводка: на сегодня и просрочено (весь день считается просроченным со следующего дня)
export const daySummary = (tasks: ReminderTask[], userId: number, now: Date) => {
  const start = new Date(now.getFullYear(), now.getMonth(), now.getDate()),
    end = new Date(start.getTime() + 86400000);
  let today = 0,
    overdue = 0;
  for (const task of mine(tasks, userId)) {
    const due = parse(task.due_at);
    if (!due) continue;
    if (due < start || (!task.all_day && due < now)) overdue++;
    else if (due < end) today++;
  }
  return { today, overdue };
};

export const plural = (n: number | undefined, one: string, few: string, many: string) => tn(n, one, few, many);
export const summaryText = ({ today, overdue }: { today: number; overdue: number }) =>
  [
    today
      ? t('на сегодня {0} {1}', { 0: today, 1: plural(today, 'задача', 'задачи', 'задач') })
      : t('на сегодня задач нет'),
    overdue ? t('просрочено {0}', { 0: overdue }) : '',
  ]
    .filter(Boolean)
    .join(', ')
    .replace(/^./, letter => letter.toUpperCase());
import { tn, t } from './i18n.ts';
