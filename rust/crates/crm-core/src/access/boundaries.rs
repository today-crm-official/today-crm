use super::{present::Kind, *};
use serde_json::json;

fn policy(db: &Connection) -> Policy<'_> {
    Policy {
        db,
        me: 7,
        role: Role::from_row(
            3,
            "staff",
            r#"["see.notes","see.files","settings.users","reports.control","section.inbox"]"#,
            "all",
            "assigned",
        ),
        scope: Scope::All,
        group: None,
        source: Source::Browser,
        team: vec![],
        pipes: Some(vec![2]),
        hidden: vec![],
    }
}
#[test]
fn promotion_and_history() -> Result<()> {
    let db = Connection::open_in_memory()?;
    let p = policy(&db);
    let guest = Role::from_row(4, "guest", r#"["see.notes"]"#, "own", "all");
    let wider = Role::from_row(5, "staff", "[]", "own", "all");
    let owner = Role::from_row(1, "owner", "[]", "all", "all");
    assert!(!p.may_change_role(&p.role));
    assert!(!p.may_assign_role(&owner));
    assert!(!p.may_assign_role(&wider));
    assert!(p.may_invite_guest(&guest, &[2]));
    assert!(!p.may_invite_guest(&guest, &[]));
    assert!(!p.may_invite_guest(&guest, &[2, 3]));
    assert!(!p.see_invite(&[3]));
    assert!(!p.may_read_access_history("role", 1)?);
    assert_eq!(
        present::mask_pipelines(
            "Коля: воронки: + Одна, две, − Три",
            Some(&["Одна, две".into()])
        ),
        "Коля: воронки: + Одна, две, − скрытая воронка"
    );
    assert!(p.may_drill("ctl.7.overdue"));
    assert!(!p.may_drill("m.all.leads"));
    assert!(p.may_read_report_list("control"));
    assert!(!p.may_read_report_list("reason"));
    assert!(!p.may_read_report_list("unknown"));
    assert!(!p.may_reschedule_task(Some(8)));
    assert!(p.may_reschedule_task(Some(7)));
    Ok(())
}
#[test]
fn attachments_mail_and_hidden_peer() -> Result<()> {
    let db = Connection::open_in_memory()?;
    let p = policy(&db);
    let raw = json!({"kind":"email","integration_id":1,"peer":"nick","conv_key":"thread",
        "recording_url":"private","thread_key":"private","external_files_json":r#"[{"url":"private","size":15,"mime":"image/png","name":"123456789"}]"#,
        "meta_json":r#"{"from":{"name":"А","address":"a@example.test"},"id":"private"}"#});
    let row = p.present(Kind::Communication, raw.clone())?;
    assert_eq!(
        row,
        json!({"kind":"email","integration_id":1,"peer":"скрыто","thread":"thread","has_recording":true,
        "external_files":[{"n":0,"size":15,"mime":"image/png","name":"скрыто"}],
        "mail":{"from":{"name":"А","address":"скрыто"},"cc":[],"to":[]}})
    );
    let full = Policy::load(&db, &Principal::Integration { key_id: 1 })?.unwrap();
    let shown = full.present_all(Kind::Communication, vec![raw])?;
    assert!(!json!(shown).to_string().contains("private"));
    assert_eq!(shown[0]["mail"]["from"]["address"], "a@example.test");
    assert!(!p.may_use_mailbox(true, None));
    assert!(!p.may_use_mailbox(true, Some(5)));
    assert!(p.may_use_mailbox(true, Some(7)));
    assert!(p.may_use_mailbox(false, None));
    assert!(!p.see_media(Media::Recording, Some(1), None)?);
    assert_eq!(
        p.present(
            Kind::Journal,
            json!({"event":"Поле «ТЕЛЕГРАМ»: — → @test","entity_name":"12345678"})
        )?,
        json!({"event":"Поле «ТЕЛЕГРАМ» изменено","entity_name":"скрыто"})
    );
    Ok(())
}
#[test]
fn guest_ownership_and_hidden_links() -> Result<()> {
    let db = Connection::open_in_memory()?;
    db.execute_batch(
        "CREATE TABLE tasks(id,owner_id,deal_id,contact_id,company_id,deleted_at);
        CREATE TABLE deals(id,owner_id,contact_id,company_id,stage_id,deleted_at);
        CREATE TABLE companies(id,owner_id,deleted_at);
        CREATE TABLE contacts(id,owner_id,deleted_at);
        CREATE TABLE deal_contacts(deal_id,contact_id);
        CREATE INDEX idx_deals_contact_live ON deals(contact_id);
        CREATE INDEX idx_deals_company_live ON deals(company_id);
        CREATE INDEX idx_deal_contacts_contact ON deal_contacts(contact_id);
        CREATE TABLE stages(id,pipeline_id);
        CREATE TABLE pipelines(id);
        CREATE TABLE inbox_leads(id,pipeline_id,status,resolved_by);
        CREATE TABLE messenger_senders(integration_id,user_id);
        INSERT INTO messenger_senders VALUES(2,8);
        INSERT INTO pipelines VALUES(2),(3);
        INSERT INTO stages VALUES(1,2),(2,3);
        INSERT INTO deals VALUES(9,8,1,NULL,2,NULL),(10,7,NULL,NULL,1,1),(11,8,NULL,NULL,1,NULL);
        INSERT INTO tasks VALUES(1,7,9,1,NULL,NULL),(2,8,11,NULL,NULL,NULL);
        INSERT INTO contacts VALUES(1,7,NULL),(2,8,NULL);
        INSERT INTO deal_contacts VALUES(11,2);
        INSERT INTO inbox_leads VALUES(8,2,'pending',NULL);
        PRAGMA query_only=ON;",
    )?;
    let mut p = policy(&db);
    assert!(!p.may_use_messenger(2)?);
    assert!(p.may_use_messenger(3)?);
    assert!(p.visible(Record::Task, 1, Trash::Live)?);
    assert!(!p.see_tasks(&[1])?);
    assert!(p.see_tasks(&[2, 999])?);
    assert!(p.see_tasks(&[])?);
    assert!(!p.see_tasks(&[-1])?);
    assert!(!p.visible(Record::Deal, 10, Trash::Live)?);
    assert!(p.visible(Record::Deal, 10, Trash::Only)?);
    assert!(p.hidden_pipeline(3)?);
    assert_eq!(
        p.comms_event(json!({"deal_id":9,"inbox_lead_id":8}))?,
        Some(json!({"deal_id":null,"inbox_lead_id":8}))
    );
    p.role = Role::from_row(9, "guest", r#"["see.notes"]"#, "all", "assigned");
    assert!(!p.visible(Record::Task, 1, Trash::Live)?);
    assert_eq!(p.seen_ids(Record::Contact, &[1, 2, 2, -1])?, [2]);
    assert_eq!(p.visible_entity_ids(Record::Contact)?, Some(vec![2]));
    assert_eq!(p.seen_ids(Record::Task, &[1, 2])?, [2]);
    Ok(())
}
#[test]
#[should_panic(expected = "Неверный псевдоним")]
fn invalid_alias() {
    let db = Connection::open_in_memory().unwrap();
    policy(&db).row_sql(Record::Deal, "d; DROP TABLE deals");
}
// Набор людей отдела пуст (сотрудника уже нет в базе): «никого» нельзя прочитать как «без отбора».
#[test]
fn empty_department_sees_nothing() -> Result<()> {
    let db = Connection::open_in_memory()?;
    db.execute_batch(
        "CREATE TABLE journal(entity_type TEXT,entity_id INTEGER,user_id INTEGER);
         INSERT INTO journal VALUES('deal',1,7),('deal',1,8);
         CREATE TABLE deals(id INTEGER PRIMARY KEY,owner_id INTEGER,stage_id INTEGER);
         CREATE TABLE stages(id INTEGER PRIMARY KEY,pipeline_id INTEGER);",
    )?;
    let mut p = policy(&db);
    (p.scope, p.pipes) = (Scope::Group, None);
    assert_eq!(p.people(), Some(&[][..]));
    assert!(!p.may_view_person(7));
    assert!(p.narrow_people(&[]).is_empty());
    assert!(p.narrow_people(&[7, 8]).is_empty());
    assert!(p.report_bounds(&[2], &[])?.is_none());
    assert!(p.report_bounds(&[2], &[7, 8])?.is_none());
    let mut stmt = db.prepare(&format!(
        "SELECT 1 FROM journal j WHERE j.entity_type='deal' AND {}",
        p.owner_sql("j.user_id").unwrap()
    ))?;
    p.bind(&mut stmt)?;
    assert!(stmt.raw_query().next()?.is_none());
    Ok(())
}
