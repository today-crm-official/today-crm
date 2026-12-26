//! Файлы выгрузки: папка 700, файлы 600 (там персональные данные), запись через .tmp и
//! переименование. Запись идёт в пуле потоков: сервер однопоточный, и JSON воронки на десятки
//! мегабайт остановил бы ответы всем.
use super::{
    egress::{Broken, Reply},
    error::{Cancel, Error, Result},
    js,
};
use serde::{Deserializer, de};
use serde_json::Value;
use std::{
    fmt,
    fs::{self, DirBuilder, File, OpenOptions, Permissions},
    io::{self, BufReader, BufWriter, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

// Файл из сети копится до этого размера и пишется одним куском.
const CHUNK: usize = 256 * 1024;

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> Result<T> {
    match tokio::task::spawn_blocking(work).await {
        Ok(done) => Ok(done?),
        Err(error) => Err(io::Error::other(error).into()),
    }
}

/// Свободное место для файлов выгрузки, байт.
pub fn free_space(dir: &Path) -> io::Result<u64> {
    let st = rustix::fs::statvfs(dir)?;
    Ok(st.f_bavail.saturating_mul(st.f_frsize))
}

pub fn tmp(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".tmp");
    name.into()
}

fn create(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    // Файл мог остаться от прерванной выгрузки с другими правами.
    file.set_permissions(Permissions::from_mode(0o600))?;
    Ok(file)
}

pub async fn prepare(dir: &Path) -> Result<()> {
    let dir = dir.to_owned();
    blocking(move || {
        let files = dir.join("files");
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&files)?;
        for path in [&dir, &files] {
            fs::set_permissions(path, Permissions::from_mode(0o700))?;
        }
        Ok(())
    })
    .await
}

/// Готовый файл шага. Нет файла или в нём не JSON — None: шаг считается заново.
pub async fn read(path: PathBuf) -> Result<Option<Value>> {
    blocking(move || match fs::read(path) {
        Ok(bytes) => Ok(js::parse(&bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    })
    .await
}

#[derive(Clone, Copy)]
pub enum Look {
    /// JSON.stringify(v, null, 1)
    Pretty,
    /// JSON.stringify(v)
    Compact,
}
/// Значение возвращается: запись забирает его в другой поток, а копия удвоила бы память.
pub async fn write(path: PathBuf, value: Value, look: Look) -> Result<Value> {
    blocking(move || {
        let part = tmp(&path);
        let mut out = BufWriter::with_capacity(64 * 1024, create(&part)?);
        match look {
            Look::Pretty => js::write_pretty(&mut out, &value)?,
            Look::Compact => js::write_compact(&mut out, &value)?,
        }
        out.flush()?;
        fs::rename(part, path)?;
        Ok(value)
    })
    .await
}

// --- массив по мере прихода ---

/// Массив пишется по записи, в памяти остаётся только то, что нужно следующим шагам (streamArrayStep).
pub struct ArrayFile {
    file: File,
    path: PathBuf,
    buf: Vec<u8>,
    first: bool,
}
impl ArrayFile {
    pub async fn create(path: PathBuf) -> Result<Self> {
        let part = tmp(&path);
        Ok(Self {
            file: blocking(move || create(&part)).await?,
            path,
            buf: vec![b'['],
            first: true,
        })
    }
    pub async fn push(&mut self, item: &Value) -> Result<()> {
        self.buf
            .extend(if self.first { &b"\n"[..] } else { b",\n" });
        self.first = false;
        js::write_pretty(&mut self.buf, item)?;
        if self.buf.len() > 64 * 1024 {
            self.flush().await?;
        }
        Ok(())
    }
    async fn flush(&mut self) -> Result<()> {
        let buf = std::mem::take(&mut self.buf);
        let mut file = self.file.try_clone()?;
        self.buf = blocking(move || {
            file.write_all(&buf)?;
            let mut buf = buf;
            buf.clear();
            Ok(buf)
        })
        .await?;
        Ok(())
    }
    pub async fn finish(mut self) -> Result<()> {
        self.buf.extend(if self.first { &b"]"[..] } else { b"\n]" });
        self.flush().await?;
        blocking(move || fs::rename(tmp(&self.path), &self.path)).await
    }
}

struct Each<F>(F);
impl<'de, T, F: FnMut(Value) -> T> de::Visitor<'de> for Each<F> {
    type Value = Vec<T>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("массив")
    }
    fn visit_seq<A: de::SeqAccess<'de>>(
        mut self,
        mut seq: A,
    ) -> std::result::Result<Vec<T>, A::Error> {
        let mut out = vec![];
        while let Some(item) = seq.next_element()? {
            out.push((self.0)(item));
        }
        Ok(out)
    }
}

/// Готовый массив, от каждой записи — только project. Файл на сотни тысяч контактов целиком в
/// память не читается.
pub async fn read_array<T: Send + 'static>(
    path: PathBuf,
    project: fn(Value) -> T,
) -> Result<Option<Vec<T>>> {
    blocking(move || {
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let mut json = serde_json::Deserializer::from_reader(BufReader::new(file));
        let read = json
            .deserialize_seq(Each(project))
            .and_then(|out| json.end().map(|()| out));
        match read {
            Ok(out) => Ok(Some(out)),
            Err(error) if error.is_io() => Err(error.into()),
            // Половинка суррогатной пары от Node: её понимает только разбор целиком.
            Err(_) => match js::parse(&fs::read(&path)?) {
                Some(Value::Array(items)) => Ok(Some(items.into_iter().map(project).collect())),
                _ => Ok(None),
            },
        }
    })
    .await
}

// --- тело ответа в файл ---

// Недописанный файл удаляется при любом исходе: сбой, предел размера, отмена, остановка сервера.
struct Part<'a> {
    path: &'a Path,
    whole: bool,
}
impl Drop for Part<'_> {
    fn drop(&mut self) {
        if !self.whole {
            let _ = fs::remove_file(self.path);
        }
    }
}

/// streamToFile: тело ответа прямо в файл, не больше limit байт. → число байт.
pub async fn save(
    reply: &mut Reply,
    limit: u64,
    path: &Path,
    label: &str,
    cancel: &Cancel,
) -> std::result::Result<u64, Broken> {
    let too_big = || Error::too_big(format!("{label} больше предела {limit} байт"));
    if reply.length().is_some_and(|n| n > limit) {
        return Err(too_big().into());
    }
    let mut part = Part { path, whole: false };
    let target = path.to_owned();
    let mut file = blocking(move || create(&target)).await?;
    let mut total = 0;
    let mut buf = Vec::new();
    loop {
        let next = reply.chunk(cancel).await?;
        if let Some(data) = &next {
            total += data.len() as u64;
            if total > limit {
                return Err(too_big().into());
            }
            buf.extend(data);
        }
        if buf.len() >= CHUNK || (next.is_none() && !buf.is_empty()) {
            (file, buf) = blocking(move || {
                file.write_all(&buf)?;
                buf.clear();
                Ok((file, buf))
            })
            .await?;
        }
        if next.is_none() {
            break;
        }
    }
    part.whole = true;
    Ok(total)
}
