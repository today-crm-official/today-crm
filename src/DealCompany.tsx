import type { Deal } from './types/api.ts';
import { t } from './i18n.ts';
import { ChevronRight, Email, Call } from './icons.tsx';

// буквы имени компании вместо значка здания: без формы собственности и кавычек, две первые буквы
export const initials = (name: string | null) =>
  String(name || '')
    .replace(/[«»"']/g, '')
    .replace(/^(ООО|АО|ПАО|ЗАО|ОАО|ИП|НКО|АНО|ГК)\s+/i, '')
    .split(/[\s-]+/)
    .filter(Boolean)
    .slice(0, 2)
    .map(word => word[0])
    .join('')
    .toLocaleUpperCase('ru-RU');
import './deal-company.css';

type Props = {
  deal: Pick<
    Deal,
    'company_name' | 'company_id' | 'company_phone' | 'company_email' | 'company_address' | 'company_website'
  >;
  onOpen: (companyId: number) => void;
};

export default function DealCompany({ deal, onOpen }: Props) {
  if (!deal.company_name) return null;
  const { company_phone: phone, company_email: email, company_website: site, company_address: address } = deal;
  const phoneHref = phone && 'tel:' + phone.replace(/[^+\d]/g, '');
  const mailHref = email && 'mailto:' + email.replace(/[\r\n?#]/g, '');
  const rows: [string, string | null, string | null][] = [
    ['Телефон', phone, phoneHref || null],
    ['Email', email, mailHref || null],
    [t('Сайт'), site, null],
    [t('Адрес'), address, null],
  ];
  const details = rows.filter(row => row[1]);
  return (
    <section className="deal-company">
      <h2>{t('КОМПАНИЯ')}</h2>
      <div className="deal-company-card">
        <button className="deal-company-title" onClick={() => onOpen(deal.company_id!)}>
          <span className="deal-company-avatar" aria-hidden="true">
            {initials(deal.company_name)}
          </span>
          <b>{deal.company_name}</b>
          <ChevronRight size="sm" />
        </button>
        {details.length > 0 && (
          <div className="deal-company-details">
            {details.map(([label, value, href]) => (
              <div key={label}>
                <span>{label}</span>
                {href ? (
                  <a href={href}>
                    {label === 'Телефон' && <Call size="xs" />} {label === 'Email' && <Email size="xs" />} {value}
                  </a>
                ) : (
                  <b>{value}</b>
                )}
              </div>
            ))}
          </div>
        )}
      </div>
    </section>
  );
}
