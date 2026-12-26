import type { CurrentUser, Notification } from './types/api.ts';
// today CRM: уведомления тому, кто обслуживает CRM (право settings.maintenance; раньше — администратору):
// корзина перед удалением навсегда, заявки под подозрением. Их число —
// красная цифра на пункте «Настройки»; перечитываются при входе, раз в 5 минут и при переходе в настройки.
// Туда же — напоминание «Поддержать проект» по графику (rust/crates/crm-core/src/boot/reminders.rs) и новая версия в «Обновлениях»
// (rust/crates/crm-core/src/updates.rs), у каждого своя цифра у раздела; у новой версии она держится до установки. Напоминание «Расскажите о today CRM»
// (rust/crates/crm-core/src/boot/reminders.rs) — у всех сотрудников, цифра у того же «Поддержать проект».
import { useCallback, useEffect, useState } from 'react';
import { api } from './api.ts';
import { quiet } from './quiet.ts';
import { can, isGuestAuth } from './access.ts';

type Reminder = { due: boolean };
type DonateReminder = { due: false } | { due: true; months: number; team: number };
type UpdateBadge = Reminder & { available?: boolean; version?: string };

export function useNotifications(auth: CurrentUser | null, view: string) {
  const [notifications, setNotifications] = useState<Notification[]>([]),
    [donate, setDonate] = useState<DonateReminder | null>(null),
    [update, setUpdate] = useState<UpdateBadge | null>(null),
    [share, setShare] = useState<Reminder | null>(null);
  const userId = auth?.id,
    maintains = can(auth, 'settings.maintenance'),
    // гостю напоминаний нет: раздела «Поддержать проект» у него нет, цифру было бы нечем погасить
    guest = isGuestAuth(auth);
  const loadNotifications = useCallback(() => {
    if (!userId || guest) return;
    api<Reminder>('/me/share-reminder').then(setShare).catch(quiet('напоминание рассказать о CRM'));
    if (!maintains) return;
    api<Notification[]>('/notifications').then(setNotifications).catch(quiet('уведомления'));
    api<DonateReminder>('/me/donate-reminder').then(setDonate).catch(quiet('напоминание о поддержке'));
    api<UpdateBadge>('/updates/badge').then(setUpdate).catch(quiet('новая версия'));
  }, [userId, maintains, guest]);
  useEffect(() => {
    loadNotifications();
    const timer = setInterval(loadNotifications, 300000);
    return () => clearInterval(timer);
  }, [loadNotifications]);
  useEffect(() => {
    if (view === 'settings') loadNotifications();
  }, [view, loadNotifications]);
  return {
    notifications,
    loadNotifications,
    donateDue: !!donate?.due || !!share?.due,
    donate,
    // due — раздел с этой версией ещё не открывали; версия для значка держится, пока её не установили
    updateDue: !!update?.due,
    updateVersion: (update?.available && update.version) || '',
  };
}
