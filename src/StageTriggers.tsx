import type { Stage, StageTrigger, StaffMember } from './types/api.ts';
import type { Api } from './api.ts';
type TriggerProps = { stage: Stage; users: StaffMember[]; stages: Stage[] };
type Application = { done: number; total: number };
import { t as tr, tn } from './i18n.ts';
import { useState } from 'react';
import { PickMenu } from './PickMenu.tsx';
import { Task, Checklist, Add, Tag, Contact, Close, Trigger, Move } from './icons.tsx';
import ImportantToggle from './ImportantToggle.tsx';
import { taskTypes } from './task-types.ts';
import './pipeline-designer.css';
import Select from './Select.tsx';
import TimeField from './TimeField.tsx';
import { assignable } from './access.ts';

// today CRM: триггеры этапа в настройке воронки — карточки в столбце этапа и окно правки.
const plural = (n: number, one: string, few: string, many: string) => tn(n, one, few, many);
const dueText = (c: StageTrigger['config']) => {
  const n = c.due_days || 0,
    unit =
      c.due_mode === 'workdays'
        ? plural(n, 'рабочий день', 'рабочих дня', 'рабочих дней')
        : plural(n, 'день', 'дня', 'дней');
  return (
    (n === 0 ? tr('сегодня') : tr('через {0} {1}', { 0: n, 1: unit })) +
    (c.due_time ? tr(' в {0}', { 0: c.due_time }) : tr(', весь день'))
  );
};
const icons = { task: Checklist, tag: Tag, owner: Contact, stage: Move };

export function describeTrigger(t: StageTrigger, users: StaffMember[], stages: Stage[]) {
  const c = t.config || {},
    userName = (id?: number | null) => users.find(u => u.id === Number(id))?.name || tr('сотрудник');
  const when =
    t.event === 'idle'
      ? tr('Без движения {0} {1}', { 0: t.idle_days, 1: plural(t.idle_days, 'день', 'дня', 'дней') })
      : tr('При переходе или создании в этапе');
  let what,
    details = '';
  if (t.action === 'task') {
    what = tr('Задача «{0}»: {1}', { 0: c.task_type || 'Связаться', 1: c.title });
    details = [
      dueText(c),
      c.assignee === 'user'
        ? userName(c.user_id)
        : c.assignee === 'actor'
          ? tr('тому, кто перевёл')
          : tr('ответственному за сделку'),
    ].join(' · ');
  } else if (t.action === 'tag') what = tr('Добавить тег: {0}', { 0: c.tags });
  else if (t.action === 'owner') what = tr('Сменить ответственного: {0}', { 0: userName(c.user_id) });
  else what = tr('Перенести в этап: {0}', { 0: stages.find(s => s.id === c.stage_id)?.name || '—' });
  return { when, what, details, important: t.action === 'task' && c.important };
}

export function TriggerCards({
  stage,
  triggers,
  users,
  stages,
  canEdit,
  onOpen,
  onAdd,
}: TriggerProps & {
  triggers: StageTrigger[];
  canEdit: boolean;
  onOpen: (stage: Stage, trigger: StageTrigger) => void;
  onAdd: (stage: Stage) => void;
}) {
  return (
    <div className="designer-rule-cell">
      {triggers.map(t => {
        const d = describeTrigger(t, users, stages),
          Icon = t.event === 'idle' ? Task : icons[t.action] || Trigger;
        return (
          <button
            key={t.id}
            className={'designer-rule' + (t.event === 'idle' ? ' is-idle' : '')}
            onClick={() => canEdit && onOpen(stage, t)}
            disabled={!canEdit}
          >
            <Icon size="md" />
            <span>
              {d.when}
              <b>{d.what}</b>
              {(d.details || d.important) && (
                <small>
                  {d.details}
                  {d.important && <em> {tr('· ★ важная')}</em>}
                </small>
              )}
            </span>
          </button>
        );
      })}
      {canEdit && (
        <button className="designer-add-trigger btn" onClick={() => onAdd(stage)}>
          <Add size="sm" />
          {tr('Добавить триггер')}
        </button>
      )}
    </div>
  );
}

const blank = {
  event: 'enter',
  idle_days: 3,
  action: 'task',
  config: {
    title: '',
    task_type: 'Связаться',
    due_days: 0,
    due_mode: 'days',
    due_time: '',
    assignee: 'deal_owner',
    user_id: '',
    important: false,
    tags: '',
    stage_id: '',
  },
};
const placeholders = ['{контакт}', '{компания}', '{сделка}', '{ответственный}'];

export function TriggerDrawer({
  stage,
  trigger,
  users,
  stages,
  dealsOnStage,
  api,
  onError,
  onSaved,
  onDeleted,
  onClose,
}: TriggerProps & {
  trigger: StageTrigger | null;
  dealsOnStage: number;
  api: Api;
  onError: (e: unknown) => void;
  onSaved: (t: StageTrigger) => void;
  onDeleted: (id: number) => void;
  onClose: () => void;
}) {
  const init = trigger
    ? { ...blank, ...trigger, idle_days: trigger!.idle_days || 3, config: { ...blank.config, ...trigger.config } }
    : blank;
  const [f, setF] = useState<
      Omit<typeof blank, 'config' | 'idle_days'> & {
        idle_days: string | number;
        config: Omit<typeof blank.config, 'user_id' | 'stage_id' | 'due_days'> & {
          user_id: string | number | null;
          stage_id: string | number;
          due_days: string | number;
        };
      }
    >(init),
    [busy, setBusy] = useState(false),
    [applied, setApplied] = useState<Application | null>(null);
  const c = f.config,
    set = (k: keyof typeof f, v: string | number) => setF(x => ({ ...x, [k]: v })),
    setC = (k: keyof typeof c, v: string | boolean | number) => setF(x => ({ ...x, config: { ...x.config, [k]: v } }));
  const others = stages.filter(s => s.id !== stage.id && s.kind !== 'lost');
  const body = () => ({
    event: f.event,
    idle_days: Number(f.idle_days),
    action: f.action,
    config: {
      ...c,
      due_days: Number(c.due_days),
      user_id: c.user_id ? Number(c.user_id) : null,
      stage_id: c.stage_id ? Number(c.stage_id) : null,
    },
  });
  const save = async (e: React.FormEvent<HTMLFormElement>) => {
    e.preventDefault();
    setBusy(true);
    try {
      const saved = trigger
        ? await api<StageTrigger>('/triggers/' + trigger!.id, { method: 'PATCH', body: body() })
        : await api<StageTrigger>('/stages/' + stage.id + '/triggers', { method: 'POST', body: body() });
      onSaved(saved);
    } catch (err) {
      onError(err);
    } finally {
      setBusy(false);
    }
  };
  const remove = async () => {
    setBusy(true);
    try {
      await api('/triggers/' + trigger!.id, { method: 'DELETE' });
      onDeleted(trigger!.id);
    } catch (err) {
      onError(err);
    } finally {
      setBusy(false);
    }
  };
  const apply = async () => {
    if (
      !window.confirm(tr('Выполнить триггер для всех сделок на этапе «{0}» ({1})?', { 0: stage.name, 1: dealsOnStage }))
    )
      return;
    setBusy(true);
    try {
      const r = await api<Application>('/triggers/' + trigger!.id + '/apply', { method: 'POST' });
      setApplied(r);
    } catch (err) {
      onError(err);
    } finally {
      setBusy(false);
    }
  };
  return (
    <div
      className="designer-drawer-backdrop"
      onMouseDown={e => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div className="designer-drawer trigger-drawer">
        <header>
          <h2>
            {trigger ? tr('Триггер этапа') : tr('Новый триггер')} «{stage.name}»
          </h2>
          <button onClick={onClose} aria-label={tr('Закрыть')}>
            <Close size="md" />
          </button>
        </header>
        <form onSubmit={save}>
          <label>
            {tr('Когда срабатывает')}
            <Select className="field" value={f.event} onChange={e => set('event', e.target.value)}>
              <option value="enter">{tr('При переходе или создании сделки в этапе')}</option>
              <option value="idle">{tr('Сделка без движения на этапе')}</option>
            </Select>
          </label>
          {f.event === 'idle' && (
            <label className="trigger-inline">
              {tr('Нет задач и записей')}
              <input
                className="field"
                type="number"
                min={1}
                max={365}
                value={f.idle_days}
                onChange={e => set('idle_days', e.target.value)}
              />
              {tr('дней')}
            </label>
          )}
          <label>
            {tr('Что сделать')}
            <Select className="field" value={f.action} onChange={e => set('action', e.target.value)}>
              <option value="task">{tr('Поставить задачу')}</option>
              <option value="tag">{tr('Добавить тег')}</option>
              <option value="owner">{tr('Сменить ответственного')}</option>
              <option value="stage">{tr('Перенести в другой этап')}</option>
            </Select>
          </label>
          {f.action === 'task' && (
            <>
              <label>
                {tr('Тип задачи')}
                <Select className="field" value={c.task_type} onChange={e => setC('task_type', e.target.value)}>
                  {[...new Set([...taskTypes, c.task_type])].map(t => (
                    <option key={t} value={t}>
                      {t}
                    </option>
                  ))}
                </Select>
              </label>
              <label>
                {tr('Что нужно сделать')}
                <textarea
                  className="field required-hint"
                  rows={3}
                  maxLength={500}
                  required
                  value={c.title}
                  onChange={e => setC('title', e.target.value)}
                  placeholder={tr('Например: Пингануть {контакт} из {компания}')}
                />
              </label>
              <div className="trigger-chips">
                {tr('Подставить:')}
                {placeholders.map(p => (
                  <button
                    type="button"
                    key={p}
                    onClick={() => setC('title', (c.title ? c.title.trimEnd() + ' ' : '') + p)}
                  >
                    {p}
                  </button>
                ))}
              </div>
              <div className="trigger-inline">
                {tr('Срок через')}
                <input
                  className="field"
                  type="number"
                  min={0}
                  max={365}
                  value={c.due_days}
                  onChange={e => setC('due_days', e.target.value)}
                />
                <Select className="field" value={c.due_mode} onChange={e => setC('due_mode', e.target.value)}>
                  <option value="days">{tr('дней')}</option>
                  <option value="workdays">{tr('рабочих дней')}</option>
                </Select>
                {tr('в')}
                <TimeField
                  value={c.due_time}
                  emptyLabel={tr('Весь день')}
                  ariaLabel={tr('Время задачи')}
                  onChange={value => setC('due_time', value)}
                />
              </div>
              <label>
                {tr('Кому')}
                <PickMenu
                  field
                  label={tr('Кому задача')}
                  placement="auto"
                  value={c.assignee === 'user' ? String(c.user_id || '') : c.assignee}
                  options={[
                    { value: 'deal_owner', label: tr('Ответственному за сделку') },
                    { value: 'actor', label: tr('Тому, кто перевёл сделку') },
                    ...assignable(users, c.assignee === 'user' ? c.user_id : null).map((u: StaffMember) => ({
                      value: String(u.id),
                      label: u.name,
                    })),
                  ]}
                  onChange={v => {
                    if (v === 'deal_owner' || v === 'actor') {
                      setC('assignee', v);
                    } else setF(x => ({ ...x, config: { ...x.config, assignee: 'user', user_id: v } }));
                  }}
                />
              </label>
              <div className="trigger-inline">
                <ImportantToggle value={!!c.important} onChange={v => setC('important', v)} />
              </div>
            </>
          )}
          {f.action === 'tag' && (
            <label>
              {tr('Теги через запятую')}
              <input
                className="field required-hint"
                required
                maxLength={300}
                value={c.tags}
                onChange={e => setC('tags', e.target.value)}
                placeholder={tr('Например: горячий')}
              />
            </label>
          )}
          {f.action === 'owner' && (
            <label>
              {tr('Новый ответственный')}
              <PickMenu
                field
                label={tr('Сотрудник')}
                placement="auto"
                placeholder={tr('Выберите сотрудника')}
                value={String(c.user_id || '')}
                options={assignable(users, c.user_id).map((u: StaffMember) => ({ value: String(u.id), label: u.name }))}
                onChange={v => setC('user_id', v)}
              />
            </label>
          )}
          {f.action === 'stage' && (
            <label>
              {tr('В какой этап')}
              <Select
                className="field"
                required
                value={String(c.stage_id || '')}
                onChange={e => setC('stage_id', e.target.value)}
              >
                <option value="">{tr('Выберите этап')}</option>
                {others.map(s => (
                  <option key={s.id} value={String(s.id)}>
                    {s.name}
                  </option>
                ))}
              </Select>
            </label>
          )}
          {applied && (
            <p className="trigger-applied">
              {tr('Готово: выполнено для')} {applied.done} {tr('из')} {applied.total} {tr('сделок на этапе.')}
            </p>
          )}
          <div className="designer-drawer-actions">
            {trigger && (
              <button type="button" className="designer-remove btn btn-icon btn-sm" onClick={remove} disabled={busy}>
                {tr('Удалить триггер')}
              </button>
            )}
            {trigger && dealsOnStage > 0 && (
              <button type="button" className="trigger-apply btn" onClick={apply} disabled={busy}>
                {tr('Применить к сделкам на этапе (')}
                {dealsOnStage})
              </button>
            )}
            <button type="submit" className="btn btn-primary" disabled={busy}>
              {tr('СОХРАНИТЬ')}
            </button>
          </div>
        </form>
      </div>
    </div>
  );
}
