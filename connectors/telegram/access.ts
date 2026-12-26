import { readSync } from 'node:fs';
import { StringDecoder } from 'node:string_decoder';
import { connect } from 'node:net';
import { performance } from 'node:perf_hooks';

export type Slot = { name: string; host: string; port: number; id?: string };
type AccessSlot = Slot & { id: string; allowed: boolean };
type Frame = { seq: number; elapsed: number } & (
  { set: AccessSlot[]; remove: string[] } | { set?: never; remove?: never }
);
export type Registry = {
  slotOf(name: string): Slot | null | false | undefined;
  allowed(slot: Slot): boolean;
  origin(slot: Slot): string;
  postOrigin(slot: Slot): string | null;
};
type Subscription = {
  path: string;
  domain: string;
  check(): void;
  start(registry: Registry, changed?: Set<string>): void;
  stop(): void;
};
type Lost = (reason?: string, delay?: number) => void;

const silence = 5000;
const invalid = 'некорректный кадр';
const valid = (slot: AccessSlot, domain: string) =>
  typeof slot?.name === 'string' &&
  /^[a-z][a-z0-9-]{2,31}$/.test(slot.name) &&
  slot.host === slot.name + '.' + domain &&
  typeof slot.id === 'string' &&
  /^[a-f0-9]{8}-[a-f0-9]{4}-4[a-f0-9]{3}-[89ab][a-f0-9]{3}-[a-f0-9]{12}$/.test(slot.id) &&
  Number.isInteger(slot.port) &&
  slot.port > 0 &&
  slot.port <= 65535 &&
  typeof slot.allowed === 'boolean';

// Каждое соединение владеет отдельной картой. Даже запоздалый обработчик
// старого клиента не получит разрешение из следующего снимка.
export function subscribe({ path, domain, check, start, stop }: Subscription) {
  let retry: NodeJS.Timeout | undefined, current: Lost | null | undefined, previous: string | null | undefined;
  function report(reason: string, active: boolean) {
    // Пока служба не запущена, не повторяем одну и ту же ошибку на каждой попытке.
    if (active || previous !== reason)
      console.warn('Telegram: связь с control потеряна (%s)%s', reason, active ? ', останавливаем клиентов' : '');
    previous = reason;
  }
  function open() {
    try {
      check();
    } catch {
      report('проверьте каталог и права control.sock', false);
      retry = setTimeout(open, 250);
      return;
    }
    const socket = connect(path);
    let seq = 0,
      pending = '',
      timer: NodeJS.Timeout;
    // SUB1 отправляем раньше, чем служба начнёт отсчёт. Даже время ожидания
    // в сокете войдёт в возраст кадра, настенные часы на него не влияют.
    const since = performance.now();
    const decoder = new StringDecoder('utf8');
    let expires = since + silence,
      last = since;
    const slots = new Map<string, AccessSlot>();
    function fresh() {
      if (current !== lost || socket.destroyed) return false;
      if (performance.now() >= expires) refresh();
      return current === lost && performance.now() < expires;
    }
    const registry: Registry = {
      slotOf: name => fresh() && slots.get(name),
      allowed(slot) {
        if (!fresh()) return false;
        const row = slots.get(slot.name);
        return row?.allowed === true && slot.id === row.id && slot.host === row.host && slot.port === row.port;
      },
      origin: slot => 'http://crm-' + slot.id + ':3001',
      postOrigin: () => 'https://' + domain,
    };
    function lost(reason?: string, delay = 250) {
      if (current !== lost) return;
      current = null;
      clearTimeout(timer);
      socket.destroy();
      if (reason) report(reason, seq > 0);
      else if (seq) console.warn('Telegram: останавливаем клиентов по сигналу завершения');
      if (seq) stop();
      if (reason) retry = setTimeout(open, delay);
    }
    current = lost;
    function watch() {
      clearTimeout(timer);
      timer = setTimeout(
        () => {
          if (performance.now() < expires) watch();
          else refresh();
        },
        Math.ceil(expires - performance.now()),
      );
    }
    watch();
    socket.on('error', (error: NodeJS.ErrnoException) => lost(error.code || 'ошибка сокета'));
    socket.on('close', () => lost('сокет закрыт')).on('end', () => lost('служба закрыла соединение'));
    socket.write('SUB1\n');
    socket.on('data', refresh);
    function refresh(chunk?: Buffer) {
      if (current !== lost) return;
      const before = seq;
      const now = performance.now();
      try {
        if (chunk) pending += decoder.write(chunk);
        if (now >= expires) {
          // Таймер, импорт или входящее сообщение могут опередить событие data.
          // Из неблокирующего Unix-сокета берём только уже доступные байты.
          console.warn('Telegram: пауза между кадрами control %d мс, проверяем сокет', Math.round(now - last));
          const buffer = Buffer.allocUnsafe(65536);
          while (pending.length <= 4 * 1024 * 1024) {
            let n: number;
            try {
              // У публичного API Socket нет синхронного чтения и доступа к дескриптору.
              n = readSync((socket as typeof socket & { _handle: { fd: number } })._handle.fd, buffer);
            } catch (error) {
              if ((error as NodeJS.ErrnoException).code === 'EAGAIN') break;
              return lost((error as NodeJS.ErrnoException).code || 'ошибка чтения сокета');
            }
            if (!n) return lost('служба закрыла соединение');
            pending += decoder.write(buffer.subarray(0, n));
          }
        }
        if (pending.length > 4 * 1024 * 1024) return lost('слишком большой кадр');
        try {
          check();
        } catch {
          return lost('изменились права control.sock');
        }
        const changed = new Set<string>();
        for (let end: number; (end = pending.indexOf('\n')) >= 0;) {
          const frame: Frame = JSON.parse(pending.slice(0, end));
          pending = pending.slice(end + 1);
          if (frame.seq !== seq + 1) return lost('нарушен порядок кадров');
          if (
            !Number.isSafeInteger(frame.elapsed) ||
            frame.elapsed < 0 ||
            since + frame.elapsed > performance.now() + 1
          )
            return lost(invalid);
          if (!seq || 'set' in frame || 'remove' in frame) {
            if (!Array.isArray(frame.set) || !Array.isArray(frame.remove)) return lost(invalid);
            const names = new Set<string>();
            for (const name of frame.remove) {
              if (!slots.delete(name)) return lost(invalid);
              names.add(name);
              changed.add(name);
            }
            for (const row of frame.set) {
              if (typeof row?.host === 'string' && row.host !== row.name + '.' + domain)
                return lost('проверьте CLOUD_HOST службы и моста', 5000);
              if (!valid(row, domain) || names.has(row.name)) return lost(invalid);
              slots.set(row.name, row);
              names.add(row.name);
              changed.add(row.name);
            }
          }
          seq++;
          expires = since + frame.elapsed + silence;
          socket.write('ACK ' + seq + '\n');
        }
        if (performance.now() >= expires) return lost('нет полного кадра 5 с');
        if (seq === before) return;
        last = now;
        previous = null;
        watch();
        if (!before || changed.size) start(registry, before ? changed : undefined);
      } catch {
        lost(invalid);
      }
    }
  }
  open();
  return () => {
    current?.();
    clearTimeout(retry);
  };
}
