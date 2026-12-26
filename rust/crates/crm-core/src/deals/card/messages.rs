use super::*;
use crate::query::positive;
use std::collections::HashMap;

pub(super) const LAST: i64 = 9_007_199_254_740_991;

pub(super) fn valid_thread(key: &str) -> bool {
    key.len() == 22
        && key
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

pub(super) const CONVERSATION:&str="deal_id=@id AND conv_key IS NOT NULL AND kind IN ('message','email')
    AND source='integration' AND integration_id IS NOT NULL AND channel IS NOT NULL AND peer IS NOT NULL AND peer<>''";

impl Card<'_> {
    pub(super) fn communications(&self, q: &Params) -> Result<JsonResponse> {
        let before = if q.contains("before") {
            let Some(n) = positive(q.single("before")) else {
                return Ok(error(400, "Проверьте курсор before"));
            };
            n
        } else {
            LAST
        };
        let thread = if q.contains("thread") {
            let key = q.single("thread");
            if !valid_thread(key) {
                return Ok(error(400, "Проверьте ключ переписки"));
            }
            // Node различает отсутствующий разговор и пустую страницу даже без see.notes.
            let exists = format!(
                "SELECT 1 FROM deal_communications WHERE {CONVERSATION} AND conv_key=@key LIMIT 1"
            );
            if !self
                .db
                .prepare_cached(&exists)?
                .exists(params![self.id, key])?
            {
                return Ok(error(404, "Переписка не найдена"));
            }
            Some(key)
        } else {
            None
        };
        let (items, cursor) = self.messages(before, q.page(50, 50).limit, thread)?;
        let rows = self.policy.present_all(Kind::Communication, items)?;
        let mut response = reply(&rows);
        if !rows.is_empty()
            && let Some(n) = cursor
        {
            response.headers.insert("x-next-before", n.to_string());
            response
                .headers
                .insert("access-control-expose-headers", "X-Next-Before".into());
        }
        Ok(response)
    }

    pub(super) fn messages(
        &self,
        before: i64,
        limit: i64,
        thread: Option<&str>,
    ) -> Result<(Vec<Value>, Option<i64>)> {
        // Проверка существования строже выборки страницы.
        let filter = if thread.is_some() {
            "AND c.conv_key=@key AND c.kind IN ('message','email') AND c.integration_id IS NOT NULL"
        } else {
            ""
        };
        let take = limit + 1;
        let mut args: Vec<(&str, &dyn rusqlite::ToSql)> =
            vec![("@before", &before), ("@limit", &take)];
        if thread.is_some() {
            args.push(("@key", &thread));
        }
        let mut messages = self.select(
            &format!(
                "SELECT c.*,u.name author,l.name link_name FROM deal_communications c
          LEFT JOIN users u ON u.id=c.user_id LEFT JOIN integration_links l ON l.id=c.integration_id
          WHERE c.deal_id=@id AND c.id<@before {filter} ORDER BY c.id DESC LIMIT @limit"
            ),
            &args,
        )?;
        // Лишняя строка заменяет подсчёт всей переписки.
        let cursor = if messages.len() > limit as usize {
            messages.pop();
            messages.last().and_then(|row| row["id"].as_i64())
        } else {
            None
        };
        with_files(self.db, &mut messages)?;
        let mut threads = HashMap::new();
        for row in &mut messages {
            if row["kind"] != "email" {
                continue;
            }
            let (Some(link), Some(key)) = (
                row["integration_id"].as_i64(),
                row["thread_key"].as_str().filter(|s| !s.is_empty()),
            ) else {
                continue;
            };
            let thread = threads.entry((link, key.to_owned()));
            let entry = match thread {
                std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::hash_map::Entry::Vacant(e) => {
                    let info=self.db.prepare_cached("SELECT COUNT(*),MIN(id),COALESCE(subject,'') FROM deal_communications WHERE integration_id=? AND thread_key=? AND deal_id IS ?")?
                     .query_row(params![link,key,self.id],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,r.get::<_,String>(2)?)))?;
                    e.insert(info)
                }
            };
            row["thread_count"] = entry.0.into();
            row["thread_subject"] = entry.2.clone().into();
            row["thread_first"] = (row["id"] == entry.1).into();
        }
        Ok((messages, cursor))
    }
}
