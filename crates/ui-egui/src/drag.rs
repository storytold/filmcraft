//! What a drag carries between panels.

use std::path::PathBuf;

use craft::ui::runtime::drag::DragPreview;
use filmcraft_project::{BinId, ItemId};

use crate::FilmcraftApp;
use crate::panels::source_drag::SourceDrag;

/// Prefix of an effect payload that names a Color Grading preset rather than an effect id.
pub(crate) const LUMETRI_PRESET_PREFIX: &str = "lumetri:";

/// Prefix of an effect payload that names a saved effect preset.
pub(crate) const PRESET_PREFIX: &str = "preset:";

/// What a dragged thing carries. A dragged selected item carries the whole selection; `Files` is
/// the Media Browser payload that drop targets import.
#[derive(Clone, Debug)]
pub(crate) enum DragPayload {
    /// Project items.
    Item(Vec<ItemId>),
    /// Bins.
    Bin(Vec<BinId>),
    /// A range dragged out of a Source monitor.
    Source(SourceDrag),
    /// An effect, by id; `preset:` and `lumetri:` prefixes name presets.
    Effect(String),
    /// A graphics template, by id.
    Template(String),
    /// Files of the Media Browser.
    Files(Vec<PathBuf>),
}

impl DragPayload {
    /// The ghost text beside the pointer, as a badge.
    pub(crate) fn preview(&self, app: &FilmcraftApp) -> DragPreview {
        let text = match self {
            DragPayload::Item(items) => match items.as_slice() {
                [one] => app.session.project.item(*one).map(|item| item.name.clone()).unwrap_or_default(),
                many => {
                    let n = many.len();
                    tlf!("{n} items", n).to_string()
                }
            },
            DragPayload::Bin(bins) => match bins.as_slice() {
                [one] => app.session.project.root.find_bin(*one).map(|bin| bin.name.clone()).unwrap_or_default(),
                many => {
                    let n = many.len();
                    tlf!("{n} bins", n).to_string()
                }
            },
            DragPayload::Source(source) => {
                let name = app.session.project.item(source.item).map(|item| item.name.as_str()).unwrap_or(tl!("Source"));
                let mode = match (source.video, source.audio) {
                    (true, true) => tl!("video + audio"),
                    (true, false) => tl!("video"),
                    _ => tl!("audio"),
                };
                let secs = format!("{:.2}", source.range.duration.seconds());
                tlf!("{name} · {mode} · {secs} s", name, mode, secs).to_string()
            }
            DragPayload::Template(id) => filmcraft_engine::graphic_templates::library(&app.session)
                .into_iter()
                .find(|entry| entry.template.id == *id)
                .map_or_else(|| id.clone(), |entry| entry.template.name),
            DragPayload::Effect(effect) => match (effect.strip_prefix(PRESET_PREFIX), effect.strip_prefix(LUMETRI_PRESET_PREFIX)) {
                (Some(name), _) => name.to_string(),
                (_, Some(name)) => crate::i18n::I18N.t(crate::i18n::lang(), name).to_string(),
                _ => filmcraft_project::find_effect(effect).map(|def| def.name.to_string()).unwrap_or_default(),
            },
            DragPayload::Files(paths) => {
                let n = paths.len();
                tlf!("{n} files", n).to_string()
            }
        };
        DragPreview::Badge(text.into())
    }
}
