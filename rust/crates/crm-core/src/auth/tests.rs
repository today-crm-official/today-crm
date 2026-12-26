use super::*;

fn fixture() -> Result<Connection> {
    let db = Connection::open_in_memory()?;
    db.execute_batch("CREATE TABLE users(id,name,email,role_id,group_id,lang,theme,skin,ping_days,access_until,disabled_at);
        CREATE TABLE roles(id,name,kind,rights_json,deal_scope,pipeline_scope);
        CREATE TABLE user_pipelines(user_id,pipeline_id);
        CREATE TABLE sessions(user_id,token_hash,expires_at);
        CREATE TABLE api_keys(id,user_id,token_hash,kind,scopes_json,revoked_at);
        INSERT INTO users VALUES (1,'Имя','a@example.test',2,3,'ru','','',3,NULL,NULL);
        INSERT INTO roles VALUES (2,'Роль','staff','[]','group','assigned');
        INSERT INTO user_pipelines VALUES (1,9),(1,4);
        INSERT INTO sessions VALUES (1,'hash',2001);")?;
    Ok(db)
}

#[test]
fn strict_expiry_and_missing_role() -> Result<()> {
    let db = fixture()?;
    let active = |ms| user::read(&db, Credential::Session("hash"), ms).map(|u| u.is_some());
    assert!(active(2000)?);
    assert!(!active(2001)?);
    db.execute_batch("UPDATE users SET access_until=2")?;
    assert!(active(1999)?);
    assert!(!active(2000)?);
    db.execute_batch("DELETE FROM roles")?;
    assert!(!active(1999)?);
    Ok(())
}

#[test]
fn key_follows_current_rights_and_revocation() -> Result<()> {
    let db = fixture()?;
    let token = format!("tcrm_{}", "a".repeat(43));
    db.execute(
        "INSERT INTO api_keys VALUES (7,1,?,'personal','[]',NULL)",
        [hash(&token)],
    )?;
    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        format!("Bearer {token}").parse().unwrap(),
    );
    let ask = || authenticate(&db, &headers, "/api/me", "::1", Route::SignedIn);
    let sleeping = ask()?;
    assert_eq!(sleeping.rate.unwrap().bucket, "u:1");
    assert_eq!(sleeping.outcome.unwrap_err().status, 401);
    db.execute(
        "UPDATE roles SET rights_json=?",
        [r#"["api.personal","unknown","see.notes","see.notes"]"#],
    )?;
    let Principal::Employee {
        user,
        via: Some(Via::Api),
        key_id: Some(7),
    } = ask()?.outcome.unwrap()
    else {
        panic!()
    };
    assert_eq!(user.rights, ["see.notes", "api.personal"]);
    assert_eq!(user.pipeline_ids, Some(vec![4, 9]));
    db.execute_batch("UPDATE roles SET rights_json='broken'")?;
    assert_eq!(ask()?.outcome.unwrap_err().status, 401);
    db.execute_batch("UPDATE api_keys SET revoked_at=1")?;
    assert_eq!(ask()?.rate.unwrap().bucket, "ip:::1");
    Ok(())
}

#[test]
fn cookie_for_rate_is_not_cookie_for_login() {
    let mut headers = HeaderMap::new();
    headers.append(
        header::COOKIE,
        "opencrm_session=first; today_session=old".parse().unwrap(),
    );
    headers.append(
        header::COOKIE,
        "today%5Fsession=n%3D1; today_session=".parse().unwrap(),
    );
    let cookie = headers::cookies(&headers);
    assert_eq!(headers::session(&cookie).unwrap().as_deref(), Some("n=1"));
    assert_eq!(
        headers::rate("/api/mcp/", "::1", &cookie, false, None).bucket,
        "mcp:s:first"
    );
    assert!(headers::session("today_session=%C0%80").is_err());
}

#[test]
fn job_does_not_inherit_reused_session_id() -> Result<()> {
    let db = fixture()?;
    let token = "example-session-not-for-login";
    db.execute(
        "UPDATE sessions SET token_hash=?, expires_at=4102444800000",
        [hash(token)],
    )?;
    let mut h = HeaderMap::new();
    h.insert(
        header::COOKIE,
        format!("opencrm_session={token}").parse().unwrap(),
    );
    let rate = browser_rate(&h, "/api/reports", "192.0.2.1").unwrap();
    assert_eq!(rate.client, format!("s:{}", hash(&format!("s:{token}"))));
    assert!(!rate.client.contains(token) && !rate.client.contains(&hash(token)));
    assert_eq!(rate.bucket, rate.client);
    let access = JobAccess::lookup(&db, &h)?;
    let wire = serde_json::to_string(&access).unwrap();
    assert!(!wire.contains(token) && !wire.contains(&hash(token)));
    assert!(access.check(&db, Route::SignedIn)?.is_ok());
    db.execute_batch("DELETE FROM sessions; INSERT INTO sessions(rowid,user_id,token_hash,expires_at) VALUES (1,1,'other',4102444800000)")?;
    assert_eq!(access.check(&db, Route::SignedIn)?.unwrap_err().status, 401);
    Ok(())
}

#[test]
fn job_rechecks_key_after_queue() -> Result<()> {
    let db = fixture()?;
    let token = format!("tcrm_{}", "b".repeat(43));
    let mut h = HeaderMap::new();
    h.insert(
        header::AUTHORIZATION,
        format!("Bearer {token}").parse().unwrap(),
    );
    db.execute(
        "INSERT INTO api_keys VALUES (1,1,?,'mcp','[]',NULL)",
        [hash(&token)],
    )?;
    db.execute("UPDATE roles SET rights_json='[\"api.mcp\"]'", [])?;
    let access = JobAccess::lookup(&db, &h)?;
    let wire = serde_json::to_string(&access).unwrap();
    assert!(!wire.contains(&token) && !wire.contains(&hash(&token)));
    assert!(access.check(&db, Route::SignedIn)?.is_ok());
    db.execute("UPDATE roles SET rights_json='[]'", [])?;
    assert_eq!(access.check(&db, Route::SignedIn)?.unwrap_err().status, 401);
    db.execute("UPDATE roles SET rights_json='[\"api.mcp\"]'", [])?;
    db.execute("UPDATE api_keys SET revoked_at=CURRENT_TIMESTAMP", [])?;
    assert_eq!(access.check(&db, Route::SignedIn)?.unwrap_err().status, 401);
    Ok(())
}
