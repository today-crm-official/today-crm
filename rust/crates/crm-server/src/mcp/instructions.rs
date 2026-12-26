//! Инструкция агенту (поле instructions в initialize и server/discover): что умеет CRM, порядок вызовов,
//! сценарии, предел ответа, что значат ошибки, от чьего имени агент работает и что ему видно.
//! Права здесь не решаются: охват и воронки берутся из политики, набор инструментов — из каталога.
use crm_core::{
    access::{Policy, Scope},
    auth::User,
};
use icu_collator::Collator;
use icu_locale_core::locale;
use rusqlite::{Connection, Result};

const MAX_LENGTH: usize = 4000;
const NAMES_SHOWN: usize = 20;

const ABOUT: &str = "today CRM: сделки, контакты, компании, задачи, отчёты. Ответы в формате API v4 (amoCRM), \
    время — unix-секунды UTC; даты в параметрах можно писать «ГГГГ-ММ-ДД» по Москве.";
const PAGES: &str = "Большие выборки: all_pages собирает до 200 страниц и до 4 МБ ответа. Если записей больше, \
    в ответе будет _truncated: сузьте фильтр или посчитайте через aggregate.";
// Сценарии загрузки живут в import_help, здесь только порядок.
const IMPORT: &str = "Загрузка таблицы: сначала import_help (сценарии и пределы). Таблицу вы читаете сами и \
    присылаете строки кусками по 100–200 в import_preview, на последнем куске done: true. Покажите сотруднику сводку \
    и только потом вызовите import_apply. План ничего не пишет, применение идёт в правах сотрудника: чужого оно не видит.";
const ERRORS: &str = "Ошибки:\n- «Нет прав» — у роли сотрудника нет этого права, повтор не поможет.\n\
    - «Не найдено или нет доступа» — записи нет или сотрудник её не видит; номера не перебирайте.";

/// Обрезка по единицам UTF-16 с многоточием, как у текстов в браузере.
fn truncate(s: String, max: usize) -> String {
    if s.encode_utf16().count() <= max {
        return s;
    }
    let mut units = s.encode_utf16().take(max - 1).collect::<Vec<_>>();
    units.push('…' as u16);
    String::from_utf16_lossy(&units)
}

// Одна строка без переносов: имя сотрудника, роли и воронки пишут люди.
fn clean(s: &str, max: usize) -> String {
    let words = s.split(crm_core::space).filter(|s| !s.is_empty());
    truncate(words.collect::<Vec<_>>().join(" "), max)
}

fn pipelines(db: &Connection, p: &Policy<'_>) -> Result<String> {
    let Some(ids) = p.pipelines() else {
        return Ok("все воронки".into());
    };
    let mut names = db
        .prepare_cached(
            "SELECT DISTINCT name FROM pipelines WHERE id IN (SELECT value FROM json_each(?))",
        )?
        .query_map([serde_json::to_string(ids).unwrap()], |r| {
            r.get::<_, String>(0)
        })?
        .map(|name| Ok(clean(&name?, 60)))
        .collect::<Result<Vec<_>>>()?;
    if names.is_empty() {
        return Ok("воронок не назначено".into());
    }
    let ru = Collator::try_new(locale!("ru").into(), Default::default()).unwrap();
    names.sort_by(|a, b| ru.compare(a, b));
    let rest = names.len().saturating_sub(NAMES_SHOWN);
    names.truncate(NAMES_SHOWN);
    let mut shown = format!("воронки: {}", names.join(", "));
    if rest > 0 {
        shown.push_str(&format!(" и ещё {rest}"));
    }
    Ok(shown)
}

/// tools — все инструменты по порядку каталога и отметка, доступен ли он сотруднику.
pub(super) fn text(
    db: &Connection,
    p: &Policy<'_>,
    user: &User,
    tools: &[(&str, bool)],
) -> Result<String> {
    let on = |name: &&str| tools.iter().any(|(n, allowed)| n == name && *allowed);
    let pick = |names: &[&str]| -> Vec<String> {
        let names = names.iter().filter(|n| on(n));
        names.map(|n| (*n).to_owned()).collect()
    };
    let with = |name: &str, note: &str| -> Vec<String> {
        pick(&[name]).into_iter().map(|n| n + note).collect()
    };

    let steps = [
        (
            "Справочники",
            pick(&[
                "list_pipelines",
                "list_users",
                "get_account",
                "list_loss_reasons",
            ])
            .join(", "),
        ),
        (
            "Поиск",
            [pick(&["search"]), with("list_leads", " с query")]
                .concat()
                .join(" или "),
        ),
        (
            "Подробности",
            [
                with("get_lead", " с with"),
                pick(&["list_notes", "list_history"]),
            ]
            .concat()
            .join(", "),
        ),
        (
            "Запись",
            pick(&["move_lead_stage", "add_task", "complete_task", "add_note"]).join(", "),
        ),
    ];
    let steps = steps
        .iter()
        .filter(|(_, tools)| !tools.is_empty())
        .enumerate()
        .map(|(i, (label, tools))| format!("\n{}. {label}: {tools}.", i + 1))
        .collect::<String>();

    let scenarios = [
        (
            "сводка по воронке",
            pick(&["report", "aggregate"]).join(" или "),
        ),
        ("где застряли сделки", pick(&["stage_times"]).join("")),
        ("скорость реакции", pick(&["reaction"]).join("")),
        (
            "кто что менял",
            pick(&["list_history", "list_events"]).join(", "),
        ),
        // Копия воронки сначала с preview: true, сделок — с request_id против повтора.
        (
            "копия воронки или сделок",
            pick(&["copy_pipeline", "copy_leads"]).join(", "),
        ),
        // Только чтение: клиенту звонит и пишет сотрудник из браузера.
        (
            "звонки, сообщения и письма",
            with(
                "list_communications",
                " по сделке, контакту или за период; звонить и писать клиенту агент не может",
            )
            .join(""),
        ),
    ];
    let scenarios = scenarios
        .iter()
        .filter(|(_, tools)| !tools.is_empty())
        .map(|(what, tools)| format!("\n- {what} — {tools}"))
        .collect::<Vec<_>>()
        .join(";");
    let end = if scenarios.is_empty() { "" } else { "." };

    let deals = match p.scope() {
        Scope::Own => "свои сделки",
        Scope::Group => "сделки отдела",
        Scope::All => "все сделки",
    };
    let mut parts = vec![
        ABOUT.to_owned(),
        format!(
            "Вы работаете от имени сотрудника {}, роль «{}». Видно то же, что ему: {deals}, {}.",
            clean(&user.name, 80),
            clean(&user.role_name, 60),
            pipelines(db, p)?
        ),
        format!("Порядок работы:{steps}"),
        format!("Сценарии:{scenarios}{end}"),
        PAGES.to_owned(),
    ];
    if ["import_preview", "import_apply", "import_help"]
        .iter()
        .all(on)
    {
        parts.push(IMPORT.to_owned());
    }
    let denied = tools.iter().filter(|(_, allowed)| !allowed);
    let denied = denied.map(|(name, _)| *name).collect::<Vec<_>>();
    if !denied.is_empty() {
        parts.push(format!("Недоступно вашей роли: {}.", denied.join(", ")));
    }
    parts.push(ERRORS.to_owned());
    Ok(truncate(parts.join("\n\n"), MAX_LENGTH))
}
