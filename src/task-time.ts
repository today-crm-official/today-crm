import type { Task } from './types/api.ts';
import { intlLocale, t } from './i18n.ts';

type Timed = Pick<Task, 'due_at'> & Partial<Pick<Task, 'duration_minutes'>> & { all_day?: Task['all_day'] | boolean };

const DAY_MS = 24 * 60 * 60 * 1000;
const MINUTE_MS = 60 * 1000;

// срок приходит строкой «ГГГГ-ММ-ДД ЧЧ:ММ»; битая или пустая строка даёт null
function readDue(raw: string | null | undefined) {
  if (!raw) return null;
  const date = new Date(String(raw).replace(' ', 'T'));
  return Number.isNaN(date.getTime()) ? null : date;
}

function midnight(date: Date, shiftDays = 0) {
  return new Date(date.getFullYear(), date.getMonth(), date.getDate() + shiftDays);
}

function hhmm(date: Date) {
  return date.toLocaleTimeString(intlLocale(), { hour: '2-digit', minute: '2-digit' });
}

function fullDate(date: Date) {
  return date.toLocaleDateString(intlLocale(), { day: '2-digit', month: '2-digit', year: 'numeric' });
}

export function taskTime(task: Timed) {
  const start = readDue(task.due_at);
  if (!start) return '';
  if (task.all_day) return t('Весь день');
  const minutes = Number(task.duration_minutes) || 0;
  if (minutes <= 0) return hhmm(start);
  return hhmm(start) + '–' + hhmm(new Date(start.getTime() + minutes * MINUTE_MS));
}

export function taskSchedule(task: Timed) {
  const due = readDue(task.due_at);
  if (!due) return t('Без срока');
  return fullDate(due) + ' ' + taskTime(task);
}

export function taskBoardSchedule(task: Timed, now = new Date()) {
  const due = readDue(task.due_at);
  if (!due) return t('Без срока');
  const daysAway = Math.round((midnight(due).getTime() - midnight(now).getTime()) / DAY_MS);
  const named: Partial<Record<number, string>> = { '-1': t('Вчера'), 0: t('Сегодня'), 1: t('Завтра') };
  const dayLabel = named[daysAway] ?? fullDate(due);
  return `${dayLabel}, ${taskTime(task).replace('–', ' - ')}`;
}

export function isUpcomingTask(task: Pick<Task, 'due_at' | 'completed_at'>, now = new Date()) {
  if (task.completed_at) return false;
  const due = readDue(task.due_at);
  return due !== null && due >= midnight(now, 1);
}
