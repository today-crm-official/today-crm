// База для скриптов и тестов: SQLite, встроенный в Node 24. Интерфейс повторяет ту часть better-sqlite3, которой они
// пользуются (prepare, pluck, raw, transaction, pragma): родной модуль требовал компилятора C++ и Python при установке.
// Сам сервер CRM работает с базой в Rust и этот файл не использует.
import { DatabaseSync } from 'node:sqlite';

// better-sqlite3 принимает параметры и списком, и массивами: run(1, [2, 3]). Логические значения не принимает ни тот, ни
// другой, а лишние именованные поля встроенный модуль пропускает сам (setAllowUnknownNamedParameters)
const args = params => (params.some(Array.isArray) ? params.flat() : params);

class Statement {
  #statement;
  #mode = 'object';
  constructor(statement, source) {
    this.#statement = statement;
    this.source = source;
    statement.setAllowUnknownNamedParameters(true);
    this.reader = statement.columns().length > 0;
  }
  pluck(on = true) {
    return this.#as(on ? 'pluck' : 'object');
  }
  raw(on = true) {
    return this.#as(on ? 'raw' : 'object');
  }
  #as(mode) {
    this.#mode = mode;
    this.#statement.setReturnArrays(mode !== 'object');
    return this;
  }
  // строка встроенного модуля без прототипа: assert.deepStrictEqual отличал бы её от обычного объекта
  #row(row) {
    if (row === undefined) return undefined;
    if (this.#mode === 'pluck') return row[0];
    return this.#mode === 'raw' ? row : { ...row };
  }
  get(...params) {
    return this.#row(this.#statement.get(...args(params)));
  }
  all(...params) {
    return this.#statement.all(...args(params)).map(row => this.#row(row));
  }
  *iterate(...params) {
    for (const row of this.#statement.iterate(...args(params))) yield this.#row(row);
  }
  run(...params) {
    return this.#statement.run(...args(params));
  }
  columns() {
    return this.#statement.columns();
  }
}

export default class Database {
  #db;
  constructor(path, { readonly = false, fileMustExist = false, timeout = 5000 } = {}) {
    // адрес вида file: понимает mode=rw — без него опечатка в пути создала бы пустую базу
    const memory = path === ':memory:';
    const target = !memory && fileMustExist && !readonly ? `${fileUrl(path)}?mode=rw` : path;
    this.#db = new DatabaseSync(target, { readOnly: readonly, timeout });
    this.name = path;
    this.readonly = readonly;
    this.memory = memory;
  }
  get open() {
    return this.#db.isOpen;
  }
  get inTransaction() {
    return this.#db.isTransaction;
  }
  prepare(sql) {
    return new Statement(this.#db.prepare(sql), sql);
  }
  exec(sql) {
    this.#db.exec(sql);
    return this;
  }
  close() {
    if (this.#db.isOpen) this.#db.close();
    return this;
  }
  pragma(text, { simple = false } = {}) {
    const rows = this.prepare(`PRAGMA ${text}`).all();
    return simple ? rows[0] && Object.values(rows[0])[0] : rows;
  }
  function(name, options, fn) {
    if (typeof options === 'function') [options, fn] = [{}, options];
    this.#db.function(name, { deterministic: !!options.deterministic, varargs: !!options.varargs }, fn);
    return this;
  }
  // вложенная транзакция — точка сохранения, как у better-sqlite3
  transaction(work) {
    const wrap =
      begin =>
      (...params) => {
        const nested = this.#db.isTransaction;
        this.#db.exec(nested ? 'SAVEPOINT nested_tx' : begin);
        try {
          const result = work(...params);
          this.#db.exec(nested ? 'RELEASE nested_tx' : 'COMMIT');
          return result;
        } catch (error) {
          // ошибку вроде SQLITE_FULL SQLite откатывает сам, второй откат упал бы и скрыл её
          if (this.#db.isTransaction) this.#db.exec(nested ? 'ROLLBACK TO nested_tx; RELEASE nested_tx' : 'ROLLBACK');
          throw error;
        }
      };
    return Object.assign(wrap('BEGIN'), {
      deferred: wrap('BEGIN DEFERRED'),
      immediate: wrap('BEGIN IMMEDIATE'),
      exclusive: wrap('BEGIN EXCLUSIVE'),
    });
  }
}

const fileUrl = path =>
  'file:' + String(path).replace(/[%?#]/g, char => '%' + char.charCodeAt(0).toString(16).toUpperCase());
