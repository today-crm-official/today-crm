use axum::body::Body;
use futures_util::stream;
use percent_encoding::percent_decode_str;
use rustix::fs::{Mode, OFlags, open, openat};
use std::{
    borrow::Cow,
    fs::{File, Metadata},
    io::{self, Read, Seek, SeekFrom},
    ops::Range,
    path::Path,
};

pub(super) fn decode(raw: &str) -> Option<Cow<'_, str>> {
    // percent_decode_str оставляет битый % как есть, а decodeURIComponent его отвергает.
    for (i, _) in raw.match_indices('%') {
        if !raw
            .as_bytes()
            .get(i + 1..i + 3)
            .is_some_and(|s| s.iter().all(u8::is_ascii_hexdigit))
        {
            return None;
        }
    }
    percent_decode_str(raw).decode_utf8().ok()
}

fn components(path: &str) -> Option<Vec<&str>> {
    if path.contains('\0') {
        return None;
    }
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => (),
            ".." => {
                parts.pop()?;
            }
            name => parts.push(name),
        }
    }
    // send проверяет скрытые имена уже после нормализации пути.
    if parts
        .iter()
        .any(|name| name.starts_with('.') || name.split('\\').any(|p| p == ".."))
    {
        return None;
    }
    Some(parts)
}

pub(super) enum Found {
    File(File, Metadata, &'static str),
    Directory,
    Missing,
}

pub(super) fn lookup(root: &Path, path: &str, index: bool) -> io::Result<Found> {
    let Some(mut parts) = components(path) else {
        return Ok(Found::Missing);
    };
    if index {
        parts.push("index.html");
    }
    let name = parts.last().copied().unwrap_or("");
    // Между проверкой пути и открытием обновление может заменить каталог ссылкой.
    // Держим дескриптор родителя и запрещаем переход по ссылке на каждом шаге.
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    let mut dir = match open(root, flags | OFlags::DIRECTORY, Mode::empty()) {
        Ok(fd) => fd,
        // До первой сборки окно отчётов отвечает 404, даже если нет самого dist.
        Err(rustix::io::Errno::NOENT) => return Ok(Found::Missing),
        Err(err) => return Err(err.into()),
    };
    for part in parts {
        dir = match openat(&dir, part, flags, Mode::empty()) {
            Ok(fd) => fd,
            Err(
                rustix::io::Errno::NOENT
                | rustix::io::Errno::NOTDIR
                | rustix::io::Errno::NAMETOOLONG
                | rustix::io::Errno::LOOP,
            ) => return Ok(Found::Missing),
            Err(err) => return Err(err.into()),
        };
    }
    let file = File::from(dir);
    let stat = file.metadata()?;
    if stat.is_dir() && !index {
        return Ok(Found::Directory);
    }
    if !stat.is_file() || (!index && path.ends_with('/')) {
        return Ok(Found::Missing);
    }
    Ok(Found::File(file, stat, mime(name)))
}

fn mime(name: &str) -> &'static str {
    match name
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .as_deref()
    {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("webp") => "image/webp",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("svg") => "image/svg+xml",
        Some("ico") => "image/vnd.microsoft.icon",
        Some("txt") => "text/plain; charset=utf-8",
        Some("json" | "map") => "application/json; charset=utf-8",
        _ => "application/octet-stream",
    }
}

const CHUNK: u64 = 64 * 1024;

fn read(file: &mut File, left: u64) -> io::Result<Vec<u8>> {
    let mut buf = vec![0; left.min(CHUNK) as usize];
    file.read_exact(&mut buf)?;
    Ok(buf)
}

pub(crate) fn body(mut file: File, span: Range<u64>) -> io::Result<Body> {
    if span.start != 0 {
        file.seek(SeekFrom::Start(span.start))?;
    }
    let len = span.end - span.start;
    // Маленькие файлы читаем в том же потоке, где открыли. Большие читаем
    // частями по мере готовности сокета, чтобы не держать копию на каждую вкладку.
    if len <= CHUNK {
        return Ok(Body::from(read(&mut file, len)?));
    }
    Ok(Body::from_stream(stream::try_unfold(
        (file, len),
        |(mut file, left)| async move {
            if left == 0 {
                return Ok::<_, io::Error>(None);
            }
            tokio::task::spawn_blocking(move || {
                let data = read(&mut file, left)?;
                let remaining = left - data.len() as u64;
                Ok(Some((data, (file, remaining))))
            })
            .await?
        },
    )))
}
