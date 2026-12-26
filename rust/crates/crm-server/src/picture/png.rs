//! PNG как в vendor/pngjs-7.0.0: разбор PNG.sync.read и запись PNG.sync.write с colorType 6.
//! Байты нового файла должны совпасть с Node до бита: размер вложения, превью и итог сжатия
//! сверяются с ним. Поэтому здесь повторены и странности pngjs: CRC проверяется только у
//! известных блоков, второй IHDR заменяет описание картинки, данные после нужного объёма
//! пикселей не читаются, палитра с глубиной 16 бит даёт «широкий» массив (Uint16Array).
//! Любая ошибка разбора для маршрутов одна и та же: «Картинка повреждена».
use super::Bad;
use zlib_rs::{DeflateConfig, InflateFlush, Method, Status, Strategy};

const SIGNATURE: [u8; 8] = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
const IHDR: u32 = 0x4948_4452;
const IEND: u32 = 0x4945_4e44;
const IDAT: u32 = 0x4944_4154;
const PLTE: u32 = 0x504c_5445;
const TRNS: u32 = 0x7452_4e53;
const GAMA: u32 = 0x6741_4d41;
// Z_MIN_CHUNK в zlib Node: меньший буфер вывода sync-inflate поднимает до 64.
const MIN_CHUNK: usize = 64;

pub struct Image {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
    // Палитра с глубиной 16 бит: pngjs отдаёт Uint16Array (значения из палитры, до 255).
    // У такого массива нет Buffer.copy, и пересохранение PNG в Node на нём падает.
    pub wide: bool,
}

// Всё после блока IEND отбрасывается.
pub fn until_end(input: &[u8]) -> &[u8] {
    let mut at = 8usize;
    while at + 12 <= input.len() {
        let length = u32::from_be_bytes(input[at..at + 4].try_into().unwrap()) as usize;
        let next = at + 12 + length;
        if next > input.len() {
            break;
        }
        if &input[at + 4..at + 8] == b"IEND" {
            return &input[..next];
        }
        at = next;
    }
    input
}

// Таблица и порядок CRC из lib/crc.js.
fn crc_table() -> &'static [u32; 256] {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table = [0u32; 256];
        for (i, slot) in table.iter_mut().enumerate() {
            let mut c = i as u32;
            for _ in 0..8 {
                c = if c & 1 == 1 {
                    0xedb8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
            }
            *slot = c;
        }
        table
    })
}

#[derive(Clone, Copy)]
struct Crc(u32);
impl Crc {
    fn new() -> Self {
        Self(u32::MAX)
    }
    fn write(&mut self, data: &[u8]) {
        let table = crc_table();
        for &b in data {
            self.0 = table[((self.0 ^ u32::from(b)) & 0xff) as usize] ^ (self.0 >> 8);
        }
    }
    fn value(self) -> u32 {
        !self.0
    }
}

fn crc32(data: &[u8]) -> u32 {
    let mut c = Crc::new();
    c.write(data);
    c.value()
}

// SyncReader: запрос исполняется, только пока в буфере что-то есть. Запрос
// с разрешением «меньше» берёт остаток, обычный ждёт всей длины.
struct Reader<'a> {
    rest: &'a [u8],
}
impl<'a> Reader<'a> {
    fn take(&mut self, n: usize, allow_less: bool) -> Result<&'a [u8], Bad> {
        if self.rest.is_empty() || (self.rest.len() < n && !allow_less) {
            return Err(Bad);
        }
        let n = n.min(self.rest.len());
        let (head, tail) = self.rest.split_at(n);
        self.rest = tail;
        Ok(head)
    }
}

fn u32_at(data: &[u8], at: usize) -> Result<u32, Bad> {
    data.get(at..at + 4)
        .map(|b| u32::from_be_bytes(b.try_into().unwrap()))
        .ok_or(Bad)
}
fn u16_at(data: &[u8], at: usize) -> Result<u16, Bad> {
    data.get(at..at + 2)
        .map(|b| u16::from_be_bytes(b.try_into().unwrap()))
        .ok_or(Bad)
}

fn bpp_of(color: u8) -> Option<usize> {
    match color {
        0 | 3 => Some(1),
        2 => Some(3),
        4 => Some(2),
        6 => Some(4),
        _ => None,
    }
}

// metaData.palette: после IHDR это признак палитры (boolean), после PLTE или tRNS —
// ссылка на общий массив разборщика (его последнее состояние).
#[derive(Clone, Copy, PartialEq)]
enum PaletteRef {
    Flag,
    Shared,
}

struct Meta {
    width: u32,
    height: u32,
    depth: u8,
    interlace: bool,
    color: u8,
    bpp: usize,
    palette: PaletteRef,
    trans: Option<Vec<u16>>,
}

pub fn read(input: &[u8]) -> Result<Image, Bad> {
    let mut r = Reader { rest: input };
    let sig = r.take(8, false)?;
    if sig != SIGNATURE {
        return Err(Bad);
    }
    let mut meta: Option<Meta> = None;
    let mut parser_color = 0u8;
    let mut palette: Vec<[u8; 4]> = Vec::new();
    let mut idat: Vec<u8> = Vec::new();
    loop {
        let head = r.take(8, false)?;
        let length = u32_at(head, 0)? as usize;
        let kind = u32_at(head, 4)?;
        let ancillary = head[4] & 0x20 != 0;
        if meta.is_none() && kind != IHDR {
            return Err(Bad);
        }
        let mut crc = Crc::new();
        crc.write(&head[4..8]);
        let known = matches!(kind, IHDR | IEND | IDAT | PLTE | TRNS | GAMA);
        if !known {
            if !ancillary {
                return Err(Bad);
            }
            // Неизвестный необязательный блок пропускается вместе с CRC без проверки.
            r.take(length + 4, false)?;
            continue;
        }
        let mut end = false;
        match kind {
            IHDR => {
                let data = r.take(length, false)?;
                crc.write(data);
                let width = u32_at(data, 0)?;
                let height = u32_at(data, 4)?;
                let field = |i: usize| data.get(i).copied().ok_or(Bad);
                let depth = field(8)?;
                let color = field(9)?;
                if !matches!(depth, 1 | 2 | 4 | 8 | 16) {
                    return Err(Bad);
                }
                let bpp = bpp_of(color).ok_or(Bad)?;
                if field(10)? != 0 || field(11)? != 0 {
                    return Err(Bad);
                }
                let interlace = field(12)?;
                if interlace > 1 {
                    return Err(Bad);
                }
                parser_color = color;
                meta = Some(Meta {
                    width,
                    height,
                    depth,
                    interlace: interlace == 1,
                    color,
                    bpp,
                    palette: PaletteRef::Flag,
                    trans: None,
                });
            }
            PLTE => {
                let data = r.take(length, false)?;
                crc.write(data);
                // Второй PLTE дописывает записи к первым, как push в pngjs.
                for c in data.as_chunks::<3>().0 {
                    palette.push([c[0], c[1], c[2], 0xff]);
                }
                if let Some(m) = meta.as_mut() {
                    m.palette = PaletteRef::Shared;
                }
            }
            TRNS => {
                let data = r.take(length, false)?;
                crc.write(data);
                if parser_color == 3 {
                    if palette.is_empty() || data.len() > palette.len() {
                        return Err(Bad);
                    }
                    for (entry, &alpha) in palette.iter_mut().zip(data) {
                        entry[3] = alpha;
                    }
                    if let Some(m) = meta.as_mut() {
                        m.palette = PaletteRef::Shared;
                    }
                }
                if parser_color == 0 {
                    let gray = u16_at(data, 0)?;
                    meta.as_mut().ok_or(Bad)?.trans = Some(vec![gray]);
                }
                if parser_color == 2 {
                    let rgb = vec![u16_at(data, 0)?, u16_at(data, 2)?, u16_at(data, 4)?];
                    meta.as_mut().ok_or(Bad)?.trans = Some(rgb);
                }
            }
            GAMA => {
                let data = r.take(length, false)?;
                crc.write(data);
                // Значение гаммы pngjs запоминает, но к пикселям и новому файлу не применяет.
                u32_at(data, 0)?;
            }
            IDAT => {
                // read(-length): берётся остаток, а недостающее снова запрашивается
                // у пустого потока, то есть обрезанный блок — ошибка.
                let data = r.take(length, true)?;
                crc.write(data);
                if parser_color == 3 && palette.is_empty() {
                    return Err(Bad);
                }
                idat.extend_from_slice(data);
                if data.len() < length {
                    return Err(Bad);
                }
            }
            _ => {
                let data = r.take(length, false)?;
                crc.write(data);
                end = true;
            }
        }
        let stored = u32_at(r.take(4, false)?, 0)?;
        if stored != crc.value() {
            return Err(Bad);
        }
        if end {
            break;
        }
    }
    if !r.rest.is_empty() {
        return Err(Bad);
    }
    let meta = meta.ok_or(Bad)?;
    // Картинку больше предела Node отвергает после разбора ('big'); вся работа до этого
    // заканчивается той же ошибкой, поэтому размер проверяем по последнему IHDR сразу.
    if f64::from(meta.width) * f64::from(meta.height) > super::MAX_PIXELS as f64 {
        return Err(Bad);
    }
    let inflated = if meta.interlace {
        inflate_all(&idat)?
    } else {
        let bits = u64::from(meta.width) * meta.bpp as u64 * u64::from(meta.depth) + 7;
        // В JS сдвиг >> 3 обрезает до int32: такая строка в Node не разбирается.
        if bits >= 1 << 31 {
            return Err(Bad);
        }
        let row = (bits >> 3) as usize + 1;
        inflate_limited(&idat, row * meta.height as usize)?
    };
    if inflated.is_empty() {
        return Err(Bad);
    }
    let unfiltered = unfilter(&inflated, &meta)?;
    drop(inflated);
    let pixels = bitmap(&unfiltered, &meta)?;
    drop(unfiltered);
    normalise(pixels, &meta, &palette)
}

// Вывод zlib Node: Z_OK и Z_BUF_ERROR с местом в выводе при Z_FINISH — «unexpected end of file».
fn inflate_step(
    z: &mut zlib_rs::Inflate,
    input: &[u8],
    out: &mut [u8],
) -> Result<(Status, usize, usize), Bad> {
    let (in0, out0) = (z.total_in(), z.total_out());
    let status = z
        .decompress(input, out, InflateFlush::Finish)
        .map_err(|_| Bad)?;
    let used = (z.total_in() - in0) as usize;
    let wrote = (z.total_out() - out0) as usize;
    if status != Status::StreamEnd && wrote < out.len() {
        return Err(Bad);
    }
    Ok((status, used, wrote))
}

// sync-inflate.js из pngjs на Node 26. Он берёт состояние zlib (_writeState) в обратном
// порядке: остаток входа считает остатком вывода и наоборот. Поэтому вызов zlib всегда один:
// после него либо набран весь объём картинки, либо цикл кончается. Длина ответа —
// буфер минус НЕпрочитанный вход; если zlib выдал меньше, хвост в Node — неинициализированная
// память Buffer.allocUnsafe (утечка памяти процесса в файл). Здесь хвост — нули: повторить
// чужую память нельзя, длина и всё прочее совпадают. Непрочитанный вход больше буфера —
// assert «have should not go down», то есть ошибка.
fn inflate_limited(input: &[u8], max: usize) -> Result<Vec<u8>, Bad> {
    let chunk = max.max(MIN_CHUNK);
    let mut z = zlib_rs::Inflate::new(true, 15);
    let mut buf = vec![0u8; chunk];
    let (_, used, _) = inflate_step(&mut z, input, &mut buf)?;
    let unread = input.len() - used;
    if unread > chunk {
        return Err(Bad);
    }
    buf.truncate((chunk - unread).min(max));
    Ok(buf)
}

// zlib.inflateSync: поток целиком, с проверкой Adler-32.
fn inflate_all(input: &[u8]) -> Result<Vec<u8>, Bad> {
    let mut z = zlib_rs::Inflate::new(true, 15);
    let mut out = Vec::new();
    let mut at = 0;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let (status, used, wrote) = inflate_step(&mut z, &input[at..], &mut buf)?;
        at += used;
        out.extend_from_slice(&buf[..wrote]);
        if status == Status::StreamEnd || wrote < buf.len() {
            return Ok(out);
        }
        if out.len() > 2 * super::MAX_PIXELS as usize * 8 + (1 << 20) {
            return Err(Bad);
        }
    }
}

struct Pass {
    width: usize,
    height: usize,
    index: usize,
}

const PASS_X: [&[usize]; 7] = [
    &[0],
    &[4],
    &[0, 4],
    &[2, 6],
    &[0, 2, 4, 6],
    &[1, 3, 5, 7],
    &[0, 1, 2, 3, 4, 5, 6, 7],
];
const PASS_Y: [&[usize]; 7] = [
    &[0],
    &[0],
    &[4],
    &[0, 4],
    &[2, 6],
    &[0, 2, 4, 6],
    &[1, 3, 5, 7],
];

fn passes(width: usize, height: usize) -> Vec<Pass> {
    let (xl, yl) = (width % 8, height % 8);
    let (xr, yr) = ((width - xl) / 8, (height - yl) / 8);
    let mut out = Vec::new();
    for i in 0..7 {
        let mut w = xr * PASS_X[i].len();
        let mut h = yr * PASS_Y[i].len();
        for &x in PASS_X[i] {
            if x < xl {
                w += 1;
            } else {
                break;
            }
        }
        for &y in PASS_Y[i] {
            if y < yl {
                h += 1;
            } else {
                break;
            }
        }
        if w > 0 && h > 0 {
            out.push(Pass {
                width: w,
                height: h,
                index: i,
            });
        }
    }
    out
}

fn byte_width(width: usize, bpp: usize, depth: u8) -> usize {
    let n = width * bpp;
    match depth {
        8 => n,
        16 => n * 2,
        d => (n * d as usize).div_ceil(8),
    }
}

fn paeth(left: i32, above: i32, up_left: i32) -> i32 {
    let p = left + above - up_left;
    let (pl, pa, pu) = ((p - left).abs(), (p - above).abs(), (p - up_left).abs());
    if pl <= pa && pl <= pu {
        left
    } else if pa <= pu {
        above
    } else {
        up_left
    }
}

// filter-parse.js: строки читаются по очереди, в каждом проходе своя предыдущая строка.
fn unfilter(data: &[u8], m: &Meta) -> Result<Vec<u8>, Bad> {
    let (w, h) = (m.width as usize, m.height as usize);
    let images: Vec<(usize, usize)> = if m.interlace {
        passes(w, h)
            .iter()
            .map(|p| (byte_width(p.width, m.bpp, m.depth), p.height))
            .collect()
    } else {
        vec![(byte_width(w, m.bpp, m.depth), h)]
    };
    let xc = match m.depth {
        8 => m.bpp,
        16 => m.bpp * 2,
        _ => 1,
    };
    // Без проходов (нулевой размер) pngjs обращается к несуществующему: TypeError.
    if images.is_empty() {
        return Err(Bad);
    }
    let mut r = Reader { rest: data };
    let mut out = Vec::with_capacity(data.len());
    for &(bw, height) in &images {
        let mut last: Option<usize> = None;
        for _ in 0..height {
            let raw = r.take(bw + 1, false)?;
            let start = out.len();
            let filter = raw[0];
            match filter {
                0 => out.extend_from_slice(&raw[1..]),
                1..=4 => {
                    out.resize(start + bw, 0);
                    for x in 0..bw {
                        let left = if x >= xc {
                            i32::from(out[start + x - xc])
                        } else {
                            0
                        };
                        let up = last.map_or(0, |l| i32::from(out[l + x]));
                        let up_left = match last {
                            Some(l) if x >= xc => i32::from(out[l + x - xc]),
                            _ => 0,
                        };
                        let add = match filter {
                            1 => left,
                            2 => up,
                            3 => (left + up) >> 1,
                            _ => paeth(left, up, up_left),
                        };
                        out[start + x] = (i32::from(raw[1 + x]) + add) as u8;
                    }
                }
                _ => return Err(Bad),
            }
            last = Some(start);
        }
    }
    if !r.rest.is_empty() {
        return Err(Bad);
    }
    Ok(out)
}

// Позиция пикселя прохода в итоговой картинке (getInterlaceIterator).
fn pass_pos(x: usize, y: usize, pass: usize, width: usize) -> usize {
    let (px, py) = (PASS_X[pass], PASS_Y[pass]);
    let ox = (x / px.len()) * 8 + px[x % px.len()];
    let oy = (y / py.len()) * 8 + py[y % py.len()];
    ox * 4 + oy * width * 4
}

// Пиксели RGBA до приведения глубины: Buffer у pngjs для глубины до 8 бит,
// Uint16Array для 16 бит. Узкий вариант не удваивает память обычной картинки.
enum Px {
    Narrow(Vec<u8>),
    Wide(Vec<u16>),
}
impl Px {
    fn set(&mut self, at: usize, rgba: [u16; 4]) {
        match self {
            Px::Narrow(v) => {
                for (d, s) in v[at..at + 4].iter_mut().zip(rgba) {
                    *d = s as u8;
                }
            }
            Px::Wide(v) => v[at..at + 4].copy_from_slice(&rgba),
        }
    }
}

// bitmapper.js: пиксели в RGBA исходной глубины.
fn bitmap(data: &[u8], m: &Meta) -> Result<Px, Bad> {
    let (w, h) = (m.width as usize, m.height as usize);
    let images: Vec<Pass> = if m.interlace {
        passes(w, h)
    } else {
        vec![Pass {
            width: w,
            height: h,
            index: 0,
        }]
    };
    let max = ((1u32 << m.depth) - 1) as u16;
    let mut px = if m.depth == 16 {
        Px::Wide(vec![0u16; w * h * 4])
    } else {
        Px::Narrow(vec![0u8; w * h * 4])
    };
    let mut seq = 0usize;
    let mut pos = |x: usize, y: usize, pass: usize| {
        if m.interlace {
            pass_pos(x, y, pass, w)
        } else {
            let p = seq;
            seq += 4;
            p
        }
    };
    let rgba = |s: &[u16]| match m.bpp {
        1 => [s[0], s[0], s[0], max],
        2 => [s[0], s[0], s[0], s[1]],
        3 => [s[0], s[1], s[2], max],
        _ => [s[0], s[1], s[2], s[3]],
    };
    if m.depth == 8 {
        let mut raw = 0usize;
        for image in &images {
            for y in 0..image.height {
                for x in 0..image.width {
                    let p = pos(x, y, image.index);
                    let Some(s) = data.get(raw..raw + m.bpp) else {
                        return Err(Bad);
                    };
                    let mut v = [0u16; 4];
                    for (d, b) in v.iter_mut().zip(s) {
                        *d = u16::from(*b);
                    }
                    px.set(p, rgba(&v));
                    raw += m.bpp;
                }
            }
        }
        if raw != data.len() {
            return Err(Bad);
        }
        return Ok(px);
    }
    // bitRetriever: остаток бит строки отбрасывается в конце каждой строки.
    let mut i = 0usize;
    let mut left: std::collections::VecDeque<u16> = std::collections::VecDeque::new();
    for image in &images {
        for y in 0..image.height {
            for x in 0..image.width {
                while left.len() < m.bpp {
                    let Some(&byte) = data.get(i) else {
                        return Err(Bad);
                    };
                    i += 1;
                    if m.depth == 16 {
                        // (byte << 8) + undefined даёт NaN, а Uint16Array пишет его нулём.
                        let value = data
                            .get(i)
                            .map_or(0, |low| (u16::from(byte) << 8) + u16::from(*low));
                        i += 1;
                        left.push_back(value);
                    } else {
                        let d = u16::from(m.depth);
                        let mask = (1u16 << d) - 1;
                        for k in (0..8 / d).rev() {
                            left.push_back((u16::from(byte) >> (k * d)) & mask);
                        }
                    }
                }
                let mut v = [0u16; 4];
                for (d, s) in v.iter_mut().zip(left.drain(..m.bpp)) {
                    *d = s;
                }
                let p = pos(x, y, image.index);
                px.set(p, rgba(&v));
            }
            left.clear();
        }
    }
    if i != data.len() {
        return Err(Bad);
    }
    Ok(px)
}

// format-normaliser.js: палитра, прозрачный цвет, приведение глубины к 8 битам.
fn normalise(px: Px, m: &Meta, palette: &[[u8; 4]]) -> Result<Image, Bad> {
    let (width, height) = (m.width, m.height);
    let len = width as usize * height as usize * 4;
    let get = |px: &Px, i: usize| match px {
        Px::Narrow(v) => u16::from(v[i]),
        Px::Wide(v) => v[i],
    };
    if m.color == 3 {
        // Без PLTE после последнего IHDR palette — boolean: любой индекс «не в палитре».
        if m.palette == PaletteRef::Flag && len > 0 {
            return Err(Bad);
        }
        let mut data = vec![0u8; len];
        for (i, out) in data.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let color = palette.get(get(&px, i * 4) as usize).ok_or(Bad)?;
            out.copy_from_slice(color);
        }
        return Ok(Image {
            width,
            height,
            data,
            wide: m.depth == 16,
        });
    }
    // Прозрачный цвет сравнивается с исходными значениями, до приведения глубины.
    let same = |s: [u16; 3]| match &m.trans {
        Some(t) if t.len() == 1 => t[0] == s[0],
        Some(t) => t[0] == s[0] && t[1] == s[1] && t[2] == s[2],
        None => false,
    };
    let data = match px {
        Px::Narrow(mut v) if m.depth == 8 => {
            for p in v.as_chunks_mut::<4>().0 {
                if same([p[0], p[1], p[2]].map(u16::from)) {
                    p.fill(0);
                }
            }
            v
        }
        px => {
            let max = f64::from((1u32 << m.depth) - 1);
            let mut out = vec![0u8; len];
            for i in (0..len).step_by(4) {
                let clear = same([get(&px, i), get(&px, i + 1), get(&px, i + 2)]);
                for k in 0..4 {
                    let v = if clear { 0 } else { get(&px, i + k) };
                    out[i + k] = ((f64::from(v) * 255.0) / max + 0.5).floor() as u8;
                }
            }
            out
        }
    };
    Ok(Image {
        width,
        height,
        data,
        wide: false,
    })
}

// PNG.sync.write(png, { colorType: 6 }): фильтр с наименьшей суммой модулей,
// deflate уровня 9 со стратегией Z_RLE, один блок IDAT.
pub fn write(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, Bad> {
    let bw = width as usize * 4;
    let rows = height as usize;
    let mut filtered = vec![0u8; (bw + 1) * rows];
    let mut sel = 0u8;
    for y in 0..rows {
        let row = &rgba[y * bw..(y + 1) * bw];
        let up = (y > 0).then(|| &rgba[(y - 1) * bw..y * bw]);
        let left = |x: usize| if x >= 4 { i32::from(row[x - 4]) } else { 0 };
        let above = |x: usize| up.map_or(0, |u| i32::from(u[x]));
        let up_left = |x: usize| match up {
            Some(u) if x >= 4 => i32::from(u[x - 4]),
            _ => 0,
        };
        let value = |f: u8, x: usize| -> i32 {
            let v = i32::from(row[x]);
            match f {
                0 => v,
                1 => v - left(x),
                2 => v - above(x),
                3 => v - ((left(x) + above(x)) >> 1),
                _ => v - paeth(left(x), above(x), up_left(x)),
            }
        };
        let mut min = i64::MAX;
        for f in 0..5u8 {
            let sum: i64 = (0..bw).map(|x| i64::from(value(f, x).abs())).sum();
            if sum < min {
                sel = f;
                min = sum;
            }
        }
        let out = &mut filtered[y * (bw + 1)..(y + 1) * (bw + 1)];
        out[0] = sel;
        for x in 0..bw {
            out[1 + x] = value(sel, x) as u8;
        }
    }
    let mut compressed = vec![0u8; zlib_rs::compress_bound(filtered.len())];
    let config = DeflateConfig {
        level: 9,
        method: Method::Deflated,
        window_bits: 15,
        mem_level: 8,
        strategy: Strategy::Rle,
    };
    let (done, code) = zlib_rs::compress_slice(&mut compressed, &filtered, config);
    if code != zlib_rs::ReturnCode::Ok || done.is_empty() {
        return Err(Bad);
    }
    let done = done.to_vec();
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    let mut out = SIGNATURE.to_vec();
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &done);
    chunk(&mut out, b"IEND", &[]);
    Ok(out)
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let crc = crc32(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}
