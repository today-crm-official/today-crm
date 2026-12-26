import type { Currency, CurrentUser, Language, ServiceNotice } from './types/api.ts';
// today CRM: что делается после входа сотрудника: экраны подкачиваются в простое; язык и валюта (свой язык
// сотрудника или язык CRM, другой, чем сейчас, — перезагрузка на нужном); тема, скин и шаг пинга — выбор сотрудника
// с сервера, одинаковый на компьютере и телефоне; время в CRM для «Журнала действий» (src/presence.ts).
import { useEffect, useState } from 'react';
import { api } from './api.ts';
import { setLang, urlLang } from './i18n.ts';
import { setCurrency } from './money.ts';
import { adoptTheme } from './theme.ts';
import { adoptSkin } from './skins/skin.ts';
import { adoptPingDays } from './ping-days.ts';
import { startPresence } from './presence.ts';
import { prefetchScreens } from './screens.tsx';
import { quiet } from './quiet.ts';

type Settings = { currency: Currency; lang: Language };
export type SavedReport = { id: number; name: string; tab: string; filters: Record<string, unknown> };

export function useSignedInSetup(auth: CurrentUser | null) {
  useEffect(() => {
    if (auth) prefetchScreens();
  }, [auth]);
  useEffect(() => {
    if (!auth?.id) return;
    api<Settings>('/settings')
      .then(settings => {
        setCurrency(settings.currency);
        // язык из адреса (?lang, public/theme-boot.js) в этой вкладке важнее языка с сервера: ссылка промо-сайта
        // ведёт в демо на языке сайта, а у демо-директора свой язык
        if (!urlLang()) setLang(auth.lang || settings.lang);
      })
      .catch(quiet('язык и валюта'));
  }, [auth?.id, auth?.lang]);
  useEffect(() => {
    if (auth?.id) adoptTheme(auth.theme);
  }, [auth?.id, auth?.theme]);
  // скин на телефоне не применяется
  useEffect(() => {
    if (auth?.id) adoptSkin(auth.skin);
  }, [auth?.id, auth?.skin]);
  useEffect(() => {
    if (auth?.id) adoptPingDays(auth.ping_days);
  }, [auth?.id, auth?.ping_days]);
  const user = auth?.id;
  const [notice, setNotice] = useState<(ServiceNotice & { user: number }) | null>(null);
  useEffect(() => {
    if (!user) return;
    return startPresence(value => setNotice(value ? { user, ...value } : null));
  }, [user]);
  return notice?.user === user ? notice : null;
}

// «Мои отчёты» в подменю «Отчёты»: читаются при открытии подменю и после «Сохранить отчёт» (событие страницы)
export function useSavedReportsSync(sectionMenu: string | null, setSavedReports: (reports: SavedReport[]) => void) {
  useEffect(() => {
    if (sectionMenu !== 'reports') return;
    api<SavedReport[]>('/me/reports').then(setSavedReports).catch(quiet('мои отчёты'));
  }, [sectionMenu, setSavedReports]);
  useEffect(() => {
    const changed = () => api<SavedReport[]>('/me/reports').then(setSavedReports).catch(quiet('мои отчёты'));
    window.addEventListener('saved-reports-changed', changed);
    return () => window.removeEventListener('saved-reports-changed', changed);
  }, [setSavedReports]);
}
