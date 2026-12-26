//! Разбор JPEG как в vendor/jpeg-js-0.4.4/lib/decoder.js (decode с tolerantDecoding: false,
//! formatAsRGBA, пределами 40 Мп и 512 МБ). Пиксели должны совпасть с Node до байта: из них
//! заново собирается файл, его размер и байты сверяются. Поэтому повторена арифметика JS:
//! int32 со сдвигами по модулю 32, запись в Int32Array и Uint8Array с отбрасыванием дробной
//! части, чтение за концом файла как undefined (ноль в битах и маркерах), учёт памяти
//! с NaN после обрезанной таблицы Хаффмана, свойство «undefined» у блока для зигзага за 63.
use super::{Bad, to_int32};
use std::collections::BTreeMap;

const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];
const COS1: i64 = 4017;
const SIN1: i64 = 799;
const COS3: i64 = 3406;
const SIN3: i64 = 2276;
const COS6: i64 = 1567;
const SIN6: i64 = 3784;
const SQRT2: i64 = 5793;
const SQRT1D2: i64 = 2896;
// Защита от зацикливания на испорченных маркерах: Node в таком случае упирается в срок
// потока (20 с) и тоже отвечает «Картинка повреждена».
const MAX_STEPS: u64 = 50_000_000;

pub struct Decoded {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub exif: Option<Vec<u8>>,
}

// ToInt32 для числа JS, полученного точной целой арифметикой.
fn i32w(x: i64) -> i32 {
    x as i32
}

// Учёт памяти requestMemoryAllocation: число JS, NaN выключает предел навсегда.
struct Memory {
    total: f64,
    max: f64,
}
impl Memory {
    fn request(&mut self, n: f64) -> Result<(), Bad> {
        let next = self.total + n;
        if next > self.max {
            return Err(Bad);
        }
        self.total = next;
        Ok(())
    }
}

// Узел дерева Хаффмана из buildHuffmanTable: массивы children в общей куче.
#[derive(Clone, Copy)]
enum Slot {
    Empty,
    Value(u8),
    Child(usize),
}
struct Tree {
    arrays: Vec<[Slot; 2]>,
    root: usize,
}

fn build_tree(lengths: &[u8; 16], values: &[u8]) -> Result<Tree, Bad> {
    struct Code {
        children: usize,
        index: usize,
    }
    let mut arrays: Vec<[Slot; 2]> = vec![[Slot::Empty; 2]];
    let mut code: Vec<Code> = vec![Code {
        children: 0,
        index: 0,
    }];
    let mut length = 16;
    while length > 0 && lengths[length - 1] == 0 {
        length -= 1;
    }
    let mut k = 0usize;
    for (i, &count) in lengths.iter().enumerate().take(length) {
        for _ in 0..count {
            let mut p = code.pop().ok_or(Bad)?;
            let value = values.get(k).map_or(Slot::Empty, |v| Slot::Value(*v));
            set(&mut arrays, p.children, p.index, value)?;
            while p.index > 0 {
                p = code.pop().ok_or(Bad)?;
            }
            p.index += 1;
            code.push(p);
            while code.len() <= i {
                arrays.push([Slot::Empty; 2]);
                let q = Code {
                    children: arrays.len() - 1,
                    index: 0,
                };
                let parent = code.last().unwrap();
                set(
                    &mut arrays,
                    parent.children,
                    parent.index,
                    Slot::Child(q.children),
                )?;
                code.push(q);
            }
            k += 1;
        }
        if i + 1 < length {
            arrays.push([Slot::Empty; 2]);
            let q = Code {
                children: arrays.len() - 1,
                index: 0,
            };
            let parent = code.last().ok_or(Bad)?;
            set(
                &mut arrays,
                parent.children,
                parent.index,
                Slot::Child(q.children),
            )?;
            code.push(q);
        }
    }
    Ok(Tree {
        arrays,
        root: code.first().ok_or(Bad)?.children,
    })
}

// children[index] = …: индекс узла не больше 1, иначе в JS появилась бы дыра.
fn set(arrays: &mut [[Slot; 2]], children: usize, index: usize, value: Slot) -> Result<(), Bad> {
    *arrays
        .get_mut(children)
        .and_then(|a| a.get_mut(index))
        .ok_or(Bad)? = value;
    Ok(())
}

struct Component {
    h: u32,
    v: u32,
    q: Option<u8>,
    blocks_per_line: usize,
    blocks_per_column: usize,
    // blocksPerColumnForMcu строк по blocksPerLineForMcu блоков подряд.
    rows: usize,
    row_len: usize,
    blocks: Vec<[i32; 64]>,
    // Запись zz[undefined] создаёт у Int32Array обычное свойство «undefined».
    extra: std::collections::HashMap<usize, f64>,
    pred: f64,
    dc: Option<usize>,
    ac: Option<usize>,
}

struct Frame {
    progressive: bool,
    scan_lines: u32,
    samples_per_line: u32,
    components: BTreeMap<u8, Component>,
    order: Vec<u8>,
    max_h: u32,
    max_v: u32,
    mcus_per_line: usize,
    mcus_per_column: usize,
}

struct Data<'a> {
    bytes: &'a [u8],
}
impl Data<'_> {
    fn at(&self, i: i64) -> Option<u8> {
        usize::try_from(i)
            .ok()
            .and_then(|i| self.bytes.get(i).copied())
    }
    // Число из байта: undefined в битовых операциях JS — ноль.
    fn z(&self, i: i64) -> i32 {
        self.at(i).map_or(0, i32::from)
    }
    fn len(&self) -> i64 {
        self.bytes.len() as i64
    }
}

pub fn decode(bytes: &[u8], max_pixels: f64) -> Result<Decoded, Bad> {
    let data = Data { bytes };
    let mut mem = Memory {
        total: 0.0,
        max: 512.0 * 1024.0 * 1024.0,
    };
    let mut offset: i64 = 0;
    let read16 = |offset: &mut i64| {
        let v = (data.z(*offset) << 8) | data.z(*offset + 1);
        *offset += 2;
        v
    };
    let mut quant: BTreeMap<usize, [i32; 64]> = BTreeMap::new();
    let mut frames = 0usize;
    let mut frame: Option<Frame> = None;
    let mut trees: Vec<Tree> = Vec::new();
    let mut dc_tables: BTreeMap<usize, usize> = BTreeMap::new();
    let mut ac_tables: BTreeMap<usize, usize> = BTreeMap::new();
    let mut reset_interval: i32 = 0;
    let mut adobe: Option<u8> = None;
    let mut exif: Option<Vec<u8>> = None;
    let mut malformed: Option<i64> = None;
    let mut steps = 0u64;

    if read16(&mut offset) != 0xFFD8 {
        return Err(Bad);
    }
    let mut marker = read16(&mut offset);
    while marker != 0xFFD9 {
        steps += 1;
        if steps > MAX_STEPS {
            return Err(Bad);
        }
        match marker {
            0xFF00 => {}
            0xFFE0..=0xFFEF | 0xFFFE => {
                let length = i64::from(read16(&mut offset));
                // subarray обрезает конец по длине файла; конец левее начала — пусто.
                let start = offset.min(data.len()).max(0);
                let end = (offset + length - 2).min(data.len()).max(start);
                let app = &bytes[start as usize..end as usize];
                offset += app.len() as i64;
                if marker == 0xFFE1 && app.len() >= 5 && &app[..5] == b"Exif\0" {
                    exif = Some(app[5..].to_vec());
                }
                if marker == 0xFFEE && app.len() >= 6 && &app[..6] == b"Adobe\0" {
                    adobe = Some(app.get(11).copied().unwrap_or(0));
                }
            }
            0xFFDB => {
                let length = i64::from(read16(&mut offset));
                let end = length + offset - 2;
                while offset < end {
                    let spec = data.z(offset);
                    offset += 1;
                    mem.request(256.0)?;
                    let mut table = [0i32; 64];
                    match spec >> 4 {
                        0 => {
                            for z in ZIGZAG {
                                table[z] = data.z(offset);
                                offset += 1;
                            }
                        }
                        1 => {
                            for z in ZIGZAG {
                                table[z] = read16(&mut offset);
                            }
                        }
                        _ => return Err(Bad),
                    }
                    quant.insert((spec & 15) as usize, table);
                }
            }
            0xFFC0..=0xFFC2 => {
                read16(&mut offset);
                let progressive = marker == 0xFFC2;
                offset += 1;
                let scan_lines = read16(&mut offset) as u32;
                let samples_per_line = read16(&mut offset) as u32;
                if f64::from(scan_lines) * f64::from(samples_per_line) > max_pixels {
                    return Err(Bad);
                }
                let count = data.at(offset);
                offset += 1;
                let mut components = BTreeMap::new();
                let mut order = Vec::new();
                for _ in 0..count.unwrap_or(0) {
                    let id = data.at(offset);
                    let h = (data.z(offset + 1) >> 4) as u32;
                    let v = (data.z(offset + 1) & 15) as u32;
                    let q = data.at(offset + 2);
                    if h == 0 || v == 0 {
                        return Err(Bad);
                    }
                    let id = id.ok_or(Bad)?;
                    order.push(id);
                    components.insert(
                        id,
                        Component {
                            h,
                            v,
                            q,
                            blocks_per_line: 0,
                            blocks_per_column: 0,
                            rows: 0,
                            row_len: 0,
                            blocks: Vec::new(),
                            extra: Default::default(),
                            pred: 0.0,
                            dc: None,
                            ac: None,
                        },
                    );
                    offset += 3;
                }
                let mut f = Frame {
                    progressive,
                    scan_lines,
                    samples_per_line,
                    components,
                    order,
                    max_h: 1,
                    max_v: 1,
                    mcus_per_line: 0,
                    mcus_per_column: 0,
                };
                prepare(&mut f, &mut mem)?;
                frame = Some(f);
                frames += 1;
            }
            0xFFC4 => {
                let length = i64::from(read16(&mut offset));
                let mut i: f64 = 2.0;
                while i < length as f64 {
                    let spec = data.z(offset);
                    offset += 1;
                    let mut lengths = [0u8; 16];
                    // codeLengthSum складывает сами байты: undefined за концом даёт NaN.
                    let mut sum = 0.0f64;
                    for slot in &mut lengths {
                        match data.at(offset) {
                            Some(b) => {
                                *slot = b;
                                sum += f64::from(b);
                            }
                            None => sum = f64::NAN,
                        }
                        offset += 1;
                    }
                    mem.request(16.0 + sum)?;
                    let n = if sum.is_nan() { 0 } else { sum as usize };
                    let mut values = vec![0u8; n];
                    for slot in &mut values {
                        *slot = data.at(offset).unwrap_or(0);
                        offset += 1;
                    }
                    i += 17.0 + sum;
                    let tree = build_tree(&lengths, &values)?;
                    trees.push(tree);
                    let id = trees.len() - 1;
                    if spec >> 4 == 0 {
                        dc_tables.insert((spec & 15) as usize, id);
                    } else {
                        ac_tables.insert((spec & 15) as usize, id);
                    }
                }
            }
            0xFFDD => {
                read16(&mut offset);
                reset_interval = read16(&mut offset);
            }
            0xFFDC => {
                read16(&mut offset);
                read16(&mut offset);
            }
            0xFFDA => {
                read16(&mut offset);
                let count = data.at(offset);
                offset += 1;
                let f = frame.as_mut().ok_or(Bad)?;
                let mut selected = Vec::new();
                for _ in 0..count.unwrap_or(0) {
                    let id = data.at(offset).ok_or(Bad)?;
                    offset += 1;
                    let spec = data.z(offset);
                    offset += 1;
                    let c = f.components.get_mut(&id).ok_or(Bad)?;
                    c.dc = dc_tables.get(&((spec >> 4) as usize)).copied();
                    c.ac = ac_tables.get(&((spec & 15) as usize)).copied();
                    selected.push(id);
                }
                let start = data.at(offset);
                offset += 1;
                let end = data.at(offset);
                offset += 1;
                let approx = data.z(offset);
                offset += 1;
                let scan = Scan {
                    data: &data,
                    trees: &trees,
                    offset,
                    bits: 0,
                    count: 0,
                    eobrun: 0.0,
                    state: 0,
                    next: 0.0,
                    start,
                    end,
                    prev: approx >> 4,
                    successive: approx & 15,
                };
                offset += scan.run(f, &selected, reset_interval)?;
            }
            0xFFFF => {
                if data.at(offset) != Some(0xFF) {
                    offset -= 1;
                }
            }
            _ => {
                if data.at(offset - 3) == Some(0xFF)
                    && data
                        .at(offset - 2)
                        .is_some_and(|b| (0xC0..=0xFE).contains(&b))
                {
                    offset -= 3;
                } else if marker == 0xE0 || marker == 0xE1 {
                    if malformed.is_some() {
                        return Err(Bad);
                    }
                    malformed = Some(offset - 1);
                    let next = i64::from(read16(&mut offset));
                    if data.at(offset + next - 2) == Some(0xFF) {
                        offset += next - 2;
                    } else {
                        return Err(Bad);
                    }
                } else {
                    return Err(Bad);
                }
            }
        }
        marker = read16(&mut offset);
    }
    if frames != 1 {
        return Err(Bad);
    }
    let f = frame.ok_or(Bad)?;
    let (width, height) = (f.samples_per_line, f.scan_lines);
    let mut lines = Vec::with_capacity(f.order.len());
    for id in &f.order {
        let c = &f.components[id];
        let table = c.q.and_then(|q| quant.get(&usize::from(q)));
        lines.push(Lines {
            data: component_lines(c, table, &mut mem)?,
            samples: c.blocks_per_line * 8,
            sx: f64::from(c.h) / f64::from(f.max_h),
            sy: f64::from(c.v) / f64::from(f.max_v),
        });
    }
    // decode(): место под RGBA просится после раскладки компонентов, до getData.
    mem.request(f64::from(width) * f64::from(height) * 4.0)?;
    let rgba = colors(&lines, width, height, adobe, &mut mem)?;
    Ok(Decoded {
        width,
        height,
        rgba,
        exif,
    })
}

fn prepare(f: &mut Frame, mem: &mut Memory) -> Result<(), Bad> {
    let (mut max_h, mut max_v) = (1, 1);
    for c in f.components.values() {
        max_h = max_h.max(c.h);
        max_v = max_v.max(c.v);
    }
    let spl = f.samples_per_line as usize;
    let lines = f.scan_lines as usize;
    let mcus_per_line = spl.div_ceil(8 * max_h as usize);
    let mcus_per_column = lines.div_ceil(8 * max_v as usize);
    for c in f.components.values_mut() {
        c.blocks_per_line = (spl.div_ceil(8) * c.h as usize).div_ceil(max_h as usize);
        c.blocks_per_column = (lines.div_ceil(8) * c.v as usize).div_ceil(max_v as usize);
        c.row_len = mcus_per_line * c.h as usize;
        c.rows = mcus_per_column * c.v as usize;
        let n = c.rows * c.row_len;
        mem.request(n as f64 * 256.0)?;
        c.blocks = vec![[0i32; 64]; n];
    }
    f.max_h = max_h;
    f.max_v = max_v;
    f.mcus_per_line = mcus_per_line;
    f.mcus_per_column = mcus_per_column;
    Ok(())
}

struct Scan<'a, 'b> {
    data: &'a Data<'b>,
    trees: &'a [Tree],
    offset: i64,
    bits: i32,
    count: i32,
    eobrun: f64,
    state: u8,
    next: f64,
    start: Option<u8>,
    end: Option<u8>,
    prev: i32,
    successive: i32,
}

#[derive(Clone, Copy)]
enum Decode {
    Baseline,
    DcFirst,
    DcSuccessive,
    AcFirst,
    AcSuccessive,
}

// Сравнение k <= e, где e может быть undefined.
fn le(k: i64, e: Option<u8>) -> bool {
    e.is_some_and(|e| k <= i64::from(e))
}

impl Scan<'_, '_> {
    fn bit(&mut self) -> Result<i32, Bad> {
        if self.count > 0 {
            self.count -= 1;
            return Ok((self.bits >> self.count) & 1);
        }
        let byte = self.data.at(self.offset);
        self.offset += 1;
        self.bits = byte.map_or(0, i32::from);
        if byte == Some(0xFF) {
            let next = self.data.at(self.offset);
            self.offset += 1;
            if next.is_some_and(|b| b != 0) {
                return Err(Bad);
            }
        }
        self.count = 7;
        Ok(((self.bits as u32) >> 7) as i32)
    }

    fn huffman(&mut self, tree: Option<usize>) -> Result<i32, Bad> {
        let tree = &self.trees[tree.ok_or(Bad)?];
        let mut node = tree.root;
        loop {
            let bit = self.bit()? as usize;
            match tree.arrays[node][bit] {
                Slot::Value(v) => return Ok(i32::from(v)),
                Slot::Child(c) => node = c,
                Slot::Empty => return Err(Bad),
            }
        }
    }

    fn receive(&mut self, mut length: i32) -> Result<i32, Bad> {
        let mut n: i32 = 0;
        while length > 0 {
            let bit = self.bit()?;
            n = n.wrapping_shl(1) | bit;
            length -= 1;
        }
        Ok(n)
    }

    // receiveAndExtend: сравнение и сдвиги int32, сумма — уже число JS.
    fn extend(&mut self, length: i32) -> Result<f64, Bad> {
        let n = self.receive(length)?;
        if n >= 1i32.wrapping_shl((length - 1) as u32) {
            return Ok(f64::from(n));
        }
        Ok(f64::from(n) + f64::from((-1i32).wrapping_shl(length as u32)) + 1.0)
    }

    fn block(&mut self, how: Decode, c: &mut Component, index: usize) -> Result<(), Bad> {
        let zz = &mut c.blocks[index];
        match how {
            Decode::Baseline => {
                let t = self.huffman(c.dc)?;
                let diff = if t == 0 { 0.0 } else { self.extend(t)? };
                c.pred += diff;
                zz[0] = to_int32(c.pred);
                let mut k: i64 = 1;
                while k < 64 {
                    let rs = self.huffman(c.ac)?;
                    let (s, r) = (rs & 15, rs >> 4);
                    if s == 0 {
                        if r < 15 {
                            break;
                        }
                        k += 16;
                        continue;
                    }
                    k += i64::from(r);
                    let value = self.extend(s)?;
                    match ZIGZAG.get(k as usize) {
                        Some(&z) => zz[z] = to_int32(value),
                        None => {
                            c.extra.insert(index, value);
                        }
                    }
                    k += 1;
                }
            }
            Decode::DcFirst => {
                let t = self.huffman(c.dc)?;
                let diff = if t == 0 {
                    0
                } else {
                    to_int32(self.extend(t)?).wrapping_shl(self.successive as u32)
                };
                c.pred += f64::from(diff);
                zz[0] = to_int32(c.pred);
            }
            Decode::DcSuccessive => {
                zz[0] |= self.bit()?.wrapping_shl(self.successive as u32);
            }
            Decode::AcFirst => {
                if self.eobrun > 0.0 {
                    self.eobrun -= 1.0;
                    return Ok(());
                }
                let Some(start) = self.start else {
                    return Ok(());
                };
                let mut k = i64::from(start);
                while le(k, self.end) {
                    let rs = self.huffman(c.ac)?;
                    let (s, r) = (rs & 15, rs >> 4);
                    if s == 0 {
                        if r < 15 {
                            self.eobrun = f64::from(self.receive(r)?)
                                + f64::from(1i32.wrapping_shl(r as u32))
                                - 1.0;
                            break;
                        }
                        k += 16;
                        continue;
                    }
                    k += i64::from(r);
                    let value =
                        self.extend(s)? * f64::from(1i32.wrapping_shl(self.successive as u32));
                    match ZIGZAG.get(k as usize) {
                        Some(&z) => zz[z] = to_int32(value),
                        None => {
                            c.extra.insert(index, value);
                        }
                    }
                    k += 1;
                }
            }
            Decode::AcSuccessive => {
                let Some(start) = self.start else {
                    return self.after_successive();
                };
                let mut k = i64::from(start);
                let mut r: i32 = 0;
                let shift = self.successive as u32;
                while le(k, self.end) {
                    let z = ZIGZAG.get(k as usize).copied();
                    let current = match z {
                        Some(z) => Some(f64::from(c.blocks[index][z])),
                        None => c.extra.get(&index).copied(),
                    };
                    let direction = if current.is_some_and(|v| v < 0.0) {
                        -1.0
                    } else {
                        1.0
                    };
                    let nonzero = current.is_some_and(|v| v != 0.0 && !v.is_nan());
                    // zz[z] += (readBit() << successive) * direction
                    let refine = |scan: &mut Self, c: &mut Component| -> Result<(), Bad> {
                        let add = f64::from(scan.bit()?.wrapping_shl(shift)) * direction;
                        match z {
                            Some(z) => {
                                let zz = &mut c.blocks[index][z];
                                *zz = to_int32(f64::from(*zz) + add);
                            }
                            None => {
                                let v = c.extra.get(&index).copied().unwrap_or(f64::NAN);
                                c.extra.insert(index, v + add);
                            }
                        }
                        Ok(())
                    };
                    match self.state {
                        0 => {
                            let rs = self.huffman(c.ac)?;
                            let s = rs & 15;
                            r = rs >> 4;
                            if s == 0 {
                                if r < 15 {
                                    self.eobrun = f64::from(self.receive(r)?)
                                        + f64::from(1i32.wrapping_shl(r as u32));
                                    self.state = 4;
                                } else {
                                    r = 16;
                                    self.state = 1;
                                }
                            } else {
                                if s != 1 {
                                    return Err(Bad);
                                }
                                self.next = self.extend(s)?;
                                self.state = if r != 0 { 2 } else { 3 };
                            }
                            continue;
                        }
                        1 | 2 => {
                            if nonzero {
                                refine(self, c)?;
                            } else {
                                r -= 1;
                                if r == 0 {
                                    self.state = if self.state == 2 { 3 } else { 0 };
                                }
                            }
                        }
                        3 => {
                            if nonzero {
                                refine(self, c)?;
                            } else {
                                let value = f64::from(to_int32(self.next).wrapping_shl(shift));
                                match z {
                                    Some(z) => c.blocks[index][z] = to_int32(value),
                                    None => {
                                        c.extra.insert(index, value);
                                    }
                                }
                                self.state = 0;
                            }
                        }
                        _ => {
                            if nonzero {
                                refine(self, c)?;
                            }
                        }
                    }
                    k += 1;
                }
                return self.after_successive();
            }
        }
        Ok(())
    }

    fn after_successive(&mut self) -> Result<(), Bad> {
        if self.state == 4 {
            self.eobrun -= 1.0;
            if self.eobrun == 0.0 {
                self.state = 0;
            }
        }
        Ok(())
    }

    fn run(mut self, f: &mut Frame, selected: &[u8], reset: i32) -> Result<i64, Bad> {
        let start_offset = self.offset;
        let how = if f.progressive {
            match (self.start == Some(0), self.prev == 0) {
                (true, true) => Decode::DcFirst,
                (true, false) => Decode::DcSuccessive,
                (false, true) => Decode::AcFirst,
                (false, false) => Decode::AcSuccessive,
            }
        } else {
            Decode::Baseline
        };
        let single = selected.len() == 1;
        let expected = if single {
            let c = &f.components[&selected[0]];
            c.blocks_per_line as i64 * c.blocks_per_column as i64
        } else {
            f.mcus_per_line as i64 * f.mcus_per_column as i64
        };
        let reset = if reset == 0 {
            expected
        } else {
            i64::from(reset)
        };
        let mut mcu: i64 = 0;
        let mut steps = 0u64;
        while mcu < expected {
            for id in selected {
                f.components.get_mut(id).unwrap().pred = 0.0;
            }
            self.eobrun = 0.0;
            if single {
                let c = f.components.get_mut(&selected[0]).unwrap();
                for _ in 0..reset {
                    steps += 1;
                    if steps > MAX_STEPS {
                        return Err(Bad);
                    }
                    let row = mcu as usize / c.blocks_per_line.max(1);
                    let col = mcu as usize % c.blocks_per_line.max(1);
                    // blocks[blockRow] за пределами — TypeError в Node.
                    if c.blocks_per_line == 0 || row >= c.rows {
                        return Err(Bad);
                    }
                    self.block(how, c, row * c.row_len + col)?;
                    mcu += 1;
                }
            } else {
                for _ in 0..reset {
                    steps += 1;
                    if steps > MAX_STEPS {
                        return Err(Bad);
                    }
                    let mcu_row = mcu as usize / f.mcus_per_line.max(1);
                    let mcu_col = mcu as usize % f.mcus_per_line.max(1);
                    for id in selected {
                        let c = f.components.get_mut(id).unwrap();
                        for j in 0..c.v as usize {
                            for k in 0..c.h as usize {
                                let row = mcu_row * c.v as usize + j;
                                let col = mcu_col * c.h as usize + k;
                                if row >= c.rows || col >= c.row_len {
                                    return Err(Bad);
                                }
                                self.block(how, c, row * c.row_len + col)?;
                            }
                        }
                    }
                    mcu += 1;
                    if mcu == expected {
                        break;
                    }
                }
            }
            if mcu == expected {
                // Хвост скана до следующего маркера.
                loop {
                    if self.data.at(self.offset) == Some(0xFF)
                        && self.data.at(self.offset + 1) != Some(0)
                    {
                        break;
                    }
                    self.offset += 1;
                    if self.offset >= self.data.len() - 2 {
                        break;
                    }
                }
            }
            self.count = 0;
            let marker = (self.data.z(self.offset) << 8) | self.data.z(self.offset + 1);
            if marker < 0xFF00 {
                return Err(Bad);
            }
            if (0xFFD0..=0xFFD7).contains(&marker) {
                self.offset += 2;
            } else {
                break;
            }
        }
        Ok(self.offset - start_offset)
    }
}

// buildComponentData: деквантование и обратное DCT (порт метода poppler) в строки компонента.
fn component_lines(
    c: &Component,
    table: Option<&[i32; 64]>,
    mem: &mut Memory,
) -> Result<Vec<u8>, Bad> {
    let samples = c.blocks_per_line * 8;
    mem.request(samples as f64 * c.blocks_per_column as f64 * 8.0)?;
    let mut lines = vec![0u8; samples * c.blocks_per_column * 8];
    let mut p = [0i32; 64];
    let mut out = [0u8; 64];
    for row in 0..c.blocks_per_column {
        for col in 0..c.blocks_per_line {
            let qt = table.ok_or(Bad)?;
            idct(&c.blocks[row * c.row_len + col], qt, &mut p, &mut out);
            for j in 0..8 {
                let at = (row * 8 + j) * samples + col * 8;
                lines[at..at + 8].copy_from_slice(&out[j * 8..j * 8 + 8]);
            }
        }
    }
    Ok(lines)
}

// Каждая операция JS: точное целое в double, затем ToInt32 перед сдвигом.
fn sh(x: i64, n: u32) -> i32 {
    i32w(x) >> n
}

fn idct(zz: &[i32; 64], qt: &[i32; 64], p: &mut [i32; 64], out: &mut [u8; 64]) {
    for i in 0..64 {
        p[i] = i32w(i64::from(zz[i]) * i64::from(qt[i]));
    }
    let w = i64::from;
    for i in 0..8 {
        let r = 8 * i;
        if (1..8).all(|k| p[k + r] == 0) {
            let t = sh(SQRT2 * w(p[r]) + 512, 10);
            p[r..r + 8].fill(t);
            continue;
        }
        let mut v0 = sh(SQRT2 * w(p[r]) + 128, 8);
        let mut v1 = sh(SQRT2 * w(p[4 + r]) + 128, 8);
        let mut v2 = p[2 + r];
        let mut v3 = p[6 + r];
        let mut v4 = sh(SQRT1D2 * (w(p[1 + r]) - w(p[7 + r])) + 128, 8);
        let mut v7 = sh(SQRT1D2 * (w(p[1 + r]) + w(p[7 + r])) + 128, 8);
        let mut v5 = p[3 + r].wrapping_shl(4);
        let mut v6 = p[5 + r].wrapping_shl(4);
        stage(
            &mut [
                &mut v0, &mut v1, &mut v2, &mut v3, &mut v4, &mut v5, &mut v6, &mut v7,
            ],
            8,
        );
        let s = |a: i32, b: i32| i32w(w(a) + w(b));
        let d = |a: i32, b: i32| i32w(w(a) - w(b));
        p[r] = s(v0, v7);
        p[7 + r] = d(v0, v7);
        p[1 + r] = s(v1, v6);
        p[6 + r] = d(v1, v6);
        p[2 + r] = s(v2, v5);
        p[5 + r] = d(v2, v5);
        p[3 + r] = s(v3, v4);
        p[4 + r] = d(v3, v4);
    }
    for col in 0..8 {
        if (1..8).all(|k| p[k * 8 + col] == 0) {
            let t = sh(SQRT2 * w(p[col]) + 8192, 14);
            for k in 0..8 {
                p[k * 8 + col] = t;
            }
            continue;
        }
        let mut v0 = sh(SQRT2 * w(p[col]) + 2048, 12);
        let mut v1 = sh(SQRT2 * w(p[32 + col]) + 2048, 12);
        let mut v2 = p[16 + col];
        let mut v3 = p[48 + col];
        let mut v4 = sh(SQRT1D2 * (w(p[8 + col]) - w(p[56 + col])) + 2048, 12);
        let mut v7 = sh(SQRT1D2 * (w(p[8 + col]) + w(p[56 + col])) + 2048, 12);
        let mut v5 = p[24 + col];
        let mut v6 = p[40 + col];
        stage(
            &mut [
                &mut v0, &mut v1, &mut v2, &mut v3, &mut v4, &mut v5, &mut v6, &mut v7,
            ],
            12,
        );
        let s = |a: i32, b: i32| i32w(w(a) + w(b));
        let d = |a: i32, b: i32| i32w(w(a) - w(b));
        p[col] = s(v0, v7);
        p[56 + col] = d(v0, v7);
        p[8 + col] = s(v1, v6);
        p[48 + col] = d(v1, v6);
        p[16 + col] = s(v2, v5);
        p[40 + col] = d(v2, v5);
        p[24 + col] = s(v3, v4);
        p[32 + col] = d(v3, v4);
    }
    for i in 0..64 {
        let sample = 128 + i64::from(sh(w(p[i]) + 8, 4));
        out[i] = sample.clamp(0, 255) as u8;
    }
}

// Стадии 3 и 2 одинаковы для строк и столбцов, кроме сдвига поворота v2/v3
// (8 для строк, 12 для столбцов).
fn stage(v: &mut [&mut i32; 8], rot: u32) {
    let w = i64::from;
    let half = |x: i64| sh(x, 1);
    let round = if rot == 8 { 128 } else { 2048 };
    // stage 3
    let t = half(w(*v[0]) - w(*v[1]) + 1);
    *v[0] = half(w(*v[0]) + w(*v[1]) + 1);
    *v[1] = t;
    let t = sh(w(*v[2]) * SIN6 + w(*v[3]) * COS6 + round, rot);
    *v[2] = sh(w(*v[2]) * COS6 - w(*v[3]) * SIN6 + round, rot);
    *v[3] = t;
    let t = half(w(*v[4]) - w(*v[6]) + 1);
    *v[4] = half(w(*v[4]) + w(*v[6]) + 1);
    *v[6] = t;
    let t = half(w(*v[7]) + w(*v[5]) + 1);
    *v[5] = half(w(*v[7]) - w(*v[5]) + 1);
    *v[7] = t;
    // stage 2
    let t = half(w(*v[0]) - w(*v[3]) + 1);
    *v[0] = half(w(*v[0]) + w(*v[3]) + 1);
    *v[3] = t;
    let t = half(w(*v[1]) - w(*v[2]) + 1);
    *v[1] = half(w(*v[1]) + w(*v[2]) + 1);
    *v[2] = t;
    let t = sh(w(*v[4]) * SIN3 + w(*v[7]) * COS3 + 2048, 12);
    *v[4] = sh(w(*v[4]) * COS3 - w(*v[7]) * SIN3 + 2048, 12);
    *v[7] = t;
    let t = sh(w(*v[5]) * SIN1 + w(*v[6]) * COS1 + 2048, 12);
    *v[5] = sh(w(*v[5]) * COS1 - w(*v[6]) * SIN1 + 2048, 12);
    *v[6] = t;
}

// NaN проходит как есть, как сравнения в jpeg-js.
fn clamp8(a: f64) -> f64 {
    a.clamp(0.0, 255.0)
}
// Строки компонента после обратного DCT и его доля от наибольшей выборки.
struct Lines {
    data: Vec<u8>,
    samples: usize,
    sx: f64,
    sy: f64,
}

// Запись числа в Uint8Array: ToUint8 (дробь отбрасывается, NaN — ноль).
fn u8_js(v: f64) -> u8 {
    super::to_int32(v) as u8
}

// getData и copyToImageData: выборка по масштабу компонента, YCbCr и CMYK в RGBA.
fn colors(
    lines: &[Lines],
    width: u32,
    height: u32,
    adobe: Option<u8>,
    mem: &mut Memory,
) -> Result<Vec<u8>, Bad> {
    let n = lines.len();
    mem.request(f64::from(width) * f64::from(height) * n as f64)?;
    if !matches!(n, 1 | 3 | 4) || (n == 4 && adobe.is_none()) {
        return Err(Bad);
    }
    // Для четырёх компонентов YCCK только при ненулевом transformCode Adobe.
    let transform = n == 3 || adobe.is_some_and(|t| t != 0);
    let (w, h) = (width as usize, height as usize);
    // 0 | (x * scale * 1): масштаб страницы getData равен единице.
    let index = |x: usize, scale: f64| super::to_int32(x as f64 * scale * 1.0) as usize;
    let mut out = vec![0u8; w * h * 4];
    let mut at = 0;
    let mut rows: Vec<&[u8]> = Vec::with_capacity(n);
    for y in 0..h {
        rows.clear();
        for c in lines {
            let line = index(y, c.sy);
            rows.push(
                c.data
                    .get(line * c.samples..(line + 1) * c.samples)
                    .ok_or(Bad)?,
            );
        }
        for x in 0..w {
            // Чтение за концом строки в JS — undefined, в арифметике NaN.
            let px = |i: usize| {
                rows[i]
                    .get(index(x, lines[i].sx))
                    .map_or(f64::NAN, |v| f64::from(*v))
            };
            let rgb = match n {
                1 => {
                    let y = u8_js(px(0));
                    [y, y, y]
                }
                3 => {
                    let (y, cb, cr) = (px(0), px(1), px(2));
                    [
                        u8_js(clamp8(y + 1.402 * (cr - 128.0))),
                        u8_js(clamp8(
                            y - 0.3441363 * (cb - 128.0) - 0.71413636 * (cr - 128.0),
                        )),
                        u8_js(clamp8(y + 1.772 * (cb - 128.0))),
                    ]
                }
                _ => {
                    let (c, m, ye) = if transform {
                        let (y, cb, cr) = (px(0), px(1), px(2));
                        (
                            255.0 - clamp8(y + 1.402 * (cr - 128.0)),
                            255.0
                                - clamp8(y - 0.3441363 * (cb - 128.0) - 0.71413636 * (cr - 128.0)),
                            255.0 - clamp8(y + 1.772 * (cb - 128.0)),
                        )
                    } else {
                        (px(0), px(1), px(2))
                    };
                    // getData хранит 255 - C… в Uint8Array, copyToImageData переводит CMYK в RGB.
                    let stored = |v: f64| f64::from(u8_js(255.0 - v));
                    let (c, m, ye, k) = (stored(c), stored(m), stored(ye), stored(px(3)));
                    let rgb = |v: f64| u8_js(255.0 - clamp8(v * (1.0 - k / 255.0) + k));
                    [rgb(c), rgb(m), rgb(ye)]
                }
            };
            out[at..at + 3].copy_from_slice(&rgb);
            out[at + 3] = 255;
            at += 4;
        }
    }
    Ok(out)
}
