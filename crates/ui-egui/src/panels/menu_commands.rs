//! Menu commands that use host services or expose menu state.

use craft::host::{PickRequest, Picked};
use craft::ui::runtime::open::{OpenRequest, request_open};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::PathBuf;

use crate::FilmcraftApp;

/// Menu choices kept with the UI state.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Extras {
    /// Whether waveforms follow the dynamic range of the clip.
    pub dynamic_waveforms: bool,
}

impl Default for Extras {
    fn default() -> Self {
        Self { dynamic_waveforms: true }
    }
}

/// Check whether an engine command can run in the current session.
pub(crate) fn enabled(app: &FilmcraftApp, id: &str) -> Result<(), String> {
    filmcraft_engine::find_command(id).map_or(Ok(()), |c| (c.enabled)(&app.session))
}

/// The project items of the selected timeline clips, in selection order without duplicates.
pub(crate) fn selected_timeline_items(session: &filmcraft_engine::Session) -> Vec<u64> {
    let mut out = Vec::new();
    if let Some(seq) = session.active_sequence() {
        for clip in &session.state.selection {
            if let Some((_, item)) = seq.find_item(*clip)
                && !out.contains(&item.item.0)
            {
                out.push(item.item.0);
            }
        }
    }
    out
}

/// What Edit Original and Reveal in Finder work on when the call names no items: with the Timeline focused, the items of
/// its selected clips. `None` leaves the choice to the engine, which takes the Project panel's selection first.
fn focused_timeline_items(app: &FilmcraftApp) -> Option<Vec<u64>> {
    if app.ui.focused != crate::dock::PanelKind::Timeline {
        return None;
    }
    let items = selected_timeline_items(&app.session);
    (!items.is_empty()).then_some(items)
}

/// Whether any of `items` has a media file to open or reveal.
pub(crate) fn any_has_file(session: &filmcraft_engine::Session, items: &[u64]) -> bool {
    items.iter().any(|&id| {
        session.project.resolve_media(filmcraft_project::ItemId(id)).is_some_and(|(_, m, _)| matches!(m.media, filmcraft_project::MediaRef::File { .. }))
    })
}

/// Whether Edit Original and Reveal in Finder can run: asked of the items [`route`] would hand them.
pub(crate) fn can_open_original(app: &FilmcraftApp, id: &str) -> bool {
    match focused_timeline_items(app) {
        Some(items) => any_has_file(&app.session, &items),
        None => app.session.is_enabled(id),
    }
}

/// The check mark of a menu command, when it has one.
pub(crate) fn checked(app: &FilmcraftApp, id: &str) -> Option<bool> {
    match id {
        "view.dynamicAudioWaveforms" => Some(app.ui.extras.dynamic_waveforms),
        "view.boostQuietWaveforms" => Some(app.session.prefs.timeline.boost_quiet_waveforms),
        "mixer.meterInputOnly" => Some(app.ui.mixer_meter_input_only),
        _ => None,
    }
}

/// Whether the software renderer is in use.
pub fn software_renderer(app: &FilmcraftApp) -> bool {
    app.session.project.settings.renderer == filmcraft_engine::project_tools::RENDERER_SOFTWARE
}

/// The folder containing session logs.
pub fn logs_dir(app: &FilmcraftApp) -> Result<PathBuf, String> {
    match app.session.prefs_path.as_ref().and_then(|p| p.parent()) {
        Some(d) => Ok(d.join("Logs")),
        None => filmcraft_engine::private_temp_dir().map(|d| d.join("Logs")).map_err(|e| format!("no private temporary folder: {e}")),
    }
}

fn write_session_log(app: &FilmcraftApp) -> Result<PathBuf, String> {
    let dir = logs_dir(app)?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let path = dir.join(format!("session-{}.log", std::process::id()));
    let mut text = format!("{}\n", system_report(app));
    for (id, p) in app.session.journal.iter().rev().take(2000).collect::<Vec<_>>().into_iter().rev() {
        text.push_str(&format!("{}\n", json!({"command": id, "params": p})));
    }
    std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path)
}

/// The engine's compatibility report, including the GPU adapter.
pub fn system_report(app: &FilmcraftApp) -> Value {
    let mut r = filmcraft_engine::project_tools::system_report();
    let gpu = app.gpu.as_ref().map(|g| {
        let i = g.render_state.adapter.get_info();
        json!({"name": i.name, "backend": format!("{:?}", i.backend), "type": format!("{:?}", i.device_type), "driver": i.driver, "driverInfo": i.driver_info})
    });
    let ok = gpu.is_some();
    r["gpu"] = gpu.unwrap_or(Value::Null);
    let detail =
        if ok { r["gpu"]["name"].as_str().unwrap_or("wgpu adapter").to_string() } else { tl!("no GPU adapter: the CPU compositor is used").to_string() };
    if let Some(c) = r["checks"].as_array_mut() {
        c.push(json!({"name": "GPU acceleration", "ok": ok, "detail": detail}));
    }
    r
}

fn picked_path(picked: Picked) -> Option<PathBuf> {
    match picked {
        Picked::Paths(paths) => paths.into_iter().next(),
        Picked::Saved { path, .. } => Some(path),
        _ => None,
    }
}

/// Route a menu command; with `dialogs` false no picker opens.
pub(crate) fn route(app: &mut FilmcraftApp, ctx: &egui::Context, id: &str, params: &Value, dialogs: bool) -> Option<Result<Value, String>> {
    match id {
        "colors.addCustomColor" => Some(crate::panels::custom_colors::open_add(app, ctx, crate::panels::custom_colors::ColorFor::Label(params.clone()))),
        "colors.manageColors" => {
            crate::panels::palette_manager::open(app, ctx);
            Some(Ok(json!({"dialog": "palette"})))
        }
        "view.dynamicAudioWaveforms" => {
            app.ui.extras.dynamic_waveforms = params.get("on").and_then(Value::as_bool).unwrap_or(!app.ui.extras.dynamic_waveforms);
            Some(Ok(json!({"dynamicAudioWaveforms": app.ui.extras.dynamic_waveforms})))
        }
        "view.boostQuietWaveforms" => {
            let mut prefs = app.session.prefs.clone();
            let on = params.get("on").and_then(Value::as_bool).unwrap_or(!prefs.timeline.boost_quiet_waveforms);
            prefs.timeline.boost_quiet_waveforms = on;
            Some(app.session.set_prefs(prefs).map(|()| json!({"boostQuietWaveforms": on})).map_err(|e| format!("saving preferences: {e}")))
        }
        "help.revealLogFiles" => Some(write_session_log(app).map(|path| {
            let s = path.to_string_lossy().to_string();
            request_open(ctx, OpenRequest::Reveal(path));
            json!({"path": s})
        })),
        "help.systemInfo" => {
            // A command from a script or agent gets the whole report back; a menu click leaves the collecting to the worker.
            let report = crate::panels::info_dialogs::open_system_info(app, ctx, !dialogs);
            Some(Ok(json!({"dialog": "systemInfo", "report": report})))
        }
        "help.systemCompatibilityReport" => {
            let report = system_report(app);
            crate::panels::info_dialogs::open_report(app, ctx);
            Some(Ok(json!({"dialog": "systemReport", "report": report})))
        }
        "edit.editOriginal" | "file.reveal" => {
            let reveal = id == "file.reveal";
            let named = params.get("items").is_some() || params.get("item").is_some();
            let params = match focused_timeline_items(app).filter(|_| !named) {
                Some(items) => json!({"items": items}),
                None => params.clone(),
            };
            Some(app.session.execute(id, params).map_err(|e| e.to_string()).map(|v| {
                for p in v["paths"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                    let path = PathBuf::from(p);
                    request_open(ctx, if reveal { OpenRequest::Reveal(path) } else { OpenRequest::File(path) });
                }
                v
            }))
        }
        "clip.generateAudioWaveform" => {
            let r = app.session.execute(id, params.clone()).map_err(|e| e.to_string());
            if let Ok(v) = &r {
                for i in v["items"].as_array().into_iter().flatten().filter_map(Value::as_u64) {
                    app.tl.peaks.forget(filmcraft_engine::project::ItemId(i));
                }
            }
            Some(r)
        }
        "file.exportSelectionProject" | "file.exportAle" if params.get("path").is_none() && dialogs => {
            if let Err(e) = enabled(app, id) {
                return Some(Err(e));
            }
            let (filter, ext, name) = if id == "file.exportAle" {
                (tl!("Avid Log Exchange"), "ale", format!("{}.ale", app.session.project.name))
            } else {
                (tl!("FilmCraft Project"), "fcproj", tlf!("{name} Selection.fcproj", name = app.session.project.name))
            };
            let mut p = params.as_object().cloned().unwrap_or_default();
            let id = id.to_string();
            Some(app.pick(PickRequest::save(id.clone()).filter(filter, &[ext]).file_name(name), move |app, picked| {
                if let Some(path) = picked_path(picked) {
                    p.insert("path".into(), json!(path));
                    if let Err(e) = app.session.execute(&id, Value::Object(p)) {
                        app.ui.status = e.to_string();
                    }
                }
            }))
        }
        "lumetri.exportCube" if params.get("path").is_none() && dialogs => {
            if let Err(e) = enabled(app, id) {
                return Some(Err(e));
            }
            let has_lumetri = |c: &filmcraft_project::ClipId| {
                let (_, it) = app.session.active_sequence()?.find_item(*c)?;
                it.effects.iter().any(|e| e.enabled && e.effect == "lumetri").then(|| (c.0, it.name.clone()))
            };
            let found = match params.get("clip").and_then(Value::as_u64) {
                Some(c) => has_lumetri(&filmcraft_project::ClipId(c)),
                None => app.session.state.selection.iter().find_map(has_lumetri),
            };
            let Some((clip, stem)) = found else { return Some(Err("select a clip with Color Grading".into())) };
            let stem: String = stem.chars().map(|c| if matches!(c, '/' | '\\') || c.is_control() { '-' } else { c }).collect();
            let mut p = params.as_object().cloned().unwrap_or_default();
            p.entry("clip").or_insert(json!(clip));
            Some(app.pick(PickRequest::save("lumetri.exportCube").filter(tl!("Cube LUT"), &["cube"]).file_name(format!("{stem}.cube")), move |app, picked| {
                if let Some(path) = picked_path(picked) {
                    let path = path.to_string_lossy().to_string();
                    p.insert("path".into(), json!(path));
                    let r = app.session.execute("lumetri.exportCube", Value::Object(p)).map_err(|e| e.to_string());
                    let left_out: Vec<&str> = r.as_ref().ok().and_then(|v| v["leftOut"].as_array()).into_iter().flatten().filter_map(Value::as_str).collect();
                    app.ui.status = match &r {
                        Ok(_) if left_out.is_empty() => tlf!("Exported {path}", path),
                        Ok(_) => tlf!("Exported {path}; not in the LUT: {effects}", path, effects = left_out.join(", ")),
                        Err(e) => e.clone(),
                    };
                }
            }))
        }
        "file.mediaPropertiesFile" if params.get("path").is_none() && dialogs => {
            let exts: Vec<&str> =
                filmcraft_media::VIDEO_EXTENSIONS.iter().chain(filmcraft_media::AUDIO_EXTENSIONS).chain(filmcraft_media::STILL_EXTENSIONS).copied().collect();
            let ctx = ctx.clone();
            Some(app.pick(PickRequest::open("file.mediaPropertiesFile").filter(tl!("Media"), &exts), move |app, picked| {
                if let Some(path) = picked_path(picked) {
                    match app.session.execute("file.mediaPropertiesFile", json!({"path": path.to_string_lossy()})) {
                        Ok(v) => crate::panels::info_dialogs::open_properties(app, &ctx, &json!([v])),
                        Err(e) => app.ui.status = e.to_string(),
                    }
                }
            }))
        }
        _ => None,
    }
}
