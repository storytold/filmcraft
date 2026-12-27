//! Export a captured monitor frame.
use crate::FilmcraftApp;
use crate::panels::command_forms::{self, Accepted, FormOwner};
use craft::timeline::{TimeFormat, format_time};
use craft::ui::contract::Bind;
use craft::ui::dialog::{PromptChoice, StandardPrompt};
use craft::ui::patterns::form_dialogs::{DialogFields, HostedParamDialog, Param, ParamDialog, ParamKind, ParamResult};
use craft::ui::runtime::memory::{Lifetime, SaveKey};
use craft::ui::runtime::requests::PathKind;
use filmcraft_engine::keyboard::{FrameExportTarget, StillFormat, frame_export_target};
use serde_json::{Value, json};

fn chosen_folder_id() -> egui::Id {
    egui::Id::unique("frame-export-folder")
}

/// Where Export Frame saves when no folder was chosen: the Default Output Folder preference, else beside the
/// project, or in the home folder for a project that has never been saved (#2211).
fn default_folder(app: &FilmcraftApp) -> String {
    if cfg!(target_arch = "wasm32") {
        "/exports".into()
    } else if let Some(dir) = filmcraft_engine::export_tools::configured_export_dir(&app.session) {
        dir.to_string_lossy().into_owned()
    } else {
        app.session
            .path
            .as_deref()
            .and_then(|p| std::path::Path::new(p).parent())
            .map(|p| p.to_string_lossy().into_owned())
            .or_else(|| app.session.services.home_dir())
            .unwrap_or_else(|| ".".into())
    }
}

fn clean(name: &str) -> String {
    name.trim().chars().map(|c| if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') { '_' } else { c }).collect()
}

/// The name the Export Frame dialog offers in `folder`: `base` when `<base>.<ext>` is free, else
/// `<base>.Still001`, `.Still002` and so on up to `.Still9999`, so repeated exports do not keep
/// offering the same name (#7199).
fn next_still_name(app: &FilmcraftApp, folder: &str, base: &str, ext: &str) -> String {
    let taken = |stem: &str| {
        let path = std::path::Path::new(folder).join(format!("{stem}.{ext}"));
        app.session.services.file_size(&path.to_string_lossy()).is_ok()
    };
    if !taken(base) {
        return base.to_owned();
    }
    (1..=9999).map(|n| format!("{base}.Still{n:03}")).find(|stem| !taken(stem)).unwrap_or_else(|| base.to_owned())
}

/// Opens the frame export settings for the captured monitor frame.
pub fn open(app: &mut FilmcraftApp, ctx: &egui::Context, params: &Value) -> Result<Value, String> {
    let target = frame_export_target(&app.session, params).map_err(|e| e.to_string())?;
    let (rate, drop_frame) = if target.source {
        let view = filmcraft_engine::clip_ops::source_view(&app.session, target.item).ok_or("Source clip is unavailable")?;
        (view.rate, false)
    } else {
        let sequence = app.session.project.sequence(target.item).ok_or("Program sequence is unavailable")?;
        (sequence.settings.frame_rate, sequence.settings.drop_frame)
    };
    let display = app.session.active_sequence().map(|sequence| sequence.settings.display).unwrap_or_default();
    let format = TimeFormat::timecode(rate).drop_frame(drop_frame).display(display);
    let frame_time = format_time(target.time, &format);
    if target.source {
        app.stop_source();
    } else if app.playback.playing {
        app.stop();
    }
    // A folder chosen in an earlier export is reused for the session; otherwise the dialog opens at the default,
    // which follows the Default Output Folder preference.
    let default_folder = default_folder(app);
    let folder = ctx.data(|m| m.get_temp::<String>(chosen_folder_id())).unwrap_or_else(|| default_folder.clone());
    let name = if target.source { std::path::Path::new(&target.name).file_stem().and_then(|s| s.to_str()).unwrap_or(&target.name) } else { &target.name };
    let name = clean(name);
    let name = next_still_name(app, &folder, &name, StillFormat::Png.extension());
    let can_browse = craft::host::Host::try_of_ctx(ctx).is_some_and(|host| {
        let files = host.files();
        files.can_pick() || files.browser_saves()
    });
    let mut form = HostedParamDialog::new(ctx, "exportFrame", DialogFields::new(), move |fields| {
        let format = StillFormat::ALL.into_iter().find(|f| Some(f.extension()) == fields.text("format")).unwrap_or(StillFormat::Png);
        let mut depth =
            Param::new("depth", tl!("Depth"), ParamKind::choice(vec![("8".into(), "8 Bit".into()), ("16".into(), "16 Bit".into())], Some("8".into())))
                .not_remembered();
        if !format.supports_16() {
            depth = depth.disabled_option("16", tl!("This format does not support 16 bit"));
        }
        let rows = vec![
            Param::new("name", tl!("Name"), ParamKind::text(name.clone())).not_remembered(),
            Param::new(
                "format",
                tl!("Format"),
                ParamKind::choice(StillFormat::ALL.into_iter().map(|f| (f.extension().into(), f.label().into())).collect(), Some("png".into())),
            )
            .resets(["depth"])
            .not_remembered(),
            depth,
            Param::new("path", tl!("Path"), ParamKind::text(folder.clone())).browse(PathKind::Folder).browse_enabled(can_browse).not_remembered(),
            Param::new("import", tl!("Import into project"), ParamKind::bool(false)).not_remembered(),
        ];
        let ready = !fields.text("name").unwrap_or(&name).trim().is_empty() && !fields.text("path").unwrap_or(&folder).trim().is_empty();
        // Production's rows stood about 34 px apart.
        ParamDialog::new("exportFrame", tl!("Export Frame"), rows)
            .row_gap(craft::ui::contract::Gap::Item)
            .remember(SaveKey::named("filmcraft.exportFrame"))
            .remember_for(Lifetime::Run)
            .ok_enabled(ready)
            .ok_key("export")
            .ok_reason(tl!("Enter a name and path").into())
            // Production's Export Frame stood its rows 15 px off the window's edges.
            .shaped(|dialog| dialog.modeless().roomy(true))
            // Production stood the accented OK then Cancel, at the end edge (`dialogs::END_FOOTERS`).
            .button_places(0, 1)
            .values(Bind::bound(fields))
    });
    form.set_notes(vec![
        format!("{} — {} × {}", if target.source { "Source" } else { "Program" }, target.width, target.height).into(),
        target.name.clone().into(),
        format!("Frame time: {frame_time}").into(),
    ]);
    form.set_note_key(2, "exportFrame.timecode");
    command_forms::open(app, ctx, form, Box::new(Owner { target, default_folder }))
}

struct Owner {
    target: FrameExportTarget,
    /// The folder the dialog offered when nothing was chosen; a different folder is a choice to keep.
    default_folder: String,
}

impl Owner {
    fn path(fields: &DialogFields) -> (String, &'static str) {
        let ext = StillFormat::ALL.into_iter().find(|f| Some(f.extension()) == fields.text("format")).unwrap_or(StillFormat::Png).extension();
        let mut stem = clean(fields.text("name").unwrap_or_default());
        let lower = stem.to_ascii_lowercase();
        for suffix in [".png", ".jpg", ".jpeg", ".tif", ".tiff", ".bmp"] {
            if lower.ends_with(suffix) {
                stem.truncate(stem.len().saturating_sub(suffix.len()));
                break;
            }
        }
        let folder = filmcraft_engine::export_tools::expand_home(fields.text("path").unwrap_or_default().trim());
        (std::path::Path::new(&folder).join(format!("{stem}.{ext}")).to_string_lossy().into_owned(), ext)
    }

    fn export(&self, app: &mut FilmcraftApp, ctx: &egui::Context, result: &ParamResult) -> Accepted {
        let fields = &result.fields;
        let (path, ext) = Self::path(fields);
        let depth = fields.text("depth").and_then(|s| s.parse::<u8>().ok()).unwrap_or(8);
        let mut params = json!({"path":path,"format":ext,"depth":depth,"import":fields.bool("import").unwrap_or(false),"target":if self.target.source {"source"} else {"program"},"time":self.target.time.0});
        params[if self.target.source { "item" } else { "sequence" }] = json!(self.target.item.0);
        match app.session.execute("file.exportFrame", params) {
            Ok(exported) => {
                app.ui.status = format!("Exported frame to {}", exported["path"].as_str().unwrap_or_default());
                result.remember(ctx);
                // Only a folder the user chose is reused; the default follows the preference.
                let folder = result.fields.text("path").unwrap_or_default();
                ctx.data_mut(|m| {
                    if folder == self.default_folder {
                        m.remove_temp::<String>(chosen_folder_id());
                    } else {
                        m.insert_temp(chosen_folder_id(), folder.to_owned());
                    }
                });
                Accepted::Close
            }
            Err(e) => {
                app.ui.status = e.to_string();
                Accepted::Refused(e.to_string())
            }
        }
    }
}

impl FormOwner for Owner {
    fn accept(&mut self, app: &mut FilmcraftApp, ctx: &egui::Context, result: &ParamResult) -> Accepted {
        let (path, _) = Self::path(&result.fields);
        match app.session.services.file_size(&path) {
            Ok(_) => {
                let name = std::path::Path::new(&path).file_name().map_or_else(|| path.clone(), |s| s.to_string_lossy().into_owned());
                Accepted::Confirm(Box::new(StandardPrompt::replace_file(name, None).automation_key("exportFrame.replace")))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => self.export(app, ctx, result),
            Err(e) => Accepted::Refused(format!("Cannot check export destination: {e}")),
        }
    }
    fn confirmed(&mut self, app: &mut FilmcraftApp, ctx: &egui::Context, result: &ParamResult, choice: PromptChoice) -> Accepted {
        if choice == PromptChoice::Proceed {
            self.export(app, ctx, result)
        } else {
            Accepted::KeepOpen(format!("This file already exists: {}", Self::path(&result.fields).0))
        }
    }
}
