use super::{
    index::key,
    terms::{Terms, by_code, codes, variants},
    *,
};
use indexmap::IndexSet;
use rusqlite::{Connection, Result};
use std::collections::HashSet;

fn swap(w: &str) -> Option<String> {
    const EN: &str = "qwertyuiop[]asdfghjkl;'zxcvbnm,.`";
    const RU: &str = "йцукенгшщзхъфывапролджэячсмитьбюё";
    for (from, to) in [(EN, RU), (RU, EN)] {
        if w.chars().all(|c| c.is_ascii_digit() || from.contains(c)) && w.chars().any(letter) {
            let s: String = w
                .chars()
                .map(|c| {
                    from.chars()
                        .position(|v| v == c)
                        .and_then(|i| to.chars().nth(i))
                        .unwrap_or(c)
                })
                .collect();
            if !squash(&s).is_empty() {
                return Some(s);
            }
        }
    }
    None
}
fn cyrillic(w: &str) -> String {
    if !w.chars().any(|c| ('а'..='я').contains(&c)) {
        return w.into();
    }
    w.chars()
        .map(|c| {
            "acekmoptxybh"
                .find(c)
                .and_then(|i| "асекмортхувн".chars().nth(i))
                .unwrap_or(c)
        })
        .collect()
}
pub(super) fn distance(a: &[u16], b: &[u16], limit: usize) -> usize {
    if a.len().abs_diff(b.len()) > limit {
        return limit + 1;
    }
    let mut old = vec![0; b.len() + 1];
    let mut prev = (0..=b.len()).collect::<Vec<_>>();
    let mut line = old.clone();
    for i in 1..=a.len() {
        line[0] = i;
        let mut best = i;
        for j in 1..=b.len() {
            let mut n = (prev[j] + 1)
                .min(line[j - 1] + 1)
                .min(prev[j - 1] + usize::from(a[i - 1] != b[j - 1]));
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                n = n.min(old[j - 2] + 1)
            }
            line[j] = n;
            best = best.min(n);
        }
        if best > limit {
            return limit + 1;
        }
        std::mem::swap(&mut old, &mut prev);
        std::mem::swap(&mut prev, &mut line);
    }
    prev[b.len()]
}

fn quoted(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}
fn utf(v: &[u16]) -> String {
    String::from_utf16_lossy(v)
}
fn gram(s: &str) -> bool {
    s.chars().nth(2).is_some()
}
/// Словарь триграмм для исправления опечаток. У поиска он создаётся при открытии базы,
/// соединению с записью нужен только в массовом действии с отбором по тексту.
pub(crate) fn grams(db: &Connection) -> Result<()> {
    let ready = db
        .prepare("SELECT 1 FROM temp.sqlite_master WHERE name='search_grams'")?
        .exists([])?;
    if !ready {
        db.execute_batch(
            "CREATE VIRTUAL TABLE temp.search_grams USING fts5vocab(main, search_fts, 'row')",
        )?;
    }
    Ok(())
}
fn probes(db: &Connection, w: &[u16], limit: usize, mark: u16, phone: bool) -> Result<String> {
    let mut t = vec![mark];
    t.extend(w);
    let mut out = IndexSet::new();
    if limit == 1 && (t.len() >= 12 || phone) {
        for i in (1..t.len()).step_by(if phone { 3 } else { 2 }) {
            let parts = [utf(&t[..i]), utf(&t[(i + 3).min(t.len())..])]
                .into_iter()
                .filter(|s| gram(s))
                .map(|s| quoted(&s))
                .collect::<Vec<_>>();
            if !parts.is_empty() {
                out.insert(parts.join(" AND "));
            }
            if phone && i > 1 && t[i] != t[i - 1] {
                let mut v = t.clone();
                v.swap(i - 1, i);
                out.insert(quoted(&utf(&v)));
            }
        }
    } else {
        let mut add = |s: String| {
            if gram(&s) {
                out.insert(quoted(&s));
            }
        };
        if t.len() == 5 {
            let first = utf(&t[..2]);
            let mut stmt =
                db.prepare("SELECT term FROM temp.search_grams WHERE term>=?1 AND term<?2")?;
            let mut rows = stmt.query([&first, &format!("{first}\u{10ffff}")])?;
            while let Some(row) = rows.next()? {
                add(row.get::<_, String>(0)? + &utf(&t[3..]))
            }
            add(utf(&t[..3]));
            add(utf(&t[2..]));
            add(first + &utf(&t[3..]));
            for i in [1, 2] {
                let mut v = t.clone();
                v.swap(i, i + 1);
                add(utf(&v))
            }
        } else {
            let cut = t.len() / (limit + 1);
            add(utf(&t[..cut]));
            if limit == 2 {
                add(utf(&t[cut..cut * 2]))
            }
            let last = limit * cut;
            add(utf(&t[last..]));
            t.swap(cut - 1, cut);
            if limit == 1 {
                add(utf(&t))
            } else {
                add(utf(&t[..cut]));
                add(utf(&[&t[last - 1..last], &t[last + 1..]].concat()));
            }
        }
    }
    Ok(out.into_iter().collect::<Vec<_>>().join(" OR "))
}

struct Budget {
    rows: usize,
    words: usize,
}
impl Budget {
    fn visit(
        &mut self,
        db: &Connection,
        sql: &str,
        fts: &str,
        mut f: impl FnMut(&rusqlite::Row<'_>, &mut usize) -> Result<()>,
    ) -> Result<()> {
        if self.rows == 0 || self.words == 0 || fts.is_empty() {
            return Ok(());
        }
        let n = self.rows.div_ceil(2);
        for order in ["ASC", "DESC"] {
            let mut stmt = db.prepare(&format!("{sql} ORDER BY f.rowid {order}"))?;
            let mut rows = stmt.query([fts])?;
            for _ in 0..n {
                let Some(row) = rows.next()? else {
                    return Ok(());
                };
                self.rows -= 1;
                f(row, &mut self.words)?;
                if self.rows == 0 || self.words == 0 {
                    return Ok(());
                }
            }
        }
        Ok(())
    }
    fn phones(&mut self, db: &Connection, types: &[&str], digits: &str) -> Result<Vec<String>> {
        let details: Vec<_> = types
            .iter()
            .copied()
            .filter(|s| s.ends_with("_details"))
            .collect();
        if details.is_empty() {
            return Ok(vec![]);
        }
        let w: Vec<_> = digits.encode_utf16().collect();
        let sql = format!(
            "SELECT c.phone,c.work_phone,co.phone FROM search_fts f
 LEFT JOIN contacts c ON (f.rowid&15)=9 AND c.id=f.rowid>>4
 LEFT JOIN companies co ON (f.rowid&15)=10 AND co.id=f.rowid>>4
 WHERE search_fts MATCH ? AND (f.rowid&15) IN ({})",
            codes(&details)
        );
        let mut found = IndexSet::new();
        self.visit(db, &sql, &probes(db, &w, 1, 32, true)?, |r, _| {
            for i in 0..3 {
                if let Some(text) = r.get::<_, Option<String>>(i)? {
                    for d in digit_variants(&text) {
                        if d.len() == digits.len()
                            && distance(&w, &d.encode_utf16().collect::<Vec<_>>(), 1) == 1
                        {
                            found.insert(d);
                        }
                    }
                }
            }
            Ok(())
        })?;
        Ok(found.into_iter().collect())
    }
    fn similar(
        &mut self,
        db: &Connection,
        types: &[&str],
        word: &str,
        context: &str,
        key: bool,
    ) -> Result<Vec<String>> {
        let w: Vec<_> = word.encode_utf16().collect();
        if w.len() < 4 || numeric(word) || self.rows == 0 || self.words == 0 {
            return Ok(vec![]);
        }
        let limits: &[usize] = if w.len() >= 11 {
            &[1, 2]
        } else if w.len() >= 8 {
            &[2]
        } else {
            &[1]
        };
        let sql=format!("SELECT si.text FROM search_fts f CROSS JOIN search_index si
 ON si.entity_type={} AND si.entity_id=f.rowid>>4 WHERE search_fts MATCH ? AND (f.rowid&15) IN ({})",by_code(),codes(types));
        for &limit in limits {
            let mut fts = probes(db, &w, limit, if key { 1 } else { 32 }, false)?;
            if fts.is_empty() {
                continue;
            }
            if !context.is_empty() {
                fts = format!("({fts}) AND ({context})")
            }
            let mut seen = HashSet::new();
            let mut best = Vec::new();
            let mut min = usize::MAX;
            self.visit(db, &sql, &fts, |r, budget| {
                let s = r
                    .get_ref(0)?
                    .as_str()
                    .map_err(|_| rusqlite::Error::InvalidQuery)?;
                for raw in s.split(' ').filter(|s| !s.is_empty()) {
                    if *budget == 0 {
                        break;
                    }
                    *budget -= 1;
                    if key != raw.starts_with('\x01') || seen.contains(raw) {
                        continue;
                    }
                    let token = raw.trim_start_matches('\x01');
                    if token.bytes().all(|b| b.is_ascii_digit()) {
                        continue;
                    }
                    let b: Vec<_> = token.encode_utf16().take(w.len() + limit + 1).collect();
                    if b.len() < 3 || b.len() + limit < w.len() {
                        continue;
                    }
                    if token.len() <= 1024 {
                        seen.insert(raw.to_owned());
                    }
                    let mut score = distance(&w, &b, limit);
                    if score > limit {
                        if b.len() <= w.len() || distance(&w, &b[..w.len()], limit) > limit {
                            continue;
                        }
                        score = limit + 1;
                    }
                    if score < min {
                        min = score;
                        best.clear()
                    }
                    if score == min && best.len() < 12 && !best.iter().any(|s| s == raw) {
                        best.push(raw.to_owned())
                    }
                }
                Ok(())
            })?;
            if !best.is_empty() {
                return Ok(best);
            }
        }
        Ok(vec![])
    }
}

impl Terms {
    fn expand(&self, mut extra: impl FnMut(usize, &str) -> Result<Vec<String>>) -> Result<Self> {
        let mut out = self.clone();
        out.fuzzy = true;
        for (i, word) in out.words.iter_mut().enumerate() {
            for v in extra(i, &word[0])? {
                if !word.contains(&v) {
                    word.push(v)
                }
            }
        }
        Ok(out)
    }
    pub fn typos(mut self, db: &Connection, types: &[&str]) -> Result<Self> {
        if self.words.is_empty() || (!self.digits.is_empty() && self.digits.len() != 10) {
            return Ok(self);
        }
        let mut strict = self.clone();
        for vars in &mut strict.words {
            if vars[0].contains('@') {
                vars.retain(|v| !numeric(v))
            }
        }
        if strict.any(db, types)? {
            return Ok(self);
        }
        self = strict;
        let mut budget = Budget {
            rows: 128,
            words: 4096,
        };
        if !self.digits.is_empty() {
            let phones = budget.phones(db, types, &self.digits)?;
            if !phones.is_empty() {
                self.digits.clear();
                self.words = vec![phones];
                self.fuzzy = true
            }
            return Ok(self);
        }
        let swaps: Vec<Vec<_>> = self
            .words
            .iter()
            .map(|v| {
                let w = &v[0];
                let raw = self.text.split(space).find(|s| edge(s) == w);
                swap(w)
                    .into_iter()
                    .chain(raw.filter(|s| s != w).and_then(swap))
                    .collect::<IndexSet<_>>()
                    .into_iter()
                    .collect()
            })
            .collect();
        let layout = self.expand(|i, w| {
            Ok(std::iter::once(cyrillic(w))
                .chain(swaps[i].iter().flat_map(|s| variants(s)))
                .collect())
        })?;
        if layout.any(db, types)? {
            return Ok(layout);
        }
        let ctx: Vec<_> = (0..self.words.len())
            .map(|i| {
                let mut other = self.clone();
                other.words.remove(i);
                other.fts().0
            })
            .collect();
        let fuzzy =
            self.expand(|i, w| budget.similar(db, types, &squash(&cyrillic(w)), &ctx[i], false))?;
        if fuzzy.any(db, types)? {
            return Ok(fuzzy);
        }
        let keys: Vec<Vec<_>> = self
            .words
            .iter()
            .enumerate()
            .map(|(i, v)| {
                std::iter::once(&v[0])
                    .chain(&swaps[i])
                    .filter(|_| !v[0].contains('@'))
                    .map(|s| key(s))
                    .filter(|k| k.len() >= 3)
                    .collect()
            })
            .collect();
        let translit =
            layout.expand(|i, _| Ok(keys[i].iter().map(|s| format!("\x01{s}")).collect()))?;
        if translit.any(db, types)? {
            return Ok(translit);
        }
        let similar = translit.expand(|i, _| {
            let mut out = Vec::new();
            for k in &keys[i] {
                out.extend(budget.similar(db, types, k, &ctx[i], true)?)
            }
            Ok(out)
        })?;
        if similar.any(db, types)? {
            Ok(similar)
        } else {
            Ok(self)
        }
    }
}
