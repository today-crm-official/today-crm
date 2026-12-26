// База моста — SQLite, встроенный в Node 24: ставить и собирать нечего.
import { DatabaseSync } from 'node:sqlite';

// timeout: сколько ждать чужую блокировку, мс
export const openDatabase = (file: string, timeout = 5000) => new DatabaseSync(file, { timeout });

// внутри чужой транзакции work становится её частью: ошибка доходит до внешней, и откатывается всё
export function transaction<T>(db: DatabaseSync, work: () => T): T {
  if (db.isTransaction) return work();
  db.exec('BEGIN');
  try {
    const result = work();
    db.exec('COMMIT');
    return result;
  } catch (error) {
    // ошибку вроде SQLITE_FULL SQLite откатывает сам: второй откат упал бы и скрыл её
    if (db.isTransaction) db.exec('ROLLBACK');
    throw error;
  }
}
