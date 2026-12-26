// Отдельный транспорт Telegram. Токен бота никогда не передаётся в CRM и журналы.
import { setTimeout as delay } from 'node:timers/promises';

import type { Api } from 'teleproto';
import type { NewMessageEvent } from 'teleproto/events';

export type App = { apiId: number; apiHash: string };
export type Peer = { id: string; hash: string; phone?: string };
export type Dialog = Peer & { name: string; username: string };
export type Incoming = {
  id: number;
  peer: string;
  hash?: string;
  text: string;
  date: number;
  name?: string;
  out?: boolean;
  history?: boolean;
};
export type Status = 'online' | 'offline' | 'reauth';
type Receive = (message: Incoming) => Promise<void>;
type BotMessage = {
  message_id: number;
  date: number;
  chat: { type: string; id: number };
  from?: { is_bot?: boolean; first_name?: string; last_name?: string; username?: string };
  has_protected_content?: boolean;
  text?: string;
  caption?: string;
} & Partial<
  Record<
    | 'photo'
    | 'voice'
    | 'video'
    | 'video_note'
    | 'sticker'
    | 'audio'
    | 'document'
    | 'animation'
    | 'location'
    | 'venue'
    | 'contact',
    unknown
  >
>;
type BotResults = {
  getMe: { id: number; is_bot: boolean; username?: string };
  getWebhookInfo: { url: string };
  getUpdates: { update_id: number; message?: BotMessage }[];
  sendMessage: { message_id: number };
};
type Entity = Api.TypeUser | Api.TypeChat;
// В зависимости от варианта TL у сообщения и собеседника есть только часть этих полей.
type Chat = {
  className: string;
  id: Entity['id'];
  title?: string;
  username?: string;
  left?: boolean;
  deactivated?: boolean;
  migratedTo?: Api.TypeInputChannel;
  noforwards?: boolean;
  kicked?: boolean;
  megagroup?: boolean;
  broadcast?: boolean;
  min?: boolean;
  accessHash?: Api.User['accessHash'];
};
type Media = {
  className: string;
  ttlSeconds?: number;
  document?: { attributes?: { className: string; voice?: boolean }[] };
};
type TelegramMessage = Api.Message;
export type BotClient = ReturnType<typeof botTransport>;
export type PersonalClient = Awaited<ReturnType<typeof personalTransport>>;

// Имя собеседника для заявки в CRM: имя и фамилия, иначе @имя пользователя.
const fullName = (first?: string, last?: string, username?: string) =>
  [first, last].filter(Boolean).join(' ').trim() || (username ? '@' + username : '');

// Вложения в CRM не передаются. Чтобы сообщение без текста не пропало молча, вместо него идёт пометка.
function botText(m: BotMessage) {
  if (m.text?.trim()) return m.text;
  const kind = m.photo
    ? 'Фото'
    : m.voice
      ? 'Голосовое сообщение'
      : m.video || m.video_note
        ? 'Видео'
        : m.sticker
          ? 'Стикер'
          : m.audio
            ? 'Аудио'
            : m.document || m.animation
              ? 'Файл'
              : m.location || m.venue
                ? 'Геопозиция'
                : m.contact
                  ? 'Контакт'
                  : '';
  return kind && ('[' + kind + '] ' + (m.caption ?? '')).trim();
}

// Сетевая ошибка не означает, что владелец отозвал сессию.
export const needsLogin = (error: unknown) =>
  (error as { code?: number })?.code === 401 ||
  ['AUTH_KEY_UNREGISTERED', 'SESSION_REVOKED', 'SESSION_EXPIRED', 'AUTH_KEY_DUPLICATED'].includes(
    (error as { errorMessage: string })?.errorMessage,
  );

export function botTransport(token: string, request = fetch) {
  if (typeof token !== 'string' || !/^\d{5,16}:[\w-]{25,100}$/.test(token)) throw Error('token');
  const controller = new AbortController();
  let name = '';
  async function call<M extends keyof BotResults>(method: M, data = {}) {
    const res = await request('https://api.telegram.org/bot' + token + '/' + method, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify(data),
      signal: AbortSignal.any([controller.signal, AbortSignal.timeout(35000)]),
      redirect: 'error',
    });
    const body = (await res.json()) as { ok: boolean; error_code?: number; result: BotResults[M] };
    if (!res.ok || !body.ok) throw Object.assign(Error('telegram'), { code: body.error_code || res.status });
    return body.result;
  }
  return {
    async check() {
      const me = await call('getMe');
      if (!me.is_bot || (await call('getWebhookInfo')).url) throw Error('bot unavailable');
      name = me.username ? '@' + me.username : '';
      return me.id;
    },
    get name() {
      return name;
    },
    async poll(
      offset: number | undefined,
      receive: Receive,
      commit: (offset: number) => void,
      active: () => boolean,
      report: (error: string, status?: Status) => void,
    ) {
      while (!controller.signal.aborted) {
        try {
          if (!active()) {
            await delay(10000, null, { signal: controller.signal });
            continue;
          }
          const updates = await call('getUpdates', { offset, timeout: 25, limit: 30, allowed_updates: ['message'] });
          for (const update of updates) {
            if (!active()) break;
            const m = update.message;
            const text = m?.chat?.type === 'private' && !m.from?.is_bot && !m.has_protected_content && botText(m);
            if (text) {
              await receive({
                id: m.message_id,
                peer: String(m.chat.id),
                text,
                date: m.date,
                name: fullName(m.from?.first_name, m.from?.last_name, m.from?.username),
              });
            }
            commit(update.update_id + 1);
            offset = update.update_id + 1;
          }
          report('');
        } catch (error) {
          if (controller.signal.aborted) break;
          if (needsLogin(error)) {
            report('Подключите бота заново с действующим токеном.', 'reauth');
            break;
          }
          report('Ошибка приёма сообщений. Повторяем подключение.');
          await delay(5000, null, { signal: controller.signal }).catch(() => {});
        }
      }
    },
    async send(peer: string, text: string) {
      if (!/^[1-9]\d{0,15}$/.test(peer)) throw Error('unknown peer');
      return (await call('sendMessage', { chat_id: peer, text })).message_id;
    },
    close() {
      controller.abort();
    },
  };
}

// Служебные уведомления Telegram: сюда приходят коды входа, в CRM им не место.
const SERVICE = new Set(['777000', '42777']);
// Собеседник — настоящий человек: не бот, не сам аккаунт («Избранное»), не поддержка и не служебный адрес Telegram.
export const isPerson = (user: Entity | undefined): user is Api.User =>
  user?.className === 'User' &&
  !user.bot &&
  !user.self &&
  !user.deleted &&
  !user.support &&
  !user.min &&
  user.accessHash != null &&
  !SERVICE.has(String(user.id));

const MEDIA: Record<string, string> = {
  MessageMediaPhoto: 'Фото',
  MessageMediaGeo: 'Геопозиция',
  MessageMediaGeoLive: 'Геопозиция',
  MessageMediaVenue: 'Геопозиция',
  MessageMediaContact: 'Контакт',
  MessageMediaPoll: 'Опрос',
};
const DOCUMENT: Record<string, string> = {
  DocumentAttributeSticker: 'Стикер',
  DocumentAttributeVideo: 'Видео',
  DocumentAttributeAudio: 'Аудио',
};
// Текст сообщения личного чата; у сообщения без текста — пометка о вложении. Страница-предпросмотр ссылки не вложение.
export function personalText(m: TelegramMessage) {
  const text = m.message?.trim() ? m.message : '';
  const media = m.media?.className;
  if (!media || media === 'MessageMediaWebPage' || media === 'MessageMediaEmpty') return text;
  let kind = MEDIA[media];
  if (media === 'MessageMediaDocument') {
    const attributes = (m.media as Media).document?.attributes ?? [];
    const audio = attributes.find(a => a.className === 'DocumentAttributeAudio');
    kind = audio?.voice ? 'Голосовое сообщение' : (attributes.map(a => DOCUMENT[a.className]).find(Boolean) ?? 'Файл');
  }
  return ('[' + (kind ?? 'Вложение') + '] ' + text).trim();
}

// У пользователей, обычных групп и супергрупп пересекаются числовые ID.
// Каналы с публикациями, покинутые и защищённые группы в список не попадают.
export function groupPeer(chat: Chat | undefined | null) {
  if (!chat || chat.left || chat.deactivated || chat.migratedTo || chat.noforwards || chat.kicked) return null;
  const basic = chat.className === 'Chat';
  if (
    !basic &&
    !(chat.className === 'Channel' && chat.megagroup && !chat.broadcast && !chat.min && chat.accessHash != null)
  )
    return null;
  return {
    id: (basic ? 'g' : 's') + chat.id,
    hash: basic ? '0' : String(chat.accessHash),
    name: chat.title!,
    username: chat.username || '',
  };
}

async function groupText(m: TelegramMessage) {
  const text = personalText(m);
  if (m.out) return text;
  const author:
    { title?: string; firstName?: string; lastName?: string; username?: string; id: Api.long } | null | undefined =
    await m.getSender().catch(() => null);
  const name = author?.title || fullName(author?.firstName, author?.lastName, author?.username) || 'Участник группы';
  return name + ' · ' + text;
}

// Рабочий аккаунт подключается отдельной сессией MTProto. В CRM попадают выбранные группы и разрешённые личные чаты.
export async function personalTransport({ apiId, apiHash, session = '' }: App & { session?: string }) {
  const { TelegramClient, Logger, Api } = await import('teleproto');
  const { StringSession } = await import('teleproto/sessions');
  const { NewMessage } = await import('teleproto/events');
  const client = new TelegramClient(new StringSession(session), apiId, apiHash, {
    baseLogger: new Logger('none' as ConstructorParameters<typeof Logger>[0]),
    connectionRetries: 2,
    requestRetries: 1,
    deviceModel: 'CRM Telegram',
    floodSleepThreshold: 0,
  });
  const credentials = { apiId, apiHash };
  // В teleproto 1.237.0 тип long объявлен как BigInteger, но сериализатор TL принимает
  // и родной bigint. Оставляем прежнее представление только на входе конструкторов.
  const long = BigInt as unknown as (value: string) => Api.long;
  const inputPeer = (peer: Peer) => {
    if (peer.id.startsWith('g')) return new Api.InputPeerChat({ chatId: long(peer.id.slice(1)) });
    if (peer.id.startsWith('s'))
      return new Api.InputPeerChannel({ channelId: long(peer.id.slice(1)), accessHash: long(peer.hash) });
    return new Api.InputPeerUser({ userId: long(peer.id), accessHash: long(peer.hash) });
  };
  // Одно правило для истории и новых сообщений: не переносим исчезающие и защищённые сообщения.
  const readable = (m: TelegramMessage) =>
    !m.action && !m.ttlPeriod && !(m.media as Media | undefined)?.ttlSeconds && !m.noforwards && !!personalText(m);
  let authorized = !!session;
  return {
    connect: () => client.connect(),
    // Вход по QR-коду с телефона или по номеру: тогда Telegram присылает код в уже открытые приложения аккаунта.
    // phone — { number, code }: code() возвращает введённый владельцем код. Новый аккаунт здесь не создаётся.
    async login(
      qrCode: (qr: { token: Uint8Array }) => Promise<void>,
      password: () => Promise<string>,
      abortSignal: AbortSignal,
      phone?: { number: string; code: () => Promise<string> },
    ) {
      const me: { id: Api.long; firstName?: string; lastName?: string; username?: string } = phone
        ? await client.signInUser(credentials, {
            phoneNumber: phone.number,
            phoneCode: phone.code,
            password,
            onError: async () => true,
          })
        : await client.signInUserWithQrCode(credentials, {
            qrCode,
            password,
            abortSignal,
            onError: async () => true,
          });
      authorized = true;
      return {
        id: String(me.id),
        session: client.session.save(),
        name: fullName(me.firstName, me.lastName, me.username),
      };
    },
    async check() {
      // checkAuthorization гасит все ошибки, в том числе обрыв сети. Нужен код ответа Telegram.
      let timer: NodeJS.Timeout | undefined;
      try {
        await Promise.race([
          client.api.updates.getState(),
          new Promise((_, reject) => {
            timer = setTimeout(() => reject(Error('timeout')), 15000).unref();
          }),
        ]);
      } finally {
        clearTimeout(timer);
      }
    },
    // Входящие и свои ответы, написанные с телефона. В личном чате «чат» — это собеседник в обе стороны.
    onMessage(receive: Receive, selectedGroup: (id: string) => boolean | undefined) {
      client.addEventHandler(async ({ message: m }: NewMessageEvent) => {
        if (!readable(m)) return;
        if (!m.isPrivate) {
          const peer: { chatId?: Api.long; channelId?: Api.long; userId?: Api.long } = m.peerId;
          const key = peer?.chatId ? 'g' + peer.chatId : 's' + peer?.channelId;
          if (!selectedGroup?.(key)) return;
          const group = groupPeer(await m.getChat().catch(() => null));
          if (group && group.id === key)
            await receive({
              id: m.id,
              peer: key,
              hash: group.hash,
              name: group.name,
              text: await groupText(m),
              date: m.date,
              out: !!m.out,
            });
          return;
        }
        const other = await m.getChat().catch(() => undefined);
        if (!isPerson(other)) return;
        await receive({
          id: m.id,
          peer: String(other.id),
          hash: String(other.accessHash),
          text: personalText(m),
          date: m.date,
          out: !!m.out,
          name: fullName(other.firstName, other.lastName, other.username),
        });
      }, new NewMessage({}));
    },
    // Обходим диалоги порциями. Ключ доступа нужен мостику для загрузки истории по ID.
    async *dialogs(groups = false) {
      let items: Dialog[] = [],
        count = 0;
      for await (const { entity } of client.iterDialogs({})) {
        if (groups) {
          const group = groupPeer(entity);
          if (group) items.push(group);
        } else if (isPerson(entity))
          items.push({
            id: String(entity.id),
            hash: String(entity.accessHash),
            name: fullName(entity.firstName, entity.lastName, entity.username),
            username: entity.username || '',
          });
        if (++count % 100 === 0) {
          yield items;
          items = [];
        }
      }
      return items;
    },
    async resolve(username: string) {
      if (!/^@[A-Za-z][A-Za-z0-9_]{3,31}$/.test(username)) throw Error('username');
      const entity = await client.getEntity(username);
      if (!isPerson(entity)) throw Error('peer');
      return { id: String(entity.id), hash: String(entity.accessHash) };
    },
    // Первое сообщение человеку по номеру телефона. Telegram находит аккаунт, только если владелец номера это разрешил.
    async byPhone(phone: string) {
      if (!/^\+[1-9]\d{6,14}$/.test(phone)) throw Error('phone');
      const found = await client.invoke(new Api.contacts.ResolvePhone({ phone: phone.slice(1) }));
      const entity = found.users?.find(u => String(u.id) === String((found.peer as Partial<Api.PeerUser>)?.userId));
      if (!isPerson(entity)) throw Error('peer');
      return { id: String(entity.id), hash: String(entity.accessHash) };
    },
    async history(peer: Peer, limit = 20) {
      const messages = await client.getMessages(inputPeer(peer), { limit });
      return Promise.all(
        messages
          .filter(readable)
          .reverse()
          .map(async m => ({
            id: m.id,
            date: m.date,
            peer: peer.id,
            text: /^[gs]/.test(peer.id) ? await groupText(m) : personalText(m),
            out: !!m.out,
          })),
      );
    },
    async read(peer: Peer, maxId: number) {
      if (peer.id.startsWith('s')) {
        const channel = new Api.InputChannel({ channelId: long(peer.id.slice(1)), accessHash: long(peer.hash) });
        await client.invoke(new Api.channels.ReadHistory({ channel, maxId }));
      } else {
        await client.invoke(new Api.messages.ReadHistory({ peer: inputPeer(peer), maxId }));
      }
    },
    async send(peer: Peer, text: string) {
      const result = await client.sendMessage(inputPeer(peer), {
        message: text,
        formattingEntities: [],
        linkPreview: false,
      });
      return result.id;
    },
    async close(revoke = false) {
      try {
        if (revoke && authorized) await client.invoke(new Api.auth.LogOut());
      } finally {
        await client.destroy();
      }
    },
  };
}
