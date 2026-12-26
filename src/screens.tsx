// today CRM: экраны грузятся отдельными файлами при первом открытии (главный файл был 760 КБ); после
// входа остальные подкачиваются в простое (prefetchScreens), так что переходы между разделами остаются мгновенными
import React from 'react';
import { t as tr } from './i18n.ts';
import { quiet } from './quiet.ts';

const SCREENS = {
  DealPage: () => import('./DealPage.tsx'),
  DealSkeleton: () => import('./DealSkeleton.tsx'),
  Reports: () => import('./Reports.tsx'),
  SettingsPage: () => import('./SettingsPage.tsx'),
  SearchPage: () => import('./SearchPage.tsx'),
  InboxPage: () => import('./InboxPage.tsx'),
  // раздел «Диалоги»: переписка в мессенджерах по всем сделкам (rust/crates/crm-core/src/entities/chat_search.rs)
  DialogsPage: () => import('./DialogsPage.tsx'),
  EntityPage: () => import('./EntityPage.tsx'),
  EntityList: () => import('./EntityList.tsx'),
  PipelineDesigner: () => import('./PipelineDesigner.tsx'),
  Duplicates: () => import('./Duplicates.tsx'),
  FilesView: () => import('./FilesView.tsx'),
  PublicLeadForm: () => import('./PublicLeadForm.tsx'),
  // страница приглашения гостя /invite/<токен> — без входа
  InvitePage: () => import('./InvitePage.tsx'),
  TasksView: () => import('./TasksView.tsx'),
  MobileTasks: () => import('./MobileTasks.tsx'),
  MobileDay: () => import('./MobileDay.tsx'),
  MobileSearch: () => import('./MobileSearch.tsx'),
  MobileDeals: () => import('./MobileDeals.tsx'),
  MobileEntities: () => import('./MobileEntities.tsx'),
  DealQuickPanel: () => import('./DealQuickPanel.tsx'),
  // окно чата справа и плашки свёрнутых (src/ChatDock.tsx)
  ChatWindow: () => import('./ChatWindow.tsx'),
  ChatRoot: () => import('./ChatRoot.tsx'),
  // окно «Такой контакт уже есть» (src/duplicate-ask.ts)
  DuplicateDialog: () => import('./DuplicateDialog.tsx'),
  // окно «Копировать воронку» из меню «Сделки»
  PipelineCopyDialog: () => import('./PipelineCopyDialog.tsx'),
  // окна по кнопке (запас бюджета главного файла): «Вид карточки» воронки, «Управление тегами»
  DealCardLayoutEditor: () => import('./DealCardLayoutEditor.tsx'),
  DealTagManager: () => import('./DealTagManager.tsx'),
};
export const DealPage = React.lazy(SCREENS.DealPage);
export const DealSkeleton = React.lazy(SCREENS.DealSkeleton);
export const Reports = React.lazy(SCREENS.Reports);
export const SettingsPage = React.lazy(SCREENS.SettingsPage);
export const SearchPage = React.lazy(SCREENS.SearchPage);
export const InboxPage = React.lazy(SCREENS.InboxPage);
export const DialogsPage = React.lazy(SCREENS.DialogsPage);
export const MailingPage = React.lazy(() => import('./MailingPage.tsx'));
// В main вид записи и сама запись хранятся в отдельных состояниях, поэтому при загрузке экрана
// типы обоих свойств берём из его параметров без сужения по полю kind.
type EntityProps = React.ComponentProps<typeof import('./EntityPage.tsx').default>;
export const EntityPage = React.lazy(SCREENS.EntityPage) as React.ComponentType<Pick<EntityProps, keyof EntityProps>>;
export const EntityList = React.lazy(SCREENS.EntityList);
export const PipelineDesigner = React.lazy(SCREENS.PipelineDesigner);
export const Duplicates = React.lazy(SCREENS.Duplicates);
export const FilesView = React.lazy(SCREENS.FilesView);
export const PublicLeadForm = React.lazy(SCREENS.PublicLeadForm);
export const InvitePage = React.lazy(SCREENS.InvitePage);
export const TasksView = React.lazy(SCREENS.TasksView);
export const MobileTasks = React.lazy(SCREENS.MobileTasks);
export const MobileDay = React.lazy(SCREENS.MobileDay);
export const MobileSearch = React.lazy(SCREENS.MobileSearch);
export const MobileDeals = React.lazy(SCREENS.MobileDeals);
export const MobileEntities = React.lazy(SCREENS.MobileEntities);
export const DealQuickPanel = React.lazy(SCREENS.DealQuickPanel);
export const ChatWindow = React.lazy(SCREENS.ChatWindow);
export const ChatRoot = React.lazy(SCREENS.ChatRoot);
export const DuplicateDialog = React.lazy(SCREENS.DuplicateDialog);
export const PipelineCopyDialog = React.lazy(SCREENS.PipelineCopyDialog);
export const DealCardLayoutEditor = React.lazy(SCREENS.DealCardLayoutEditor);
export const DealTagManager = React.lazy(SCREENS.DealTagManager);
let prefetched = false;
export const prefetchScreens = () => {
  if (prefetched) return;
  prefetched = true;
  const idle = window.requestIdleCallback || ((fn: IdleRequestCallback) => setTimeout(fn, 1200));
  idle(() => Object.values(SCREENS).forEach(load => load().catch(quiet('загрузка экранов заранее'))));
};
export const ScreenLoading = () => <div className="center-load">{tr('Загружаем…')}</div>;
