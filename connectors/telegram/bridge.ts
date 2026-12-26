// Организация подключает несколько рабочих аккаунтов и ботов. Сессия владельца нужна только при настройке.
// В рабочем режиме CRM видит ключ подключения, а Telegram — только свой токен или сессию.
// У каждого аккаунта свой канал CRM: по каналу сотрудник выбирает, с какого аккаунта писать, а ответ в переписке
// уходит с того аккаунта, которому написал клиент.
// Рабочий аккаунт входит через приложение Telegram самой службы (app): компании ключи приложения не нужны,
// достаточно номера и кода или QR-кода. Режим приёма чатов выбирает владелец отдельно для каждого аккаунта.
import { createCipheriv, createDecipheriv, createHmac, randomBytes, randomUUID, timingSafeEqual } from 'node:crypto';
import { createServer } from 'node:http';
import timers from 'node:timers/promises';
import { transaction } from './sqlite.ts';
import { botTransport, needsLogin, personalTransport } from './transport.ts';

import type { IncomingHttpHeaders, IncomingMessage } from 'node:http';
import type { DatabaseSync } from 'node:sqlite';
import type { Registry, Slot } from './access.ts';
import type { App, BotClient, Dialog, Incoming, Peer, PersonalClient, Status } from './transport.ts';

type Mode = 'bot' | 'personal';
type Policy = 'all' | 'selected';
type Connect = { pipeline_id?: number } & (
  { action: 'bot'; botToken: string; policy?: never } | { action: 'personal'; policy?: Policy; phone?: string }
);
type Choice = { account: string; cursor: string } & (
  | { action: 'dialogs' }
  | { action: 'historyList' }
  | { action: 'groups' }
  | { action: 'filter'; policy: Policy; peers: string }
  | { action: 'groupFilter'; peers: string; policy?: never }
);
export type Action =
  | ({ account?: never } & (
      Connect | { action: 'password'; password: string } | { action: 'code'; code: string } | { action: 'cancel' }
    ))
  | Choice
  | { action: 'disconnect'; account: string; mode: Mode }
  | { action: 'chat'; account: string; username: string }
  | { action: 'history'; account: string; peer: string; cursor?: string };

type Channel = { code: string; title: string };
type LinkInput = {
  kind: 'messaging';
  name: string;
  channels: Channel[];
  url: string;
  pipeline_id: number;
  active: boolean;
};
type CrmLink = Partial<Saved> & {
  id: number;
  url: string;
  channels?: Channel[];
  active: boolean;
  key_revoked_at?: string | number | null;
};
type Saved = { id: number; token: string; secret: string };
type Pipelines = { id: number; archived_at?: string | number | null }[];
type Delivery = { status: 'sent'; external_id: string } | { status: 'failed'; error: string };
type Outgoing = { id: number; channel: string; to: string; text: string; attachments?: unknown[] };
type Event = { id: number } & (
  | { type: 'message.send'; data: Outgoing }
  | { type: 'telegram.read'; data: { id: number; channel: string; external_id: string } }
);
type CrmMessage = {
  channel: string;
  peer: string;
  external_id: string;
  direction: 'incoming' | 'outgoing';
  text: string;
  sent_at: number;
  history?: boolean;
  peer_name?: string;
};
type CrmBody = LinkInput | { active: false } | CrmMessage | Delivery | { channel: string; status: Status };

type Selection = { id: string; name: string; username?: string };
type Picker = {
  token: string;
  cookie: string;
  pages: AsyncGenerator<Dialog[], Dialog[]>;
  hashes: Map<string, string>;
  items: Map<string, Selection>;
  timer: NodeJS.Timeout;
};
type PickerKey = 'picker' | 'groupPicker' | 'historyPicker';
type Login = {
  key: string;
  cookie: string;
  controller: AbortController;
  phone: boolean;
  timeout?: NodeJS.Timeout;
  qr?: string;
  step?: 'code' | 'password';
  resolve?: ((value: string) => void) | null;
  reject?: ((error: Error) => void) | null;
};
type BotCredentials = { token: string };
type PersonalCredentials = App & { session: string };
type Client = BotClient | PersonalClient;
// До ответа на первый POST на диске есть маршрут и канал, но ещё нет ключей CRM.
type State<C> = {
  account: string;
  channel?: Channel;
  offset?: number;
  peers?: Peer[];
  selection?: Selection[] | null;
  groups?: Selection[];
} & (
  | (Saved & { credentials: C | null; rollback?: boolean })
  | { credentials: null; rollback?: boolean; id?: never; secret?: never; token?: never }
);
type Common = {
  key: string;
  scope: string;
  slot: Slot;
  route: string;
  paused?: boolean;
  status?: Status | null;
  reporting?: Promise<void>;
  nextReportAt?: number;
  rollback?: Promise<void>;
  own?: Set<string>;
  flight?: Promise<unknown>;
} & Partial<Record<PickerKey, Picker>>;
type Link = Common &
  (
    | { mode: 'bot'; state: State<BotCredentials>; client?: BotClient | null }
    | { mode: 'personal'; state: State<PersonalCredentials>; client?: PersonalClient | null }
  );
type Active = Link & ({ mode: 'personal'; client: PersonalClient } | { mode: 'bot'; client: BotClient });
type Stored = { slot: string; route: string; state: Uint8Array };
type Session = { cookie: string; timer: NodeJS.Timeout };
type Rollback = (link: Link, cookie: string) => Promise<void>;
export type Recovery = {
  sessions: Map<string, Session>;
  configuring: Set<string>;
  database?: () => DatabaseSync;
  current?: () => { rollback?: Rollback } | null | undefined;
};
export type Options = Pick<Registry, 'origin' | 'allowed'> & {
  db: DatabaseSync;
  key: Buffer;
  isolated?: boolean;
  recovery?: Recovery;
  app?: App;
  hookBase?: string;
  request?: typeof fetch;
  bot?: typeof botTransport;
  personal?: typeof personalTransport;
  qr?: typeof qrImage;
};
export type Bridge = ReturnType<typeof createBridge>;

const modes = {
  bot: { code: 'telegram', title: 'Telegram Bot', limit: 5 },
  personal: { code: 'tg_personal', title: 'Telegram Personal', limit: 10 },
};
const MAX_TITLE = 40;
// Подключения, сделанные до нескольких аккаунтов, остаются на прежнем канале без номера аккаунта.
const channelOf = (link: Link) => link.state.channel ?? { code: modes[link.mode].code, title: modes[link.mode].title };
const cleanName = (name: unknown) => (typeof name === 'string' ? name.replace(/[\p{Cc}\s]+/gu, ' ').trim() : '');
const newChannel = (mode: Mode, account: string, name: string) => ({
  code: modes[mode].code + '_' + account,
  title: ('Telegram · ' + (cleanName(name) || account)).slice(0, MAX_TITLE).trim(),
});
const unavailable = 'Не удалось подключиться. Проверьте доступ к Telegram и настройки интеграций CRM.';
const invalid = 'Проверьте параметры подключения.';
const interrupted = 'Отправка прервалась. Проверьте чат в Telegram перед повтором.';
const noApp = 'Рабочий аккаунт на этом сервере пока не подключается. Обратитесь в поддержку.';
const validId = (id: number | undefined): id is number => Number.isSafeInteger(id) && id! > 0;
const validPeer = (id: string | undefined | false): id is string => /^[1-9]\d{0,15}$/.test(id as string);
const isGroup = (id: string | undefined | false): id is string => /^[gs][1-9]\d{0,15}$/.test(id as string);
const validChat = (id: string | undefined | false): id is string => validPeer(id) || isGroup(id);
const validHash = (hash: unknown): hash is string => typeof hash === 'string' && /^-?\d{1,20}$/.test(hash);
const validPhone = (phone: unknown): phone is string => typeof phone === 'string' && /^\+[1-9]\d{6,14}$/.test(phone);
// Для tg_personal CRM проверяет цифры перед @ как телефон. ID Telegram никогда не должен дать совпадение.
const address = (account: string, peer: string) => 'tg@' + account + '.' + peer;
const externalId = (account: string, peer: string, id: number) => address(account, peer) + ':' + id;
const scopeOf = ({ name, host, port, id }: Slot, mode: Mode) => JSON.stringify([name, host, port, mode, id ?? null]);
const identity = ({ name, host, port, id }: Slot, mode: Mode, account: string) =>
  JSON.stringify([name, host, port, mode, id ?? null, account]);

class PublicError extends Error {
  declare readonly publicMessage: string;
  constructor(publicMessage: string) {
    super(publicMessage);
    this.publicMessage = publicMessage;
  }
}
function requireValue(value: unknown, message = invalid): asserts value {
  if (!value) throw new PublicError(message);
}

async function qrImage(token: Uint8Array) {
  const { default: qr } = await import('qrcode');
  return qr.toDataURL('tg://login?token=' + Buffer.from(token).toString('base64url'), { width: 256, margin: 4 });
}

function signed(headers: IncomingHttpHeaders, raw: Buffer, secret: string) {
  const time = headers['x-today-crm-timestamp'] as string;
  if (!/^\d{10}$/.test(time) || Math.abs(Date.now() / 1000 - Number(time)) > 300) return false;
  const digest = createHmac('sha256', secret)
    .update(time + '.')
    .update(raw)
    .digest('hex');
  const want = Buffer.from('sha256=' + digest);
  const got = Buffer.from((headers['x-today-crm-signature'] as string) ?? '');
  return got.length === want.length && timingSafeEqual(got, want);
}

function storage(db: DatabaseSync, key: Buffer) {
  if (!Buffer.isBuffer(key) || key.length !== 32) throw Error('Нужен 32-байтный ключ Telegram');
  db.exec(`
    CREATE TABLE IF NOT EXISTS telegram_links (
      slot TEXT PRIMARY KEY, route TEXT NOT NULL UNIQUE, state BLOB NOT NULL
    );
    CREATE TABLE IF NOT EXISTS telegram_contacts (
      route TEXT NOT NULL, peer TEXT NOT NULL, PRIMARY KEY(route,peer)
    );
    CREATE TABLE IF NOT EXISTS telegram_peers (
      route TEXT NOT NULL, peer TEXT NOT NULL, hash BLOB NOT NULL, PRIMARY KEY(route,peer)
    ) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS telegram_sends (
      route TEXT NOT NULL, message INTEGER NOT NULL, event INTEGER NOT NULL, result BLOB,
      PRIMARY KEY(route,message)
    );
  `);
  function seal(aad: string, value: unknown) {
    const iv = randomBytes(12);
    const cipher = createCipheriv('aes-256-gcm', key, iv);
    cipher.setAAD(Buffer.from(aad));
    return Buffer.concat([iv, cipher.update(JSON.stringify(value)), cipher.final(), cipher.getAuthTag()]);
  }
  function open<T>(aad: string, blob: Uint8Array): T {
    const cipher = createDecipheriv('aes-256-gcm', key, blob.subarray(0, 12));
    cipher.setAAD(Buffer.from(aad));
    cipher.setAuthTag(blob.subarray(-16));
    return JSON.parse(Buffer.concat([cipher.update(blob.subarray(12, -16)), cipher.final()]).toString());
  }
  const peerKey = (route: string, id: string) =>
    createHmac('sha256', key)
      .update('peer:' + route + ':' + id)
      .digest('hex');
  return {
    load() {
      return (db.prepare('SELECT slot,route,state FROM telegram_links').all() as Stored[]).map(
        ({ slot, route, state }) => {
          const [name, host, port, mode, id, account]: [string, string, number, Mode, (string | null)?, string?] =
            JSON.parse(slot);
          const link = {
            key: slot,
            slot: { name, host, port, ...(id ? { id } : {}) },
            mode,
            route,
            state: open<Link['state']>(slot + route, state),
          } as Link;
          link.scope = scopeOf(link.slot, mode);
          // Прежний ключ был один на организацию и вид подключения: теперь в ключе есть аккаунт.
          if (account === undefined) {
            link.key = identity(link.slot, mode, link.state.account);
            transaction(db, () => {
              db.prepare('DELETE FROM telegram_links WHERE slot=?').run(slot);
              this.save(link);
            });
          }
          return link;
        },
      );
    },
    save({ key: slot, route, state }: Pick<Link, 'key' | 'route' | 'state'>) {
      db.prepare(
        `INSERT INTO telegram_links VALUES(?,?,?) ON CONFLICT(slot)
        DO UPDATE SET route=excluded.route,state=excluded.state`,
      ).run(slot, route, seal(slot + route, state));
    },
    remember(route: string, id: string) {
      db.prepare('INSERT OR IGNORE INTO telegram_contacts VALUES (?,?)').run(route, peerKey(route, id));
    },
    known(route: string, id: string) {
      return !!db.prepare('SELECT 1 FROM telegram_contacts WHERE route=? AND peer=?').get(route, peerKey(route, id));
    },
    // Собеседники рабочего аккаунта: без ключа доступа Telegram ответить человеку нельзя. Номер собеседника в базе
    // открыто не хранится: строка находится по отпечатку, ключ доступа и телефон зашифрованы.
    // Человеку, которому из CRM написали первым по телефону, CRM и дальше пишет по телефону: phone — его адрес в CRM,
    // а вторая строка с отпечатком телефона ведёт к его номеру в Telegram.
    keep(route: string, id: string, hash: string, phone?: string) {
      const peer = peerKey(route, id);
      const old = this.peer(route, id);
      const next = { hash, ...((phone ?? old?.phone) ? { phone: phone ?? old!.phone } : {}) };
      if (old?.hash === next.hash && old.phone === next.phone) return;
      const write = db.prepare('INSERT OR REPLACE INTO telegram_peers VALUES (?,?,?)');
      transaction(db, () => {
        write.run(route, peer, seal(route + ':peer:' + peer, next));
        if (phone) write.run(route, peerKey(route, phone), seal(route + ':peer:' + peerKey(route, phone), { id }));
      });
    },
    peer(route: string, id: string): Peer | undefined {
      const peer = peerKey(route, id);
      const row = db.prepare('SELECT hash FROM telegram_peers WHERE route=? AND peer=?').get(route, peer) as
        { hash: Uint8Array } | undefined;
      if (!row) return undefined;
      const value = open<{ id: string; hash?: never; phone?: never } | { id?: never; hash: string; phone?: string }>(
        route + ':peer:' + peer,
        row.hash,
      );
      if (value.id) return this.peer(route, value.id);
      return { id, hash: value.hash!, ...(value.phone ? { phone: value.phone } : {}) };
    },
    forget(route: string) {
      db.prepare('DELETE FROM telegram_peers WHERE route=?').run(route);
    },
    get(route: string, id: number) {
      const row = db.prepare('SELECT event,result FROM telegram_sends WHERE route=? AND message=?').get(route, id) as
        { event: number; result: Uint8Array | null } | undefined;
      if (row?.result) return { ...row, result: open<Delivery>(route + ':' + id + ':' + row.event, row.result) };
      return row && { event: row.event, result: null };
    },
    begin(route: string, id: number, event: number) {
      db.prepare('INSERT OR REPLACE INTO telegram_sends VALUES(?,?,?,NULL)').run(route, id, event);
    },
    finish(route: string, id: number, event: number, result: Delivery) {
      db.prepare('UPDATE telegram_sends SET result=? WHERE route=? AND message=? AND event=?').run(
        seal(route + ':' + id + ':' + event, result),
        route,
        id,
        event,
      );
    },
  };
}

// origin(slot) — адрес CRM этой организации (облако: контейнер компании, своя установка: одна CRM рядом).
// hookBase — адрес, по которому CRM шлёт мосту события («http://edge:3088» в облаке, «http://telegram:3088» рядом с CRM).
export function createBridge({
  db,
  key,
  allowed,
  isolated = false,
  recovery = { sessions: new Map(), configuring: new Set() },
  app,
  origin,
  hookBase = 'http://edge:3088',
  request = fetch,
  bot = botTransport,
  personal = personalTransport,
  qr = qrImage,
}: Options) {
  if (typeof origin !== 'function') throw Error('Нужен адрес CRM (origin)');
  if (!/^http:\/\/[a-z0-9.-]+:\d{1,5}$/.test(hookBase)) throw Error('Проверьте адрес моста для CRM (hookBase)');
  const hookUrl = hookBase + '/send/';
  const store = storage(db, key);
  const links = new Map(store.load().map(link => [link.key, link]));
  // Прежние подключения хранили выбранные чаты в состоянии: переносим собеседников в общую таблицу.
  for (const link of links.values()) {
    if (!Array.isArray(link.state.peers)) continue;
    for (const p of link.state.peers) if (validPeer(p.id) && validHash(p.hash)) store.keep(link.route, p.id, p.hash);
    delete link.state.peers;
    store.save(link);
  }
  const serviceApp =
    app && validId(app.apiId) && app.apiId <= 2147483647 && /^[a-f0-9]{32}$/i.test(app.apiHash) ? app : null;
  const pending = new Map<string, Login>();
  // Пока первая организация ждёт CRM, вторая не должна успеть запустить опрос того же бота.
  const connectingBots = new Set<string>();
  const busy = new Set<string>();
  const sending = new Set<string>();
  const errors = new Map<string, string>();
  let stopped = false,
    timer: NodeJS.Timeout | undefined;
  const enabled = (slot: Slot) => !stopped && allowed(slot) === true;
  const active = (link: Link): link is Active =>
    enabled(link.slot) && links.get(link.key) === link && !!link.client && !link.paused;
  const owner = (slot: Slot, cookie: string) =>
    requireValue(enabled(slot) && typeof cookie === 'string' && /^[a-f0-9]{64}$/.test(cookie));

  async function crm<T = unknown>(
    slot: Slot,
    path: string,
    headers: Record<string, string>,
    method = 'GET',
    body?: CrmBody,
  ): Promise<T> {
    requireValue(enabled(slot) && validId(slot.port) && slot.port <= 65535);
    const response = await request(origin(slot) + '/api/' + path, {
      method,
      headers: { 'content-type': 'application/json', ...headers },
      redirect: 'error',
      signal: AbortSignal.timeout(10000),
      body: JSON.stringify(body),
    });
    if (!response.ok) throw Object.assign(Error('CRM'), { status: response.status });
    return response.json() as Promise<T>;
  }
  function admin(slot: Slot, cookie: string, path: 'pipelines'): Promise<Pipelines>;
  function admin(slot: Slot, cookie: string, path: 'integrations/links'): Promise<CrmLink[]>;
  function admin(
    slot: Slot,
    cookie: string,
    path: 'integrations/links',
    method: 'POST',
    body: LinkInput,
  ): Promise<Saved>;
  function admin(
    slot: Slot,
    cookie: string,
    path: `integrations/links/${number}`,
    method: 'PATCH',
    body: LinkInput | { active: false },
  ): Promise<CrmLink>;
  function admin(
    slot: Slot,
    cookie: string,
    path: string,
    method?: 'POST' | 'PATCH',
    body?: LinkInput | { active: false },
  ) {
    owner(slot, cookie);
    return crm(slot, path, { cookie: 'today_session=' + cookie }, method, body);
  }
  function message(link: Link, suffix: string, body: CrmMessage | Delivery) {
    requireValue(active(link));
    return crm(
      link.slot,
      'v1/messages' + suffix,
      { authorization: 'Bearer ' + link.state.token },
      suffix ? 'PATCH' : 'POST',
      body,
    );
  }
  // Состояние отправляем последовательно: запоздалый ответ не должен затереть отключение.
  // После сбоя CRM повторим при следующей проверке, без очереди персональных данных.
  function publish(link: Link, status: Status) {
    if (!enabled(link.slot) || !link.state.credentials || (link.paused && status !== 'offline')) return;
    if (link.status === status && Date.now() < link.nextReportAt!) return link.reporting;
    link.status = status;
    link.nextReportAt = Date.now() + 300000;
    link.reporting = Promise.resolve(link.reporting).then(async () => {
      if (links.get(link.key) !== link || !link.state.credentials) return;
      try {
        await crm(link.slot, 'v1/channel-status', { authorization: 'Bearer ' + link.state.token }, 'POST', {
          channel: channelOf(link).code,
          status,
        });
      } catch {
        // Ошибка не должна порождать запрос при каждом обновлении бота.
        if (link.status === status) link.nextReportAt = Date.now() + 30000;
      }
    });
    return link.reporting;
  }
  // У прежних подключений нет selection. Пустой список, напротив, закрывает все чаты.
  const permitted = (link: Link, id: string) =>
    isGroup(id)
      ? link.mode === 'personal' && link.state.groups?.some(group => group.id === id)
      : link.state.selection == null || link.state.selection.some(p => p.id === id);
  const excluded = 'Чат не выбран для этого аккаунта. Измените выбор в настройках Telegram.';
  async function receive(link: Link, m: Incoming) {
    if (!active(link) || !validChat(m.peer) || !permitted(link, m.peer) || !validId(m.id) || !m.text?.trim()) return;
    let known: Peer | undefined;
    if (link.mode === 'personal') {
      if (m.out) {
        // Свой ответ с телефона нужен только в уже идущей переписке. Отправленное из CRM там уже записано.
        await link.flight;
        if (!active(link) || !permitted(link, m.peer) || link.own?.has(m.peer + ':' + m.id)) return;
      } else {
        if (!validHash(m.hash)) return;
        store.keep(link.route, m.peer, m.hash);
      }
      known = store.peer(link.route, m.peer);
      if (!known) return;
    }
    const { account } = link.state;
    const body: CrmMessage = {
      channel: channelOf(link).code,
      // переписка, начатая из CRM по телефону, продолжается под тем же адресом
      peer: known?.phone ?? address(account, m.peer),
      external_id: externalId(account, m.peer, m.id),
      direction: m.out ? 'outgoing' : 'incoming',
      text: m.text,
      sent_at: m.date,
      ...(m.history ? { history: true } : {}),
    };
    const from = (!m.out || m.history) && cleanName(m.name).slice(0, 120);
    if (isGroup(m.peer)) body.peer_name = ('Группа · ' + (cleanName(m.name) || m.peer)).slice(0, 120);
    else if (from) body.peer_name = from;
    // У бота повтором управляет offset. MTProto не ждёт подтверждения от CRM, поэтому повторяем сами.
    if (link.mode === 'bot') {
      await message(link, '', body);
      store.remember(link.route, m.peer);
      return;
    }
    for (let attempt = 0; ; attempt++) {
      if (!active(link) || !permitted(link, m.peer)) return;
      try {
        await message(link, '', body);
        return;
      } catch (error) {
        if (
          attempt === 3 ||
          ((error as { status: number }).status < 500 && (error as { status: number }).status !== 429)
        )
          throw error;
        await timers.setTimeout(500 * 2 ** attempt);
      }
    }
  }

  function listen(link: Link, client: Client) {
    link.client = client;
    errors.delete(link.key);
    void publish(link, 'online');
    const report = (error: string, status: Status = error ? 'offline' : 'online') => {
      if (link.client !== client || link.paused) return;
      void publish(link, status);
      if (error) errors.set(link.key, error);
      else errors.delete(link.key);
    };
    if (link.mode === 'bot') {
      (client as BotClient)
        .poll(
          link.state.offset,
          m => receive(link, m),
          offset => {
            if (link.client !== client) return;
            link.state.offset = offset;
            store.save(link);
          },
          () => link.client === client && active(link),
          report,
        )
        .catch(() => report(unavailable));
    } else {
      (client as PersonalClient).onMessage(
        async m => {
          if (link.client !== client) return;
          try {
            await receive(link, m);
          } catch {
            errors.set(link.key, 'CRM не приняла сообщение. Проверьте подключение и повторите импорт истории.');
          }
        },
        id => active(link) && isGroup(id) && permitted(link, id),
      );
    }
  }

  const connected = (slot: Slot, mode: Mode) => {
    const scope = scopeOf(slot, mode);
    return [...links.values()].filter(l => l.scope === scope && l.state.credentials);
  };
  const unfinished = 'Подключение не завершено. Мост повторит отключение канала в CRM. Повторите подключение позже.';
  const manual = 'Подключение не завершено. Проверьте канал в интеграциях CRM и отключите его вручную.';
  const rolledBack = 'Не удалось подключить Telegram. Попробуйте ещё раз.';

  // Повторный вход и фоновый откат не должны одновременно менять один канал.
  // После перезапуска или истечения сессии повторный вход даст свежую куку.
  async function compensate(link: Link, cookie: string) {
    if (link.rollback) return link.rollback;
    if (links.get(link.key) !== link || !link.state.rollback) return;
    link.rollback = (async () => {
      const list = await admin(link.slot, cookie, 'integrations/links');
      // До ответа на первый POST у нас есть только случайный маршрут и код
      // канала. При повторном включении известен и ID прежнего подключения.
      const target = list.find(
        l =>
          l.url === hookUrl + link.route &&
          validId(l.id) &&
          (link.state.id == null ? l.channels?.some(c => c.code === channelOf(link).code) : l.id === link.state.id),
      );
      if (target?.active) await admin(link.slot, cookie, `integrations/links/${target.id}`, 'PATCH', { active: false });
      const state = { ...link.state };
      delete state.rollback;
      store.save({ ...link, state });
      link.state = state;
      clearTimeout(recovery.sessions.get(link.route)?.timer);
      recovery.sessions.delete(link.route);
      if (errors.get(link.scope) === unfinished) errors.set(link.scope, rolledBack);
    })();
    try {
      await link.rollback;
    } finally {
      delete link.rollback;
    }
  }

  async function rollback(link: Link, cookie: string) {
    // Только текущий мост может обращаться к CRM. Если его ещё нет,
    // достаточно записать признак отката для ближайшего восстановления.
    const offline = !db.isOpen;
    let saved = false;
    try {
      const target = offline ? storage(recovery.database!(), key) : store;
      target.save(link);
      saved = true;
    } catch {
      console.warn('Telegram: не удалось сохранить откат, компания %s, подключение %s', link.slot.id, link.state.id);
      if (offline) throw new PublicError(manual);
    }
    const { sessions } = recovery;
    clearTimeout(sessions.get(link.route)?.timer);
    const route = link.route;
    const timer = setTimeout(() => sessions.delete(route), 180000).unref();
    sessions.set(route, { cookie, timer });
    if (offline) throw new PublicError(unfinished);
    links.set(link.key, link);
    try {
      await compensate(link, cookie);
    } catch {
      const message = saved ? unfinished : manual;
      errors.set(link.scope, message);
      throw new PublicError(message);
    }
  }

  type Config<M extends Mode> = [
    slot: Slot,
    cookie: string,
    mode: M,
    fields: Extract<Connect, { action: M }>,
    client: M extends 'bot' ? BotClient : PersonalClient,
    account: string,
    credentials: M extends 'bot' ? BotCredentials : PersonalCredentials,
    current: () => boolean,
    name: string,
  ];
  function configure(...args: Config<'bot'> | Config<'personal'>): Promise<void>;
  async function configure(
    slot: Slot,
    cookie: string,
    mode: Mode,
    fields: Connect,
    client: Client,
    account: string,
    credentials: BotCredentials | PersonalCredentials,
    current: () => boolean,
    name: string,
  ) {
    requireValue(validPeer(account) && current());
    const id = identity(slot, mode, account),
      old = links.get(id);
    requireValue(!recovery.configuring.has(id), 'Дождитесь завершения предыдущей операции.');
    requireValue(!old?.state.credentials, 'Этот аккаунт уже подключён.');
    if (old?.state.rollback)
      await compensate(old, cookie).catch(() => {
        throw new PublicError(unfinished);
      });
    requireValue(connected(slot, mode).length < modes[mode].limit, 'Подключено предельное число аккаунтов.');
    // Канал отключённого прежде аккаунта остаётся прежним: его переписка в CRM продолжится в тех же окнах.
    const channel = old ? channelOf(old) : newChannel(mode, account, name);
    const pipeline_id = fields.pipeline_id
      ? Number(fields.pipeline_id)
      : (await admin(slot, cookie, 'pipelines')).find(p => !p.archived_at)?.id;
    requireValue(validId(pipeline_id), 'Выберите действующую воронку для заявок.');
    const list = await admin(slot, cookie, 'integrations/links');
    requireValue(
      !list.some(l => l.active && l.channels?.some(c => c.code === channel.code)),
      'Этот канал уже подключён в CRM. Сначала отключите прежнее подключение.',
    );
    const reuse =
      old?.state.account === account &&
      list.some(l => l.id === old.state.id && l.url === hookUrl + old.route && !l.key_revoked_at);
    const route = reuse ? old.route : randomUUID();
    const input: LinkInput = {
      kind: 'messaging',
      name: (
        (mode === 'personal' ? 'Рабочий аккаунт Telegram' : modes[mode].title) +
        ' · ' +
        (cleanName(name) || account)
      ).slice(0, 120),
      channels: [channel],
      url: hookUrl + route,
      pipeline_id,
      active: true,
    };
    requireValue(current());
    // Повторный вход после обрыва не должен опередить ответ на прежний
    // POST или PATCH и получить откат поверх нового подключения.
    if (isolated) {
      // CRM может включить канал, даже если ответ потеряется или процесс
      // завершится до его получения. Владелец даст куку при повторном входе.
      const marker: Link = {
        key: id,
        scope: scopeOf(slot, mode),
        slot,
        mode,
        route,
        state: { ...(reuse ? old.state : { account, channel }), credentials: null, rollback: true },
      };
      store.save(marker);
      links.set(id, marker);
      recovery.configuring.add(id);
    }
    let saved: CrmLink | Saved;
    try {
      saved = reuse
        ? await admin(slot, cookie, `integrations/links/${old.state.id!}`, 'PATCH', input)
        : await admin(slot, cookie, 'integrations/links', 'POST', input);
    } finally {
      if (isolated) recovery.configuring.delete(id);
    }
    const { id: linkId, token, secret } = reuse ? old.state : saved;
    const link = {
      key: id,
      scope: scopeOf(slot, mode),
      slot,
      mode,
      route,
      state: {
        id: linkId,
        token,
        secret,
        account,
        channel,
        credentials,
        ...(mode === 'personal' && fields.policy !== 'all' && (fields.policy === 'selected' || old?.state.selection)
          ? { selection: old?.state.selection ?? [] }
          : {}),
        ...(reuse && old.state.groups ? { groups: old.state.groups } : {}),
        offset: reuse ? old.state.offset : 0,
      },
    } as Link;
    try {
      requireValue(validId(linkId) && token && secret && enabled(slot) && current());
      store.save(link);
      links.set(id, link);
      listen(link, client);
      if (isolated) errors.delete(link.scope);
    } catch (error) {
      if (!validId(linkId)) throw error;
      if (isolated && token && secret) {
        // На диске остаются только реквизиты отключённого канала и признак
        // незавершённого отката. Сессию владельца в базу не записываем.
        link.state.credentials = null;
        link.state.rollback = true;
        const recover = recovery.current?.()?.rollback ?? rollback;
        await recover(link, cookie);
        throw new PublicError(rolledBack);
      } else {
        await admin(slot, cookie, `integrations/links/${linkId}`, 'PATCH', { active: false }).catch(() => {});
      }
      throw error;
    }
  }

  // В отдельном процессе зависший клиент не должен пережить потерю связи с control.
  const connecting = new Set<() => void>();
  function bounded<T>(task: T, closing = false) {
    if (!isolated) return task;
    let timeout: NodeJS.Timeout, cancel: () => void;
    return Promise.race([
      task,
      new Promise<never>((_, reject) => {
        cancel = () => reject(Error('timeout'));
        if (!closing) connecting.add(cancel);
        timeout = setTimeout(cancel, closing ? 5000 : 15000).unref();
      }),
    ]).finally(() => {
      connecting.delete(cancel);
      clearTimeout(timeout);
    });
  }

  async function stopClient(client?: Client | null, revoke = false) {
    try {
      if (!client) return false;
      await bounded(client.close(revoke), true);
      return true;
    } catch {
      return false;
    }
  }
  function cancel(login: Login) {
    pending.delete(login.key);
    clearTimeout(login.timeout);
    login.controller.abort();
    login.reject?.(Error('cancel'));
  }
  async function startLogin(
    slot: Slot,
    cookie: string,
    fields: Extract<Connect, { action: 'personal' }>,
    apiId: number,
    apiHash: string,
    phone: string,
  ) {
    const id = scopeOf(slot, 'personal');
    const login: Login = { key: id, cookie, controller: new AbortController(), phone: !!phone };
    pending.set(id, login);
    errors.delete(id);
    const current = () => pending.get(id) === login && enabled(slot);
    login.timeout = setTimeout(() => {
      cancel(login);
      errors.set(id, 'Время входа истекло. Подключите аккаунт заново.');
    }, 180000).unref();
    let client: PersonalClient | null | undefined;
    try {
      client = await personal({ apiId, apiHash });
      requireValue(current());
      await bounded(client.connect());
      requireValue(current());
      // Вход ждёт владельца: код из Telegram при входе по номеру, облачный пароль при двухэтапной проверке.
      const ask = (step: 'code' | 'password') => () =>
        new Promise<string>((resolve, reject) => {
          requireValue(current());
          login.qr = undefined;
          login.step = step;
          login.resolve = resolve;
          login.reject = reject;
        });
      const me = await client.login(
        async ({ token }) => {
          const image = await qr(token);
          if (current() && !login.resolve) login.qr = image;
        },
        ask('password'),
        login.controller.signal,
        phone ? { number: phone, code: ask('code') } : undefined,
      );
      requireValue(current() && me.session);
      login.qr = undefined;
      const credentials = { apiId, apiHash, session: me.session };
      await configure(slot, cookie, 'personal', fields, client, String(me.id), credentials, current, me.name);
      client = null;
    } catch (error) {
      if (isolated ? pending.get(id) === login : current())
        errors.set(
          id,
          error instanceof PublicError && error.publicMessage !== invalid ? error.publicMessage : unavailable,
        );
    } finally {
      if (pending.get(id) === login) cancel(login);
      await stopClient(client, true);
    }
  }

  // Список существует только во время выбора и привязан к сеансу владельца и конкретному подключению.
  function forgetPicker(link: Link, key?: PickerKey) {
    for (const field of key ? [key] : (['picker', 'historyPicker', 'groupPicker'] as const)) {
      clearTimeout(link[field]?.timer);
      delete link[field];
    }
  }

  async function choose(link: Link | undefined, cookie: string, fields: Choice) {
    requireValue(link && active(link) && link.mode === 'personal');
    // Разовый импорт не меняет режим и не закрывает редактор, открытый в другой вкладке.
    const history = fields.action === 'historyList';
    if (history) requireValue(link.state.selection == null, excluded);
    const groups = fields.action === 'groups' || fields.action === 'groupFilter';
    const current = groups ? link.state.groups || [] : link.state.selection;
    const key = groups ? 'groupPicker' : history ? 'historyPicker' : 'picker';
    const first = !['filter', 'groupFilter'].includes(fields.action) && fields.cursor === 'new';
    if (first) {
      forgetPicker(link, key);
      link[key] = {
        token: randomUUID(),
        cookie,
        pages: link.client.dialogs(groups),
        hashes: new Map(),
        items: new Map((current || []).map(p => [p.id, p])),
        timer: setTimeout(() => forgetPicker(link, key), 15 * 60 * 1000).unref(),
      };
    }
    const picker = link[key];
    requireValue(
      picker && picker.cookie === cookie && (first || picker.token === fields.cursor),
      'Список устарел. Откройте выбор чатов заново.',
    );
    if (history || fields.action === 'dialogs' || fields.action === 'groups') {
      const { value = [], done } = await picker.pages.next();
      requireValue(active(link) && picker === link[key]);
      const items = new Map(first ? picker.items : []);
      for (const { id, name, username, hash } of value) {
        if (typeof id !== 'string' || !(groups ? isGroup(id) : validPeer(id))) continue;
        const item = { id, name: cleanName(name).slice(0, 128), username: cleanName(username).slice(0, 32) };
        if (validHash(hash)) picker.hashes.set(id, hash);
        items.set(id, item);
        picker.items.set(id, item);
      }
      return {
        cursor: picker.token,
        items: [...items.values()],
        more: !done,
        ...(first ? { selected: current?.map(p => p.id) ?? null } : {}),
      };
    }
    requireValue((groups || ['all', 'selected'].includes(fields.policy)) && typeof fields.peers === 'string');
    const ids = fields.peers ? fields.peers.split(',') : [];
    requireValue(new Set(ids).size === ids.length && ids.every(id => picker.items.has(id)));
    const selection = !groups && fields.policy === 'all' ? null : ids.map(id => picker.items.get(id)!);
    const state = { ...link.state, [groups ? 'groups' : 'selection']: selection };
    transaction(db, () => {
      for (const { id } of selection || []) {
        const hash = picker.hashes.get(id);
        if (hash) store.keep(link.route, id, hash);
      }
      store.save({ ...link, state });
    });
    link.state = state;
    forgetPicker(link, key);
    if (!groups) forgetPicker(link, 'historyPicker');
    return { selectedCount: selection?.length ?? null };
  }

  async function change(slot: Slot, cookie: string, fields: Action, mode: Mode, id: string) {
    // Отключение и загрузка переписки относятся к одному аккаунту из подключённых.
    const link = validPeer(fields.account) ? links.get(identity(slot, mode, fields.account)) : undefined;
    const login = pending.get(id);
    if (fields.action === 'cancel' || fields.action === 'password' || fields.action === 'code') {
      requireValue(login && login.cookie === cookie);
      if (fields.action === 'cancel') return cancel(login);
      // ответ принимается только на тот вопрос, который вход сейчас задал
      const value = fields.action === 'code' ? fields.code?.replace(/\s/g, '') : fields.password;
      requireValue(
        login.resolve &&
          login.step === fields.action &&
          typeof value === 'string' &&
          value.length &&
          value.length <= 1024 &&
          (fields.action !== 'code' || /^\d{5,8}$/.test(value)),
      );
      login.resolve(value);
      login.resolve = login.reject = null;
      return;
    }
    requireValue(!login, 'Вход в Telegram уже начат.');
    if (['dialogs', 'filter', 'historyList', 'groups', 'groupFilter'].includes(fields.action))
      return choose(link, cookie, fields as Choice);
    if (fields.action === 'disconnect') {
      requireValue(link?.state.credentials);
      link.paused = true;
      const previous = link.status;
      try {
        const list = await admin(slot, cookie, 'integrations/links');
        const old = list.find(l => l.id === link.state.id);
        if (old?.url === hookUrl + link.route) {
          // После выключения ключ уже не сможет передать состояние.
          await publish(link, 'offline');
          await admin(slot, cookie, `integrations/links/${old.id}`, 'PATCH', { active: false });
        }
        forgetPicker(link);
        if (isolated) {
          // При отказе записи в SQLite подключение в памяти тоже остаётся действующим.
          const state = { ...link.state, credentials: null };
          transaction(db, () => {
            store.save({ ...link, state });
            store.forget(link.route);
          });
          link.state = state;
        } else {
          link.state.credentials = null;
          store.save(link);
          store.forget(link.route);
        }
        errors.delete(link.key);
        const client = link.client;
        link.client = null;
        const closed = await stopClient(client, true);
        if (mode === 'personal' && !closed)
          throw new PublicError(
            'Синхронизация отключена. Завершите сеанс CRM Telegram в разделе «Устройства» Telegram.',
          );
      } finally {
        link.paused = false;
        if (isolated && link.state.credentials && previous && previous !== link.status) void publish(link, previous);
      }
      return;
    }
    // Владелец подтверждает пакет в CRM. Перед каждым чатом заново проверяем доступ и текущий выбор.
    if (fields.action === 'chat' || fields.action === 'history') {
      requireValue(mode === 'personal' && link && active(link));
      let peer: Peer | undefined, name: string;
      if (fields.action === 'chat') {
        const username = fields.username?.trim();
        requireValue(/^@[A-Za-z][A-Za-z0-9_]{3,31}$/.test(username), 'Укажите имя пользователя в формате @username.');
        peer = await (link.client as PersonalClient).resolve(username);
        name = username;
      } else {
        const id = fields.peer;
        const picker = link.historyPicker;
        const groups = isGroup(id);
        const selection = groups ? link.state.groups || [] : link.state.selection;
        const once = selection == null;
        if (once)
          requireValue(
            picker && picker.cookie === cookie && picker.token === fields.cursor,
            'Список устарел. Откройте выбор чатов заново.',
          );
        const chosen = once ? picker!.items.get(id) : selection.find(p => p.id === id);
        requireValue(chosen, excluded);
        name = chosen.name || (chosen.username && '@' + chosen.username) || 'Telegram · ' + id;
        peer = once ? { id, hash: picker!.hashes.get(id)! } : store.peer(link.route, id);
        // В ранней версии списка сохраняли только имена. Находим ключи выбранных собеседников за один проход.
        if (!peer) {
          const pages = (link.client as PersonalClient).dialogs(groups);
          const missing = new Set(selection!.filter(p => !store.peer(link.route, p.id)).map(p => p.id));
          while (missing.size) {
            const { value = [], done } = await pages.next();
            requireValue(active(link));
            for (const item of value)
              if (validHash(item.hash) && missing.delete(item.id)) store.keep(link.route, item.id, item.hash);
            if (done) break;
          }
          peer = store.peer(link.route, id);
        }
        requireValue(peer, 'Чат не найден. Проверьте подключение и выбор чатов.');
      }
      requireValue(active(link) && validChat(peer.id) && validHash(peer.hash));
      requireValue(permitted(link, peer.id), excluded);
      store.keep(link.route, peer.id, peer.hash);
      let count = 0;
      try {
        const limit = fields.action === 'history' ? 15 : 20;
        const messages = await (link.client as PersonalClient).history(peer, limit);
        for (const m of messages.slice(-limit)) {
          requireValue(active(link));
          if (m.peer !== peer.id) continue;
          await receive(link, { ...m, name, hash: peer.hash, history: true });
          count++;
        }
        errors.delete(link.key);
      } catch {
        throw new PublicError('Не удалось загрузить всю переписку. Повторите загрузку.');
      }
      return { count };
    }
    requireValue(connected(slot, mode).length < modes[mode].limit, 'Подключено предельное число аккаунтов.');
    if (fields.action === 'personal') {
      requireValue(serviceApp, noApp);
      const { apiId, apiHash } = serviceApp;
      const phone = (fields.phone ?? '').replace(/[\s()-]/g, '');
      requireValue(
        !phone || /^\+[1-9]\d{6,14}$/.test(phone),
        'Укажите номер в международном формате, например +79001234567.',
      );
      void startLogin(slot, cookie, fields, apiId, apiHash, phone);
      return;
    }
    requireValue(fields.action === 'bot');
    const token = fields.botToken?.trim();
    requireValue(/^\d{5,16}:[\w-]{25,100}$/.test(token), 'Проверьте токен Telegram Bot.');
    const client = bot(token, request);
    try {
      // Telegram не узнал токен (отозван, опечатка): владельцу — проверить токен, а не сеть
      const account = String(
        await bounded(client.check()).catch((error: unknown) => {
          throw [401, 404].includes((error as { code: number })?.code)
            ? new PublicError('Проверьте токен Telegram Bot.')
            : error;
        }),
      );
      requireValue(
        !connectingBots.has(account) &&
          ![...links.values()].some(l => l.mode === 'bot' && l.state.credentials && l.state.account === account),
        'Бот уже подключён.',
      );
      connectingBots.add(account);
      try {
        await configure(slot, cookie, 'bot', fields, client, account, { token }, () => !stopped, client.name);
      } finally {
        connectingBots.delete(account);
      }
    } catch (error) {
      await stopClient(client);
      throw error;
    }
  }

  async function action(slot: Slot, cookie: string, fields: Action) {
    try {
      owner(slot, cookie);
      const mode = fields.action === 'disconnect' ? fields.mode : fields.action === 'bot' ? 'bot' : 'personal';
      requireValue(mode === 'bot' || mode === 'personal');
      const id = scopeOf(slot, mode);
      const target = isolated && validPeer(fields.account) ? identity(slot, mode, fields.account) : null;
      requireValue(
        !busy.has(id) &&
          !(target ? busy.has(target) : [...links.values()].some(l => l.scope === id && busy.has(l.key))),
        'Дождитесь завершения предыдущей операции.',
      );
      busy.add(id);
      try {
        return await change(slot, cookie, fields, mode, id);
      } finally {
        busy.delete(id);
      }
    } catch (error) {
      throw error instanceof PublicError ? error : new PublicError(unavailable);
    }
  }

  // Эти данные доступны владельцу. Не включаем их в служебную сводку оператора.
  function selection(slot: Slot, cookie: string) {
    owner(slot, cookie);
    return connected(slot, 'personal').map(link => ({
      account: link.state.account,
      channel: channelOf(link).code,
      label: channelOf(link).title,
      all: link.state.selection == null,
      ...(link.state.groups?.length ? { groups: link.state.groups } : {}),
      chats: (link.state.selection || []).map(({ id, name, username }) => ({ id, name, username })),
    }));
  }

  function status(slot: Slot, cookie: string) {
    owner(slot, cookie);
    function view(mode: Mode) {
      const id = scopeOf(slot, mode),
        login = pending.get(id);
      const accounts = connected(slot, mode).map(link => ({
        account: link.state.account,
        label: channelOf(link).title,
        channel: channelOf(link).code,
        ...(link.state.groups?.length ? { groupCount: link.state.groups.length } : {}),
        ...(link.state.selection ? { selectedCount: link.state.selection.length } : {}),
        status: link.status || 'offline',
        ...(errors.has(link.key) ? { error: errors.get(link.key) } : {}),
      }));
      const state: {
        connected: boolean;
        accounts: typeof accounts;
        full: boolean;
        available?: boolean;
        error?: string;
        pending?: boolean;
        qr?: string;
        phone?: boolean;
        code?: boolean;
        password?: boolean;
      } = { connected: accounts.length > 0, accounts, full: accounts.length >= modes[mode].limit };
      if (mode === 'personal') state.available = !!serviceApp;
      if (errors.has(id)) state.error = errors.get(id);
      if (
        isolated &&
        [...links.values()].some(
          l =>
            l.scope === id && l.state.rollback && !recovery.configuring.has(l.key) && !recovery.sessions.has(l.route),
        )
      )
        state.error = 'Подключение не завершено. Повторите вход, чтобы отключить незавершённый канал в CRM.';
      if (login?.cookie === cookie)
        Object.assign(state, {
          pending: true,
          qr: login.qr,
          phone: login.phone,
          code: login.step === 'code' && !!login.resolve,
          password: login.step === 'password' && !!login.resolve,
        });
      return state;
    }
    return { bot: view('bot'), personal: view('personal') };
  }

  async function send(link: Active, data: Outgoing): Promise<Delivery> {
    const { account } = link.state;
    const failed = (error: string): Delivery => ({ status: 'failed', error });
    if (typeof data.text !== 'string' || !data.text.trim() || [...data.text].length > 4096 || data.attachments?.length)
      return failed('Telegram принимает текст до 4096 знаков без вложений.');
    const expired = () => {
      void publish(link, 'reauth');
      return failed('Нужен повторный вход в Telegram. Откройте /telegram/ и подключите аккаунт заново.');
    };
    if (link.status === 'reauth') return expired();
    let target: Peer | { id: string } | false | undefined;
    if (link.mode === 'personal' && validPhone(data.to)) {
      // Первое сообщение по телефону контакта: аккаунт ищет человека в Telegram по номеру.
      target = store.peer(link.route, data.to);
      if (!target) {
        try {
          const found = await link.client.byPhone(data.to);
          requireValue(validPeer(found.id) && validHash(found.hash));
          if (!permitted(link, found.id)) return failed(excluded);
          store.keep(link.route, found.id, found.hash, data.to);
          target = store.peer(link.route, found.id);
        } catch (error) {
          if (needsLogin(error)) return expired();
          return failed('Telegram не нашёл человека по этому номеру: аккаунта нет или номер скрыт.');
        }
      }
    } else {
      const id = typeof data.to === 'string' && data.to.split('.').at(-1);
      if (validChat(id) && address(account, id) === data.to)
        target = link.mode === 'bot' ? store.known(link.route, id) && { id } : store.peer(link.route, id);
    }
    if (!target) return failed('Ответьте в подключённый чат Telegram.');
    const peer = target.id;
    if (!active(link) || !permitted(link, peer)) return failed(excluded);
    try {
      // Telegram вернёт это же сообщение событием «исходящее»: запоминаем номер, чтобы не записать его второй раз.
      const flight = (
        link.mode === 'bot' ? link.client.send(peer, data.text) : link.client.send(target as Peer, data.text)
      ).then(sent => {
        if (validId(sent)) {
          link.own ??= new Set();
          link.own.add(peer + ':' + sent);
          if (link.own.size > 1000) link.own.delete(link.own.values().next().value!);
        }
        return sent;
      });
      link.flight = Promise.allSettled([link.flight, flight]);
      const id = await flight;
      if (!validId(id)) return failed(interrupted);
      return { status: 'sent', external_id: externalId(account, peer, id) };
    } catch (error) {
      if (needsLogin(error)) return expired();
      return failed('Не удалось подтвердить отправку. Проверьте чат в Telegram перед повтором.');
    }
  }

  // CRM повторяет доставку и при тайм-ауте, и при сбое PATCH. До отправки отмечаем попытку на диске.
  // Только явное «Повторить» после ошибки создаёт новое событие и разрешает ещё одну отправку.
  async function deliver(link: Active, event: number, data: Outgoing) {
    const { route } = link,
      id = data.id;
    const lock = route + ':' + id;
    if (sending.has(lock)) return 503;
    sending.add(lock);
    try {
      const row = store.get(route, id);
      if (row && row.event > event) return 204;
      let result = row?.result;
      if (!row || (event > row.event && result?.status === 'failed')) {
        store.begin(route, id, event);
        result = await send(link, data);
        store.finish(route, id, event, result);
      } else if (!result) {
        result = { status: 'failed', error: interrupted };
        store.finish(route, id, row.event, result);
      }
      await message(link, '/' + id, result);
      return 204;
    } finally {
      sending.delete(lock);
    }
  }
  async function hook(req: IncomingMessage) {
    if (req.method !== 'POST') return 404;
    const link = [...links.values()].find(l => req.url === '/send/' + l.route);
    if (!link || !link.state.credentials) return 404;
    if (!active(link)) return 503;
    const chunks: Buffer[] = [];
    let size = 0;
    for await (const chunk of req as AsyncIterable<Buffer>) {
      size += chunk.length;
      if (size > 64 * 1024) return 413;
      chunks.push(chunk);
    }
    const raw = Buffer.concat(chunks);
    if (!signed(req.headers, raw, link.state.secret)) return 401;
    let event: Event;
    try {
      event = JSON.parse(raw.toString());
    } catch {
      return 400;
    }
    if (event?.type === 'telegram.read') {
      const data = event.data;
      if (link.mode !== 'personal' || !validId(event.id) || !validId(data?.id) || data.channel !== channelOf(link).code)
        return 400;
      const match = /^tg@([1-9]\d{0,15})\.([gs]?[1-9]\d{0,15}):([1-9]\d{0,9})$/.exec(data.external_id);
      if (!match || match[1] !== link.state.account || Number(match[3]) > 2147483647) return 400;
      if (!permitted(link, match[2])) return 204;
      const peer = store.peer(link.route, match[2]);
      if (!peer || !active(link)) return 503;
      await link.client.read(peer, Number(match[3]));
      return 204;
    }
    if (
      event?.type !== 'message.send' ||
      !validId(event.id) ||
      !validId(event.data?.id) ||
      event.data.channel !== channelOf(link).code
    )
      return 400;
    if (!active(link)) return 503;
    return deliver(link, event.id, event.data);
  }
  const hooks = createServer({ requestTimeout: 10000 }, (req, res) => {
    hook(req).then(
      code => res.writeHead(code).end(),
      () => res.writeHead(503).end(),
    );
  });

  async function restore(link: Link) {
    if (link.state.rollback) {
      const cookie = recovery.sessions.get(link.route)?.cookie;
      if (cookie) return compensate(link, cookie).catch(() => {});
    }
    const occupied = busy.has(link.key) || busy.has(link.scope);
    if (!link.state.credentials || (!isolated && occupied)) return;
    if (!enabled(link.slot)) {
      forgetPicker(link);
      const client = link.client;
      link.client = null;
      link.status = null;
      return stopClient(client);
    }
    if (occupied) return;
    if (link.status === 'reauth') return publish(link, 'reauth');
    // Бот сообщает о связи после каждого getUpdates. У рабочего аккаунта в пустом чате
    // событий может не быть часами, поэтому проверяем и уже открытый сеанс.
    if (link.client && link.mode === 'bot') return;
    busy.add(link.key);
    let client: Client | null | undefined;
    try {
      if (link.client) {
        const current = link.client;
        await bounded(current.check());
        if (isolated && link.client !== current) return;
        return publish(link, 'online');
      }
      if (link.mode === 'bot') {
        client = bot(link.state.credentials.token, request);
        requireValue(String(await bounded(client.check())) === link.state.account);
      } else {
        client = await personal(link.state.credentials);
        if (isolated && !enabled(link.slot)) return;
        await bounded(client.connect());
        if (isolated && !enabled(link.slot)) return;
        await bounded(client.check());
      }
      requireValue(enabled(link.slot));
      listen(link, client);
      client = null;
    } catch (error) {
      if (stopped) return;
      const expired = needsLogin(error);
      errors.set(link.key, expired ? 'Отключите аккаунт и подключите его заново.' : unavailable);
      void publish(link, expired ? 'reauth' : 'offline');
      if (link.client) {
        client = link.client;
        link.client = null;
      }
    } finally {
      await stopClient(client);
      busy.delete(link.key);
    }
  }
  async function resume(changed?: Set<string>) {
    if (stopped) return;
    if (!timer) timer = setInterval(() => resume().catch(() => {}), 30000).unref();
    await Promise.all([...links.values()].filter(link => !changed || changed.has(link.slot.name)).map(restore));
  }
  async function close() {
    clearInterval(timer);
    for (const cancel of connecting) cancel();
    await Promise.all(
      [...links.values()].map(link => {
        forgetPicker(link);
        link.paused = true;
        return publish(link, 'offline');
      }),
    );
    stopped = true;
    hooks.close();
    for (const login of pending.values()) cancel(login);
    await Promise.all([...links.values()].map(link => stopClient(link.client)));
  }
  return { hooks, resume, close, status, action, selection, ...(isolated && { rollback }) };
}
