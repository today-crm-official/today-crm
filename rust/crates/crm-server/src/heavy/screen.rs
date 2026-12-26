//! Страница отчёта берётся из снимка того же расчёта. Номера сотрудников,
//! права на список и принадлежность вкладке проверяются заново при каждом GET.
use super::*;
use crm_core::query::{Query, decimal, positive};

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Instant,
};

const MAX: usize = 32 * 1024 * 1024;
const TTL: Duration = Duration::from_secs(900);
const PREFIX: u32 = u32::MAX;

#[derive(Serialize, Deserialize)]
struct Identity {
    token: String,
    owner: i64,
    tab: String,
}
struct Group {
    key: String,
    rows: payload::Rows,
    flags: Vec<(i64, i64, u8)>,
}
pub(super) struct Builder {
    identity: Identity,
    groups: Vec<Group>,
}
impl Builder {
    pub fn new(owner: i64, tab: &str) -> Self {
        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes).expect("Источник случайных чисел");
        bytes[6] = bytes[6] & 15 | 64;
        bytes[8] = bytes[8] & 63 | 128;
        let s = format!("{:032x}", u128::from_be_bytes(bytes));
        let token = format!(
            "{}-{}-{}-{}-{}",
            &s[..8],
            &s[8..12],
            &s[12..16],
            &s[16..20],
            &s[20..]
        );
        Self {
            identity: Identity {
                owner,
                tab: tab.into(),
                token,
            },
            groups: vec![],
        }
    }
    pub fn token(&self) -> &str {
        &self.identity.token
    }

    // Для страницы достаточно границ строк. Признаки контроля кладём рядом
    // со строкой, чтобы не разбирать повторно её JSON для фильтра по этапу.
    pub fn pack(&mut self, key: &str, rows: &mut payload::Rows, flags: &[(i64, i64, u8)]) {
        let page = rows.iter().take(200).cloned().collect();
        self.groups.push(Group {
            key: key.into(),
            rows: std::mem::replace(rows, page),
            flags: flags.to_vec(),
        });
    }

    pub fn send(self, out: &mut impl Write) -> io::Result<()> {
        let head = serde_json::to_vec(&self.identity)?;
        out.write_all(&PREFIX.to_le_bytes())?;
        out.write_all(&(head.len() as u32).to_le_bytes())?;
        out.write_all(&head)?;
        let size =
            |g: &Group| g.rows.iter().map(|(_, r)| 4 + r.len()).sum::<usize>() + 9 * g.flags.len();
        let total = self
            .groups
            .iter()
            .map(|g| size(g) + 8 + g.key.len())
            .sum::<usize>();
        out.write_all(&(total as u32).to_le_bytes())?;
        for group in self.groups {
            out.write_all(&(group.key.len() as u32).to_le_bytes())?;
            out.write_all(group.key.as_bytes())?;
            out.write_all(&(size(&group) as u32).to_le_bytes())?;
            for (i, (_, row)) in group.rows.into_iter().enumerate() {
                if let Some((_, stage, mask)) = group.flags.get(i) {
                    out.write_all(&stage.to_le_bytes())?;
                    out.write_all(&[*mask])?;
                }
                out.write_all(&(row.len() as u32).to_le_bytes())?;
                out.write_all(&row)?;
            }
        }
        Ok(())
    }
}
pub(crate) struct Snapshot {
    identity: Identity,
    data: Vec<u8>,
    at: Instant,
}
static STORE: Mutex<VecDeque<Arc<Snapshot>>> = Mutex::new(VecDeque::new());

pub(super) async fn receive(out: &mut tokio::process::ChildStdout) -> io::Result<u32> {
    let len = out.read_u32_le().await?;
    if len != PREFIX {
        return Ok(len);
    }
    let n = out.read_u32_le().await? as usize;
    if n > 256 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut head = vec![0; n];
    out.read_exact(&mut head).await?;
    let identity = serde_json::from_slice(&head)?;
    let size = out.read_u32_le().await? as usize;
    // Как в Node, последний снимок может быть крупнее 32 МиБ. Ограничиваем
    // и такой случай, иначе сбой ребёнка может исчерпать память родителя.
    if size > MAX * 2 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut data = vec![0; size];
    out.read_exact(&mut data).await?;
    let next = out.read_u32_le().await?;
    let mut store = STORE.lock().unwrap();
    // У вкладки директора нет списков. Ограничиваем и число таких
    // снимков, иначе нулевой размер оставляет без предела сами метаданные.
    let mut total = size + store.iter().map(|s| s.data.len()).sum::<usize>();
    while store
        .front()
        .is_some_and(|s| total > MAX || s.at.elapsed() > TTL || store.len() >= 4096)
    {
        total -= store.pop_front().unwrap().data.len();
    }
    store.push_back(Arc::new(Snapshot {
        identity,
        data,
        at: Instant::now(),
    }));
    Ok(next)
}
fn take<'a>(data: &mut &'a [u8]) -> Option<&'a [u8]> {
    let size = u32::from_le_bytes(data.split_off(..4)?.try_into().ok()?) as usize;
    data.split_off(..size)
}
impl Snapshot {
    fn page(&self, q: &Query, list: &str, p: &Policy) -> Option<JsonResponse> {
        let id = &self.identity;
        if id.owner != p.me()
            || self.at.elapsed() > TTL
            || !id.tab.is_empty() && id.tab != if list == "control" { "control" } else { "rop" }
        {
            return None;
        }
        let get = |key| q.single(key);
        let key = if list == "reason" {
            format!("reason:{}", get("reason"))
        } else {
            list.into()
        };
        let mut data = self.data.as_slice();
        let mut rows = loop {
            let k = take(&mut data)?;
            let group = take(&mut data)?;
            if k == key.as_bytes() {
                break group;
            }
        };
        let offset = decimal(get("offset")).unwrap_or_default().max(0);
        let limit = decimal(get("limit"))
            .filter(|&n| n != 0)
            .unwrap_or(200)
            .clamp(1, 1000);
        let mask = match get("mode") {
            "no_task" => 1,
            "overdue" => 2,
            _ => 3,
        };
        let stage = positive(get("stage"));
        let mut total = 0;
        let mut bytes = b"{\"items\":[".to_vec();
        while !rows.is_empty() {
            let keep = if list == "control" {
                let s = i64::from_le_bytes(rows.split_off(..8)?.try_into().ok()?);
                let flags = *rows.split_off_first()?;
                flags & mask != 0 && stage.is_none_or(|v| v == s)
            } else {
                true
            };
            let row = take(&mut rows)?;
            if !keep {
                continue;
            }
            if total >= offset && total - offset < limit {
                if total != offset {
                    bytes.push(b',')
                }
                bytes.extend_from_slice(row);
            }
            total += 1;
        }
        bytes.extend_from_slice(format!("],\"total\":{total}}}").as_bytes());
        Some(JsonResponse::new(200, String::from_utf8(bytes).ok()?))
    }
}
pub(crate) fn read(
    db: &rusqlite::Connection,
    request: &Request,
    headers: &HeaderMap,
    ip: &str,
    method: &Method,
) -> rusqlite::Result<JsonResponse> {
    let policy = match request.authorize_external(db, headers, ip, method)? {
        Ok((Execution::ReportRows, p)) => p,
        Ok(_) => return Err(rusqlite::Error::InvalidQuery),
        Err(e) => return Ok(e),
    };
    let q = request.query();
    let list = match q.single("list") {
        "control" => "control",
        "reason" => "reason",
        _ => "abandoned",
    };
    if !policy.may_read_report_list(list) {
        return Ok(error(403, "Нет прав на это действие"));
    }
    let token = q.single("token");
    let found = STORE
        .lock()
        .unwrap()
        .iter()
        .find(|s| s.identity.token == token)
        .cloned();
    Ok(found
        .and_then(|s| s.page(q, list, &policy))
        .unwrap_or_else(|| error(410, "Отчёт обновился — откройте его заново")))
}
