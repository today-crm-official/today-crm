use super::*;
use crate::{
    access::{catalog::SECTION_INBOX, present::Search},
    sql::search::{
        Query as Needle,
        terms::{Terms, code},
        words,
    },
};
use std::collections::BTreeSet;

impl Read<'_> {
    pub(super) fn chat_matches(&mut self, tab: &str, asked: &str) -> Result<Vec<Value>> {
        let q = self.policy.search_terms(asked);
        let sq = Terms::parse(&q);
        let (fts, exact) = sq.fts();
        if fts.is_empty() {
            return Ok(vec![]);
        }
        self.bind("match", fts);
        self.bind("wanted", q.clone());
        let contact = *self
            .policy
            .search_types(Search::Contact, false)
            .last()
            .unwrap();
        let hits = if exact {
            // Для частого слова останавливаем сам FTS по достижении предела 500.
            ["deal",contact].map(|kind|format!("SELECT rowid>>4 entity_id FROM search_fts WHERE search_fts MATCH @match AND (rowid&15)={}",code(kind)))
        } else {
            let found = sq.hits(self.db, &["deal", contact])?;
            self.bind("dealsFound", found.get("deal"));
            self.bind("contactsFound", found.get(contact));
            ["dealsFound", "contactsFound"]
                .map(|k| format!("SELECT value entity_id FROM json_each(@{k})"))
        };
        let [deals, contacts] = hits;
        let visible = format!(
            "d.deleted_at IS NULL AND {} {}",
            self.policy.row_sql(Record::Deal, "d"),
            if tab == "mine" {
                "AND d.owner_id=@me"
            } else {
                ""
            }
        );
        let leads = tab != "mine" && self.policy.can(SECTION_INBOX);
        let lead = self.policy.row_sql(Record::Lead, "l");
        let mut places = BTreeSet::new();
        let mut peers = BTreeSet::new();
        for row in self.rows(&format!(
            "SELECT d.id place FROM ({deals}) h CROSS JOIN deals d ON d.id=h.entity_id
 WHERE {visible} AND contains_search(d.name,@wanted) LIMIT 500"
        ))? {
            places.insert(row["place"].as_i64().unwrap());
        }
        let other = if leads {
            format!(
                "OR EXISTS(SELECT 1 FROM inbox_leads l WHERE l.id=-t.place AND l.status='pending' AND {lead})"
            )
        } else {
            String::new()
        };
        let named=self.rows(&format!("WITH named AS MATERIALIZED (
 SELECT ct.id,ct.name FROM ({contacts}) h CROSS JOIN contacts ct ON ct.id=h.entity_id
 WHERE ct.deleted_at IS NULL AND {} AND contains_search(ct.name,@wanted) LIMIT 500)
 SELECT d.id place,n.name contact_name,NULL thread FROM named n
 CROSS JOIN deals d INDEXED BY idx_deals_contact_live ON d.contact_id=n.id WHERE {visible}
 UNION ALL SELECT d.id,n.name,NULL FROM named n
 CROSS JOIN deal_contacts dc INDEXED BY idx_deal_contacts_contact ON dc.contact_id=n.id
 CROSS JOIN deals d ON d.id=dc.deal_id WHERE d.contact_id IS NOT n.id AND {visible}
 UNION ALL SELECT t.place,n.name,t.conv_key FROM named n
 CROSS JOIN deal_communications c INDEXED BY idx_deal_communications_contact ON c.contact_id=n.id
 CROSS JOIN comms_chats t ON t.place=COALESCE(c.deal_id,-c.inbox_lead_id) AND t.conv_key=c.conv_key AND t.last_id=c.id
 WHERE EXISTS(SELECT 1 FROM deals d WHERE d.id=t.place AND {visible}) {other} LIMIT 500",self.policy.row_sql(Record::Contact,"ct")))?;
        let needle = Needle::new(&q);
        for row in self.policy.present_all(Kind::Deal, named)? {
            if !needle.contains(text(&row["contact_name"])) {
                continue;
            }
            let place = row["place"].as_i64().unwrap();
            if let Some(thread) = row["thread"].as_str().filter(|s| !s.is_empty()) {
                peers.insert((place, thread.to_owned()));
            } else {
                places.insert(place);
            }
        }
        let tokens = words(&sq.text).collect::<Vec<_>>();
        if leads && !tokens.is_empty() {
            self.bind(
                "prefix",
                tokens
                    .iter()
                    .map(|w| format!("\"{w}\"*"))
                    .collect::<Vec<_>>()
                    .join(" AND "),
            );
            let queries = tokens.into_iter().map(Needle::new).collect::<Vec<_>>();
            let rows=self.rows(&format!("SELECT -l.id place,l.title,l.contact_name,l.company_name FROM chat_leads_fts f
 CROSS JOIN inbox_leads l ON l.id=f.rowid WHERE chat_leads_fts MATCH @prefix AND l.status='pending' AND {lead} ORDER BY f.rowid DESC LIMIT 500"))?;
            for row in self.policy.present_all(Kind::Lead, rows)? {
                let name = ["title", "contact_name", "company_name"]
                    .map(|k| text(&row[k]))
                    .join(" ");
                if queries.iter().all(|n| n.contains(&name)) {
                    places.insert(row["place"].as_i64().unwrap());
                }
            }
            let rows = self.rows(&format!(
                "SELECT r.conv_key thread,r.contact_name FROM chat_rooms_fts f
 CROSS JOIN chat_rooms r ON r.id=f.rowid CROSS JOIN pipelines p ON p.id=r.pipeline_id
 WHERE chat_rooms_fts MATCH @prefix AND {} ORDER BY f.rowid DESC LIMIT 500",
                self.policy.row_sql(Record::Pipeline, "p")
            ))?;
            for row in self.policy.present_all(Kind::Lead, rows)? {
                if queries
                    .iter()
                    .all(|n| n.contains(text(&row["contact_name"])))
                {
                    peers.insert((0, text(&row["thread"]).to_owned()));
                }
            }
        }
        let mut out: Vec<_> = places.iter().map(|id| json!([id])).collect();
        out.extend(
            peers
                .into_iter()
                .filter(|(id, _)| !places.contains(id))
                .map(|(id, key)| json!([id, key])),
        );
        Ok(out)
    }
}
