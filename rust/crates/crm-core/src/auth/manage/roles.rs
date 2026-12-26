use super::*;
use crate::access::Scope;

#[derive(Clone, Copy)]
pub(crate) enum Edit {
    Create,
    Update(i64),
    Remove(i64, Option<i64>),
}
pub(super) struct Saved {
    pub name: String,
    pub role: Role,
    builtin: Option<String>,
}
impl Saved {
    fn view(&self) -> Value {
        let r = &self.role;
        let pipeline = if r.all_pipelines { "all" } else { "assigned" };
        json!({
            "id":r.id, "name":self.name, "kind":r.kind, "builtin":self.builtin,
            "rights":r.rights(), "deal_scope":r.deals, "pipeline_scope":pipeline
        })
    }
}
fn deals(r: &Role) -> &'static str {
    match r.deals {
        Scope::All => "все",
        Scope::Own => "свои",
        Scope::Group => "отдела",
    }
}
fn pipes(r: &Role) -> &'static str {
    if r.all_pipelines {
        "все"
    } else {
        "назначенные"
    }
}
fn kind(r: &Role) -> &'static str {
    if r.guest() {
        "гостевая"
    } else {
        "обычная"
    }
}
fn title(r: Right) -> &'static str {
    RIGHTS.iter().find(|e| e.code == r).unwrap().title
}
fn diff(old: &Saved, name: &str, r: &Role) -> String {
    let mut out = vec![];
    let before = &old.role;
    if name != old.name {
        out.push(format!("название → «{name}»"))
    }
    if before.kind != r.kind {
        out.push(format!("вид: {} → {}", kind(before), kind(r)))
    }
    for (a, b, sign) in [(r, before, "+"), (before, r, "−")] {
        for &right in a.rights() {
            if !b.rights().contains(&right) {
                out.push(format!("{sign} {}", title(right)))
            }
        }
    }
    if before.deals != r.deals {
        out.push(format!("видимость: {} → {}", deals(before), deals(r)))
    }
    if before.all_pipelines != r.all_pipelines {
        out.push(format!("воронки: {} → {}", pipes(before), pipes(r)))
    }
    out.join(", ")
}
impl Request<'_> {
    pub(super) fn saved(&self, id: i64) -> Result<Option<Saved>> {
        let sql = "SELECT name,builtin,kind,rights_json,deal_scope,pipeline_scope
                 FROM roles WHERE id=?";
        self.db
            .query_row(sql, [id], |row| {
                let s = |i: usize| row.get::<_, String>(i);
                Ok(Saved {
                    name: s(0)?,
                    builtin: row.get(1)?,
                    role: Role::from_row(id, &s(2)?, &s(3)?, &s(4)?, &s(5)?),
                })
            })
            .optional()
    }
    fn active_links(&self, id: i64) -> Result<bool> {
        let sql = "SELECT 1 FROM invites WHERE role_id=? AND accepted_at IS NULL
                 AND revoked_at IS NULL AND expires_at>unixepoch()";
        self.db.prepare(sql)?.exists([id])
    }
    pub(super) fn role(&self, p: &Policy<'_>, edit: Edit) -> Result<JsonResponse> {
        let b = self.body;
        let id = match edit {
            Edit::Create => None,
            Edit::Update(n) | Edit::Remove(n, _) => Some(n),
        };
        let old = if let Some(id) = id {
            let Some(old) = self.saved(id)? else {
                return Ok(error(404, "Роль не найдена"));
            };
            if !p.may_change_role(&old.role) {
                return Ok(forbidden());
            }
            if let Edit::Remove(_, target) = edit {
                return self.remove_role(p, old, target);
            }
            Some(old)
        } else {
            None
        };
        let source = if old.is_none() && b.get("copy_of").is_some() {
            let Some(s) = self.saved(int(&b["copy_of"]).unwrap_or_default())? else {
                return Ok(error(400, "Роль для копии не найдена"));
            };
            Some(s)
        } else {
            None
        };
        let mut base = if let Some(o) = &old {
            o.view()
        } else if let Some(s) = &source {
            let mut view = s.view();
            view["name"] = json!(format!("{} (копия)", s.name));
            if s.role.owner() {
                view["kind"] = json!("staff")
            }
            view
        } else {
            json!({"kind":"staff","rights":[],"deal_scope":"own","pipeline_scope":"all"})
        };
        for k in ["name", "kind", "rights", "deal_scope", "pipeline_scope"] {
            if let Some(v) = b.get(k) {
                base[k] = v.clone()
            }
        }
        let name = text(&base["name"]);
        if !valid(name, 80) {
            return Ok(error(400, "Укажите название роли до 80 знаков"));
        }
        if self
            .db
            .prepare("SELECT 1 FROM roles WHERE ru_lower(name)=ru_lower(?) AND id IS NOT ?")?
            .exists((name, id))?
        {
            return Ok(error(400, "Роль с таким названием уже есть"));
        }
        let Some(k @ ("guest" | "staff")) = base["kind"].as_str() else {
            return Ok(error(400, "Проверьте вид роли"));
        };
        let Some(rights) = base["rights"]
            .as_array()
            .filter(|a| a.iter().all(Value::is_string))
        else {
            return Ok(error(400, "Проверьте права роли"));
        };
        // В Node результат find проверяется по истинности. Если первая неизвестная
        // строка пуста, её отбрасывает фильтр каталога при сохранении роли.
        if let Some(code) = rights
            .iter()
            .filter_map(Value::as_str)
            .find(|v| Right::parse(v).is_err())
            && !code.is_empty()
        {
            return Ok(error(400, &format!("Неизвестное право: {code}")));
        }
        if k == "guest"
            && let Some(v) = rights
                .iter()
                .find(|v| !RIGHTS.iter().any(|e| e.guest && *v == e.code.code()))
            && v != ""
        {
            return Ok(error(
                400,
                &format!("Гостевой роли нельзя: {}", v.as_str().unwrap()),
            ));
        }
        let Some(d @ ("own" | "all" | "group")) = base["deal_scope"].as_str() else {
            return Ok(error(400, "Проверьте видимость сделок"));
        };
        let Some(q @ ("assigned" | "all")) = base["pipeline_scope"].as_str() else {
            return Ok(error(400, "Проверьте воронки роли"));
        };
        let r = Role::for_save(id.unwrap_or_default(), k, rights, d, q);
        if r.scope_conflict() {
            return Ok(error(400, CONFLICT));
        }
        if old
            .as_ref()
            .is_some_and(|o| o.builtin.is_some() && o.role.kind != k)
        {
            return Ok(error(400, "У встроенной роли вид не меняется"));
        }
        if !p.role_within(&r) {
            return Ok(forbidden());
        }
        let codes = json!(r.rights()).to_string();
        let (d, q) = if r.guest() {
            ("all", "assigned")
        } else {
            (d, q)
        };
        let (id, status) = if let Some(old) = old {
            let id = old.role.id;
            if old.role.guest() != r.guest()
                && (self
                    .db
                    .prepare("SELECT 1 FROM users WHERE role_id=?")?
                    .exists([id])?
                    || self.active_links(id)?)
            {
                return Ok(error(400, GUEST_CHANGE));
            }
            let sql = "UPDATE roles
                     SET name=?,kind=?,rights_json=?,deal_scope=?,pipeline_scope=?,updated_at=?
                     WHERE id=?";
            self.db
                .execute(sql, params![name, k, codes, d, q, ms(), id])?;
            let change = diff(&old, name, &r);
            if !change.is_empty() {
                self.event(
                    "role",
                    id,
                    name,
                    p.me(),
                    &format!("Роль «{}»: {change}", old.name),
                )?
            }
            (id, 200)
        } else {
            // Не отдаём новой роли историю последней удалённой.
            let sql = "SELECT 1+max(coalesce((SELECT max(id)
                     FROM roles),0),coalesce((SELECT max(target_id) FROM access_activity
                     WHERE target_type='role'),0))";
            let id: i64 = self.db.query_row(sql, [], |row| row.get(0))?;
            let sql = "INSERT INTO roles(id,name,kind,builtin,rights_json,
                                       deal_scope,pipeline_scope,updated_at)
                     VALUES(?,?,?,NULL,?,?,?,?)";
            self.db
                .execute(sql, params![id, name, k, codes, d, q, ms()])?;
            let action = source.map_or_else(
                || "создана".into(),
                |s| format!("скопирована из «{}»", s.name),
            );
            let titles = if r.rights().is_empty() {
                "нет".into()
            } else {
                r.rights()
                    .iter()
                    .copied()
                    .map(title)
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            self.event(
                "role",
                id,
                name,
                p.me(),
                &format!(
                    "Роль «{name}» {action}; права: {titles}; видимость: {}; воронки: {}",
                    deals(&r),
                    pipes(&r)
                ),
            )?;
            (id, 201)
        };
        let mut out = self
            .saved(id)?
            .ok_or(rusqlite::Error::QueryReturnedNoRows)?
            .view();
        let sql = "SELECT COUNT(*) FROM users WHERE role_id=? AND disabled_at IS NULL
                 AND (access_until IS NULL OR access_until>unixepoch())";
        out["users"] = json!(self.db.query_row(sql, [id], |r| r.get::<_, i64>(0))?);
        Ok(JsonResponse::new(status, out.to_string()))
    }
    fn remove_role(&self, p: &Policy<'_>, old: Saved, target: Option<i64>) -> Result<JsonResponse> {
        let id = old.role.id;
        let name = &old.name;
        if old.builtin.is_some() {
            return Ok(error(409, "Встроенную роль нельзя удалить"));
        }
        if self.active_links(id)? {
            return Ok(error(
                409,
                "На роль есть действующие приглашения: отзовите их",
            ));
        }
        let count: i64 =
            self.db
                .query_row("SELECT COUNT(*) FROM users WHERE role_id=?", [id], |r| {
                    r.get(0)
                })?;
        let mut msg = format!("Роль «{name}» удалена");
        if let Some(to) = target {
            let Some(t) = self.saved(to)?.filter(|_| to != id) else {
                return Ok(error(400, "Выберите другую роль для сотрудников"));
            };
            if !t.role.may_replace(&old.role) {
                return Ok(error(
                    400,
                    if old.role.guest() != t.role.guest() {
                        GUEST_CHANGE
                    } else {
                        CONFLICT
                    },
                ));
            }
            if !p.may_assign_role(&t.role) || !p.may_move_role_holders(id)? {
                return Ok(forbidden());
            }
            if count > 0 {
                let target = t.name;
                let rows = self
                    .db
                    .prepare("SELECT id,name FROM users WHERE role_id=? ORDER BY id")?
                    .query_map([id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
                    .collect::<Result<Vec<_>>>()?;
                self.db
                    .execute("UPDATE users SET role_id=? WHERE role_id=?", (to, id))?;
                for (uid, who) in rows {
                    self.journal(
                        uid,
                        &who,
                        p.me(),
                        &format!("роль «{name}» → «{target}» (роль «{name}» удалена)"),
                    )?
                }
                msg.push_str(&format!(", сотрудники переведены на «{target}»: {count}"));
            }
        } else if count > 0 {
            return Ok(error(
                409,
                &format!("На роли сотрудников: {count}. Выберите роль, на которую их перевести"),
            ));
        }
        self.db
            .execute("DELETE FROM invites WHERE role_id=?", [id])?;
        self.db.execute("DELETE FROM roles WHERE id=?", [id])?;
        self.event("role", id, name, p.me(), &msg)?;
        Ok(ok(json!({"ok":true,"moved":count})))
    }
}
