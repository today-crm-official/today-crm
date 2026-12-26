//! Разовые правки контактов (docs/admin/data.md): без --apply только отчёт.
use super::{Result, database};
use crm_core::service;

const APPLY: &str = "--apply";

fn apply(args: &[String]) -> bool {
    args.iter().any(|a| a == APPLY)
}

pub fn phones(args: &[String]) -> Result<()> {
    service::contact_phones(&database(None)?, apply(args), &mut std::io::stdout())
}

pub fn names(args: &[String]) -> Result<()> {
    let path = args.iter().find(|a| !a.starts_with("--"));
    let path = database(path.map(String::as_str))?;
    service::contact_names(&path, apply(args), &mut std::io::stdout())
}
