//! Запись JPEG как в vendor/jpeg-js-0.4.4/lib/encoder.js: базовый JPEG 4:4:4, стандартные
//! таблицы Хаффмана, плавающее fDCT AAN в том же порядке действий. Байты должны совпасть
//! с Node: размер и содержимое сохранённого файла видит человек и сверка.
use super::Bad;

const ZIGZAG: [usize; 64] = [
    0, 1, 5, 6, 14, 15, 27, 28, 2, 4, 7, 13, 16, 26, 29, 42, 3, 8, 12, 17, 25, 30, 41, 43, 9, 11,
    18, 24, 31, 40, 44, 53, 10, 19, 23, 32, 39, 45, 52, 54, 20, 22, 33, 38, 46, 51, 55, 60, 21, 34,
    37, 47, 50, 56, 59, 61, 35, 36, 48, 49, 57, 58, 62, 63,
];
const DC_LUMA_CODES: [u8; 17] = [0, 0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0];
const DC_VALUES: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
const AC_LUMA_CODES: [u8; 17] = [0, 0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 0x7d];
const AC_LUMA_VALUES: [u8; 162] = [
    0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07,
    0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xa1, 0x08, 0x23, 0x42, 0xb1, 0xc1, 0x15, 0x52, 0xd1, 0xf0,
    0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0a, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x25, 0x26, 0x27, 0x28,
    0x29, 0x2a, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49,
    0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69,
    0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89,
    0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7,
    0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5,
    0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe1, 0xe2,
    0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8,
    0xf9, 0xfa,
];
const DC_CHROMA_CODES: [u8; 17] = [0, 0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0];
const AC_CHROMA_CODES: [u8; 17] = [0, 0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 0x77];
const AC_CHROMA_VALUES: [u8; 162] = [
    0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71,
    0x13, 0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xa1, 0xb1, 0xc1, 0x09, 0x23, 0x33, 0x52, 0xf0,
    0x15, 0x62, 0x72, 0xd1, 0x0a, 0x16, 0x24, 0x34, 0xe1, 0x25, 0xf1, 0x17, 0x18, 0x19, 0x1a, 0x26,
    0x27, 0x28, 0x29, 0x2a, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48,
    0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68,
    0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87,
    0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5,
    0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3,
    0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda,
    0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8,
    0xf9, 0xfa,
];
const YQT: [f64; 64] = [
    16.0, 11.0, 10.0, 16.0, 24.0, 40.0, 51.0, 61.0, 12.0, 12.0, 14.0, 19.0, 26.0, 58.0, 60.0, 55.0,
    14.0, 13.0, 16.0, 24.0, 40.0, 57.0, 69.0, 56.0, 14.0, 17.0, 22.0, 29.0, 51.0, 87.0, 80.0, 62.0,
    18.0, 22.0, 37.0, 56.0, 68.0, 109.0, 103.0, 77.0, 24.0, 35.0, 55.0, 64.0, 81.0, 104.0, 113.0,
    92.0, 49.0, 64.0, 78.0, 87.0, 103.0, 121.0, 120.0, 101.0, 72.0, 92.0, 95.0, 98.0, 112.0, 100.0,
    103.0, 99.0,
];
const AASF: [f64; 8] = [
    1.0,
    1.387039845,
    1.306562965,
    1.175875602,
    1.0,
    0.785694958,
    0.541196100,
    0.275899379,
];

// Код Хаффмана: значение и длина в битах; индекс — символ.
type Table = Vec<Option<(u32, u32)>>;

fn huffman(codes: &[u8; 17], values: &[u8]) -> Table {
    let mut table = vec![None; 256];
    let (mut code, mut pos) = (0u32, 0usize);
    for (k, &n) in codes.iter().enumerate().skip(1) {
        for _ in 0..n {
            table[values[pos] as usize] = Some((code, k as u32));
            pos += 1;
            code += 1;
        }
        code *= 2;
    }
    table
}

// Категория и дополнительные биты числа: bitcode/category из initCategoryNumber.
fn bitcode(n: i32) -> Option<(u32, u32)> {
    if n == 0 || !(-32767..=32767).contains(&n) {
        return None;
    }
    let cat = 32 - n.unsigned_abs().leading_zeros();
    let bits = if n > 0 { n } else { n + (1 << cat) - 1 };
    Some((bits as u32, cat))
}

struct Out {
    bytes: Vec<u8>,
    byte: u32,
    pos: i32,
}

impl Out {
    fn bits(&mut self, (value, len): (u32, u32)) {
        let mut posval = len as i32 - 1;
        while posval >= 0 {
            if value & (1 << posval) != 0 {
                self.byte |= 1 << self.pos;
            }
            posval -= 1;
            self.pos -= 1;
            if self.pos < 0 {
                if self.byte == 0xFF {
                    self.bytes.extend([0xFF, 0]);
                } else {
                    self.bytes.push(self.byte as u8);
                }
                self.pos = 7;
                self.byte = 0;
            }
        }
    }
    fn word(&mut self, v: u32) {
        self.bytes.extend([(v >> 8) as u8, v as u8]);
    }
}

struct Tables {
    y: [u8; 64],
    uv: [u8; 64],
    fd_y: [f64; 64],
    fd_uv: [f64; 64],
}

fn tables(quality: u32) -> Tables {
    let quality = quality.clamp(1, 100);
    let sf = if quality < 50 {
        (5000 / quality) as f64
    } else {
        (200 - quality * 2) as f64
    };
    let mut t = Tables {
        y: [0; 64],
        uv: [0; 64],
        fd_y: [0.0; 64],
        fd_uv: [0.0; 64],
    };
    for i in 0..64 {
        let uv_base = if (i / 8 < 4 && i % 8 < 4) && UVQT_LOW[i / 8][i % 8] != 0 {
            f64::from(UVQT_LOW[i / 8][i % 8])
        } else {
            99.0
        };
        t.y[ZIGZAG[i]] = ((YQT[i] * sf + 50.0) / 100.0).floor().clamp(1.0, 255.0) as u8;
        t.uv[ZIGZAG[i]] = ((uv_base * sf + 50.0) / 100.0).floor().clamp(1.0, 255.0) as u8;
    }
    let mut k = 0;
    for row in AASF {
        for col in AASF {
            t.fd_y[k] = 1.0 / (f64::from(t.y[ZIGZAG[k]]) * row * col * 8.0);
            t.fd_uv[k] = 1.0 / (f64::from(t.uv[ZIGZAG[k]]) * row * col * 8.0);
            k += 1;
        }
    }
    t
}

// Левый верхний угол UVQT; остальное — 99.
const UVQT_LOW: [[u8; 4]; 4] = [
    [17, 18, 24, 47],
    [18, 21, 26, 66],
    [24, 26, 56, 99],
    [47, 66, 99, 99],
];

fn fdct_quant(data: &mut [f64; 64], fdtbl: &[f64; 64]) -> [i32; 64] {
    for r in 0..8 {
        let o = r * 8;
        let d = |i: usize| data[o + i];
        let (tmp0, tmp7) = (d(0) + d(7), d(0) - d(7));
        let (tmp1, tmp6) = (d(1) + d(6), d(1) - d(6));
        let (tmp2, tmp5) = (d(2) + d(5), d(2) - d(5));
        let (tmp3, tmp4) = (d(3) + d(4), d(3) - d(4));
        let out = pass([tmp0, tmp1, tmp2, tmp3, tmp4, tmp5, tmp6, tmp7]);
        for (i, v) in out.into_iter().enumerate() {
            data[o + i] = v;
        }
    }
    for c in 0..8 {
        let d = |i: usize| data[c + i * 8];
        let (tmp0, tmp7) = (d(0) + d(7), d(0) - d(7));
        let (tmp1, tmp6) = (d(1) + d(6), d(1) - d(6));
        let (tmp2, tmp5) = (d(2) + d(5), d(2) - d(5));
        let (tmp3, tmp4) = (d(3) + d(4), d(3) - d(4));
        let out = pass([tmp0, tmp1, tmp2, tmp3, tmp4, tmp5, tmp6, tmp7]);
        for (i, v) in out.into_iter().enumerate() {
            data[c + i * 8] = v;
        }
    }
    let mut out = [0i32; 64];
    for i in 0..64 {
        let q = data[i] * fdtbl[i];
        // (q ± 0.5) | 0: отбрасывание дробной части к нулю.
        out[i] = if q > 0.0 {
            super::to_int32(q + 0.5)
        } else {
            super::to_int32(q - 0.5)
        };
    }
    out
}

// Одна строка или столбец: те же действия и в том же порядке, что в fDCTQuant.
// Константы jpeg-js записаны с девятью знаками: точное 1/√2 дало бы другие байты.
#[allow(clippy::approx_constant)]
fn pass([tmp0, tmp1, tmp2, tmp3, tmp4, tmp5, tmp6, tmp7]: [f64; 8]) -> [f64; 8] {
    let mut out = [0.0; 8];
    let tmp10 = tmp0 + tmp3;
    let tmp13 = tmp0 - tmp3;
    let tmp11 = tmp1 + tmp2;
    let tmp12 = tmp1 - tmp2;
    out[0] = tmp10 + tmp11;
    out[4] = tmp10 - tmp11;
    let z1 = (tmp12 + tmp13) * 0.707106781;
    out[2] = tmp13 + z1;
    out[6] = tmp13 - z1;
    let tmp10 = tmp4 + tmp5;
    let tmp11 = tmp5 + tmp6;
    let tmp12 = tmp6 + tmp7;
    let z5 = (tmp10 - tmp12) * 0.382683433;
    let z2 = 0.541196100 * tmp10 + z5;
    let z4 = 1.306562965 * tmp12 + z5;
    let z3 = tmp11 * 0.707106781;
    let z11 = tmp7 + z3;
    let z13 = tmp7 - z3;
    out[5] = z13 + z2;
    out[3] = z13 - z2;
    out[1] = z11 + z4;
    out[7] = z11 - z4;
    out
}

fn block(
    out: &mut Out,
    data: &mut [f64; 64],
    fdtbl: &[f64; 64],
    dc: i32,
    ht_dc: &Table,
    ht_ac: &Table,
) -> Result<i32, Bad> {
    let eob = ht_ac[0x00].ok_or(Bad)?;
    let zeroes16 = ht_ac[0xF0].ok_or(Bad)?;
    let dct = fdct_quant(data, fdtbl);
    let mut du = [0i32; 64];
    for j in 0..64 {
        du[ZIGZAG[j]] = dct[j];
    }
    let diff = du[0].wrapping_sub(dc);
    if diff == 0 {
        out.bits(ht_dc[0].ok_or(Bad)?);
    } else {
        // За пределами таблиц category/bitcode JS упал бы на undefined: та же ошибка.
        let code = bitcode(diff).ok_or(Bad)?;
        out.bits(ht_dc[code.1 as usize].ok_or(Bad)?);
        out.bits(code);
    }
    let mut end = 63;
    while end > 0 && du[end] == 0 {
        end -= 1;
    }
    if end == 0 {
        out.bits(eob);
        return Ok(du[0]);
    }
    let mut i = 1;
    while i <= end {
        let start = i;
        while du[i] == 0 && i <= end {
            i += 1;
        }
        let mut zeroes = i - start;
        if zeroes >= 16 {
            for _ in 0..zeroes >> 4 {
                out.bits(zeroes16);
            }
            zeroes &= 0xF;
        }
        let code = bitcode(du[i]).ok_or(Bad)?;
        out.bits(
            ht_ac
                .get((zeroes << 4) + code.1 as usize)
                .copied()
                .flatten()
                .ok_or(Bad)?,
        );
        out.bits(code);
        i += 1;
    }
    if end != 63 {
        out.bits(eob);
    }
    Ok(du[0])
}

// RGB_YUV_TABLE из initRGBYUVTable.
fn yuv_table() -> Vec<i32> {
    let mut t = vec![0i32; 2048];
    for i in 0..256i32 {
        let u = i as usize;
        t[u] = 19595 * i;
        t[u + 256] = 38470 * i;
        t[u + 512] = 7471 * i + 0x8000;
        t[u + 768] = -11059 * i;
        t[u + 1024] = -21709 * i;
        t[u + 1280] = 32768 * i + 0x807FFF;
        t[u + 1536] = -27439 * i;
        t[u + 1792] = -5329 * i;
    }
    t
}

/// RGBA → JPEG заданного качества (88 для фото, 85 при сжатии PNG, 75 для превью).
pub fn encode(width: u32, height: u32, rgba: &[u8], quality: u32) -> Result<Vec<u8>, Bad> {
    let t = tables(quality);
    let ydc = huffman(&DC_LUMA_CODES, &DC_VALUES);
    let uvdc = huffman(&DC_CHROMA_CODES, &DC_VALUES);
    let yac = huffman(&AC_LUMA_CODES, &AC_LUMA_VALUES);
    let uvac = huffman(&AC_CHROMA_CODES, &AC_CHROMA_VALUES);
    let table = yuv_table();
    let mut out = Out {
        bytes: Vec::with_capacity(rgba.len() / 8 + 1024),
        byte: 0,
        pos: 7,
    };
    out.word(0xFFD8);
    // APP0 JFIF 1.1 без плотности.
    out.word(0xFFE0);
    out.word(16);
    out.bytes.extend(b"JFIF\0");
    out.bytes.extend([1, 1, 0]);
    out.word(1);
    out.word(1);
    out.bytes.extend([0, 0]);
    out.word(0xFFDB);
    out.word(132);
    out.bytes.push(0);
    out.bytes.extend(t.y);
    out.bytes.push(1);
    out.bytes.extend(t.uv);
    out.word(0xFFC0);
    out.word(17);
    out.bytes.push(8);
    // writeWord берёт младшие 16 бит.
    out.word(height & 0xFFFF);
    out.word(width & 0xFFFF);
    out.bytes.extend([3, 1, 0x11, 0, 2, 0x11, 1, 3, 0x11, 1]);
    out.word(0xFFC4);
    out.word(0x01A2);
    for (info, codes, values) in [
        (0u8, &DC_LUMA_CODES, &DC_VALUES[..]),
        (0x10, &AC_LUMA_CODES, &AC_LUMA_VALUES[..]),
        (1, &DC_CHROMA_CODES, &DC_VALUES[..]),
        (0x11, &AC_CHROMA_CODES, &AC_CHROMA_VALUES[..]),
    ] {
        out.bytes.push(info);
        out.bytes.extend(&codes[1..]);
        out.bytes.extend(values);
    }
    out.word(0xFFDA);
    out.word(12);
    out.bytes.extend([3, 1, 0, 2, 0x11, 3, 0x11, 0, 0x3f, 0]);

    let (mut dcy, mut dcu, mut dcv) = (0, 0, 0);
    let quad = width as usize * 4;
    let height = height as usize;
    let (mut ydu, mut udu, mut vdu) = ([0f64; 64], [0f64; 64], [0f64; 64]);
    let mut y = 0;
    while y < height {
        let mut x = 0;
        while x < quad {
            let start = quad * y + x;
            for pos in 0..64 {
                let row = pos >> 3;
                let col = (pos & 7) * 4;
                let mut p = start + row * quad + col;
                if y + row >= height {
                    p -= quad * (y + 1 + row - height);
                }
                if x + col >= quad {
                    p -= x + col - quad + 4;
                }
                let px = |i: usize| rgba.get(p + i).map_or(0, |v| *v as usize);
                let (r, g, b) = (px(0), px(1), px(2));
                ydu[pos] = f64::from(((table[r] + table[g + 256] + table[b + 512]) >> 16) - 128);
                udu[pos] =
                    f64::from(((table[r + 768] + table[g + 1024] + table[b + 1280]) >> 16) - 128);
                vdu[pos] =
                    f64::from(((table[r + 1280] + table[g + 1536] + table[b + 1792]) >> 16) - 128);
            }
            dcy = block(&mut out, &mut ydu, &t.fd_y, dcy, &ydc, &yac)?;
            dcu = block(&mut out, &mut udu, &t.fd_uv, dcu, &uvdc, &uvac)?;
            dcv = block(&mut out, &mut vdu, &t.fd_uv, dcv, &uvdc, &uvac)?;
            x += 32;
        }
        y += 8;
    }
    // Добивка единицами: при пустом байте JS дописывает целый 0xFF (и 0 после него).
    let fill = out.pos as u32 + 1;
    out.bits(((1u32 << fill) - 1, fill));
    out.word(0xFFD9);
    Ok(out.bytes)
}
