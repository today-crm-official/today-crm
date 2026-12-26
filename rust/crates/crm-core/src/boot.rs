//! Общий снимок для права, видимости справочника и его содержимого.
mod fields;
mod people;
mod pipelines;
mod reminders;
mod settings;
pub(crate) use fields::{Columns, valid_keys};
pub(crate) use settings::colors;

use crate::{
    access::{Policy, Record, catalog::*, present::Kind},
    auth::JsonResponse,
    query::{Query, positive as positive_id},
    response::{error as fail, object, ok},
};
use rusqlite::{Connection, OptionalExtension, Result, ToSql};
use serde_json::{Value, json};
use std::collections::HashMap;

pub(crate) enum Read {
    Share,
    Donate,
    Layout(i64),
    EntityColumns,
    DealColumns,
    Filters,
    Skin,
    LossReasons,
    TagColors,
    UsedColors,
    FieldsShown,
    FieldOrder,
    Fields,
    Settings,
    Pipelines,
    PipelineGroups,
    Favorites,
    Stages,
    Users,
    UserGroups,
    Roles,
}

pub(crate) fn read(
    db: &Connection,
    p: &Policy<'_>,
    route: &Read,
    query: &Query,
) -> Result<JsonResponse> {
    let ctx = Context { db, p, query };
    match route {
        Read::Share => ctx.share(),
        Read::Donate => ctx.donate(),
        Read::Layout(id) => ctx.layout(*id),
        Read::EntityColumns => ctx.columns(false),
        Read::DealColumns => ctx.columns(true),
        Read::Filters => ctx.filters(),
        Read::Skin => ctx.skin(),
        Read::LossReasons => ctx.loss_reasons(),
        Read::UsedColors => ctx.used_colors(),
        Read::TagColors => ctx.tag_colors(),
        Read::FieldsShown => ctx.field_order(true),
        Read::FieldOrder => ctx.field_order(false),
        Read::Fields => ctx.fields(),
        Read::Settings => ctx.settings(),
        Read::Pipelines => ctx.pipelines(),
        Read::PipelineGroups => ctx.groups(),
        Read::Favorites => ctx.favorites(),
        Read::Stages => ctx.stages(),
        Read::Users => ctx.users(),
        Read::UserGroups => ctx.user_groups(),
        Read::Roles => ctx.roles(),
    }
}
struct Context<'a> {
    db: &'a Connection,
    p: &'a Policy<'a>,
    query: &'a Query,
}

impl Context<'_> {
    fn param(&self, name: &str) -> &str {
        self.query.single(name)
    }

    fn rows(&self, sql: &str, params: &[(&str, &dyn ToSql)]) -> Result<Vec<Value>> {
        let mut stmt = self.db.prepare_cached(sql)?;
        self.bind(&mut stmt, params)?;
        stmt.raw_query().mapped(object).collect()
    }
    fn bind(
        &self,
        stmt: &mut rusqlite::Statement<'_>,
        params: &[(&str, &dyn ToSql)],
    ) -> Result<()> {
        self.p.bind(stmt)?;
        for (name, value) in params {
            let i = stmt
                .parameter_index(name)?
                .ok_or(rusqlite::Error::InvalidQuery)?;
            stmt.raw_bind_parameter(i, *value)?;
        }
        Ok(())
    }
}
