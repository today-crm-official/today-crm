//! У полного отчёта только один экземпляр каждой строки. Для Content-Length
//! и ETag сначала обходим те же байты, которые затем уйдут в stdout.
//! Сплошной Vec при росте требует места и для старого, и для нового буфера.
use super::*;
use base64::prelude::{BASE64_STANDARD_NO_PAD, Engine as _};
use serde_json::Value;
use sha1::{Digest, Sha1};

pub(super) type Rows = Vec<(i64, Box<[u8]>)>;

/// Сделки отчёта для API. На 200 тысячах сделок это 98 МБ JSON, а процессу отведено 112.
/// Ключи у всех строк одни, поэтому держим их сжатыми и разворачиваем по блоку.
#[derive(Default)]
pub(super) struct Packed {
    open: Vec<u8>,
    // Длина до сжатия и сжатый блок.
    blocks: Vec<(usize, Box<[u8]>)>,
}
impl Packed {
    const BLOCK: usize = 64 * 1024;

    pub fn push(&mut self, row: &[u8]) {
        if !self.open.is_empty() || !self.blocks.is_empty() {
            self.open.push(b',');
        }
        self.open.extend_from_slice(row);
        if self.open.len() >= Self::BLOCK {
            let mut block = vec![0; zlib_rs::compress_bound(self.open.len())];
            let level = zlib_rs::DeflateConfig::new(1);
            let (packed, code) = zlib_rs::compress_slice(&mut block, &self.open, level);
            assert_eq!(code, zlib_rs::ReturnCode::Ok);
            self.blocks.push((self.open.len(), packed[..].into()));
            self.open.clear();
        }
    }
    fn visit(&self, send: &mut impl FnMut(&[u8]) -> io::Result<()>) -> io::Result<()> {
        let mut raw = vec![];
        for (len, block) in &self.blocks {
            raw.resize(*len, 0);
            let (data, code) = zlib_rs::decompress_slice(&mut raw, block, Default::default());
            if code != zlib_rs::ReturnCode::Ok || data.len() != *len {
                return Err(io::ErrorKind::InvalidData.into());
            }
            send(data)?;
        }
        send(&self.open)
    }
}

enum Part {
    Bytes(Vec<u8>),
    List(Rows),
    Packed(Packed),
}
#[derive(Default)]
pub(super) struct Payload {
    parts: Vec<Part>,
}
impl Payload {
    fn tail(&mut self) -> &mut Vec<u8> {
        if !matches!(self.parts.last(), Some(Part::Bytes(_))) {
            self.parts.push(Part::Bytes(vec![]));
        }
        let Some(Part::Bytes(bytes)) = self.parts.last_mut() else {
            unreachable!()
        };
        bytes
    }
    pub fn push(&mut self, b: u8) {
        self.tail().push(b)
    }
    pub fn pop(&mut self) {
        self.tail().pop();
    }
    pub fn extend_from_slice(&mut self, bytes: &[u8]) {
        self.tail().extend_from_slice(bytes)
    }
    // Поля перед первым полем уже готового объекта.
    pub fn prefix(&mut self, fields: Value) {
        let mut head = crm_core::json_bytes(fields);
        if let Some(Part::Bytes(body)) = self.parts.first_mut() {
            head.pop();
            body[0] = b',';
            self.parts.insert(0, Part::Bytes(head));
        }
    }
    pub fn list(&mut self, rows: Rows) {
        self.parts.push(Part::List(rows))
    }
    pub fn packed(&mut self, rows: Packed) {
        self.parts.push(Part::Packed(rows))
    }
    fn visit(&self, mut send: impl FnMut(&[u8]) -> io::Result<()>) -> io::Result<()> {
        for part in &self.parts {
            match part {
                Part::Bytes(b) => send(b)?,
                Part::Packed(rows) => {
                    send(b"[")?;
                    rows.visit(&mut send)?;
                    send(b"]")?;
                }
                Part::List(rows) => {
                    send(b"[")?;
                    for (i, (_, row)) in rows.iter().enumerate() {
                        if i != 0 {
                            send(b",")?;
                        }
                        send(row)?;
                    }
                    send(b"]")?;
                }
            }
        }
        Ok(())
    }
    pub fn send(&self, out: &mut impl Write, head: bool) -> io::Result<()> {
        let mut response = JsonResponse::new(200, String::new());
        let mut digest = Sha1::new();
        let mut len = 0;
        self.visit(|part| {
            digest.update(part);
            len += part.len();
            Ok(())
        })?;
        let hash = BASE64_STANDARD_NO_PAD.encode(digest.finalize());
        response.headers.insert("content-length", len.to_string());
        response
            .headers
            .insert("etag", format!("W/\"{len:x}-{hash}\""));
        send_header(out, &response)?;
        if !head {
            self.visit(|part| out.write_all(part))?;
        }
        Ok(())
    }
}

#[test]
fn segmented_response_has_the_same_length_and_etag() {
    let mut payload = Payload::default();
    payload.extend_from_slice(b"{\"rows\":");
    payload.list(vec![(0, b"12"[..].into()), (1, b"34"[..].into())]);
    payload.push(b'}');
    let mut actual = vec![];
    payload.send(&mut actual, false).unwrap();
    let mut expected = vec![];
    send_json(
        &mut expected,
        JsonResponse::new(200, r#"{"rows":[12,34]}"#.into()),
        false,
    )
    .unwrap();
    assert_eq!(actual, expected);
}

#[test]
fn packed_rows_come_back_unchanged() {
    for count in [0, 1, 5000] {
        let rows = (0..count)
            .map(|id| crm_core::json_bytes(serde_json::json!({"id":id,"name":"Сделка"})))
            .collect::<Vec<_>>();
        let mut packed = Packed::default();
        rows.iter().for_each(|row| packed.push(row));
        assert_eq!(packed.blocks.is_empty(), count < 5000);
        let mut payload = Payload::default();
        payload.packed(packed);
        let mut actual = vec![];
        payload
            .visit(|part| {
                actual.extend_from_slice(part);
                Ok(())
            })
            .unwrap();
        assert_eq!(actual, [b"[", &rows.join(&b',')[..], b"]"].concat());
    }
}
