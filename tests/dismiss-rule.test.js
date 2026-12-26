// today CRM: общее правило всплывающих окон — щелчок мимо и Esc закрывают окно.
// Свой обработчик «щелчка мимо» в компоненте не пишем: только useDismiss из src/use-dismiss.ts.
// Сторож: прямой document/window.addEventListener('mousedown' | 'pointerdown') разрешён только в файлах ниже.
import { browserFiles, browserSource } from './browser-source.js';
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const ALLOWED = {
  [browserSource('use-dismiss')]: 'сам общий хук',
  [browserSource('floating-panel')]: 'панель календаря: ещё закрывается прокруткой и сменой размера окна',
  [browserSource('DealComposer')]: 'форма записи сворачивается щелчком мимо, только если пустая',
  [browserSource('DealPage')]:
    'шапка сделки: правка названия возвращает исходное, меню и панели причин — одним обработчиком',
  [browserSource('board-drag')]: 'перетаскивание карточек, к окнам не относится',
  [browserSource('popup-behavior')]:
    'только запоминает, куда щёлкнули (меню открыто щелчком, фокус в него), ничего не закрывает',
  [browserSource('NewTabMenu')]:
    'только запоминает, был ли текст выделен до правого щелчка (Safari на Mac выделяет слово сам), закрывает useDismiss',
  [browserSource('deal-intent')]:
    'карточка сделки заранее: по наведению и нажатию только загружает данные, ничего не закрывает',
};

test('щелчок мимо окна — только через useDismiss', () => {
  const bad = browserFiles
    .filter(name => !ALLOWED[name])
    .filter(name => /addEventListener\(\s*['"](mousedown|pointerdown)['"]/.test(readFileSync(name, 'utf8')));
  assert.deepEqual(bad, [], 'замените свой обработчик на useDismiss(open, onClose, ref) из src/use-dismiss.ts');
});
