// Ключ разговора мессенджера (deal_communications.conv_key): без него окно чата не найдёт строку. Правило то же, что в
// сервере: rust/crates/crm-core/src/comms.rs — HMAC тройки «подключение, канал, собеседник» на секрете CRM.
import { createHmac } from 'node:crypto';
import { phoneKeys } from './duplicate-keys.mjs';

// у Telegram собеседник — номер пользователя, у почты — адрес: телефон в них только явный, с «+»
const peerIdentity = (channel, peer) => {
  const text = String(peer).trim();
  const maybePhone = !['telegram', 'email'].includes(channel) || text.startsWith('+');
  const [phone] = maybePhone ? phoneKeys(text.replace(/@[\w.-]+$/, '')) : [];
  return phone ? 'phone:' + phone : text;
};

export function threadKeys(db) {
  const secret = db.prepare("SELECT value FROM app_settings WHERE key='comms_thread_secret'").pluck().get();
  return (link, channel, peer) =>
    link == null || !channel || !peer
      ? null
      : createHmac('sha256', secret)
          .update(`${link}\n${channel}\n${peerIdentity(channel, peer)}`)
          .digest('base64url')
          .slice(0, 22);
}
