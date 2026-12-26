// today CRM: скелет сделки («обязательно!»). Карточка не успела подгрузиться заранее
// (src/prefetch.ts) — страница сделки открывается сразу: название, номер, воронка, этап, бюджет, ответственный,
// компания и контакт берутся из карточки доски или строки списка (src/deal-hints.ts), остальное — серыми полосами,
// пока не придёт ответ сервера (main.tsx openDeal). Раскладка и стили — те же, что у DealPage, отдельный файл экрана.
import type { Deal, Stage } from './types/api.ts';
import { t as tr } from './i18n.ts';
import { money } from './money.ts';
import { Back, ChevronDown } from './icons.tsx';
import DetailResizer, { useDetailSplit } from './DetailResizer.tsx';
import { stageDuration } from './deal-stage-time.ts';
import './deal-page.css';
import './deal-timeline.css';
import './deal-skeleton.css';

// deal-hints.ts подставляет null вместо полей, которых не было в строке списка.
type HintField =
  | 'price'
  | 'pipeline_id'
  | 'stage_id'
  | 'owner_name'
  | 'company_name'
  | 'contact_name'
  | 'stage_name'
  | 'pipeline_name'
  | 'created_at';
type Hint = Pick<Deal, 'id' | 'name'> & { [K in HintField]: Deal[K] | null } & { stage_since: string | null };

const TABS = ['Сделка', 'Задачи', 'Файлы', 'Другие сделки'];

export default function DealSkeleton({
  hint,
  stages = [],
  phone,
  onBack,
}: {
  hint: Hint;
  stages?: Stage[];
  phone?: boolean;
  onBack: () => void;
}) {
  const split = useDetailSplit();
  const stage = stages.find(s => s.id === hint.stage_id),
    active = stages.filter(s => s.kind === 'active'),
    current = active.findIndex(s => s.id === hint.stage_id),
    closed = stage && stage.kind !== 'active';
  const rows: [string, string | null][] = [
    [tr('Ответственный'), hint.owner_name],
    [tr('Компания'), hint.company_name],
    [tr('Контакт'), hint.contact_name],
    [tr('Бюджет'), hint.price ? money(hint.price) : ''],
  ];
  return (
    <div
      ref={split.layoutRef}
      className={'detail-layout deal-detail resizable-detail deal-skeleton' + (phone ? ' is-phone phone-tab-deal' : '')}
      style={phone ? undefined : split.style}
      aria-busy="true"
    >
      <div className="detail-left">
        <div className="detail-hero">
          <div className="detail-heading">
            <button onClick={onBack} title={tr('К сделкам')}>
              <Back size="md" />
            </button>
            <h1>{hint.name}</h1>
          </div>
          <div className="detail-id">#{hint.id}</div>
          <div className="deal-stage-picker">
            <button className="deal-pipeline-button" disabled>
              {hint.pipeline_name || tr('Воронка')}
              <ChevronDown size="xs" />
            </button>
            <button disabled>
              <span>
                {hint.stage_name || stage?.name || ''}{' '}
                {(hint.stage_since || hint.created_at) && (
                  <em className="deal-stage-age">({stageDuration(hint.stage_since || hint.created_at)})</em>
                )}
              </span>
              <ChevronDown size="sm" />
            </button>
            <span className="deal-stage-bar" aria-hidden="true">
              {active.map((s, i) => (
                <i
                  key={s.id}
                  style={{
                    background: closed
                      ? stage.color || 'var(--accent-line)'
                      : i <= current
                        ? s.color || 'var(--accent-line)'
                        : undefined,
                  }}
                />
              ))}
            </span>
          </div>
          {!phone && (
            <div className="detail-tabs">
              {TABS.map((name, i) => (
                <button key={name} className={i === 0 ? 'active' : ''} disabled>
                  {tr(name)}
                </button>
              ))}
            </div>
          )}
        </div>
        <div className="detail-fields deal-inline-fields">
          {rows.map(([label, value]) => (
            <div className="deal-inline-row" key={label}>
              <span className="deal-inline-label">{label}</span>
              <div className="deal-inline-value">
                {value ? <span>{value}</span> : <i className="deal-skeleton-line is-short" />}
              </div>
            </div>
          ))}
        </div>
      </div>
      {!phone && <DetailResizer split={split} />}
      <div className="detail-timeline">
        <div className="timeline-scroll deal-skeleton-feed" role="status" aria-label={tr('Загружаем…')}>
          {[0, 1, 2].map(n => (
            <div className="deal-skeleton-item" key={n}>
              <i className="deal-skeleton-line is-short" />
              <i className="deal-skeleton-line" />
              <i className="deal-skeleton-line is-mid" />
            </div>
          ))}
        </div>
      </div>
    </div>
  );
}
