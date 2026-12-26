import type { ChangeEvent } from 'react';
import { useEffect, useState } from 'react';
import { t } from './i18n.ts';

type Preference =
  { available: false } | { available: true; contact_id: number; contact_name: string; blocked: boolean };
type Update = { method: 'PUT'; body: { contact_id: number; blocked: boolean } };
type Props = {
  api: (path: string, options?: Update) => Promise<Preference>;
  dealId: number;
  thread: string;
  onError?: (error: unknown) => void;
};

export default function MailingPreference({ api, dealId, thread, onError }: Props) {
  const [item, setItem] = useState<Preference | null>(null);
  const [saving, setSaving] = useState(false);
  const path = '/deals/' + dealId + '/mailing-contact?thread=' + encodeURIComponent(thread);
  useEffect(() => {
    let live = true;
    api(path)
      .then(row => live && setItem(row))
      .catch(error => live && onError?.(error));
    return () => {
      live = false;
    };
  }, [api, path, onError]);
  if (!item?.available) return null;
  const change = async (event: ChangeEvent<HTMLInputElement>) => {
    setSaving(true);
    try {
      setItem(await api(path, { method: 'PUT', body: { contact_id: item.contact_id, blocked: event.target.checked } }));
    } catch (error) {
      onError?.(error);
    } finally {
      setSaving(false);
    }
  };
  return (
    <label title={item.contact_name}>
      <input className="check" type="checkbox" checked={item.blocked} disabled={saving} onChange={change} />{' '}
      {t('Не писать рассылки')}
    </label>
  );
}
