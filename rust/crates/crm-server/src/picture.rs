//! Пересохранение картинок.
//! Присланный PNG или JPEG раскладывается в пиксели и записывается заново: от файла
//! остаются только пиксели. Кодеки повторяют замороженные vendor/pngjs-7.0.0 и
//! vendor/jpeg-js-0.4.4 до байта, поэтому размер, байты вложения и превью совпадают с Node.
//!
//! Раскладка идёт в отдельном процессе `--image` с пределом памяти и сроком (20 с,
//! при сжатии 60 с): испорченный или огромный файл не уронит сервер. Разом не больше
//! двух процессов и двадцати ждущих, дальше «сервер занят» (429), как очередь Node.
mod jpeg_read;
mod jpeg_write;
mod png;

use std::{
    io::{self, Read, Write},
    process::Stdio,
    sync::{
        Arc, LazyLock,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::Semaphore,
};

pub const MAX_PIXELS: u64 = 40_000_000;
pub const SIDE: u32 = 320;
const WORKERS: usize = 2;
const WAITING: usize = 20;
pub const BUSY: &str = "Сервер занят обработкой картинок, повторите позже";
const SIGNATURE: [u8; 8] = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];

/// Любая ошибка разбора: для людей она одна — «Картинка повреждена или слишком большая».
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bad;

pub enum Failure {
    // Очередь полна: 429 с Retry-After.
    Busy,
    // Не PNG и не JPEG, испорченная или слишком большая картинка, срок вышел.
    Bad,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Png,
    Jpeg,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Only {
    // Загрузка: новый файл и превью.
    Clean,
    // Превью уже сохранённой картинки.
    Preview,
    // Еженедельное сжатие: непрозрачный PNG → JPEG 85%.
    ToJpeg,
}

#[derive(Default, Debug, PartialEq, Eq)]
pub struct Cleaned {
    pub buffer: Vec<u8>,
    pub mime: &'static str,
    pub width: u32,
    pub height: u32,
    pub preview: Vec<u8>,
    // tojpeg: у PNG есть прозрачность, файл остаётся как есть.
    pub skip_alpha: bool,
}

// ToInt32 числа JS (x | 0, запись в Int32Array).
pub(crate) fn to_int32(x: f64) -> i32 {
    if !x.is_finite() {
        return 0;
    }
    x.trunc().rem_euclid(4_294_967_296.0) as u64 as u32 as i32
}

// Запись числа в Buffer: дробь отбрасывается, NaN — ноль, остальное по модулю 256.
fn u8_js(x: f64) -> u8 {
    to_int32(x) as u8
}

// Math.round для неотрицательных: половина вверх, без ошибки x + 0.5.
fn js_round(x: f64) -> f64 {
    let f = x.floor();
    if x - f >= 0.5 { f + 1.0 } else { f }
}

/// imageKind: тип по содержимому файла, а не по словам браузера.
pub fn kind(b: &[u8]) -> Option<Kind> {
    if b.len() < 12 {
        return None;
    }
    if b.starts_with(&SIGNATURE) {
        return Some(Kind::Png);
    }
    b.starts_with(&[0xff, 0xd8, 0xff]).then_some(Kind::Jpeg)
}

/// pngSize: размеры из первого заголовка, до раскладки.
pub fn png_size(b: &[u8]) -> Option<(u32, u32)> {
    if kind(b) != Some(Kind::Png) || b.get(12..16) != Some(b"IHDR".as_slice()) {
        return None;
    }
    // Длина не меньше 12 проверена в kind, но заголовок может быть обрезан:
    // readUInt32BE за концом в Node бросает ошибку, итог тот же — отказ.
    let at = |i: usize| {
        b.get(i..i + 4)
            .map(|s| u32::from_be_bytes(s.try_into().unwrap()))
    };
    Some((at(16)?, at(20)?))
}

// Предварительная проверка cleanImage: огромную или пустую картинку отказываем сразу.
fn too_big((w, h): (u32, u32)) -> bool {
    w == 0 || h == 0 || u64::from(w) * u64::from(h) > MAX_PIXELS
}

/// exifOrientation: отметка поворота 1…8 из EXIF JPEG, 1 — как есть.
fn exif_orientation(exif: Option<&[u8]>) -> u16 {
    let Some(data) = exif else { return 1 };
    let find = |needle: &[u8]| data.windows(4).position(|w| w == needle);
    let Some(start) = find(b"II*\0").or_else(|| find(b"MM\0*")) else {
        return 1;
    };
    if start + 8 > data.len() {
        return 1;
    }
    let le = data[start] == 0x49;
    let u16_at = |at: usize| {
        let b = [data[at], data[at + 1]];
        if le {
            u16::from_le_bytes(b)
        } else {
            u16::from_be_bytes(b)
        }
    };
    let b = [
        data[start + 4],
        data[start + 5],
        data[start + 6],
        data[start + 7],
    ];
    let offset = if le {
        u32::from_le_bytes(b)
    } else {
        u32::from_be_bytes(b)
    };
    let ifd = start + offset as usize;
    if ifd + 2 > data.len() {
        return 1;
    }
    for i in 0..usize::from(u16_at(ifd)) {
        let entry = ifd + 2 + i * 12;
        if entry + 12 > data.len() {
            break;
        }
        if u16_at(entry) == 0x0112 {
            let value = u16_at(entry + 8);
            return if (1..=8).contains(&value) { value } else { 1 };
        }
    }
    1
}

struct Pixels {
    data: Vec<u8>,
    width: u32,
    height: u32,
    // Uint16Array из pngjs (палитра 16 бит): Buffer.copy у него нет.
    wide: bool,
}

/// orient: поворот и отражение RGBA по отметке камеры.
fn orient(p: Pixels, orientation: u16) -> Pixels {
    if orientation == 1 {
        return p;
    }
    let (width, height) = (p.width as usize, p.height as usize);
    let swap = orientation >= 5;
    let (w, h) = if swap {
        (height, width)
    } else {
        (width, height)
    };
    let mut out = vec![0u8; w * h * 4];
    for y in 0..height {
        for x in 0..width {
            let (nx, ny) = match orientation {
                2 => (width - 1 - x, y),
                3 => (width - 1 - x, height - 1 - y),
                4 => (x, height - 1 - y),
                5 => (y, x),
                6 => (height - 1 - y, x),
                7 => (height - 1 - y, width - 1 - x),
                8 => (y, width - 1 - x),
                _ => (x, y),
            };
            let from = (y * width + x) * 4;
            let to = (ny * w + nx) * 4;
            out[to..to + 4].copy_from_slice(&p.data[from..from + 4]);
        }
    }
    Pixels {
        data: out,
        width: w as u32,
        height: h as u32,
        wide: false,
    }
}

/// preview: уменьшенная копия по длинной стороне, среднее по клеткам исходника,
/// прозрачное — на белом, JPEG качества 75.
fn preview(p: &Pixels, side: u32) -> Result<Vec<u8>, Bad> {
    let (width, height) = (u64::from(p.width), u64::from(p.height));
    let scale = (f64::from(side) / (width.max(height) as f64)).min(1.0);
    let w = js_round(width as f64 * scale).max(1.0) as u64;
    let h = js_round(height as f64 * scale).max(1.0) as u64;
    // Пустая сторона: Node читает за концом массива (undefined → NaN) и пишет 0.
    let at = |i: u64| {
        usize::try_from(i)
            .ok()
            .and_then(|i| p.data.get(i))
            .map_or(f64::NAN, |v| f64::from(*v))
    };
    let mut out = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        let y0 = y * height / h;
        let y1 = (y0 + 1).max((y + 1) * height / h);
        for x in 0..w {
            let x0 = x * width / w;
            let x1 = (x0 + 1).max((x + 1) * width / w);
            let (mut r, mut g, mut b, mut n) = (0f64, 0f64, 0f64, 0f64);
            for sy in y0..y1 {
                for sx in x0..x1 {
                    let i = (sy * width + sx) * 4;
                    let a = at(i + 3) / 255.0;
                    r += at(i) * a + 255.0 * (1.0 - a);
                    g += at(i + 1) * a + 255.0 * (1.0 - a);
                    b += at(i + 2) * a + 255.0 * (1.0 - a);
                    n += 1.0;
                }
            }
            let o = ((y * w + x) * 4) as usize;
            out[o] = u8_js(r / n);
            out[o + 1] = u8_js(g / n);
            out[o + 2] = u8_js(b / n);
            out[o + 3] = 255;
        }
    }
    jpeg_write::encode(w as u32, h as u32, &out, 75)
}

fn read_png(input: &[u8]) -> Result<Pixels, Bad> {
    let png = png::read(png::until_end(input))?;
    Ok(Pixels {
        data: png.data,
        width: png.width,
        height: png.height,
        wide: png.wide,
    })
}

fn read_jpeg(input: &[u8]) -> Result<Pixels, Bad> {
    let raw = jpeg_read::decode(input, MAX_PIXELS as f64)?;
    let orientation = exif_orientation(raw.exif.as_deref());
    Ok(orient(
        Pixels {
            data: raw.rgba,
            width: raw.width,
            height: raw.height,
            wide: false,
        },
        orientation,
    ))
}

/// Пересохранение одной картинки: то, что делает процесс `--image`.
pub fn work(kind: Kind, input: &[u8], only: Only) -> Result<Cleaned, Bad> {
    let pixels = |kind| match kind {
        Kind::Png => read_png(input),
        Kind::Jpeg => read_jpeg(input),
    };
    match only {
        Only::Preview => Ok(Cleaned {
            preview: preview(&pixels(kind)?, SIDE)?,
            ..Cleaned::default()
        }),
        Only::ToJpeg => {
            let image = pixels(Kind::Png)?;
            if image.data.iter().skip(3).step_by(4).any(|a| *a != 255) {
                return Ok(Cleaned {
                    skip_alpha: true,
                    ..Cleaned::default()
                });
            }
            Ok(Cleaned {
                buffer: jpeg_write::encode(image.width, image.height, &image.data, 85)?,
                preview: preview(&image, SIDE)?,
                ..Cleaned::default()
            })
        }
        Only::Clean => {
            let image = pixels(kind)?;
            let (buffer, mime) = match kind {
                Kind::Png => {
                    // png.data.copy(out.data): у Uint16Array такого метода нет.
                    if image.wide {
                        return Err(Bad);
                    }
                    (
                        png::write(image.width, image.height, &image.data)?,
                        "image/png",
                    )
                }
                Kind::Jpeg => (
                    jpeg_write::encode(image.width, image.height, &image.data, 88)?,
                    "image/jpeg",
                ),
            };
            Ok(Cleaned {
                buffer,
                mime,
                width: image.width,
                height: image.height,
                preview: preview(&image, SIDE)?,
                skip_alpha: false,
            })
        }
    }
}

// ---- процесс `--image` ----

fn only_code(only: Only) -> u8 {
    match only {
        Only::Clean => 0,
        Only::Preview => 1,
        Only::ToJpeg => 2,
    }
}

/// Точка входа `today-crm-server --image`: на входе байт вида работы, байт типа и файл,
/// на выходе ответ. При нехватке памяти процесс завершается, родитель видит обрыв.
pub fn worker() -> crate::Result<()> {
    crate::budget::image()?;
    let mut input = Vec::new();
    io::stdin().lock().read_to_end(&mut input)?;
    let (head, bytes) = input
        .split_at_checked(2)
        .ok_or(io::Error::from(io::ErrorKind::InvalidInput))?;
    let only = match head[0] {
        0 => Only::Clean,
        1 => Only::Preview,
        _ => Only::ToJpeg,
    };
    let kind = if head[1] == 0 { Kind::Png } else { Kind::Jpeg };
    let mut out = io::BufWriter::new(io::stdout().lock());
    match work(kind, bytes, only) {
        Err(Bad) => out.write_all(&[0])?,
        Ok(c) => {
            out.write_all(&[if c.skip_alpha { 2 } else { 1 }])?;
            let mime: u8 = match c.mime {
                "image/png" => 1,
                "image/jpeg" => 2,
                _ => 0,
            };
            out.write_all(&[mime])?;
            for n in [
                c.width,
                c.height,
                c.buffer.len() as u32,
                c.preview.len() as u32,
            ] {
                out.write_all(&n.to_le_bytes())?;
            }
            out.write_all(&c.buffer)?;
            out.write_all(&c.preview)?;
        }
    }
    out.flush()?;
    Ok(())
}

fn parse_reply(reply: &[u8]) -> Option<Cleaned> {
    let (&status, rest) = reply.split_first()?;
    if status == 0 {
        return None;
    }
    let (&mime, rest) = rest.split_first()?;
    let n = |i: usize| -> Option<u32> {
        Some(u32::from_le_bytes(
            rest.get(i * 4..i * 4 + 4)?.try_into().ok()?,
        ))
    };
    let (width, height) = (n(0)?, n(1)?);
    let (len, plen) = (n(2)? as usize, n(3)? as usize);
    let body = rest.get(16..)?;
    if body.len() != len + plen {
        return None;
    }
    Some(Cleaned {
        buffer: body[..len].to_vec(),
        mime: match mime {
            1 => "image/png",
            2 => "image/jpeg",
            _ => "",
        },
        width,
        height,
        preview: body[len..].to_vec(),
        skip_alpha: status == 2,
    })
}

struct Queue {
    slots: Arc<Semaphore>,
    waiting: AtomicUsize,
}

static QUEUE: LazyLock<Queue> = LazyLock::new(|| Queue {
    slots: Arc::new(Semaphore::new(WORKERS)),
    waiting: AtomicUsize::new(0),
});

// Место в очереди ожидания: отпускается и при уходе запроса.
struct Waiting;
impl Drop for Waiting {
    fn drop(&mut self) {
        QUEUE.waiting.fetch_sub(1, Ordering::AcqRel);
    }
}

async fn acquire() -> Result<tokio::sync::OwnedSemaphorePermit, Failure> {
    if let Ok(p) = QUEUE.slots.clone().try_acquire_owned() {
        return Ok(p);
    }
    if QUEUE.waiting.fetch_add(1, Ordering::AcqRel) >= WAITING {
        QUEUE.waiting.fetch_sub(1, Ordering::AcqRel);
        return Err(Failure::Busy);
    }
    let _wait = Waiting;
    QUEUE
        .slots
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| Failure::Bad)
}

async fn run(kind: Kind, bytes: Arc<Vec<u8>>, only: Only, limit: Duration) -> Option<Cleaned> {
    let mut child = Command::new(std::env::current_exe().ok()?)
        .arg("--image")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let mut stdin = child.stdin.take()?;
    let mut stdout = child.stdout.take()?;
    let head = [only_code(only), u8::from(kind == Kind::Jpeg)];
    let talk = async move {
        let feed = async {
            stdin.write_all(&head).await?;
            stdin.write_all(&bytes).await?;
            stdin.shutdown().await
        };
        let mut reply = Vec::new();
        let (fed, read) = tokio::join!(feed, stdout.read_to_end(&mut reply));
        fed.ok()?;
        read.ok()?;
        Some(reply)
    };
    // Срок как у потока Node: по истечении процесс убивается (kill_on_drop).
    let reply = tokio::time::timeout(limit, talk).await.ok()??;
    let status = child.wait().await.ok()?;
    if !status.success() {
        return None;
    }
    parse_reply(&reply)
}

// Место держит сама работа: ушедший запрос не освобождает его раньше конца раскладки.
async fn queued(
    kind: Kind,
    bytes: Arc<Vec<u8>>,
    only: Only,
    limit: Duration,
) -> Result<Cleaned, Failure> {
    let permit = acquire().await?;
    tokio::spawn(async move {
        let _permit = permit;
        run(kind, bytes, only, limit).await
    })
    .await
    .ok()
    .flatten()
    .ok_or(Failure::Bad)
}

/// cleanImage: { buffer, mime, width, height, preview }.
pub async fn clean(bytes: Arc<Vec<u8>>) -> Result<Cleaned, Failure> {
    let kind = kind(&bytes).ok_or(Failure::Bad)?;
    if png_size(&bytes).is_some_and(too_big) {
        return Err(Failure::Bad);
    }
    queued(kind, bytes, Only::Clean, Duration::from_secs(20)).await
}

/// makePreview: превью уже сохранённой картинки.
pub async fn make_preview(bytes: Vec<u8>) -> Result<Vec<u8>, Failure> {
    let kind = kind(&bytes).ok_or(Failure::Bad)?;
    queued(
        kind,
        Arc::new(bytes),
        Only::Preview,
        Duration::from_secs(20),
    )
    .await
    .map(|c| c.preview)
}

/// pngToJpeg: { buffer, preview } или пропуск из-за прозрачности.
pub async fn png_to_jpeg(bytes: Arc<Vec<u8>>) -> Result<Cleaned, Failure> {
    if kind(&bytes) != Some(Kind::Png) || png_size(&bytes).is_none_or(too_big) {
        return Err(Failure::Bad);
    }
    queued(Kind::Png, bytes, Only::ToJpeg, Duration::from_secs(60)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exif_and_round() {
        assert_eq!(js_round(0.49999999999999994), 0.0);
        assert_eq!(js_round(128.5), 129.0);
        let mut exif = b"xxII*\0\x08\0\0\0".to_vec();
        exif.extend([1, 0, 0x12, 1, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0]);
        assert_eq!(exif_orientation(Some(&exif[2..])), 6);
        assert_eq!(exif_orientation(Some(b"nothing")), 1);
    }

    #[test]
    fn round_trip_png_and_jpeg() {
        let (w, h) = (17u32, 9u32);
        let data: Vec<u8> = (0..w * h * 4).map(|i| (i * 7 % 251) as u8).collect();
        let png = png::write(w, h, &data).unwrap();
        let back = png::read(&png).unwrap();
        assert_eq!((back.width, back.height, &back.data), (w, h, &data));
        let opaque: Vec<u8> = data
            .chunks(4)
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect();
        let jpeg = jpeg_write::encode(w, h, &opaque, 88).unwrap();
        let decoded = jpeg_read::decode(&jpeg, MAX_PIXELS as f64).unwrap();
        assert_eq!((decoded.width, decoded.height), (w, h));
        let c = work(Kind::Png, &png, Only::Clean).unwrap();
        assert_eq!((c.mime, c.width, c.height), ("image/png", w, h));
        assert!(kind(&c.preview) == Some(Kind::Jpeg));
        assert!(work(Kind::Png, &png, Only::ToJpeg).unwrap().skip_alpha);
    }
}
