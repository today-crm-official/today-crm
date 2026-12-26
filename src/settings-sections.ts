import type { CurrentUser } from './types/api.ts';
import { t } from './i18n.ts';
import { can, canAny, canConfigureTelegram, isGuestAuth, isOwnerAuth } from './access.ts';
// today CRM: разделы «Настроек» — одни и те же слева на экране настроек и в подменю по наведению.
// Разделы по правам: «Уведомления», «Обслуживание», «Обновления» — settings.maintenance; «Причины отказа» —
// settings.pipelines; «Интеграции» — settings.integrations; «Переезд из другой CRM» — только владелец (isOwnerAuth, как на
// сервере mayMigrate); «Роли» — settings.roles. Остальные — всем сотрудникам, правка внутри — по праву маршрута.
// «Поддержать проект» — всем, включая гостя, отдельной строкой вне папок. Раздел
// обязателен по лицензии (AGPLv3, условие 7(b), см. NOTICE): убирать его из меню и прятать от кого-либо нельзя.
// Гостю — личный блок: пароль, язык, тема в «Общих настройках», и «Поддержать проект».
// Папки: пять папок по смыслу.
// «Значки» из меню убраны, каталог открывается по адресу /settings#icons — HIDDEN_SECTIONS.

type Auth = CurrentUser | null | undefined;
export type SettingsSection = [key: string, label: string, folder: string | null];

export const SETTINGS_FOLDERS: [folder: string, label: string][] = [
  ['account', 'Аккаунт'],
  ['team', 'Команда'],
  ['deals', 'Сделки'],
  ['data', 'Данные'],
  ['system', 'Система'],
];

const allowed = (right: boolean, ...section: SettingsSection): SettingsSection[] => (right ? [section] : []);

// раздел → [ключ, подпись, папка]; папка null — строка вне папок
export function settingsSections(auth: Auth): SettingsSection[] {
  const donate: SettingsSection = ['donate', t('Поддержать проект'), null];
  if (isGuestAuth(auth)) return [['general', t('Общие настройки'), null], donate];
  const maintenance = can(auth, 'settings.maintenance'),
    pipelines = can(auth, 'settings.pipelines'),
    integrations = can(auth, 'settings.integrations');
  return [
    ['general', t('Общие настройки'), 'account'],
    ...allowed(canAny(auth, 'api.mcp', 'api.personal'), 'keys', t('Ключи API и MCP'), 'account'),
    ['users', t('Пользователи'), 'team'],
    ...allowed(can(auth, 'settings.roles'), 'roles', t('Роли'), 'team'),
    ['pipelines', t('Воронки и этапы'), 'deals'],
    ['fields', t('Поля'), 'deals'],
    ...allowed(pipelines, 'loss-reasons', t('Причины отказа'), 'deals'),
    ...allowed(integrations, 'message-templates', t('Шаблоны сообщений'), 'data'),
    ...allowed(integrations, 'auto-replies', t('Автоответы'), 'data'),
    ...allowed(canConfigureTelegram(auth), 'telegram', t('Telegram'), 'data'),
    ...allowed(integrations, 'integrations', t('Интеграции'), 'data'),
    ...allowed(isOwnerAuth(auth), 'migration', t('Переезд из другой CRM'), 'data'),
    ['trash', t('Корзина'), 'data'],
    ...allowed(maintenance, 'notifications', t('Уведомления'), 'system'),
    ...allowed(maintenance, 'maintenance', t('Обслуживание'), 'system'),
    ...allowed(maintenance, 'updates', t('Обновления'), 'system'),
    donate,
  ];
}

// разделы вне меню: открываются только по адресу, если есть право
export const HIDDEN_SECTIONS = (auth: Auth) => (can(auth, 'settings.pipelines') ? ['icons'] : []);

// меню по папкам: [{ folder, label, items }] — у строки вне папок folder null; пустые папки не показываются
export function settingsMenu(sections: SettingsSection[]) {
  const out: { folder: string | null; label: string; items: SettingsSection[] }[] = [];
  for (const [folder, label] of SETTINGS_FOLDERS) {
    const items = sections.filter(s => s[2] === folder);
    if (items.length) out.push({ folder, label: t(label), items });
  }
  for (const item of sections.filter(s => !s[2])) out.push({ folder: null, label: item[1], items: [item] });
  return out;
}
