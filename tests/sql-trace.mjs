/* global Buffer, process */
// Планы запросов сервера. Сервер пишет каждый выполненный SQL в файл (rust/crates/crm-core/src/sql/trace.rs), тест
// забирает новые строки после своего HTTP-запроса и строит план в своём соединении к той же базе. Рабочие процессы
// отчётов, поиска и загрузки пишут в тот же файл, поэтому их запросы тоже видны.
import { closeSync, fstatSync, mkdtempSync, openSync, readSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

// таблицы, которые растут вместе с работой CRM: перебор любой из них целиком — секунды на большой базе
export const BIG = [
  'deals',
  'contacts',
  'companies',
  'tasks',
  'task_checklist_items',
  'notes',
  'entity_notes',
  'deal_contacts',
  'deal_stage_history',
  'deal_field_history',
  'deal_communications',
  'entity_activity',
  'custom_field_values',
  'attachments',
  'inbox_leads',
  'webhook_events',
  'webhook_deliveries',
  'search_index',
  'sessions',
  'api_idempotency',
  'import_plan_rows',
  'entity_keys',
  'migration_map',
];

// { env — для openServer; take() — запросы с прошлого вызова по порядку, с повторами; queries() — то же без повторов и
// служебных команд; close() }. После запуска сервера вызовите take(): в журнале лежит подготовка базы
export function sqlTrace() {
  const dir = mkdtempSync(join(tmpdir(), 'today-crm-sql-'));
  const path = join(dir, 'sql.log');
  const fd = openSync(path, 'a+');
  let at = 0;
  process.once('exit', () => rmSync(dir, { recursive: true, force: true }));
  return {
    env: { TODAY_CRM_SQL_TRACE: path },
    take() {
      const bytes = Buffer.alloc(fstatSync(fd).size - at);
      readSync(fd, bytes, 0, bytes.length, at);
      // сервер пишет в журнал одновременно с чтением: последняя строка может быть ещё не дописана, её заберёт
      // следующий вызов
      const whole = bytes.lastIndexOf(10) + 1;
      at += whole;
      return bytes
        .toString('utf8', 0, whole)
        .split('\n')
        .filter(Boolean)
        .map(line => JSON.parse(line));
    },
    queries() {
      return [...new Set(this.take())].filter(isQuery);
    },
    // запросы, которые сервер выполнил, пока шёл run
    async during(run) {
      this.take();
      await run();
      return this.queries();
    },
    close() {
      closeSync(fd);
    },
  };
}

// строки EXPLAIN QUERY PLAN. Своих функций сервера у соединения теста нет: на план они не влияют, ставим заглушки
export function planOf(db, sql) {
  for (;;)
    try {
      return db
        .prepare('EXPLAIN QUERY PLAN ' + sql)
        .all()
        .map(row => row.detail);
    } catch (error) {
      const name = /no such function: (\w+)/.exec(error.message)?.[1];
      if (!name) throw new Error(`${error.message}: ${sql}`, { cause: error });
      db.function(name, { deterministic: true, varargs: true }, () => null);
    }
}
// INSERT … VALUES ничего не ищет. Его план показывает только проверки внешних ключей, а до них SQLite доходит, когда в
// транзакции уже есть нарушенная ссылка
// Временные таблицы (словарь триграмм поиска) живут в соединении сервера: тест их не видит, и с базой они не растут
const isQuery = sql =>
  !/\btemp\.\w/i.test(sql) &&
  (/^\s*(SELECT|WITH|UPDATE|DELETE)\b/i.test(sql) || (/^\s*(INSERT|REPLACE)\b/i.test(sql) && /\bSELECT\b/i.test(sql)));

const KEYWORDS = new Set(
  'where on left inner outer cross join group order limit using natural select values as set union indexed not'.split(
    ' ',
  ),
);
// имя в плане (таблица или её псевдоним в запросе) → таблица
const tablesOf = sql => {
  const map = new Map();
  for (const [, table, alias] of sql.matchAll(
    /(?:\b(?:FROM|JOIN|UPDATE|INTO)|,)\s+"?([A-Za-z_]\w*)"?(?:\s+(?:AS\s+)?([A-Za-z_]\w*))?/gi,
  )) {
    if (!map.has(table)) map.set(table, table);
    if (alias && !KEYWORDS.has(alias.toLowerCase())) map.set(alias, table);
  }
  return map;
};
// Переборы растущих таблиц целиком: [{ table, detail }]. AUTOMATIC INDEX — тоже перебор: SQLite читает всю таблицу, чтобы
// построить временный индекс на один запрос
export function bigScans(db, sql, tables = BIG) {
  const names = tablesOf(sql);
  return planOf(db, sql).flatMap(detail => {
    const table = names.get(/^(?:SCAN (?=\w+)|SEARCH (?=\w+ USING AUTOMATIC))(\w+)/.exec(detail)?.[1]);
    return tables.includes(table) ? [{ table, detail }] : [];
  });
}
// то же по списку запросов, строками для сообщения теста
export const scansOf = (db, queries) =>
  queries.flatMap(sql => bigScans(db, sql).map(({ detail }) => `${detail} — ${sql.replace(/\s+/g, ' ')}`));
