// Своё поле типа «Список» в карточке сделки, контакта и компании: пункты меню видны целиком,
// выбранное сохраняется галочкой. Стили галочки и крестика не должны задевать кнопки самого меню.
import { test, expect, uniqueName, uniquePhone } from './fixtures.js';

// не помещается в левую колонку карточки: должно перенестись по словам, а не уйти под край
const WIDE_NAME = 'Очень длинное название тарифа для крупных клиентов с отсрочкой оплаты';
const SHORT = ['Старт', 'Стандарт', WIDE_NAME, 'Энтерпрайз'];
// больше восьми пунктов — в меню появляется поиск
const LONG = [...SHORT, 'Месяц', 'Квартал', 'Полугодие', 'Год', 'Разовая оплата по счёту', 'Рассрочка'];

const targets = {
  deal: async api => {
    const [stage] = await api.stages();
    return `/deals/${(await api.createDeal(uniqueName('Список в сделке'), stage.id)).id}`;
  },
  contact: async api =>
    `/contacts/${(await api.post('/api/contacts', { name: uniqueName('Список в контакте'), phone: uniquePhone().input })).id}`,
  company: async api =>
    `/companies/${(await api.post('/api/companies', { name: uniqueName('Список в компании') })).id}`,
};

for (const [type, create] of Object.entries(targets))
  for (const [kind, options] of Object.entries({ короткий: SHORT, 'длинный с поиском': LONG }))
    test(`своё поле «Список» (${type}, ${kind}): пункты видны целиком, выбор сохраняется`, async ({ page, api }) => {
      const url = await create(api);
      const name = uniqueName('Тариф');
      await api.post('/api/custom-fields', { entity_type: type, name, field_type: 'select', options });
      await page.goto(url);
      const row = page.locator('.custom-field-row', { hasText: name });
      const more = page.getByRole('button', { name: /^ещё \d+$/ });
      await expect(row.or(more).first()).toBeVisible();
      if (!(await row.count())) await more.click();
      await row.getByRole('button', { name: '···' }).click();
      const pick = row.locator('.pick-menu-button');
      expect((await pick.boundingBox()).width).toBeGreaterThan(80);
      await pick.click();

      const list = row.getByRole('listbox');
      await expect(list.getByRole('option')).toHaveCount(options.length + 1);
      const rows = await list.getByRole('option').evaluateAll(all =>
        all.map(option => {
          option.scrollIntoView({ block: 'nearest' }); // длинный список прокручивается
          const scrolled = option.parentElement.scrollTop;
          const range = document.createRange();
          range.selectNodeContents(option.lastChild);
          const text = range.getBoundingClientRect(),
            box = option.getBoundingClientRect();
          const lines = [...range.getClientRects()];
          // край каждой строки текста виден: его не обрезала колонка и не закрыл соседний пункт
          const seen = lines.every(line =>
            option.contains(document.elementFromPoint(line.right - 1, (line.top + line.bottom) / 2)),
          );
          return {
            text: option.textContent,
            lines: lines.length,
            top: box.top + scrolled,
            bottom: box.bottom + scrolled,
            seen,
            width: text.width,
          };
        }),
      );
      for (const [i, option] of rows.entries()) {
        expect(option.seen, `${option.text}: виден целиком`).toBe(true);
        if (option.text === WIDE_NAME) expect(option.width, 'перенос по словам').toBeGreaterThan(120);
        else expect(option.lines, option.text).toBe(1);
        if (i) expect(option.top, option.text).toBeGreaterThanOrEqual(rows[i - 1].bottom - 1);
      }
      await list.screenshot({ path: `test-results/custom-select-${type}-${options.length}.png` });

      if (options === LONG) await list.getByRole('searchbox').fill('рассро');
      const chosen = options.at(-1);
      await list.getByRole('option', { name: chosen }).click();
      await expect(pick).toHaveText(chosen);
      for (const label of ['Сохранить', 'Отмена'])
        expect((await row.getByRole('button', { name: label }).boundingBox()).width, label).toBe(24);
      await row.getByRole('button', { name: 'Сохранить' }).click();
      await expect(row.locator('.custom-field-value')).toHaveText(chosen);
      await page.reload();
      await expect(row.locator('.custom-field-value')).toHaveText(chosen);
    });
