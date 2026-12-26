// Проверяем до запуска всего набора, чтобы на старом Node ошибка импорта не затерялась в выводе тестов.
// В 23 и начале ветки 24 предупреждение об экспериментальной поддержке TS меняет stderr моста.
const [major, minor] = process.versions.node.split('.').map(Number);
const supported = (major === 22 && minor >= 18) || (major === 24 && minor >= 3) || major > 24;
if (!supported || !process.features.typescript) {
  console.error(
    `Тесты моста Telegram загружают TypeScript. Нужен Node.js 22.18+ в ветке 22 или 24.3+ с включённой поддержкой TypeScript. Сейчас ${process.version}.`,
  );
  process.exit(1);
}
