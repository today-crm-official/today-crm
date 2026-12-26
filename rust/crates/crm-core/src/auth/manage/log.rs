use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    sync::atomic::{AtomicBool, Ordering},
};

fn clean(raw: &str) -> String {
    let ip = if raw
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("::ffff:"))
    {
        &raw[7..]
    } else {
        raw
    };
    if (ip.split('.').count() == 4
        && ip
            .split('.')
            .all(|s| (1..=3).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit())))
        || (ip.len() <= 39
            && ip.contains(':')
            && ip.bytes().all(|b| b == b':' || b.is_ascii_hexdigit()))
    {
        ip.to_ascii_lowercase()
    } else {
        "-".into()
    }
}
fn append(path: &std::path::Path, line: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let time = chrono::DateTime::from_timestamp_millis(super::ms())
        .unwrap()
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o640)
        .open(path)?
        .write_all(format!("{time} {line}\n").as_bytes())
}
pub(super) fn failure(ip: &str, place: &str) {
    static WARNED: AtomicBool = AtomicBool::new(false);
    let line = format!("today-crm: auth_fail ip={} where={place}", clean(ip));
    let _ = writeln!(io::stdout(), "{line}");
    if let Some(path) = std::env::var_os("AUTH_LOG_FILE").filter(|p| !p.is_empty())
        && let Err(e) = append(std::path::Path::new(&path), &line)
        && !WARNED.swap(true, Ordering::Relaxed)
    {
        // libuv выводит короткое имя ошибки без пути к файлу.
        use rustix::io::Errno;
        let code = match Errno::from_io_error(&e) {
            Some(Errno::ACCESS) => "EACCES",
            Some(Errno::PERM) => "EPERM",
            Some(Errno::NOENT) => "ENOENT",
            Some(Errno::NOTDIR) => "ENOTDIR",
            Some(Errno::ISDIR) => "EISDIR",
            Some(Errno::NOSPC) => "ENOSPC",
            Some(Errno::ROFS) => "EROFS",
            Some(Errno::MFILE) => "EMFILE",
            Some(Errno::NFILE) => "ENFILE",
            Some(Errno::LOOP) => "ELOOP",
            Some(Errno::NAMETOOLONG) => "ENAMETOOLONG",
            _ => "EIO",
        };
        eprintln!("today-crm: AUTH_LOG_FILE не пишется ({code}), строки входа — только в stdout");
    }
}
#[test]
fn log_address() {
    assert_eq!(clean("::FFFF:192.0.2.1"), "192.0.2.1");
    assert_eq!(clean("2001:DB8::A"), "2001:db8::a");
    assert_eq!(clean("bad\nwhere=setup"), "-");
}

#[test]
fn addresses_like_node() {
    for (args, expected) in crate::node_answers::of("cleanIp") {
        assert_eq!(clean(args[0].as_str().unwrap_or("")), expected, "{args:?}");
    }
}
