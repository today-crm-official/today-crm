// Проверяем прежний и новый расчёт в одном снимке, с одним и тем же «сейчас».
// Цены разного масштаба и совпадающие даты делают порядок чтения наблюдаемым.
use super::*;

pub(super) fn fixture() -> Result<Connection> {
    let db = Connection::open_in_memory()?;
    db.execute_batch("
        CREATE TABLE users(id INTEGER PRIMARY KEY,name,disabled_at);
        INSERT INTO users VALUES(1,'Иван',NULL),(2,'Юрий',NULL),(3,'Олег',NULL),(4,'Бот',NULL),(5,'Архив',1);
        CREATE TABLE stages(id INTEGER PRIMARY KEY,pipeline_id INTEGER);
        INSERT INTO stages VALUES(1,1),(2,1),(3,2);
        CREATE TABLE deals(id INTEGER PRIMARY KEY,stage_id INTEGER,owner_id INTEGER,deleted_at,price REAL,
            created_at TEXT,updated_at TEXT,name TEXT,board_position REAL);
        CREATE INDEX idx_deals_board ON deals(stage_id,coalesce(board_position,-id),updated_at DESC,id DESC)
            WHERE deleted_at IS NULL;
        CREATE INDEX idx_deals_stage_live ON deals(stage_id,deleted_at,owner_id,price);
        CREATE INDEX idx_deals_stage ON deals(stage_id);
        WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<257)
        INSERT INTO deals SELECT i,1+i%3,1+i%2,CASE WHEN i%17=0 THEN 'x' END,
            CASE WHEN i=7 THEN 1e16 ELSE 0.1*(i%13) END,'2026-11-24 07:00:00',
            '2026-11-24 08:00:00','Сделка '||i,CASE WHEN i%4=0 THEN i%5 END FROM n;
        CREATE TABLE deal_stage_history(id INTEGER PRIMARY KEY,deal_id,to_stage_id,from_stage_id,user_id,created_at);
        CREATE INDEX idx_stage_history_deal ON deal_stage_history(deal_id,id);
        INSERT INTO deal_stage_history SELECT id,id,stage_id,1,1,updated_at FROM deals;
        CREATE TABLE deal_communications(id INTEGER PRIMARY KEY,deal_id,user_id,direction,created_at);
        CREATE INDEX idx_deal_communications ON deal_communications(deal_id,created_at);
        INSERT INTO deal_communications SELECT 300-id,id,2,'outgoing',created_at FROM deals;
        CREATE TABLE notes(deal_id,user_id,created_at);
        CREATE INDEX idx_notes_deal ON notes(deal_id,user_id);
        INSERT INTO notes SELECT id,owner_id,created_at FROM deals WHERE id%7=0;
        CREATE TABLE contacts(id INTEGER PRIMARY KEY,deleted_at);
        CREATE TABLE companies(id INTEGER PRIMARY KEY,deleted_at);
        INSERT INTO contacts VALUES(1,'x');
        INSERT INTO companies VALUES(1,NULL);
        CREATE TABLE tasks(id INTEGER PRIMARY KEY,deal_id,owner_id INTEGER,task_type,due_at TEXT,
            created_at TEXT,completed_at TEXT,deleted_at,contact_id,company_id);
        CREATE INDEX idx_tasks_owner_live ON tasks(owner_id,deleted_at,completed_at);
        CREATE INDEX idx_tasks_deal ON tasks(deal_id,completed_at);
        INSERT INTO tasks SELECT id,CASE WHEN id%11!=0 THEN id END,owner_id,'пинг',
            CASE id%4 WHEN 0 THEN '2026-11-24T11:00:00Z' WHEN 1 THEN '2026-11-24T01:00:00Z'
                WHEN 2 THEN '2026-11-25T01:00:00Z' END,created_at,
            CASE id%5 WHEN 0 THEN '2026-11-24T10:00:00Z' WHEN 1 THEN '2026-11-20T11:00:00Z' END,
            CASE WHEN id%13=0 THEN 'x' END,CASE WHEN id%3=1 THEN 1 END,1 FROM deals;
        CREATE TABLE activity(id INTEGER PRIMARY KEY,user_id INTEGER,deal_id INTEGER,event,created_at TEXT);
        CREATE INDEX idx_activity_user ON activity(user_id,created_at);
    ")?;
    Ok(db)
}

pub(super) fn context(drill: &str, all: bool) -> Context<'_> {
    let from = date("2026-11-24").unwrap();
    let stages = [(1, 1, "active"), (2, 1, "won"), (3, 2, "active")]
        .into_iter()
        .filter(|&(_, pid, _)| all || pid == 1)
        .map(|(id, pid, kind)| {
            (
                id,
                Stage {
                    id,
                    pid,
                    name: kind.into(),
                    kind: kind.into(),
                    color: String::new(),
                    order: id,
                    role: "first_touch".into(),
                },
            )
        })
        .collect();
    Context {
        from,
        to: from + DAY,
        now: from + DAY / 2,
        days: 1,
        work: [true; 7],
        hours: (0, 1440),
        bounds: ReportBounds {
            pipeline_ids: if all { vec![1, 2] } else { vec![1] },
            owner_ids: vec![],
            people: None,
            all_pipelines: all,
        },
        settings: json!({}),
        abandon: 7.,
        all: true,
        tab: "compare",
        drill,
        lang: "ru",
        stages,
        pipes: BTreeMap::new(),
        users: HashMap::from([(1, "Иван".into()), (2, "Юрий".into())]),
        service: HashSet::from([4]),
        outbound: HashSet::new(),
        first: HashMap::from([(1, 1), (2, 3)]),
        late: HashMap::new(),
    }
}

pub(super) fn bytes(answer: Answer) -> Vec<u8> {
    let Ok(payload) = answer else {
        panic!("Расчёт отклонён")
    };
    let mut out = vec![];
    payload.send(&mut out, false).unwrap();
    out
}
