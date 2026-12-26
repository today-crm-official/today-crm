import type { DealFilterState } from '../deal-filter-chips.ts';
// apiPage собирает одну страницу из тела ответа и заголовков X-Total-Count, X-Next-Offset и X-Next-Before.
export type Page<T> = {
  items: T[];
  total: number;
  next: number | null;
  before: number | null;
};

// До первого ответа у списка ещё нет курсора.
export type ListPage<T> = Pick<Page<T>, 'items' | 'total' | 'next'>;

export type Currency = 'RUB' | 'USD' | 'EUR' | 'RSD';
export type Language = 'ru' | 'en' | 'sr';

// /api/me содержит личные настройки. В справочнике сотрудников состав полей другой.
export type CurrentUser = {
  email: string;
  role_id: number | null;
  role_name: string | null;
  chats: boolean;
  telegram_portal?: true;
  id: number;
  name: string;
  rights: string[];
  role_kind: string;
  deal_scope: 'own' | 'group' | 'all';
  pipeline_scope: 'all' | 'assigned';
  // назначенные воронки, null — доступны все
  pipeline_ids: number[] | null;
  // срок доступа гостя в unix-секундах, null — без срока
  access_until: number | null;
  group_id: number | null;
  lang: Language | '';
  theme: string;
  skin: string;
  ping_days: number;
  comms: { call: boolean; channels: Channel[]; mail: { id: number; name: string; mailbox: string }[] };
};

export type ServiceNotice = {
  id: number;
  title: string;
  message: string;
  remaining_ms: number;
};

export type Company = {
  id: number;
  name: string;
  phone: string;
  email: string;
  website: string;
  address: string;
};

export type Contact = Pick<Company, 'id' | 'name' | 'phone' | 'email'> & {
  company_id: number | null;
  company_name: string | null;
  work_phone: string;
};

export type Records = { contact: Contact; company: Company };

// Строку сделки возвращают и список, и доска. Поля компании приходят из LEFT JOIN.
export type Deal = {
  loss_reason: string;
  id: number;
  name: string;
  price: number;
  pipeline_id: number;
  stage_id: number;
  board_position: number | null;
  stage_color: string;
  source: string;
  tags: string;
  updated_at: string;
  contact_count: number;
  contact_id: number | null;
  custom_values: string;
  open_tasks_count: number;
  overdue_tasks_count: number;
  next_task_at: string | null;
  upcoming_task_at: string | null;
  last_communication_kind: Communication['kind'] | null;
  last_communication_text: string | null;
  comms_unseen?: { count: number; oldest: string; channel: string | null } | null;
  company_id: number | null;
  company_name: string | null;
  pipeline_name: string;
  stage_name: string;
  owner_name: string | null;
  contact_name: string | null;
  created_at: string;
  company_phone: string | null;
  company_email: string | null;
  company_website: string | null;
  company_address: string | null;
};

export type Task = {
  id: number;
  title: string;
  task_type: string;
  completion_result: string;
  duration_minutes: number;
  deleted_by_name?: string | null;
  deleted_at: string | null;
  stage_name?: string | null;
  stage_color?: string | null;
  created_at: string;
  deal_contact_name?: string | null;
  contact_phone?: string | null;
  owner_name: string | null;
  attachments?: Attachment[];
  deal_name?: string | null;
  contact_name?: string | null;
  company_name?: string | null;
  due_at: string | null;
  completed_at: string | null;
  owner_id: number | null;
  deal_id: number | null;
  contact_id: number | null;
  company_id: number | null;
  important: 0 | 1;
  all_day: 0 | 1;
  checklist_total: number;
  checklist_done: number;
};

export type Activity = {
  id: number;
  author: string | null;
  created_at: string;
  event: string;
};

export type MailPerson = { name: string; address: string };
export type MailHeaders = { from: MailPerson | null; to: MailPerson[]; cc: MailPerson[] };
export type Communication = {
  integration_id: number | null;
  telegram_group?: 0 | 1;
  body: string;
  subject: string;
  duration_sec: number | null;
  important: 0 | 1;
  peer: string;
  link_name?: string | null;
  author: string | null;
  user_id: number | null;
  contact_id: number | null;
  reply_to_id: number | null;
  created_at: string;
  attachments?: Attachment[];
  external_files: { n: number; name: string; mime: string; size: number | null }[];
  mail: MailHeaders | null;
  error_text: string;

  id: number;
  kind: 'call' | 'message' | 'email';
  direction: 'incoming' | 'outgoing';
  source: 'manual' | 'integration';
  status: string | null;
  channel: string | null;
  seen_at: string | null;
  thread?: string;
  // только у писем: сколько их в цепочке, её тема и первое ли это письмо
  thread_count?: number;
  thread_subject?: string;
  thread_first?: boolean;
  has_recording: boolean;
};

export type EntityKind = 'deal' | 'contact' | 'company';
export type FieldKind = 'text' | 'number' | 'date' | 'url' | 'select';
export type CustomField = {
  id: number;
  entity_type: EntityKind;
  name: string;
  field_type: FieldKind;
  options_json: string;
  api_only: 0 | 1;
};
export type FieldValue = CustomField & { value: string };

export type Attachment = { id: number; filename: string; mime_type: string; byte_size: number };
export type RecordAttachment = Attachment & { author: string | null; created_at: string };
export type DealNoteRow = {
  id: number;
  body: string;
  pinned: 0 | 1;
  author: string | null;
  created_at: string;
  attachments: Attachment[];
};

export type UndoAction = { token: string; label: string };
export type UndoResult = { ok: true; restored: number; skipped: number; label: string };
export type Pipeline = {
  sort_order: number;
  id: number;
  name: string;
  archived_at: string | null;
  group_id: number | null;
};
export type Stage = {
  sort_order: number;
  id: number;
  pipeline_id: number;
  name: string;
  color: string;
  kind: 'active' | 'won' | 'lost';
};
export type CardLayout = { pipeline_id: number; fields: string[]; show_avatar: boolean };
export type MessageTemplate = { id: number; name: string; text: string; sort_order: number };
export type Invite = {
  id: number;
  note: string;
  role_name: string;
  pipelines: Pick<Pipeline, 'id' | 'name'>[];
  access: { days: 7 | 14 | 30 | 90 } | { until: string } | { forever: true };
  status: 'active' | 'accepted' | 'expired' | 'revoked';
  user_name: string | null;
  author_name: string | null;
};
export type TrashItem = { id: number; name: string; deleted_at: string; stage_name?: string; price?: number };
export type LeadForm = { title: string; stamp: string };

export type StaffMember = Pick<CurrentUser, 'id' | 'name' | 'group_id'> & {
  email: string;
  // в выбор ответственного попадает и ответ /api/me, у него нет отдела и отметки об отключении
  group_name?: string | null;
  pipeline_ids?: number[] | null;
  pipelines_hidden?: true;
  access_until?: number | null;
  role_id: number | null;
  role_name: string | null;
  role_kind: string | null;
  disabled_at?: number | null;
};
export type PipelineGroup = Pick<Pipeline, 'id' | 'name' | 'sort_order'>;
export type CopyPreview = { count: number; stage: string; hidden: Pick<StaffMember, 'id' | 'name'>[] };
export type PipelineCopy = Pick<Pipeline, 'id' | 'name'> &
  Pick<CopyPreview, 'hidden'> & { stage_id: number; copied: number; assigned: number };
export type InviteLink = { id: number; token: string; path: string; expires_at: number };

export type EntityRow = Pick<Company, 'id' | 'name' | 'phone' | 'email' | 'website'> & {
  _kind: keyof Records;
  company_id: number | null;
  owner_id: number | null;
  owner_name: string;
  tags: string;
  created_at: string;
  custom_values: string;
  company_name: string;
  position: string;
};
export type EntityListPage = { items: EntityRow[]; total: number; page: number; page_size: number; pages: number };

export type EntityTag = { tag: string; count: number };
export type FileTarget = { id: number; name: string };
export type FilesPage = {
  items: (RecordAttachment & { entity_type: EntityKind; entity_id: number; entity_name: string | null })[];
  total: number;
  page: number;
  page_size: number;
  pages: number;
};
export type SearchHit = { field: string; label?: string; text: string };
export type SearchDeal = Pick<
  Deal,
  | 'id'
  | 'name'
  | 'price'
  | 'contact_name'
  | 'company_name'
  | 'company_id'
  | 'pipeline_name'
  | 'stage_name'
  | 'stage_color'
  | 'updated_at'
  | 'owner_name'
> & {
  stage_kind: Stage['kind'];
  match_by?: 'deal' | 'contact' | 'company' | 'linked';
  match_contact?: string | null;
  found?: SearchHit;
};
export type SearchResults = {
  deals: SearchDeal[];
  contacts: (Pick<Contact, 'id' | 'name' | 'phone' | 'email' | 'company_name'> & {
    position: string;
    found?: SearchHit;
  })[];
  companies: (Pick<Company, 'id' | 'name' | 'phone' | 'email' | 'website'> & {
    deals_total: number;
    deals_open: number;
    found?: SearchHit;
  })[];
  totals: { deals: number; contacts: number; companies: number };
  fuzzy?: true;
};

export type Duplicate = {
  kind: keyof Records;
  by: 'inn' | 'site' | 'phone' | 'email';
  reason: string;
  owner_name: string | null;
  force: boolean;
} & ({ visible: true; id: number; name: string } | { visible: false; id: null; name: null });

export type CommsEvent = {
  id: number;
  what: string;
  communication_id: number | null;
  deal_id: number | null;
  inbox_lead_id: number | null;
  chat_id?: number;
};
export type CommsWait = { last: number } & ({ reset: true; events?: never } | { reset?: false; events: CommsEvent[] });
export type Conversation = {
  link_id: number | null;
  link_name: string;
  last_id: number;
  telegram_group?: true;
  thread: string;
  contact_id: number | null;
  contact_name: string;
  peer: string;
  channel: string | null;
  unseen: number;
  last_direction: Communication['direction'];
  last_text: string;
};
export type ChatContact = Pick<Contact, 'id' | 'name' | 'phone' | 'email'> & {
  has_email: boolean;
  has_phone: boolean;
  peers: { channel: string; peer: string }[];
};
export type DealConversations = {
  contacts: ChatContact[];
  senders: Record<string, string>;
  deal: Pick<Deal, 'id' | 'name' | 'owner_name' | 'stage_name'>;
  conversations: Conversation[];
};
export type DialogTarget = {
  thread: string;
  chat_id?: number | null;
  lead_id?: number | null;
  telegram_group?: boolean | 0 | 1;
};

export type SkinEffect = {
  type: 'fall' | 'sparkle';
  shape: 'dot' | 'snow' | 'star' | 'bill' | 'heart';
  count: number;
  size: number;
  speed: number;
  wind: number;
  colors: string[];
};
export type Skin = {
  format: 1;
  name: string;
  author: string;
  authorUrl: string;
  base: 'light' | 'dark';
  tokens: Record<string, string>;
  font: 'default' | 'mono' | 'rounded' | 'serif' | 'condensed' | 'tahoma';
  logo: string;
  backdrop: string;
  icons: Record<string, string>;
  secret: { hovers: number; text: string } | null;
  effects: SkinEffect[];
};

export type ChecklistItem = {
  id: number;
  text: string;
  sort_order: number;
  done_at: string | null;
  done_by: number | null;
  done_by_name: string | null;
};
export type TaskChecklistData = { items: ChecklistItem[] };

export type Role = {
  id: number;
  name: string;
  kind: string;
  builtin: string | null;
  rights: string[];
  deal_scope: CurrentUser['deal_scope'];
  pipeline_scope: CurrentUser['pipeline_scope'];
  users: number;
};

export type Channel = {
  remaining?: number | null;
  daily_limit?: number | null;
  code: string;
  title: string;
  status?: 'reauth' | 'offline' | 'online';
  status_at?: string;
};
export type MailingAccount = Channel & { integration_id: number; name: string };
export type Mailing = {
  id: number;
  integration_id: number | null;
  channel: string;
  name: string;
  text: string;
  filters: string;
  pause_sec: number;
  start_time: string;
  end_time: string;
  state: 'draft' | 'running' | 'paused' | 'done' | 'stopped';
  reason: string | null;
  total: number;
  sent: number;
  errors: number;
  skipped: number;
};
export type Recipient = {
  deal_id: number | null;
  contact_name: string | null;
  deal_name: string | null;
  status?: 'waiting' | 'pending' | 'sent' | 'failed' | 'skipped';
};
export type MailingPreview = { mailing: Mailing; count: number; items: Recipient[] };

export type UserGroup = { id: number; name: string; members: number };
export type PersonalKey = {
  id: number;
  kind: 'personal' | 'mcp';
  name: string;
  prefix: string;
  created_at: string;
  last_used_at: string | null;
  revoked_at: string | null;
};
export type IssuedKey = Pick<PersonalKey, 'id' | 'kind' | 'name' | 'prefix'> & { token: string };
export type AccountSettings = { name: string; lang: Language; currency: Currency; public_url: string; guests: boolean };
export type AutoReply = {
  id: number;
  integration_id: number | null;
  kind: 'first' | 'keywords';
  keywords: string[];
  text: string;
  enabled: boolean;
  sort_order: number;
};
export type IntegrationLink = { id: number; name: string; kind: string };

export type DealTag = { name: string; count: number; color: string };
export type TagChange = { changed: number; tags: DealTag[] };
export type LossReason = { id: number; name: string; position: number; hidden: 0 | 1; deals?: number };
export type ReasonChange =
  { reason: LossReason; changed: number } | ((LossReason | LossReason[] | { ok: true }) & { changed?: never });

export type DealContact = Contact & {
  first_name: string;
  last_name: string;
  position: string;
  email2: string;
  email3: string;
  custom_fields: FieldValue[];
};
export type RelatedDeal = Pick<
  Deal,
  'id' | 'name' | 'price' | 'updated_at' | 'stage_name' | 'stage_color' | 'pipeline_name' | 'owner_name'
>;
export type DealDetails = Deal & {
  kind: Stage['kind'];
  description: string;
  related_deals: RelatedDeal[];
  related_total: number;
  open_twin: Pick<Deal, 'id' | 'name'> | null;
  communications: Communication[];
  communications_before: number | null;
  activity: Activity[];
  activity_total: number;
  custom_fields: FieldValue[];
  attachments: RecordAttachment[];
  owner_id: number | null;
  notes: DealNoteRow[];
  contacts: DealContact[];
  tasks: Task[];
  stage_since: string;
};

export type EntityColumns = { columns: string[] };

export type TaskFacets = {
  types: string[];
  authors: { id: number; name: string | null }[];
  stages: (Pick<Stage, 'id' | 'name' | 'pipeline_id'> & { pipeline_name: string })[];
};
export type TaskPatch = {
  completed?: boolean;
  result?: string;
  important?: boolean;
  due_at?: string;
  all_day?: boolean;
  duration_minutes?: number;
};

export type TaskCounts = { open: number; overdue: number; today: number; done: number };

export type EntityNote = Pick<DealNoteRow, 'id' | 'created_at' | 'author' | 'body'>;
export type EntityDetails = {
  owner_id: number | null;
  owner_name: string | null;
  tags: string;
  notes: string;
  created_at: string;
  deals: Deal[];
  tasks: Task[];
  activity: Activity[];
  activity_total: number;
  timeline_notes: EntityNote[];
  custom_fields: FieldValue[];
  attachments: RecordAttachment[];
  email2: string;
  email3: string;
} & (
  | (DealContact & { comms_chat: { channel: string; deal_id: number; unseen: number }[] | null })
  | (Company & {
      contacts: Pick<Contact, 'id' | 'name'>[];
      work_phone?: never;
      first_name?: never;
      last_name?: never;
      comms_chat?: never;
    })
);

export type SearchItem = { id: number; name: string } & Partial<
  SearchResults['deals'][number] & SearchResults['companies'][number] & SearchResults['contacts'][number]
>;

export type DuplicateRecord = Pick<Company, 'id' | 'name' | 'phone' | 'email'> & {
  company_id?: number | null;
  company_name?: string | null;
  owner_id: number | null;
  owner_name: string | null;
  work_phone?: string;
  email2: string;
  email3: string;
  position?: string;
  website?: string;
  address?: string;
  tags: string;
  notes: string;
  created_at: string;
  custom: Record<number, string>;
  deals_count: number;
  contacts_count?: number;
  tasks_count: number;
  notes_count: number;
  files_count: number;
};
export type DuplicateGroup = { ids: number[]; items: DuplicateRecord[]; reasons: string[] };
export type MergeHistory = {
  id: number;
  label: string;
  user_name: string | null;
  created_at: string;
  undone_at: string | null;
};

export type TelegramChat = { id: string; name: string; username: string };

export type TelegramAccount = {
  account: string;
  label: string;
  channel: string;
  selectedCount?: number;
  groupCount?: number;
  status: string;
  error?: string;
};
export type TelegramPage = { items: TelegramChat[]; cursor: string; more: boolean; selected?: string[] | null };
export type TelegramMode = {
  accounts: TelegramAccount[];
  available?: boolean;
  full: boolean;
  error?: string;
  pending?: boolean;
  password?: boolean;
  code?: boolean;
  qr?: string;
};
export type TelegramStatus = Record<'bot' | 'personal', TelegramMode>;
export type UpdateInfo = {
  feed: boolean;
  managed?: boolean;
  error: string;
  checked_at: string | null;
  current: { version: string; commit: string };
  updater: {
    enabled: boolean;
    alive?: boolean;
    pending?: boolean;
    status?: {
      state: string;
      version: string;
      message?: string;
      steps: { name: string; ok?: boolean | null }[];
    } | null;
  };
} & ({ available: true; latest: UpdateRelease } | { available: false; latest: UpdateRelease | null });
type UpdateRelease = { version: string; url: string; notes: string; published_at: string | null };

export type BridgeLink = IntegrationLink & {
  kind: 'mail' | 'telephony' | 'messaging';
  pipeline_id: number | null;
  active: 0 | 1;
  missed_task: 0 | 1;
  channels: Channel[];
  url: string;
  key_prefix: string | null;
  key_revoked_at: string | null;
  last_used_at: string | null;
  daily_limit?: number | null;
  remaining?: number | null;
  sender_ids?: number[];
  mailbox: string;
  personal: boolean;
  owner_id: number | null;
  inbox_unknown: boolean;
  webhook_endpoint_id: number | null;
};
export type IntegrationKey = {
  id: number;
  name: string;
  prefix: string;
  scopes: string[];
  revoked_at: string | null;
  link_name: string | null;
};
export type Webhook = {
  id: number;
  name: string;
  url: string;
  active: 0 | 1;
  events: string[];
  link_name: string | null;
};
export type WebhookDelivery = {
  id: number;
  attempts: number;
  event_type: string;
  created_at: string;
  last_error: string | null;
  response_status: number | null;
  status: string;
};

export type Notification = {
  id: 'migration' | 'trash' | 'disk' | 'suspicious';
  title: string;
  text: string;
  count: number;
  level?: number;
};
export type ExpiringItem = {
  kind: EntityKind | 'task';
  id: number;
  kind_label: string;
  name: string;
  deleted_at: string;
  purge_at: string;
  days_left: number;
};
export type Maintenance = {
  now: { disk_total: number; disk_free: number; company_disk?: boolean; db_bytes: number; uploads_bytes: number };
  last: { at: string; purged: Record<string, number>; files: { quarantined: number; removed: number } } | null;
  compress: {
    settings: { enabled: boolean; day: number; hour: number };
    last: { at: string; files: number; saved_bytes: number } | null;
    running: boolean;
    next: string | null;
  };
};
export type AccessHistoryEntry = { id: number; author_name: string | null; created_at: string; text: string };
export type Right = { code: string; short: string; guest: boolean };

export type StageTrigger = {
  id: number;
  stage_id: number;
  position: number;
  event: 'idle' | 'enter';
  action: 'task' | 'tag' | 'owner' | 'stage';
  idle_days: number;
  config: {
    title?: string;
    task_type?: string;
    due_days?: number;
    due_mode?: string;
    due_time?: string;
    assignee?: string;
    user_id?: number | null;
    important?: boolean;
    tags?: string;
    stage_id?: number;
  };
};
export type PipelineForm = { id: number; title: string; token: string; active: 0 | 1 };
export type DealFacets = { sources: string[]; tags: [string, number][]; sourceCounts: [string, number][] };

export type DealColumns = { columns: string[]; widths: Record<string, number> };
export type SavedDealFilter = { id: number; name: string; filter: Partial<DealFilterState> };

export type InboxLead = {
  id: number;
  title: string;
  status: 'pending' | 'accepted' | 'rejected';
  contact_name: string;
  company_name: string;
  created_at: string;
  last_repeat_at: string | null;
  repeats: number;
  resolved_at: string | null;
  resolved_by_name: string | null;
  source: string;
  website: string;
  phone: string;
  email: string;
  suspicious: string;
  message: string;
  deal_id: number | null;
  comms_source: string | null;
};
export type DialogRow = DialogTarget & {
  id: string;
  channel: string;
  channel_title: string;
  name: string;
  deal_id: number | null;
  deal_name: string | null;
  lead_title: string | null;
  pipeline_id: number | null;
  stage_name: string | null;
  owner_name: string | null;
  last_id: number;
  last_at: string | null;
  last_direction: Communication['direction'] | null;
  last_text: string;
  waiting: boolean;
  unseen: number;
};

export type JournalEntry = {
  key: string;
  entity_type: EntityKind | 'user' | 'role' | 'invite';
  entity_id: number;
  entity_name: string | null;
  type: string;
  event: string;
  created_at: string;
  user_name: string | null;
};
export type JournalUser = {
  user_id: number;
  name: string;
  actions: number;
  first_at: string | null;
  last_at: string | null;
  days: number;
  active_hours: number;
  longest_pause_min: number;
  longest_pause_day: string | null;
  longest_pause_from: string | null;
  by_type: Record<string, number>;
  presence_min: number;
  idle_min: number;
  hours?: { h: number; actions: number; presence: number }[];
};
export type JournalSummary = { users: JournalUser[]; work: { start: string; end: string }; types: [string, string][] };
export type DayTask = Pick<
  Task,
  | 'id'
  | 'title'
  | 'task_type'
  | 'due_at'
  | 'all_day'
  | 'duration_minutes'
  | 'important'
  | 'completed_at'
  | 'deal_id'
  | 'deal_name'
  | 'owner_id'
  | 'contact_id'
  | 'contact_name'
  | 'company_id'
  | 'company_name'
  | 'deal_contact_name'
  | 'contact_phone'
> & { deal_company_name: string | null; deal_next_due: string | null; age?: string; done?: boolean };
export type DayDeal = Pick<Deal, 'id' | 'name' | 'updated_at' | 'contact_name'> & { stage: string };
export type DayActivity = {
  id: number;
  deal_id: number;
  deal_name: string;
  event: string;
  created_at: string;
  author?: string | null;
};
type DayPeriod = { kind: string; from: string; to: string; past: boolean };
type DayBlock<T> = { total: number; items: T[] };
export type DayReport = {
  owner: { id: number; name: string };
  day: string;
  period: DayPeriod;
  summary: { done: number; left: number; actions: number; yesterday: number | null };
  important: DayBlock<DayTask>;
  overdue: DayBlock<DayTask> & { buckets: Record<string, number>; ids: number[] };
  today: DayBlock<DayTask>;
  done: DayBlock<DayTask>;
  next: DayBlock<DayTask>;
  timeline:
    | { kind: 'hours'; items: DayTask[]; untimed: number }
    | { kind: 'days'; days: { day: string; done: number; open: number }[] };
  actions: DayBlock<DayActivity>;
  work: { first: string | null; last: string | null; hours: number[] } | null;
  no_task: DayBlock<DayDeal>;
  requests: DayBlock<
    Pick<InboxLead, 'id' | 'title' | 'contact_name' | 'company_name' | 'source' | 'created_at'> & {
      pipeline: string;
      pipeline_id: number;
    }
  >;
  changes: DayBlock<DayActivity> & { span: string; deals: number };
};
export type TeamReport = {
  day: string;
  period: DayPeriod;
  rows: {
    id: number;
    name: string;
    last: { created_at: string; event: string; deal_name: string | null; deal_id: number | null } | null;
    hours: number[];
    actions: number;
    done: number;
    today: number;
    overdue: number;
    no_task: number;
  }[];
};

type ReportBase = {
  settings: { work_start: string; work_end: string; abandon_days: number };
  period: { working_days: number };
};
type SalesBase = ReportBase & {
  scope: string;
  outbound: boolean;
  by_month: { month: string; leads: number }[];
  rows_token: string;
  pipeline_names: Record<number, string>;
};
export type CeoReport = SalesBase & {
  ceo: {
    cards: { key: string; title: string; value: string; hint: string; status: string; drill?: string }[];
    questions: string[];
  };
};
export type ReactionStats = {
  leads: number;
  touched: number;
  not_touched: number;
  median_min: number | null;
  within_15m: number | null;
  within_1h: number | null;
  within_1d: number | null;
  buckets: { label: string; count: number }[];
};
type SalesStats = {
  leads: number;
  leads_per_day: number;
  won_period: number;
  late: number;
  late_sum: number;
  late_priced: number;
  late_stages: boolean;
  won_pct: number | null;
  lost_pct: number | null;
  closed_pct: number | null;
  cycle_days_median: number | null;
  cycle_count: number;
  avg_check: number | null;
  avg_check_count: number;
  revenue: number;
  abandoned: number;
  abandoned_pct: number | null;
  replied: number;
  replied_pct: number | null;
  followup_deals: number;
  followup_pct: number | null;
  followups: number;
  touched: number;
  first_touches: number;
  worked: number;
  reaction_all: ReactionStats;
  reaction_working: ReactionStats;
  reaction_off: ReactionStats;
};
export type SalesManager = SalesStats & { id: number; name: string; leads_per_week: number; leads_per_month: number };
type ReportDeal = Pick<Deal, 'id' | 'name' | 'price'> & { owner: string };
export type LostDeal = ReportDeal & { lost_at: number };
export type SalesReport = SalesBase & {
  total: SalesStats;
  managers: SalesManager[];
  funnel: {
    pipeline_id: number;
    stage_id: number;
    name: string;
    kind: string;
    role: string | null;
    reached: number;
    reached_pct: number | null;
    conversion: number | null;
    now: number;
  }[];
  reaction_by_pipeline: {
    pipeline_id: number;
    name: string;
    outbound: boolean;
    all: ReactionStats;
    working: ReactionStats;
    off: ReactionStats;
  }[];
  lost_reasons: {
    total: number;
    prev_total: number | null;
    items: {
      reason: string;
      count: number;
      amount: number;
      prev: number | null;
      owners: { name: string; count: number }[];
      deals: LostDeal[];
      share: number | null;
      deals_total: number;
    }[];
  };
  abandoned: (ReportDeal & { stage: string; idle_days: number })[];
  abandoned_total: number;
  sources: {
    i: number;
    source: string;
    leads: number;
    replied: number;
    won: number;
    won_pct: number | null;
    revenue: number;
  }[];
  stage_times: {
    id: number;
    name: string;
    pipeline_id: number;
    median_days: number | null;
    passed: number;
    now: number;
    now_median_days: number | null;
    stuck: { id: number; name: string; owner: string; days: number }[];
  }[];
  cohort_weeks: { week: string; touched: number; replied: number; proposal: number; meeting: number; won: number }[];
};
export type CompareMetric = {
  key: string;
  group: string;
  title: string;
  hint: string;
  fmt: string;
  better: number;
  per_day?: boolean;
  now?: boolean;
};
export type CompareReport = ReportBase & {
  metrics: CompareMetric[];
  managers: {
    id: number;
    name: string;
    values: Record<string, { v: number | null; prev: number | null }>;
    cohort: number;
    due_closed: number;
  }[];
};
export type ControlReport = {
  rows_token: string;
  control: {
    id: number;
    name: string;
    owner_id: number | null;
    owner: string;
    stage: string;
    stage_id: number;
    pipeline_id: number;
    idle_days: number;
    first_touch: string | null;
    no_task: boolean;
    overdue_count: number;
    overdue_days: number | null;
    overdue_due: string | null;
    overdue_type: string | null;
    problem_days: number;
  }[];
  control_people: { id: number; name: string; overdue: number; no_task: number; abandoned: number; open: number }[];
  control_open: Record<string, number>;
  control_facets: Record<
    string,
    { total: number; stages: { id: number; name: string; order: number; count: number }[] }
  >;
};
export type ReportSettings = {
  settings: ReportBase['settings'] & { work_days: number[]; service_users: number[] };
  users: Pick<StaffMember, 'id' | 'name' | 'email'>[];
  stored: boolean;
  roles: Record<number, string>;
  stages: Pick<Stage, 'id' | 'name' | 'kind'>[];
};
export type DrillResult = { title: string; deals: (ReportDeal & { stage: string })[] };
