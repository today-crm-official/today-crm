use super::*;
use rusqlite::{Statement, types::Value as Param};

// Имена параметров фильтров отделены от @me, @team и @scopePipes политики.
// Каждый запрос использует лишь часть параметров одного экрана.
pub(super) struct Read<'a> {
    pub db: &'a Connection,
    pub policy: &'a Policy<'a>,
    params: HashMap<&'static str, Param>,
}
impl<'a> Read<'a> {
    pub fn new(db: &'a Connection, policy: &'a Policy<'a>) -> Self {
        Self {
            db,
            policy,
            params: HashMap::new(),
        }
    }
    pub fn bind(&mut self, key: &'static str, value: impl Into<Param>) {
        self.params.insert(key, value.into());
    }
    pub fn stmt(&self, sql: &str) -> Result<Statement<'a>> {
        #[cfg(test)]
        crate::heavy::plan(self.db, sql)?;
        let mut stmt = self.db.prepare(sql)?;
        self.policy.bind(&mut stmt)?;
        for (&name, v) in &self.params {
            if let Some(i) = stmt.parameter_index(name)? {
                stmt.raw_bind_parameter(i, v)?;
            }
        }
        Ok(stmt)
    }
}
