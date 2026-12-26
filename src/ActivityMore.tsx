import { t, intlLocale } from './i18n.ts';
// Место в ленте, где кончаются загруженные изменения: сколько осталось и кнопка дозагрузки (activity-feed.ts)
type Feed = { left: number; busy: boolean; error: string; more: () => void };
const count = (n: number) => new Intl.NumberFormat(intlLocale()).format(n);

export default function ActivityMore({ feed }: { feed: Feed }) {
  return (
    <div className="activity-more">
      <button type="button" className="btn btn-sm" onClick={feed.more} disabled={feed.busy}>
        {feed.busy ? t('Загружаю…') : t('Показать более ранние изменения: ещё {0}', { 0: count(feed.left) })}
      </button>
      {feed.error && (
        <span className="activity-more-error" role="alert">
          {feed.error}
        </span>
      )}
    </div>
  );
}
