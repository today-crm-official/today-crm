//! Журнал выполненного SQL для сторожей планов (tests/sql-trace.mjs): тест строит план по каждому запросу, который
//! сервер отправил базе, поэтому новый запрос попадает под проверку сам. Только при NODE_ENV=test.
use rusqlite::{
    Connection,
    trace::{TraceEvent, TraceEventCodes},
};
use std::{
    env,
    fs::{File, OpenOptions},
    io::Write,
    sync::LazyLock,
};

static FILE: LazyLock<Option<File>> = LazyLock::new(|| {
    if env::var("NODE_ENV").as_deref() != Ok("test") {
        return None;
    }
    let path = env::var_os("TODAY_CRM_SQL_TRACE")?;
    OpenOptions::new().create(true).append(true).open(path).ok()
});

pub(super) fn start(db: &Connection) {
    if FILE.is_some() {
        db.trace_v2(TraceEventCodes::SQLITE_TRACE_STMT, Some(write));
    }
}

fn write(event: TraceEvent<'_>) {
    let (Some(mut file), TraceEvent::Stmt(_, sql)) = (FILE.as_ref(), event) else {
        return;
    };
    // Шаги триггеров SQLite показывает комментарием с именем триггера.
    if !sql.starts_with("--") {
        // Одна запись — одна строка: потоки и дочерние процессы дописывают в общий файл.
        let line = format!("{}\n", crate::response::stringify(sql));
        let _ = file.write_all(line.as_bytes());
    }
}
