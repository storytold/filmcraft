use super::{DEFAULT_PRESET, FilmcraftApp, NonBlank, builtin_presets, is_export_busy, json, preset_key};
use craft::behavior::overlay::{Align, Side};
use craft::behavior::{DisplayOrder, IconId, ItemSource, Selection, SelectionChange};
use craft::host::PickRequest;
use craft::theme::variant::Tone;
use craft::ui::buttons::{Button, Link};
use craft::ui::choice::Checkbox;
use craft::ui::contract::overlay::{Anchor, Place};
use craft::ui::contract::{Bind, CollectionEvent, LeastWidth, Props as _, RowHeight, SelectMode, Show as _, ShowCollection as _, ShowContainer as _, Sizing};
use craft::ui::display::{Icon, Shade, Text};
use craft::ui::layout::RowAlign;
use craft::ui::layout_components::Row;
use craft::ui::list::{List, ListRow};
use craft::ui::popover::Popover;
use craft::ui::primitives::IconSpec;
use craft::ui::primitives::Wrap;
use craft::ui::style::TypeRole;
use craft::ui::text::TextField;
use std::borrow::Cow;

/// The preset rows Quick Export shows before its list scrolls: production's 220-point list held nine of its
/// 20-point rows at 4 points apart.
const QUICK_PRESET_ROWS: u16 = 9;

/// Presets offered by Quick Export: favourites first, then the common delivery presets.
fn quick_presets(app: &FilmcraftApp) -> Vec<String> {
    let mut v: Vec<String> =
        app.session.export_presets.all().iter().filter(|p| app.session.export_presets.is_favorite(&p.name)).map(|p| p.name.clone()).collect();
    for p in builtin_presets().into_iter().filter(|p| p.category == "Match Source" || p.category == "Web & Social").map(|p| p.name) {
        if !v.contains(&p) {
            v.push(p);
        }
    }
    v
}

/// Resolve the Quick Export path and whether its folder follows the default. Keep the file name
/// across folder and preset changes, swapping extensions that belong to another export format.
fn quick_file(app: &FilmcraftApp, default_dir: std::path::PathBuf, seq_name: &str, ext: &str) -> (Option<String>, bool) {
    let path = &app.ui.export.quick_path;
    let p = std::path::Path::new(path);
    let folder = path.ends_with(['/', '\\']);
    let dir = if app.ui.export.quick_folder_uses_default { None } else { (if folder { Some(p) } else { p.parent() }).filter(|d| !d.as_os_str().is_empty()) };
    let name = if folder { None } else { p.file_name().and_then(std::ffi::OsStr::to_str) }.filter(|n| !n.trim().is_empty());
    let cur = name.and_then(|n| std::path::Path::new(n).extension()).and_then(std::ffi::OsStr::to_str).unwrap_or("");
    if dir.is_some() && name.is_some() && cur.eq_ignore_ascii_case(ext) {
        return (None, false);
    }
    let file = match name {
        // Sequence names come from the project, not from this Quick Export interaction. Keep
        // metadata in one filename component before joining it to the selected/default folder.
        None => format!("{}.{}", filmcraft_engine::export_tools::file_safe(seq_name), ext),
        Some(n) if cur.eq_ignore_ascii_case(ext) => n.to_string(),
        Some(n) if !cur.is_empty() && app.session.export_presets.all().iter().any(|x| x.settings.extension().eq_ignore_ascii_case(cur)) => {
            std::path::Path::new(n).with_extension(ext).to_string_lossy().to_string()
        }
        Some(n) => format!("{n}.{ext}"),
    };
    let uses_default = dir.is_none();
    let dir = dir.map(std::path::Path::to_path_buf).unwrap_or(default_dir);
    (Some(dir.join(file).to_string_lossy().into_owned()), uses_default)
}

struct Rows<'a>(&'a [String]);
impl DisplayOrder<String> for Rows<'_> {
    fn len(&self) -> usize {
        self.0.len()
    }
    fn key(&self, at: usize) -> String {
        self.0[at].clone()
    }
    fn text(&self, at: usize) -> Option<Cow<'_, str>> {
        self.0.get(at).map(|name| Cow::Borrowed(name.as_str()))
    }
}
impl ItemSource<String> for Rows<'_> {}

/// Shows the Quick Export popover at its header button.
pub fn quick_export(app: &mut FilmcraftApp, ui: &mut egui::Ui, opener: &egui::Response) {
    if opener.clicked() {
        app.ui.export.quick_open = !app.ui.export.quick_open;
    }
    if !app.ui.export.quick_open {
        // Version Number starts as the setting says each time the popover opens
        app.ui.export.quick_version_number = None;
        return;
    }
    let Some(seq) = app.session.state.active_sequence else {
        app.ui.export.quick_open = false;
        app.ui.status = tl!("Quick Export: open a sequence first").into();
        return;
    };
    if app.ui.export.quick_preset.is_empty() {
        app.ui.export.quick_preset = app.session.export_queue.quick_preset.clone().unwrap_or_else(|| DEFAULT_PRESET.to_string());
    }
    let preset = app.session.export_presets.find(&app.ui.export.quick_preset);
    let ext = preset.as_ref().map(|p| p.settings.extension()).unwrap_or("mp4");
    let format = preset.as_ref().map(|p| p.settings.format.label()).unwrap_or("MP4");
    let seq_name = app.session.project.item(seq).map(|i| i.name.clone()).unwrap_or_else(|| "Sequence".into());
    let default_dir = super::default_dir(app);
    let (path, uses_default) = quick_file(app, default_dir, &seq_name, ext);
    if let Some(path) = path {
        app.ui.export.quick_path = path;
    }
    app.ui.export.quick_folder_uses_default = uses_default;
    let path = std::path::Path::new(&app.ui.export.quick_path);
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let folder = path.parent().map(|d| d.to_string_lossy().to_string()).unwrap_or_default();
    let est = app
        .session
        // only the size is wanted: no version number, so the default folder is not listed every frame
        .execute("export.resolve", json!({"preset": app.ui.export.quick_preset, "versionNumber": false}))
        .ok()
        .and_then(|v| v["summary"]["estimated_size"].as_str().map(str::to_owned));
    let presets = quick_presets(app);
    let busy = is_export_busy(app);
    // an image sequence numbers its own files and gets no version number
    let sequence = preset.as_ref().is_some_and(|p| p.settings.is_image_sequence());
    let versioned = !sequence && app.ui.export.quick_version_number.unwrap_or(app.session.prefs.media.export_version_number);
    let mut version_switched = None;
    let selection = Selection::single(app.ui.export.quick_preset.clone());
    let mut browse = false;
    let mut go = false;
    let mut close = false;
    let mut typed = None;
    let mut chosen = None;
    // Production's popover is one fixed width (`size.popover_max`): a long folder elides inside it.
    let popover = Popover::new(tl!("Quick Export"), Bind::bound(&mut app.ui.export.quick_open))
        .automation_key("quickExport")
        .opened_by(opener)
        // Production hangs it under the header's export button with its right edge at the button's.
        .overlay(|overlay| overlay.place(Place::anchored(Anchor::Response, Side::Below, Align::End)))
        .least_width(LeastWidth::Popover)
        .max_width(LeastWidth::Popover);
    let _ = popover.show(ui, |ui, _| {
        Row::new().fill_width().align(RowAlign::SpaceBetween).show(ui, |ui, _| {
            Text::new(tl!("Quick Export")).role(TypeRole::Title).show(ui);
            close = Button::new(tl!("Close")).automation_key("quickExport.close").show(ui).clicked();
        });
        Text::new(tl!("File Name & Location")).shade(Shade::Muted).show(ui);
        // The name runs across the popover, as production's field.
        let edit = TextField::with_codec(tl!("File Name"), Bind::given(name.clone()), NonBlank)
            .enabled(!busy)
            .sizing(Sizing::FillWidth)
            .automation_key("quickExport.path")
            .show(ui);
        typed = edit.value().cloned();
        // Production's folder glyph in the link's accent before the path.
        Row::new().fill_width().show(ui, |ui, _| {
            Icon::new(IconSpec::svg(IconId::new("folder"))).tone(Tone::Accent).show(ui);
            browse = Link::new(folder.clone()).wrap(Wrap::ElidePath).enabled(!busy).automation_key("quickExport.location").show(ui).clicked();
        });
        let mut check =
            Checkbox::new(Bind::given(versioned)).label(tl!("Version Number")).enabled(!busy && !sequence).automation_key("quickExport.versionNumber");
        if sequence {
            check = check.tooltip(super::version_sequence_reason());
        }
        version_switched = check.show(ui).value().copied();
        Text::new(tl!("Preset")).shade(Shade::Muted).show(ui);
        let rows = Rows(&presets);
        // Production draws the preset rows at the tree row height (24), not a plain list's 28 (L-RR4).
        let out = List::new(tl!("Preset"))
            .row_height(RowHeight::Tree)
            .enabled(!busy)
            .select(SelectMode::Single)
            .selection(Bind::given(selection.clone()))
            .max_rows(QUICK_PRESET_ROWS)
            .show_items(ui, &rows, &mut |_, cx| {
                let name = &presets[cx.at];
                // Options of a picker: the chosen preset takes FilmCraft's chosen-option fill, production's accent row.
                ListRow::new(crate::i18n::t(name).to_owned()).option().automation_key(format!("quickExport.preset.{name}"))
            });
        for event in out.events {
            match event {
                // One preset is always chosen: a change that empties the selection keeps the current one.
                CollectionEvent::Selection { change, .. } => match change {
                    SelectionChange::Set(keys) => {
                        if let Some(key) = keys.last() {
                            chosen = Some(key.clone());
                        }
                    }
                    SelectionChange::Toggle(key) => chosen = Some(key),
                    _ => {}
                },
                CollectionEvent::Picked { key, .. } => chosen = Some(key),
                _ => {}
            }
        }
        Text::new(tlf!("Estimated file size: {size}", size = est.as_deref().unwrap_or("–"))).shade(Shade::Muted).show(ui);
        Row::new().fill_width().align(RowAlign::End).show(ui, |ui, _| {
            // Production's Export was a round-ended accent pill, 88 points across.
            go = Button::new(tl!("Export"))
                .enabled(!busy)
                .variant(craft::ui::buttons::PILL_ACCEPT)
                .least_width(craft::ui::contract::LeastWidth::Points(88))
                .automation_key("quickExport.go")
                .show(ui)
                .clicked();
        });
    });
    if let Some(name) = typed {
        let has_path = name.contains(['/', '\\']);
        app.ui.export.quick_path = if has_path { name } else { std::path::Path::new(&folder).join(name.trim()).to_string_lossy().to_string() };
        // a typed or pasted path replaces the default folder; a file name alone keeps following it
        if has_path {
            app.ui.export.quick_folder_uses_default = false;
        }
    }
    if let Some(name) = chosen
        && preset_key(&name) != preset_key(&app.ui.export.quick_preset)
    {
        app.ui.export.quick_preset = name;
    }
    if browse && !busy {
        // the shown path's existing folder and its file name (#2018: not a relative or missing folder)
        let (dir, name) = crate::native_dialogs::save_name_parts(&app.ui.export.quick_path);
        let mut request = PickRequest::save("export").title(format).filter(format, &[ext]).suggested_extension(ext).file_name(name);
        if let Some(dir) = dir {
            request = request.directory(dir);
        }
        app.pick_ui(request, |app, picked| {
            if let Some(path) = picked.first_path() {
                app.ui.export.quick_path = path.to_string_lossy().to_string();
                app.ui.export.quick_folder_uses_default = false;
            }
        });
    }
    if let Some(on) = version_switched {
        app.ui.export.quick_version_number = Some(on);
    }
    if go && !busy {
        // the popover names a file, so the Media setting reaches this export through the box
        let mut params = json!({"preset": app.ui.export.quick_preset, "path": app.ui.export.quick_path});
        if !sequence {
            params["versionNumber"] = json!(version_switched.unwrap_or(versioned));
        }
        match app.session.execute("export.quick", params) {
            Ok(v) => app.ui.status = tlf!("Quick Export: {path}", path = v["path"].as_str().unwrap_or("")),
            Err(e) => app.ui.status = e.to_string(),
        }
        close = true;
    }
    if close {
        app.ui.export.quick_open = false;
    }
}
