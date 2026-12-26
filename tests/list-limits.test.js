// Сторож пределов: список с сервера не обрезается молча.
// В SQL каждый LIMIT идёт со страницей (OFFSET) или стоит в списке ниже с причиной; в интерфейсе нет .slice(0, N)
// на 20 и больше строк. Новый предел — либо страницы и X-Total-Count (rust/crates/crm-core/src/deals/list.rs), либо строка здесь с причиной.
import { browserFiles } from './browser-source.js';
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import { join, relative } from 'node:path';

const root = new URL('..', import.meta.url).pathname;
const crates = join(root, 'rust/crates');
// исходники сервера без его тестов
const walk = dir =>
  readdirSync(dir, { withFileTypes: true }).flatMap(entry => {
    const path = join(dir, entry.name);
    if (entry.isDirectory()) return entry.name === 'tests' ? [] : walk(path);
    return /\.(rs|sql)$/.test(entry.name) && !/^(tests?|previous|contention)\.rs$/.test(entry.name) ? [path] : [];
  });

// [файл в rust/crates, предел, сколько раз, почему можно]
const ALLOWED = [
  [
    'crm-core/src/comms/mailings.rs',
    'LIMIT @cap',
    1,
    'рассылка по открытым диалогам: до 2 000 уникальных клиентов, дубли пропускаем по курсору last_id',
  ],
  [
    'crm-core/src/schema/comms.rs',
    'LIMIT 5000',
    1,
    'перенос ключа разговора conv_key: строки пачками по номеру до конца, один раз при подготовке базы',
  ],
  [
    'crm-core/src/access/people.rs',
    'LIMIT 501',
    1,
    'допуск загрузки: список включённых сотрудников с потолком 500 (+1 — признак «больше»), не список для экрана',
  ],
  [
    'crm-core/src/import/plans.rs',
    'LIMIT ?',
    1,
    'строки плана загрузки читаются кусками по seq>курсор (до 10 000 строк в плане), не список для экрана',
  ],
  [
    'crm-core/src/sql/search/index.rs',
    'LIMIT ?',
    1,
    'фоновый разбор отметок search_dirty порциями, пока очередь не опустеет',
  ],
  [
    'crm-core/src/sql/search/matched.rs',
    'LIMIT @limit',
    1,
    'счётчик видимых сделок: дальше половины найденного считать незачем, это выбор способа чтения, не список',
  ],
  ['crm-server/src/search.rs', 'LIMIT 100000', 1, 'сколько отметок осталось: оценка срока для Retry-After, не список'],
  ['crm-core/src/entities.rs', 'LIMIT @limit', 1, 'страницы по before=<id> и X-Total-Count: лента контакта и компании'],
  ['crm-core/src/deals/card.rs', 'LIMIT @limit', 1, 'страницы по before=<id> и X-Total-Count: лента сделки'],
  [
    'crm-core/src/deals/card/messages.rs',
    'LIMIT @limit',
    1,
    'переписка сделки и окно чата: страницами по курсору before=<id> (X-Next-Before) до конца',
  ],
  [
    'crm-core/src/deals.rs',
    'LIMIT 10001',
    1,
    'массовое действие и «Копировать в»: больше 10 000 сделок сервер отклоняет с сообщением',
  ],
  [
    'crm-core/src/deals/board.rs',
    'LIMIT @per',
    1,
    'первые карточки колонки доски; число колонки — в count, остальные догружаются страницами /api/deals?stage_id',
  ],
  ['crm-core/src/entities/library.rs', 'LIMIT 30', 1, 'подсказки при выборе записи для файла: сужаются запросом'],
  [
    'crm-core/src/entities/settings.rs',
    'LIMIT 20',
    1,
    'история прав роли или сотрудника: последние 20 строк по замыслу, полный список — «Журнал действий»',
  ],
  [
    'crm-core/src/entities/duplicates.rs',
    'LIMIT 50',
    1,
    'журнал объединений: последние 50, отменить можно только недавнее',
  ],
  ['crm-core/src/entities/integrations.rs', 'LIMIT 50', 1, 'журнал доставок вебхука для отладки: последние 50'],
  ['crm-core/src/entities/tasks.rs', 'LIMIT 3', 1, 'подсказки результата задачи: по замыслу не больше трёх'],
  [
    'crm-core/src/entities/chat_search.rs',
    'LIMIT 500',
    5,
    'поиск диалогов в сделках, заявках и самостоятельных чатах: до 500 кандидатов на ветку, чтобы частое слово не читало всю базу, дальше уточнение запроса',
  ],
  [
    'crm-core/src/entities/inbox.rs',
    'LIMIT @take',
    2,
    'раздел «Диалоги»: разговоры страницами по курсору before=<номер последнего сообщения> (X-Next-Before) до конца',
  ],
  ['crm-core/src/api.rs', 'LIMIT @count', 1, 'выгрузка сделок v1 по курсору after=<id>: страницами до конца'],
  [
    'crm-core/src/api/v4/communications.rs',
    'LIMIT @count',
    2,
    'переписка для агента: страницами по курсору before_id (_links.next) до конца; за период — предел прочитанных строк за запрос, дальше курсор',
  ],
  ['crm-server/src/hooks.rs', 'LIMIT ?2', 1, 'очередь вебхуков: пачками до конца'],
];

test('сторож пределов: SQL-списки со страницами или с причиной в списке разрешённых', () => {
  const found = new Map();
  for (const file of ['crm-core/src', 'crm-server/src'].flatMap(dir => walk(join(crates, dir)))) {
    // тесты внутри файла стоят в его конце
    const text = readFileSync(file, 'utf8').split(/^#\[cfg\(test\)\]\nmod \w+ \{/m)[0],
      name = relative(crates, file);
    for (const match of text.matchAll(/\bLIMIT\s+(\d+|@\w+|\?\d*|\{\w*\})/g)) {
      if (match[1] === '1') continue;
      if (/OFFSET/.test(text.slice(match.index, match.index + 40))) continue;
      const key = `${name} | LIMIT ${match[1]}`;
      found.set(key, (found.get(key) || 0) + 1);
    }
  }
  const allowed = new Map(ALLOWED.map(([file, limit, count]) => [`${file} | ${limit}`, count]));
  const unknown = [...found].filter(([key, count]) => allowed.get(key) !== count);
  assert.deepEqual(unknown, [], 'предел без страниц: добавьте OFFSET и X-Total-Count или причину в ALLOWED');
  const stale = [...allowed.keys()].filter(key => !found.has(key));
  assert.deepEqual(stale, [], 'в ALLOWED осталась строка, которой в коде больше нет');
});

test('сторож пределов: интерфейс не режет списки с сервера', () => {
  const cut = [];
  for (const file of browserFiles)
    for (const match of readFileSync(file, 'utf8').matchAll(/\.slice\(0,\s*(\d+)\)/g))
      if (Number(match[1]) >= 20) cut.push(`${relative(root, file)}: ${match[0]}`);
  assert.deepEqual(cut, [], 'список обрезан в браузере: нужна подгрузка страницами (paged-list.ts, ListMore.tsx)');
});
