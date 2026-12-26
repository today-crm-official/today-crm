import type { CurrentUser } from './types/api.ts';
import { t } from './i18n.ts';
import { readLocal } from './storage.ts';
import { can } from './access.ts';
// today CRM: вкладки «Отчётов» — одни и те же на экране отчётов и в подменю по наведению.
// Каждая вкладка — по своему праву (reports.<вкладка>), журнал — ещё и с правом видеть примечания и историю (как его
// маршрут). «Мой день» — первым: им пользуется сам менеджер.
type Auth = Pick<CurrentUser, 'rights'> | null | undefined;
export const REPORT_TABS: [key: string, label: string][] = [
  ['day', t('Мой день')],
  ['ceo', t('Директору')],
  ['rop', t('Руководителю продаж')],
  ['compare', t('Сравнение менеджеров')],
  ['control', t('Контроль менеджера')],
  ['journal', t('Журнал действий')],
];
export const REPORT_TAB_KEY = 'today.reports.tab';
const tabAllowed = (auth: Auth, key: string) =>
  can(auth, 'reports.' + key) && (key !== 'journal' || can(auth, 'see.notes'));
export const reportTabs = (auth: Auth) => REPORT_TABS.filter(([key]) => tabAllowed(auth, key));
// пункт «Отчёты» в меню — только по правам: есть хоть одна вкладка. Прежний сотрудник со «своими» сделками до ролей
// пункта не видел, теперь видит: цифры сервер сужает до его данных
export const reportsInMenu = (auth: Auth) => reportTabs(auth).length > 0;
export const storedReportTab = () => readLocal(REPORT_TAB_KEY) || 'ceo';
// вкладка, которую экран показывает и запрашивает: выбранная (запомненная, из «Моих отчётов», из ссылки), если на неё
// есть право, иначе первая доступная; без вкладок — null, и экран ничего не запрашивает (сервер ответил бы 403)
export const effectiveReportTab = (auth: Auth, tab: string) => {
  const keys = reportTabs(auth).map(([key]) => key);
  return keys.includes(tab) ? tab : (keys[0] ?? null);
};
