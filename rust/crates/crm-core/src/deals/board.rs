use super::{query::Query, rows::bind, *};
use std::collections::HashMap;
#[derive(Serialize)]
struct Stage {
    id: i64,
    pipeline_id: i64,
    count: i64,
    amount: f64,
    items: Vec<Value>,
}
#[derive(Default, Serialize)]
pub(super) struct Board {
    count: i64,
    amount: f64,
    pipelines: Vec<i64>,
    stages: Vec<Stage>,
}

impl Board {
    pub(super) fn wide(&self) -> bool {
        self.stages
            .iter()
            .map(|stage| stage.items.len())
            .sum::<usize>()
            >= crate::response::WIDE_ROWS
    }
}

pub(super) fn load(db: &Connection, p: &Policy<'_>, q: Query) -> Result<Board> {
    // CROSS JOIN удерживает внешний цикл по этапам, LIMIT использует индекс порядка доски.
    let mut groups = db.prepare_cached(&format!(
        "SELECT d.stage_id,s.pipeline_id,COUNT(*),COALESCE(SUM(d.price),0)
        FROM pipelines p JOIN stages s ON s.pipeline_id=p.id CROSS JOIN deals d ON d.stage_id=s.id
        WHERE {} GROUP BY d.stage_id",
        q.conditions
    ))?;
    let mut board = Board::default();
    q.apply(p, &mut groups)?;
    let mut rows = groups.raw_query();
    while let Some(row) = rows.next()? {
        let stage = Stage {
            id: row.get(0)?,
            pipeline_id: row.get(1)?,
            count: row.get(2)?,
            amount: row.get(3)?,
            items: vec![],
        };
        board.count += stage.count;
        board.amount += stage.amount;
        if !board.pipelines.contains(&stage.pipeline_id) {
            board.pipelines.push(stage.pipeline_id);
        }
        board.stages.push(stage);
    }
    if q.per == 0 || board.stages.is_empty() {
        return Ok(board);
    }
    let mut first = db.prepare_cached(&format!(
        "SELECT d.id FROM deals d JOIN stages s ON s.id=d.stage_id JOIN pipelines p ON p.id=s.pipeline_id
        {} WHERE {} AND d.stage_id=@boardStage ORDER BY {} LIMIT @per",
        q.joins,q.conditions, q.order,
    ))?;
    q.apply(p, &mut first)?;
    bind(&mut first, "@per", q.per)?;
    let mut ids = Vec::new();
    for stage in &board.stages {
        bind(&mut first, "@boardStage", stage.id)?;
        let mut rows = first.raw_query();
        while let Some(row) = rows.next()? {
            ids.push(row.get::<_, i64>(0)?);
        }
    }
    let mut stages: HashMap<_, _> = board.stages.iter_mut().map(|s| (s.id, s)).collect();
    for card in rows::page(db, p, &ids, q.searching)? {
        if let Some(stage) = card["stage_id"].as_i64().and_then(|id| stages.get_mut(&id)) {
            stage.items.push(card);
        }
    }
    Ok(board)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{auth::Principal, sql};

    fn fixture() -> Result<Connection> {
        let db = Connection::open_in_memory()?;
        sql::register(&db, sql::Mode::Main)?;
        let schema: HashMap<String, String> =
            serde_json::from_str(include_str!("../../../crm-core/fixtures/schema.json")).unwrap();
        for table in [
            "deals",
            "stages",
            "pipelines",
            "users",
            "contacts",
            "companies",
            "deal_contacts",
            "custom_field_values",
            "custom_fields",
            "deal_communications",
            "tasks",
        ] {
            db.execute_batch(&format!("CREATE TABLE {table} ({})", schema[table]))?;
        }
        db.execute_batch("CREATE INDEX idx_deal_communications_unseen ON deal_communications(deal_id);
        INSERT INTO stages(id,pipeline_id,name) VALUES(1,1,'Этап');
        INSERT INTO pipelines(id,name) VALUES(1,'Воронка');
        INSERT INTO users(id,name) VALUES(1,'Анна'),(2,'Борис');
        INSERT INTO companies(id,name) VALUES(1,'Яма'),(2,'Бор');
        INSERT INTO contacts(id,name) VALUES(1,'Анна'),(2,'Борис');
        INSERT INTO deals(id,price,stage_id,owner_id,company_id,contact_id,updated_at,board_position)
        VALUES(1,3,1,1,1,1,'2026-01-01',1),(2,5,1,2,2,2,'2026-01-02',2);
        PRAGMA query_only=ON;")?;
        Ok(db)
    }

    #[test]
    fn list_pages() -> Result<()> {
        let db = fixture()?;
        let p = Policy::load(&db, &Principal::Integration { key_id: 1 })?.unwrap();
        for (page, id, next) in [
            ("limit=1", 2, Some("1")),
            ("limit=1&offset=1", 1, None),
            ("order=board&limit=-5", 1, Some("1")),
        ] {
            let q = test_query(&db, &format!("pipeline_id=1&{page}"), &p, &Handler::List)?.unwrap();
            let response = list::load(&db, &p, q)?;
            assert_eq!(response.headers["x-total-count"], "2");
            assert_eq!(
                response.headers.get("x-next-offset").map(String::as_str),
                next
            );
            let items: Vec<Value> = serde_json::from_str(&response.body).unwrap();
            assert_eq!(items.len(), 1);
            assert_eq!(items[0]["id"], id);
        }
        Ok(())
    }

    fn check(key: &str, expected: [i64; 2]) -> Result<()> {
        let db = fixture()?;
        let p = Policy::load(&db, &Principal::Integration { key_id: 1 })?.unwrap();
        let q = test_query(
            &db,
            &format!("pipeline_id=1&sort={key}"),
            &p,
            &Handler::Board,
        )?
        .unwrap();
        let b = load(&db, &p, q)?;
        assert_eq!(
            b.stages[0]
                .items
                .iter()
                .map(|r| r["id"].as_i64().unwrap())
                .collect::<Vec<_>>(),
            expected
        );
        Ok(())
    }
    #[test]
    fn owner() -> Result<()> {
        check("owner", [1, 2])
    }
    #[test]
    fn contact() -> Result<()> {
        check("contact", [1, 2])
    }
    #[test]
    fn company() -> Result<()> {
        check("company", [2, 1])
    }
    // Внутри этапа имена этапа и воронки одинаковы. Равенство решает updated_at, не позиция.
    #[test]
    fn stage() -> Result<()> {
        check("stage", [2, 1])
    }
    #[test]
    fn pipeline() -> Result<()> {
        check("pipeline", [2, 1])
    }
}
