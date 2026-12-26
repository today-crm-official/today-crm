// «Обновления» в настройках: новая версия, что изменилось, кнопка «Обновить» с подтверждением,
// ход обновления по шагам и блок поддержки проекта. Ответы сервера подменены: сервер и обновлятор проверяют юнит-тесты
// (tests/updates.test.js)
import { test, expect, openSettingsSection } from './fixtures.js';
import { WIDE } from './board.js';

const base = {
  current: { version: '0.3.0', commit: 'abc1234' },
  feed: true,
  latest: {
    version: '0.4.0',
    name: '0.4.0',
    notes: 'Быстрые окна\n- колёсико обновления сверху',
    published_at: '2026-12-01T09:00:00Z',
    url: 'https://github.com/today/today-crm/releases/tag/v0.4.0',
  },
  error: '',
  checked_at: '2026-12-01T10:00:00Z',
  available: true,
  updater: { enabled: true, alive: true, pending: false, status: null },
};

test('настройки: новая версия ставится кнопкой «Обновить»', async ({ page }) => {
  await page.setViewportSize(WIDE);
  let installed = null;
  await page.route('**/api/updates', route =>
    route.fulfill({
      json: installed
        ? {
            ...base,
            updater: {
              ...base.updater,
              pending: false,
              status: {
                version: '0.4.0',
                state: 'running',
                steps: [
                  { name: 'backup', ok: true },
                  { name: 'download', ok: null },
                ],
              },
            },
          }
        : base,
    }),
  );
  await page.route('**/api/updates/install', route => {
    installed = route.request().postDataJSON();
    return route.fulfill({ status: 202, json: { ok: true } });
  });
  await page.goto('/settings');
  await openSettingsSection(page, 'Обновления');
  await expect(page.getByText('Доступна версия 0.4.0')).toBeVisible();
  await expect(page.getByText('колёсико обновления сверху')).toBeVisible();
  await expect(page.getByRole('heading', { name: 'Поддержать развитие проекта' })).toBeVisible();
  await expect(page.locator('.donate-qr.is-small')).toHaveCount(3);
  await page.getByRole('button', { name: 'Обновить до 0.4.0' }).click();
  await expect(page.getByText('CRM перезапустится, это займёт около минуты.')).toBeVisible();
  await page.getByRole('button', { name: 'Да, обновить' }).click();
  expect(installed).toEqual({ version: '0.4.0' });
  await expect(page.getByRole('heading', { name: 'Идёт обновление до 0.4.0' })).toBeVisible();
  await expect(page.getByText('Скачивание новой версии')).toBeVisible();
});

test('настройки: без обновлятора кнопки нет, есть подсказка', async ({ page }) => {
  await page.setViewportSize(WIDE);
  await page.route('**/api/updates', route => route.fulfill({ json: { ...base, updater: { enabled: false } } }));
  await page.goto('/settings');
  await openSettingsSection(page, 'Обновления');
  await expect(page.getByText('новую версию ставит администратор сервера')).toBeVisible();
  await expect(page.getByRole('button', { name: /Обновить до/ })).toHaveCount(0);
});

test('облако: версию меняет сервис, кнопок и ошибок проверки нет', async ({ page }) => {
  await page.setViewportSize(WIDE);
  const managed = { ...base, feed: false, managed: true, latest: null, available: false, updater: { enabled: false } };
  await page.route('**/api/updates', route => route.fulfill({ json: managed }));
  await page.goto('/settings');
  await openSettingsSection(page, 'Обновления');
  await expect(page.getByText('Версию обновляет today, вам ничего ставить не нужно.')).toBeVisible();
  await expect(page.getByRole('button', { name: 'Проверить обновления' })).toHaveCount(0);
});

// Новая версия: значок в меню и у «Обновлений» держится, пока её не установили; настройки сами открываются на
// «Обновлениях» один раз, пока раздел с этой версией не видели
test('новая версия: значок в меню держится до установки, раздел сам открывается один раз', async ({ page }) => {
  await page.setViewportSize(WIDE);
  let due = true,
    available = true,
    seen = 0;
  await page.route('**/api/notifications', route => route.fulfill({ json: [] }));
  await page.route('**/api/me/donate-reminder', route => route.fulfill({ json: { due: false } }));
  await page.route('**/api/updates', route => route.fulfill({ json: base }));
  await page.route('**/api/updates/badge', route =>
    route.fulfill({ json: available ? { due, available, version: '0.4.0' } : { due: false } }),
  );
  await page.route('**/api/updates/seen', route => {
    seen++;
    due = false;
    return route.fulfill({ json: { due: false } });
  });
  await page.goto('/deals');
  const badge = page.locator('.nav-badge[title="Доступно новое обновление 0.4.0"]');
  await expect(badge).toHaveText('1');
  // подменю «Настроек» по наведению говорит то же словами
  await page.locator('.side nav a[href="/settings"]').hover();
  await expect(page.locator('.section-menu').getByText('Доступно новое обновление 0.4.0')).toBeVisible();
  await page.goto('/settings');
  await expect(page.locator('.settings-nav button.active')).toHaveText(/Обновления/);
  await expect.poll(() => seen).toBe(1);
  await expect(badge).toHaveText('1');
  await page.goto('/deals');
  await page.goto('/settings');
  await expect(page.locator('.settings-nav button.active')).not.toHaveText(/Обновления/);
  // установили — значка нет
  available = false;
  await page.goto('/deals');
  await expect(page.locator('.side nav a[href="/settings"]')).toBeVisible();
  await expect(page.locator('.nav-badge')).toHaveCount(0);
});
