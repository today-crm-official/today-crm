import { useCallback, useEffect, useRef, useState } from 'react';
import type { Channel, CurrentUser, Pipeline, Role, StaffMember, Task } from './types/api.ts';
import type { Api } from './api.ts';
import { intlLocale, t } from './i18n.ts';

type Auth = CurrentUser | null | undefined;
type Id = string | number | null | undefined;
type List<T> = T[] | null | undefined;
// что сверяют зеркала политики: роль из /api/roles или пустая роль сотрудника без роли
type RoleAccess = Pick<Role, 'rights' | 'deal_scope' | 'pipeline_scope'> & { id?: number; kind: string | null };
// окно сотрудника зовёт проверки и до того, как поля нового сотрудника заполнены
type StaffDraft = Partial<
  Pick<StaffMember, 'id' | 'group_id' | 'role_id' | 'role_kind' | 'pipeline_ids' | 'pipelines_hidden'>
>;

// Права в браузере: сервер отдаёт в /api/me список кодов прав роли, интерфейс сверяет код, а не имя роли.
export const can = (auth: Pick<CurrentUser, 'rights'> | null | undefined, code: string) =>
  Array.isArray(auth?.rights) && auth.rights.includes(code);
// хотя бы одно из прав (как needAny у маршрута)
export const canAny = (auth: Auth, ...codes: string[]) => codes.some(code => can(auth, code));
// роль администратора (вид роли owner из /api/me)
export const isOwnerAuth = (auth: Auth) => auth?.role_kind === 'owner';
// видит команду: администратор и роль «своего отдела». Для элементов, за которыми на сервере нет своего права
// (фильтр «Ответственные» в поиске, «Менеджеры» в задачах): прежний сотрудник с доступом «все» их не видел — и не видит
export const seesTeam = (auth: Auth) => isOwnerAuth(auth) || auth?.deal_scope === 'group';
// перенос и переоткрытие задачи: администратор — любую, остальные — только свою. Решает сервер (mayRescheduleTask
// в rust/crates/crm-core/src/access.rs); браузер только не показывает кнопок, которые ответят отказом
export const mayRescheduleTask = (auth: Auth, task: Partial<Pick<Task, 'owner_id'>> | null | undefined) =>
  !!auth && !!task && (isOwnerAuth(auth) || (task.owner_id != null && String(task.owner_id) === String(auth.id)));

// «Копировать» в меню воронки — только администратор (зеркало may_copy_pipeline в rust/crates/crm-core/src/access/actions.rs; маршрут ещё
// требует settings.pipelines и deals.create, они у администратора всегда есть)
export const mayCopyPipeline = (auth: Auth) => isOwnerAuth(auth);
// массовое «Копировать в» — право создавать сделки (объявление POST /api/deals/bulk-copy)
export const mayCopyDeals = (auth: Auth) => can(auth, 'deals.create');

// чек-лист задачи: пункты — часть задачи из see.notes, правит тот, кто их видит и правит задачи. Решает сервер
// (rust/crates/crm-core/src/access/actions.rs, AddChecklist); браузер только не показывает кнопок, которые ответят отказом
export const canEditChecklist = (auth: Auth) => can(auth, 'tasks.edit') && can(auth, 'see.notes');

// Кого можно назначить ответственным: отключённые не предлагаются, но тот, кто уже стоит в записи, остаётся в списке,
// чтобы поле показывало его имя (старые записи не теряют ответственного). Гость не предлагается никогда, даже нынешний:
// ответственным он не бывает (зеркало activeUserExists и mayAssignOwner сервера)
export const assignable = <T extends Pick<StaffMember, 'id' | 'role_kind' | 'disabled_at'>>(
  users: List<T>,
  currentId?: Id,
): T[] =>
  (users || []).filter(
    user =>
      user.role_kind !== 'guest' && (!user.disabled_at || (currentId != null && String(user.id) === String(currentId))),
  );

// роль, которую можно назначить сотруднику: гостевая — нет, гость появляется только по приглашению.
// Решает сервер (rust/crates/crm-core/src/access.rs, assignable: ещё и несовместимые сочетания прав, их роль сохранить нельзя);
// браузер только не предлагает гостя
export const assignableRole = (role: Pick<Role, 'kind'> | null | undefined) => !!role && role.kind !== 'guest';

// перевести с роли from на роль to (зеркало roleChangeError сервера): через границу гостя — нельзя, гостевую на
// гостевую — можно, обычную — если её можно назначить. Для переноса сотрудников удаляемой роли
export const roleMoveAllowed = (
  from: Pick<Role, 'kind'> | null | undefined,
  to: Pick<Role, 'kind'> | null | undefined,
) => !!to && (from?.kind === 'guest') === (to.kind === 'guest') && (to.kind === 'guest' || assignableRole(to));

// из кого выбирать ответственного (видимость сделок сотрудника, /api/me deal_scope): свои — только я; отдел — сотрудники
// моего отдела, включая отключённых (их записи видны, окно само уберёт их из выбора через assignable); без отдела —
// только я; все — все. Для окон, которые сами зовут assignable(users, нынешний)
export function ownerPool(auth: Auth, users: List<StaffMember>): StaffMember[] {
  if (!auth) return [];
  if (auth.deal_scope === 'all') return users || [];
  if (auth.deal_scope === 'group' && auth.group_id != null)
    return (users || []).filter(user => String(user.group_id) === String(auth.group_id));
  return [auth];
}

// кого можно назначить ответственным: свои — [я]; отдел — включённые сотрудники отдела; все — включённые.
// Нынешний ответственный (currentId) остаётся в списке, если он в пределах видимости. Решает сервер (mayAssignOwner)
export const ownerChoices = (auth: Auth, users: List<StaffMember>, currentId?: Id) =>
  auth?.deal_scope === 'all' || auth?.deal_scope === 'group'
    ? assignable(ownerPool(auth, users), currentId)
    : ownerPool(auth, users);

// --- экран «Роли» ---

// ширина видимости — как в rust/crates/crm-core/src/access.rs: свои < отдела < все; назначенные воронки < все
const DEAL_RANK = { own: 0, group: 1, all: 2 };
const PIPELINE_RANK = { assigned: 0, all: 1 };
const rankOf = (table: Record<string, number>, key: unknown) =>
  typeof key === 'string' && Object.hasOwn(table, key) ? table[key] : null;

// роль не шире своей (зеркало roleWithin): все её права есть у меня, видимость и воронки не шире моих.
// role — вид роли из /api/roles (действующие права и видимость), auth — /api/me
function roleWithinAuth(auth: Auth, role: RoleAccess | null | undefined) {
  if (!auth || !role) return false;
  if (isOwnerAuth(auth)) return true;
  if (!Array.isArray(role.rights) || !role.rights.every(code => can(auth, code))) return false;
  const deal = rankOf(DEAL_RANK, role.deal_scope),
    pipeline = rankOf(PIPELINE_RANK, role.pipeline_scope),
    myDeal = rankOf(DEAL_RANK, auth.deal_scope),
    myPipeline = rankOf(PIPELINE_RANK, auth.pipeline_scope);
  return (
    deal !== null &&
    pipeline !== null &&
    myDeal !== null &&
    myPipeline !== null &&
    deal <= myDeal &&
    pipeline <= myPipeline
  );
}

// править или удалять роль (зеркало mayChangeRole): роль владельца — никто, свою — только владелец, остальные — роли
// не шире своей. Решает сервер; браузер показывает такую роль только для чтения
export const mayEditRole = (auth: Auth, role: Role | null | undefined) =>
  !!auth &&
  !!role &&
  role.kind !== 'owner' &&
  (isOwnerAuth(auth) || (String(role.id) !== String(auth.role_id) && roleWithinAuth(auth, role)));

// назначить роль или перевести на неё сотрудников удаляемой (зеркало mayAssignRole): не шире своей, роль владельца —
// только владелец
export const mayAssignRole = (auth: Auth, role: Role | null | undefined) =>
  !!role && (role.kind === 'owner' ? isOwnerAuth(auth) : roleWithinAuth(auth, role));

// что даёт роль, коротко: владелец — «всё»; гостевая — «назначенные воронки, только чтение»; иначе видимость
// сделок, «назначенные воронки», «без удаления». Подпись под выбором роли в окне сотрудника
export function roleDescription(role: Partial<Role> | null | undefined) {
  if (role?.kind === 'owner') return t('всё');
  if (role?.kind === 'guest') return t('назначенные воронки, только чтение');
  const parts = [
    role?.deal_scope === 'all' ? t('все сделки') : role?.deal_scope === 'group' ? t('сделки отдела') : t('свои сделки'),
  ];
  if (role?.pipeline_scope === 'assigned') parts.push(t('назначенные воронки'));
  if (!role?.rights?.includes('deals.delete')) parts.push(t('без удаления'));
  return parts.join(', ');
}

// подпись роли в списке: «N · сводка», N — включённые сотрудники роли
export const roleSummary = (role: Partial<Role> | null | undefined) => `${role?.users ?? 0} · ${roleDescription(role)}`;

// --- окно сотрудника и список «Пользователи» ---

// роли, которые я могу назначить (зеркало assignable сервера): гостевая — нет (гость — по
// приглашению), роль владельца — только владельцу, остальные — не шире своей
export const assignableRoles = (auth: Auth, roles: List<Role>) =>
  (roles || []).filter(role => assignableRole(role) && mayAssignRole(auth, role));

// поставить сотрудника в отдел (зеркало mayPlaceInGroup): владелец и кто видит все сделки — в любой; остальные —
// только в свой (без отдела — только если сам без отдела)
export const mayPlaceInGroupAuth = (auth: Auth, groupId: Id) =>
  !!auth && (isOwnerAuth(auth) || auth.deal_scope === 'all' || String(groupId ?? '') === String(auth.group_id ?? ''));

// роль сотрудника по номеру; без роли политика считает права пустыми, видимость — «свои» и «назначенные воронки»
const NO_ROLE: RoleAccess = { kind: null, rights: [], deal_scope: 'own', pipeline_scope: 'assigned' };
const roleOfUser = (user: StaffDraft, roles: List<Role>): RoleAccess =>
  (roles || []).find(role => String(role.id) === String(user.role_id)) || NO_ROLE;

// менять сотрудника: данные, роль, пароль, отключение, его история (зеркало mayManageUser). Владелец — всех;
// остальные — не себя и не владельцев, роль сотрудника не шире своей, при видимости не «все» — только свой отдел,
// при назначенных воронках — только с воронками из своего набора. user — строка /api/users (pipelines_hidden —
// у сотрудника есть воронки, которых кадровик не видит), roles — /api/roles. Решает сервер; окно без права —
// только для чтения
export function mayManageUserAuth(auth: Auth, user: StaffDraft | null | undefined, roles: List<Role>) {
  if (!auth || !user) return false;
  if (isOwnerAuth(auth)) return true;
  if (String(user.id) === String(auth.id)) return false;
  const role = roleOfUser(user, roles);
  if (user.role_kind === 'owner' || role.kind === 'owner') return false;
  if (!mayPlaceInGroupAuth(auth, user.group_id)) return false;
  if (!roleWithinAuth(auth, role)) return false;
  if (auth.pipeline_scope === 'all') return true;
  if (user.pipelines_hidden) return false;
  const mine = new Set((auth.pipeline_ids || []).map(String));
  return (user.pipeline_ids || []).every(id => mine.has(String(id)));
}

// --- приглашение гостя ---

// выдать воронки (зеркало mayAssignPipelines): владелец и кто видит все воронки — любые, остальные — из своих
// назначенных (auth.pipeline_ids из /api/me)
const mayAssignPipelinesAuth = (auth: Auth, ids: number[]) => {
  if (!auth || !Array.isArray(ids)) return false;
  if (isOwnerAuth(auth) || auth.pipeline_scope === 'all') return true;
  const mine = new Set((auth.pipeline_ids || []).map(String));
  return ids.every(id => mine.has(String(id)));
};

// пригласить гостя на роль и воронки (зеркало mayInviteGuest): роль гостевая и не шире своей (гость видит все сделки
// своих воронок — значит, приглашает только тот, кто сам видит все сделки), воронки — хотя бы одна и в пределах своих.
// Решает сервер; окно не предлагает того, на что он ответит отказом
export const mayInviteGuestAuth = (auth: Auth, role: Role | null | undefined, pipelineIds: number[]) =>
  role?.kind === 'guest' &&
  mayAssignRole(auth, role) &&
  Array.isArray(pipelineIds) &&
  pipelineIds.length > 0 &&
  mayAssignPipelinesAuth(auth, pipelineIds);

// гостевые роли для окна приглашения (role — вид из /api/roles); пусто — кнопки «Пригласить гостя» нет
export const inviteRoles = (auth: Auth, roles: List<Role>) =>
  (roles || []).filter(role => role.kind === 'guest' && mayAssignRole(auth, role));

// воронки для окна приглашения: те, что я могу выдать
export const invitePipelines = (auth: Auth, pipelines: List<Pipeline>) =>
  (pipelines || []).filter(pipe => mayAssignPipelinesAuth(auth, [pipe.id]));

// --- гость ---

// гость: вид роли guest из /api/me. Меню, настройки и окна гостя решаются по виду роли, без имени роли
export const isGuestAuth = (auth: Auth) => auth?.role_kind === 'guest';

// разделы, которых у гостя нет: «Задачи», «Поиск», «База» с карточками списков и «Файлами», «Входящие»,
// настройка воронки. Старая ссылка на них ведёт на «Сделки». Карточка контакта или компании из сделки остаётся
export const GUEST_HIDDEN_VIEWS = Object.freeze([
  'tasks',
  'search',
  'lists',
  'contacts',
  'companies',
  'all',
  'files',
  'inbox',
  'pipeline-settings',
]);

// раздел скрыт: у гостя — разделы GUEST_HIDDEN_VIEWS, на телефоне — разделы, которых там нет (phoneHidden,
// src/phone.ts PHONE_HIDDEN_VIEWS). Куда вести вместо него — homeView
// «today» («Мой день») — только с правом reports.day
export const viewHidden = (auth: Auth, view: string, phoneHidden: readonly string[] = []) =>
  phoneHidden.includes(view) ||
  (isGuestAuth(auth) && GUEST_HIDDEN_VIEWS.includes(view)) ||
  (view === 'today' && !can(auth, 'reports.day')) ||
  (view === 'chats' && !seesChats(auth));

// первый экран: на телефоне — «Мой день», без права на него — «Мои задачи»;
// у гостя задач нет — «Сделки» и на телефоне
export const homeView = (auth: Auth, phone: boolean) =>
  phone && !isGuestAuth(auth) ? (can(auth, 'reports.day') ? 'today' : 'tasks') : 'deals';

// день срока по Москве, как его пишет сервер (rust/crates/crm-core/src/auth/manage/invites.rs, access_text): «15 декабря»; год — если
// срок не в текущем году по Москве: «15 января 2027». until — unix-секунды, now — миллисекунды
const MOSCOW = 'Europe/Moscow';
function accessDay(until: number, now: number) {
  const at = new Date(until * 1000);
  const yearOf = (date: Date) => new Intl.DateTimeFormat('en', { year: 'numeric', timeZone: MOSCOW }).format(date);
  const withYear = yearOf(at) !== yearOf(new Date(now));
  const parts = new Intl.DateTimeFormat(intlLocale(), {
    day: 'numeric',
    month: 'long',
    ...(withYear ? { year: 'numeric' } : {}),
    timeZone: MOSCOW,
  }).formatToParts(at);
  // без хвоста после года: «15 января 2027», а не «15 января 2027 г.»
  const last = withYear ? parts.findLastIndex(part => part.type === 'year') : parts.length - 1;
  return parts
    .slice(0, last + 1)
    .map(part => part.value)
    .join('');
}

// срок доступа: «до 15 декабря» или «без срока» (подпись в окне сотрудника: «сейчас: до 15 декабря»)
export const accessTermText = (until: number | null | undefined, now = Date.now()) =>
  until == null ? t('без срока') : t('до {0}', { 0: accessDay(until, now) });

// строка внизу меню гостя: «Гостевой доступ до 15 декабря» или «Гостевой доступ без срока»
export const guestAccessText = (auth: Auth, now = Date.now()) =>
  auth?.access_until == null
    ? t('Гостевой доступ без срока')
    : t('Гостевой доступ до {0}', { 0: accessDay(auth.access_until, now) });

// роли в окне сотрудника: у гостя — только гостевые не шире моей (гостя не переводят в сотрудники), у сотрудника —
// назначаемые (assignableRoles). Нынешняя роль остаётся в списке, даже если её назначить нельзя
export function userRoleChoices(auth: Auth, roles: List<Role>, user: StaffDraft | null | undefined) {
  const current = (roles || []).find(role => String(role.id) === String(user?.role_id));
  const guest = user?.role_kind === 'guest' || current?.kind === 'guest';
  const choices = guest
    ? (roles || []).filter(role => role.kind === 'guest' && mayAssignRole(auth, role))
    : assignableRoles(auth, roles);
  return (roles || []).filter(role => choices.includes(role) || role === current);
}

// --- карточка сделки и доска: право кнопки — право маршрута ---

// что может сотрудник в карточке сделки; у гостя нет ни одного права записи, и карточка читается без кнопок правки.
// Каждое поле называет маршрут, который вызывает кнопка (tests/access-declarations.json)
export function dealCardRights(auth: Auth) {
  const edit = can(auth, 'deals.edit');
  return {
    // PATCH /deals/:id, связи и коммуникации сделки, PUT значений полей, теги: название, этап, воронка, поля
    edit,
    // PATCH /contacts/:id: поля контакта (должность, телефон, почта)
    editContact: can(auth, 'contacts.edit'),
    // POST /deals/:id/contacts/new: нужны оба права
    createContact: edit && can(auth, 'contacts.create'),
    // POST /companies: новая компания прямо из поля сделки
    createCompany: can(auth, 'contacts.create'),
    // DELETE /deals/:id
    remove: can(auth, 'deals.delete'),
    // POST /tasks
    addTask: can(auth, 'tasks.create'),
    // PATCH /tasks/:id: выполнить, отметить важной
    editTask: can(auth, 'tasks.edit'),
    // PATCH /deals/:id/notes/:noteId: закрепить примечание (право то же, что на создание)
    note: can(auth, 'notes.create'),
    // POST /api/attachments/...
    upload: can(auth, 'files.upload'),
  };
}

// виды записи в форме под лентой: примечание — notes.create, задача и «Пинг», «Встреча», «КП» — tasks.create,
// звонок, письмо, сообщение — deals.edit (POST /deals/:id/communications)
export const composerKinds = (auth: Auth) => ({
  note: can(auth, 'notes.create'),
  task: can(auth, 'tasks.create'),
  communication: can(auth, 'deals.edit'),
});

// форма нужна, если открыт хотя бы один вид записи
export const canCompose = (auth: Auth) => Object.values(composerKinds(auth)).some(Boolean);

// перенос карточки по доске: PATCH /deals/:id и PUT /deals/:id/position — deals.edit
export const canDragDeal = (auth: Auth) => can(auth, 'deals.edit');

// быстрое окно сделки (счётчики задач на карточке): ставит и закрывает задачи, двигает этап
export const canQuickPanel = (auth: Auth) => canAny(auth, 'tasks.create', 'tasks.edit', 'deals.edit');

// звонки и переписка из CRM (/api/me → comms): кнопка «Через телефонию» — POST /deals/:id/call, строки «— в CRM» —
// POST /deals/:id/messages. Сервер отдаёт их только тому, кому можно (право deals.edit, вход из браузера)
export const canCallService = (auth: Auth) => !!auth?.comms?.call;
export const writeChannels = (auth: Auth): Channel[] =>
  Array.isArray(auth?.comms?.channels) ? auth.comms.channels : [];

// Список отправителей может измениться прямо в открытом чате. Встроенный чат и отбор «Диалогов»
// используют один снимок. При сбое оставляем последний ответ, при смене сотрудника — только его данные.
export function useMessengerAccounts(auth: CurrentUser, api: Api, active = true) {
  const [snapshot, setSnapshot] = useState<CurrentUser | null>(null);
  const revision = useRef(0);
  const refresh = useCallback(async () => {
    const current = ++revision.current;
    try {
      const me = await api<CurrentUser>('/me');
      if (current === revision.current && me.id === auth.id) setSnapshot(me);
    } catch {
      // Повторим при следующем обновлении.
    }
  }, [api, auth.id]);
  useEffect(() => {
    if (!active) return;
    const update = () => {
      if (!document.hidden) void refresh();
    };
    update();
    const timer = setInterval(update, 60000);
    document.addEventListener('visibilitychange', update);
    return () => {
      clearInterval(timer);
      document.removeEventListener('visibilitychange', update);
    };
  }, [active, refresh]);
  return { channels: writeChannels(snapshot?.id === auth.id ? snapshot : auth), refresh };
}

export const accountFilter = (channels: Channel[], code: string) =>
  channels.some(item => item.code === code) ? code : '';
export const accountStatus = (channel: Pick<Channel, 'status'> | null | undefined) =>
  channel?.status === 'reauth'
    ? t('Нужен повторный вход')
    : channel?.status === 'offline'
      ? t('Нет связи')
      : channel?.status === 'online'
        ? t('В сети')
        : '';

// окно чата: видит тот, кто видит переписку (see.notes); гостевой доступ окна не видит. Писать —
// по каналам writeChannels (deals.edit, вход из браузера). Файлы к сообщению — POST /attachments/deal/:id и право
// mayAttachDealFiles сервера (files.upload и see.files). Ответ собеседнику по его номеру или нику — с контактными
// данными (mayAddressPeer сервера), без них — контакту переписки
// ящики почты, с которых сотрудник пишет из CRM (/api/me → comms.mail): общие и свой личный
export const mailboxes = (auth: Auth) => (Array.isArray(auth?.comms?.mail) ? auth.comms.mail : []);
export const canOpenChat = (auth: Auth) => !!auth && !isGuestAuth(auth) && can(auth, 'see.notes');
export const canConfigureTelegram = (auth: Auth) =>
  auth?.telegram_portal === true && isOwnerAuth(auth) && can(auth, 'settings.integrations');
// Владелец облачной CRM может перейти к подключению и из пустого списка диалогов.
export const seesChats = (auth: Auth) => canOpenChat(auth) && (!!auth?.chats || canConfigureTelegram(auth));
export const canManageMailings = (auth: Auth) =>
  canOpenChat(auth) && can(auth, 'deals.edit') && can(auth, 'settings.integrations');
export const canAttachChatFiles = (auth: Auth) => can(auth, 'files.upload') && can(auth, 'see.files');
export const canAddressPeer = (auth: Auth) => can(auth, 'see.contact_details');
