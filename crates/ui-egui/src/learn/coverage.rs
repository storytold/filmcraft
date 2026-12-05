//! What "Le Everything" has to teach: every panel, tool, menu command and automation id the app
//! has. `coverage_tests` checks the Everything lessons (or `lessons/everything/EXCLUDED.toml`)
//! account for each one.

use std::collections::BTreeSet;

use super::lesson::{Done, Reveal};
use super::{EVERYTHING_EXCLUDED, Lesson};

/// Every id the Everything session must cover, prefixed by kind: `panel:<Name>`, `tool:<name>`,
/// `cmd:<id>` (engine commands with a menu placement) and `ui:<id>` (frontend `uic!` commands).
pub fn inventory() -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    out.extend(crate::dock::PanelKind::ALL.iter().map(|p| format!("panel:{p:?}")));
    out.extend(crate::state::Tool::ALL.iter().map(|t| format!("tool:{}", format!("{t:?}").to_ascii_lowercase())));
    out.extend(filmcraft_engine::commands::command_specs().iter().filter(|c| !c.menu.is_empty()).map(|c| format!("cmd:{}", c.id)));
    out.extend(crate::menus::UI_COMMANDS.iter().chain(crate::panels::keyboard::COMMANDS).map(|c| format!("ui:{}", c.id)));
    out
}

/// Ids listed in `EXCLUDED.toml`, with the reason for each.
pub fn excluded() -> Result<Vec<(String, String)>, String> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Entry {
        id: String,
        reason: String,
    }
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct File {
        #[serde(default)]
        excluded: Vec<Entry>,
    }
    let f: File = toml::from_str(EVERYTHING_EXCLUDED).map_err(|e| format!("EXCLUDED.toml: {e}"))?;
    Ok(f.excluded.into_iter().map(|e| (e.id, e.reason)).collect())
}

/// The inventory ids these lessons reference: through `covers`, a step `target`, a `reveal`, or a
/// `done` (commands, tools, panels). A `target` or command id also counts for the `cmd:` and `ui:`
/// id it names, a `panel.<Name>` target for its panel and a `tools.<Name>` (or flyout row
/// `tools.select.<Name>`) target for its tool; a target may end in `*`-patterns, which match every inventory id they fit.
pub fn covered_by(lessons: &[&Lesson], inventory: &BTreeSet<String>) -> BTreeSet<String> {
    let mut out: BTreeSet<String> = BTreeSet::new();
    let mut raw: Vec<String> = Vec::new();
    for l in lessons {
        out.extend(l.covers.iter().cloned());
        for s in &l.steps {
            raw.extend(s.target.iter().cloned());
            if let Some(Reveal::Panel(p)) = &s.reveal
                && let Some(k) = crate::dock::PanelKind::from_name(p)
            {
                out.insert(format!("panel:{k:?}"));
            }
            done_ids(&s.done, &mut out, &mut raw);
        }
    }
    for pat in &raw {
        if let Some(name) = pat.strip_prefix("panel.")
            && let Some(k) = crate::dock::PanelKind::from_name(name)
        {
            out.insert(format!("panel:{k:?}"));
        }
        if let Some(name) = pat.strip_prefix("tools.").map(|n| n.strip_prefix("select.").unwrap_or(n))
            && let Some(t) = crate::state::Tool::from_name(name)
        {
            out.insert(format!("tool:{}", format!("{t:?}").to_ascii_lowercase()));
        }
        for id in inventory {
            if let Some(bare) = id.strip_prefix("cmd:").or_else(|| id.strip_prefix("ui:"))
                && super::lesson::target_matches(pat, bare)
            {
                out.insert(id.clone());
            }
        }
    }
    out
}

fn done_ids(done: &Done, out: &mut BTreeSet<String>, raw: &mut Vec<String>) {
    match done {
        Done::Command { id, .. } => raw.push(id.clone()),
        Done::Tool(t) => {
            if let Some(t) = crate::state::Tool::from_name(t) {
                out.insert(format!("tool:{}", format!("{t:?}").to_ascii_lowercase()));
            }
        }
        Done::PanelVisible(p) => {
            if let Some(k) = crate::dock::PanelKind::from_name(p) {
                out.insert(format!("panel:{k:?}"));
            }
        }
        Done::Any(v) => v.iter().for_each(|d| done_ids(d, out, raw)),
        Done::Next | Done::Workspace(_) | Done::SelectionNonEmpty | Done::PlayheadInRange { .. } => {}
    }
}
