// today CRM: намерение открыть сделку. Курсор задержался на элементе с data-deal на 120 мс
// или по нему нажали (на телефоне наведения нет, от касания до отпускания ~100 мс) — onIntent(id): карточка уже
// грузится (src/prefetch.ts). Только загружает данные, окна не закрывает (tests/dismiss-rule.test.js).
export function watchDealIntent(onIntent: (id: number) => void, delay = 120) {
  let timer: number | null = null,
    over: HTMLElement | null | undefined = null;
  const dealOf = (event: PointerEvent) => (event.target as Element).closest?.<HTMLElement>('[data-deal]');
  const fire = (el: HTMLElement | null | undefined) => {
    const id = Number(el?.dataset.deal);
    if (id > 0) onIntent(id);
  };
  const onOver = (event: PointerEvent) => {
    if (event.pointerType !== 'mouse') return;
    const el = dealOf(event);
    if (el === over) return;
    clearTimeout(timer!);
    over = el;
    if (el) timer = setTimeout(() => fire(el), delay);
  };
  const onDown = (event: PointerEvent) => fire(dealOf(event));
  document.addEventListener('pointerover', onOver);
  document.addEventListener('pointerdown', onDown);
  return () => {
    clearTimeout(timer!);
    document.removeEventListener('pointerover', onOver);
    document.removeEventListener('pointerdown', onDown);
  };
}
