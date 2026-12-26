//! Инструменты MCP: схемы, маршруты и права. Собраны в сервер из catalog.json, его правят руками;
//! маршруты и права сверяет tests/mcp-tools.test.js.
use super::*;
use crm_core::{
    access::{Policy, catalog::Right},
    auth::{Principal, User},
};
use serde::Deserialize;
use std::sync::LazyLock;

pub(crate) struct Catalog {
    pub(super) info: Value,
    pub(super) tools: Vec<Tool>,
}

#[derive(Deserialize)]
pub(super) struct Tool {
    pub schema: Value,
    pub routes: Vec<String>,
    #[serde(deserialize_with = "codes")]
    rights: Vec<Right>,
    write: bool,
}

pub(crate) struct View {
    pub user: i64,
    // По порядку каталога: предлагать ли инструмент агенту.
    pub allowed: Vec<bool>,
    pub instructions: String,
}

impl Tool {
    pub fn name(&self) -> &str {
        self.schema["name"].as_str().unwrap()
    }
}

fn codes<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Vec<Right>, D::Error> {
    Vec::<String>::deserialize(d)?
        .iter()
        .map(|s| Right::parse(s).map_err(|_| serde::de::Error::custom("неизвестное право")))
        .collect()
}

pub(crate) fn catalog() -> &'static Catalog {
    static CATALOG: LazyLock<Catalog> = LazyLock::new(|| Catalog {
        info: json!({
            "name": "today-crm",
            "version": crm_core::updates::current()["version"],
        }),
        tools: serde_json::from_str(include_str!("catalog.json")).expect("каталог MCP"),
    });
    &CATALOG
}

impl Catalog {
    pub(crate) fn view(
        &self,
        db: &rusqlite::Connection,
        actor: &Principal,
        user: &User,
        instructions: bool,
    ) -> rusqlite::Result<View> {
        let policy = Policy::load(db, actor)?.ok_or(rusqlite::Error::InvalidQuery)?;
        let allowed = self
            .tools
            .iter()
            .map(|t| policy.mcp_tool_allowed(&t.rights, t.write))
            .collect::<Vec<_>>();
        let instructions = if instructions {
            let names = self.tools.iter().map(Tool::name);
            let tools = names.zip(allowed.iter().copied()).collect::<Vec<_>>();
            instructions::text(db, &policy, user, &tools)?
        } else {
            String::new()
        };
        Ok(View {
            user: user.id,
            allowed,
            instructions,
        })
    }

    pub(crate) fn lead_arguments(&self) -> Option<&serde_json::Map<String, Value>> {
        self.tools.iter().find(|t| t.name() == "list_leads")?.schema["inputSchema"]["properties"]
            .as_object()
    }
}

#[test]
fn catalog_is_readable() {
    assert!(catalog().tools.len() > 30);
    assert!(catalog().lead_arguments().is_some());
    // Каждый маршрут инструмента — «МЕТОД /путь».
    for t in &catalog().tools {
        assert!(
            t.routes.iter().all(|r| r.contains(" /api/")),
            "{}",
            t.name()
        );
    }
}
