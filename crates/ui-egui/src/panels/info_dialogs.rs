//! The information dialogs: properties, source settings and reports.

use std::sync::{Arc, Mutex, PoisonError};

use craft::behavior::IconId;
use craft::platform::clipboard::Written;
use craft::platform::diagnostics;
use craft::platform::diagnostics::RuntimeDiagnostics;
use craft::ui::buttons::Button;
use craft::ui::contract::{Bind, Politeness, Props as _, Show as _, ShowContainer as _, announce};
use craft::ui::dialog::Prompt;
use craft::ui::display::{Icon, Shade, Text};
use craft::ui::layout_components::Row;
use craft::ui::patterns::form_dialogs::{DialogFields, HostedParamDialog, Param, ParamDialog, ParamResult};
use craft::ui::primitives::IconSpec;
use craft::ui::runtime::commands::{ClipItem, ClipboardHandle};
use craft::ui::sections::{DialogRole, FooterButton};
use craft::ui::text::SelectableText;
use serde_json::{Value, json};

use super::command_forms::{self, Accepted, FormOwner};
use crate::FilmcraftApp;

struct ReadOnly;

impl FormOwner for ReadOnly {
    fn accept(&mut self, _: &mut FilmcraftApp, _: &egui::Context, _: &ParamResult) -> Accepted {
        Accepted::Close
    }
}

fn open_read_only(app: &mut FilmcraftApp, ctx: &egui::Context, command: &str, rows: Vec<Param>) {
    let Some((title, key, ok)): Option<(&'static str, &'static str, &'static str)> = super::menu_dialogs::meta(command) else { return };
    show_report(app, ctx, title, key, ok, rows);
}

fn show_report(app: &mut FilmcraftApp, ctx: &egui::Context, title: &'static str, key: &'static str, ok: &'static str, rows: Vec<Param>) {
    let form = HostedParamDialog::new(ctx, key, DialogFields::new(), move |fields| {
        ParamDialog::new(key, title, rows.clone())
            .read_only(true)
            .ok_label(ok.into())
            .values(Bind::bound(fields))
            .shaped(command_forms::width(command_forms::MENU_DIALOG))
    });
    if let Err(error) = command_forms::open(app, ctx, form, Box::new(ReadOnly)) {
        app.ui.status = error;
    }
}

fn string(value: &Value) -> String {
    value.as_str().map(str::to_owned).unwrap_or_else(|| if value.is_null() { String::new() } else { value.to_string() })
}

/// Report every skipped source and unused file in the same scrollable form as Properties.
pub(crate) fn proxy_results(app: &mut FilmcraftApp, ctx: &egui::Context, total: usize, result: Result<Value, String>) {
    let mut rows = Vec::new();
    let summary = match result {
        Ok(report) => {
            let count = report["attached"].as_array().map_or(0, Vec::len);
            for (i, entry) in report["skipped"].as_array().into_iter().flatten().enumerate() {
                let source = string(&entry["source"]);
                let reason = string(&entry["reason"]);
                let line = tlf!("Unchanged: {source} — {reason}", source, reason);
                rows.push(Param::content_line(format!("source.{i}"), line).full_width());
            }
            for (i, entry) in report["deferred"].as_array().into_iter().flatten().enumerate() {
                let source = string(&entry["source"]);
                let reason = string(&entry["reason"]);
                let line = tlf!("Not ready: {source} — {reason}", source, reason);
                rows.push(Param::content_line(format!("deferred.{i}"), line).full_width());
            }
            for (i, path) in report["unused"].as_array().into_iter().flatten().enumerate() {
                let line = tlf!("Unused proxy: {path}", path = string(path));
                rows.push(Param::content_line(format!("unused.{i}"), line).full_width());
            }
            tlf!("Attached proxies to {count} of {total} clips", count, total)
        }
        Err(error) => {
            rows.push(Param::content_line("error", error).full_width());
            tl!("No proxies attached").to_string()
        }
    };
    app.ui.status.clone_from(&summary);
    announce(ctx, summary.clone(), Politeness::Polite);
    if !rows.is_empty() {
        rows.insert(0, Param::content_line("count", summary).full_width());
        // The picker already ran the command. This report only displays its results.
        show_report(app, ctx, tl!("Attach Proxies"), "proxyResults", tl!("Close"), rows);
    }
}

static NEXT_PROPERTIES_REQUEST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn properties_request_key() -> egui::Id {
    egui::Id::unique("file.mediaPropertiesFile.latest")
}

/// Mark a new Properties request in `ctx`; older pending file reads must not replace it.
pub(crate) fn properties_request(ctx: &egui::Context) -> u64 {
    let request = NEXT_PROPERTIES_REQUEST.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    ctx.data_mut(|d| d.insert_temp(properties_request_key(), request));
    request
}

/// Whether `request` is still the newest Properties request.
pub(crate) fn properties_request_is_current(ctx: &egui::Context, request: u64) -> bool {
    ctx.data(|d| d.get_temp::<u64>(properties_request_key())) == Some(request)
}

/// Open the Properties dialog for `info`.
pub(crate) fn open_properties(app: &mut FilmcraftApp, ctx: &egui::Context, info: &Value) {
    properties_request(ctx);
    app.cancel_loading_retries_for_command("file.mediaPropertiesFile");
    let mut rows = Vec::new();
    for (index, file) in info.as_array().into_iter().flatten().enumerate() {
        rows.push(Param::section(string(&file["name"])));
        let mut line = |key: &str, value: String, make: fn(&str) -> String| {
            if !value.is_empty() && value != "null" {
                rows.push(Param::content_line(format!("file.{index}.{key}"), make(&value)).full_width());
            }
        };
        line("path", string(&file["path"]), |value| tlf!("File Path: {value}", value));
        line("type", format!("{} ({})", string(&file["type"]), string(&file["container"])), |value| tlf!("Type: {value}", value));
        line("size", file["fileSize"].as_u64().map(|b| format!("{:.2} MB", b as f64 / 1e6)).unwrap_or_default(), |value| tlf!("File Size: {value}", value));
        line("duration", string(&file["duration"]["timecode"]), |value| tlf!("Total Duration: {value}", value));
        line("rate", file["dataRateKbps"].as_f64().map(|k| format!("{k} kbit/s")).unwrap_or_default(), |value| tlf!("Average Data Rate: {value}", value));
        if file["video"].is_object() {
            let video = &file["video"];
            line(
                "video",
                format!(
                    "{} · {} x {} ({}) · {} fps · {}",
                    string(&video["codec"]),
                    video["width"],
                    video["height"],
                    string(&video["pixelAspectRatio"]),
                    string(&video["frameRateLabel"]),
                    string(&video["pixelFormat"])
                ),
                |value| tlf!("Video: {value}", value),
            );
            line("colour", string(&video["color"]), |value| tlf!("Colour: {value}", value));
            // Built from the configuration, so the base layer's name is translated as in the Info panel.
            let dolby_vision = serde_json::from_value::<filmcraft_engine::dolby_vision::DolbyVisionSummary>(video["dolbyVision"].clone())
                .map(|dv| dv.label(|base| crate::i18n::t(base).to_owned()))
                .unwrap_or_default();
            line("dolbyVision", dolby_vision, |value| tlf!("Dolby Vision: {value}", value));
            let scan = match video["fieldOrder"].as_str() {
                Some("progressive") => tl!("Progressive"),
                Some("upperFirst") => tl!("Upper First"),
                Some("lowerFirst") => tl!("Lower First"),
                _ => tl!("Unknown"),
            };
            line("fieldOrder", scan.to_string(), |value| tlf!("Field Order: {value}", value));
        }
        for (stream, audio) in file["audioStreams"].as_array().into_iter().flatten().enumerate() {
            let key = if stream == 0 { "audio".to_string() } else { format!("audio.{stream}") };
            line(
                &key,
                tlf!("{codec} · {rate} Hz · {n} channel(s)", codec = string(&audio["codec"]), rate = audio["sampleRate"], n = audio["channels"]),
                |value| tlf!("Audio: {value}", value),
            );
        }
        // Production ruled off each file's lines, so the last rule stands over the Close button.
        rows.push(Param::separator(format!("file.{index}.end")));
    }
    open_read_only(app, ctx, "file.mediaProperties", rows);
}

/// Open the Source Settings dialog.
pub(crate) fn open_source_settings(app: &mut FilmcraftApp, ctx: &egui::Context) {
    match app.session.execute("clip.sourceSettings", json!({})) {
        Ok(info) => open_read_only(
            app,
            ctx,
            "clip.sourceSettings",
            vec![Param::content_line("codec", tlf!("Codec: {codec}", codec = string(&info["codec"]))).full_width(), {
                let message = string(&info["message"]);
                Param::custom("message", "", move |ui, _, _| Text::new(message.clone()).shade(Shade::Muted).show(ui)).full_width()
            }],
        ),
        Err(error) => app.ui.status = error.to_string(),
    }
}

/// Open the report dialog: production's plain report, the app's name, a line per check with its mark, then each list
/// written out as one wrapped line, closed by its one Close button.
pub(crate) fn open_report(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let report = super::menu_commands::system_report(app);
    let name = string(&report["app"]);
    // The app's name is the report's first plain line, in the body weight as the lines under it (production's).
    let mut rows = vec![Param::content_line("app", name).full_width()];
    for (index, check) in report["checks"].as_array().into_iter().flatten().enumerate() {
        let ok = check["ok"].as_bool().unwrap_or(false);
        let line = format!("{}: {}", string(&check["name"]), string(&check["detail"]));
        rows.push(
            Param::custom(format!("check.{index}"), "", move |ui, _, _| {
                // The mark says the outcome in words too, so the glyph is not the only signal.
                let (glyph, said) = if ok { ("check", tl!("Passed")) } else { ("warning", tl!("Warning")) };
                Row::new()
                    .show(ui, |ui, _| {
                        Icon::new(IconSpec::svg(IconId::new(glyph))).label(said).show(ui);
                        Text::new(line.clone()).show(ui);
                    })
                    .output
            })
            .full_width(),
        );
    }
    rows.push(Param::separator("lists"));
    for (key, label) in [("decoders", tl!("Decoders")), ("containers", tl!("Containers")), ("exportFormats", tl!("Export formats"))] {
        let items: Vec<String> = report[key]
            .as_array()
            .into_iter()
            .flatten()
            .map(|item| {
                item.as_str().map(str::to_owned).unwrap_or_else(|| {
                    let unavailable = item.get("available").and_then(Value::as_bool) == Some(false);
                    format!("{}{}", string(&item["format"]), if unavailable { tl!(" (unavailable)") } else { "" })
                })
            })
            .collect();
        rows.push(Param::content_line(key, format!("{label}: {}", items.join(", "))).full_width());
    }
    open_read_only(app, ctx, "help.systemCompatibilityReport", rows);
}

pub(crate) struct SystemInfo {
    /// The FilmCraft build line.
    head: String,
    /// The build architecture and graphics lines.
    rest: String,
    /// The operating system lines, once they are known.
    os: Arc<Mutex<Option<String>>>,
    /// Whether the report being ready has been announced.
    announced: bool,
    /// Why the last Copy failed, shown beside the report.
    copy_error: Option<String>,
}

/// The report: the build, then the operating system lines, then the architecture and graphics.
fn compose(head: &str, os: &str, rest: &str) -> String {
    format!("{head}\n{os}\n{rest}")
}

/// What the report says when the native details are missing.
#[cfg(not(target_arch = "wasm32"))]
fn without_details(fallback: &str) -> String {
    format!("{fallback}\nOS details: could not be collected")
}

/// The operating system lines from a native snapshot, or `fallback` where the target has none.
fn os_block(fallback: &str) -> String {
    let Some(info) = diagnostics::collect(RuntimeDiagnostics::default()) else { return fallback.to_owned() };
    let mut block = format!("Operating system: {}", info.os);
    for (label, value) in [("OS version", info.os_version), ("Kernel or OS build", info.kernel_version), ("CPU", info.cpu_model)] {
        if let Some(value) = value {
            block.push_str(&format!("\n{label}: {value}"));
        }
    }
    block
}

/// Hands the worker's operating system lines to the dialog. Dropped without lines (the worker died, or never
/// started), it hands over `fallback` and says the details are missing, so the dialog never waits for good.
#[cfg(not(target_arch = "wasm32"))]
struct Delivery {
    output: Arc<Mutex<Option<String>>>,
    wake: egui::Context,
    fallback: String,
    block: Option<String>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for Delivery {
    fn drop(&mut self) {
        let block = self.block.take().unwrap_or_else(|| without_details(&self.fallback));
        *self.output.lock().unwrap_or_else(PoisonError::into_inner) = Some(block);
        self.wake.request_repaint();
    }
}

/// Collect an allowlisted snapshot on demand. Project data stays outside the copied report. The native part is read
/// on a worker; with `collect_now` (a script or agent asked) it is also read here, and the whole report comes back.
pub(crate) fn open_system_info(app: &mut FilmcraftApp, ctx: &egui::Context, collect_now: bool) -> Option<String> {
    let adapter = app.gpu.as_ref().filter(|gpu| !gpu.broken.load(std::sync::atomic::Ordering::Relaxed)).map(|gpu| gpu.render_state.adapter.get_info());
    let platform = if cfg!(target_arch = "wasm32") { "Web" } else { std::env::consts::OS };
    let head = format!("FilmCraft {}", crate::os_window::display_version());
    let mut rest = format!("Build architecture: {}", std::env::consts::ARCH);
    if let Some(info) = adapter {
        rest.push_str(&format!("\nGPU: {}\nGraphics backend: {:?}", info.name, info.backend));
        for (label, value) in [("GPU driver", info.driver), ("GPU driver details", info.driver_info)] {
            if !value.trim().is_empty() {
                rest.push_str(&format!("\n{label}: {value}"));
            }
        }
    } else {
        rest.push_str("\nPreview compositor: CPU");
    }
    let fallback = format!("Operating system: {platform}");
    let report = collect_now.then(|| compose(&head, &os_block(&fallback), &rest));
    let os = Arc::new(Mutex::new(None::<String>));
    #[cfg(not(target_arch = "wasm32"))]
    if diagnostics::available() {
        let delivery = Delivery { output: Arc::clone(&os), wake: ctx.clone(), fallback: fallback.clone(), block: None };
        let spawned = std::thread::Builder::new().name("filmcraft-system-info".into()).spawn(move || {
            let mut delivery = delivery;
            delivery.block = Some(os_block(&delivery.fallback));
        });
        if let Err(error) = spawned {
            log::warn!("can't collect the system information on a worker: {error}");
            os.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert_with(|| without_details(&fallback));
        }
    } else {
        *os.lock().unwrap_or_else(PoisonError::into_inner) = Some(fallback);
    }
    #[cfg(target_arch = "wasm32")]
    {
        *os.lock().unwrap_or_else(PoisonError::into_inner) = Some(fallback);
    }
    app.system_info = Some(SystemInfo { head, rest, os, announced: false, copy_error: None });
    ctx.request_repaint();
    report
}

pub(crate) fn show_system_info(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    let Some(info) = app.system_info.as_mut() else { return };
    let os = info.os.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let text = os.map(|os| compose(&info.head, &os, &info.rest));
    if text.is_some() && !info.announced {
        info.announced = true;
        announce(ui.ctx(), tl!("System information is ready to copy"), Politeness::Polite);
    }
    let copy_error = info.copy_error.clone();
    let mut open = true;
    let mut copied = None;
    let prompt = Prompt::new(tl!("System Info"), tl!("Copy these details into your bug report."))
        .automation_key("systemInfo")
        .opened(Bind::bound(&mut open))
        .extras(|ui| {
            let Some(text) = text.as_deref() else {
                Text::new(tl!("Collecting system information…")).show(ui);
                return;
            };
            let _ = SelectableText::new(tl!("System information"), text).multiline().automation_key("systemInfo.report").show(ui);
            if let Some(error) = copy_error.as_ref() {
                Text::new(error.clone()).show(ui);
            }
            if Button::new(tl!("Copy")).automation_key("systemInfo.copy").show(ui).clicked() {
                copied = Some(ClipboardHandle::of(ui.ctx()).offer(&[ClipItem::Text(Arc::from(text))]));
            }
        })
        .answers([FooterButton::new(tl!("Close"), DialogRole::Cancel).key("close")]);
    let shown = craft::ui::runtime::env::with_env(ui, super::dialogs::small_window, |ui| prompt.show(ui));
    if shown.picked.is_some() || shown.closed.is_some() || !open {
        app.system_info = None;
        return;
    }
    let Some(result) = copied else { return };
    match result {
        Ok(Written::Written) => {
            announce(ui.ctx(), tl!("System information copied"), Politeness::Polite);
            if let Some(info) = app.system_info.as_mut() {
                info.copy_error = None;
            }
        }
        // a write the clipboard fenced off kept what the user had copied; nothing was copied, and nothing failed
        Ok(_) => {}
        Err(error) => {
            let message = tlf!("Couldn't copy the system information: {error}", error = error.to_string());
            announce(ui.ctx(), message.clone(), Politeness::Assertive);
            if let Some(info) = app.system_info.as_mut() {
                info.copy_error = Some(message.to_string());
            }
        }
    }
}
