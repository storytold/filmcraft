//! AAF and OMF export settings.
use crate::FilmcraftApp;
use crate::panels::command_forms::{self, Accepted, FormOwner};
use craft::host::PickRequest;
use craft::ui::patterns::form_dialogs::{DialogFields, HostedParamDialog, Param, ParamDialog, ParamKind, ParamResult};
use serde_json::{Value, json};

const RATES: [u32; 4] = [32_000, 44_100, 48_000, 96_000];

/// Opens the AAF or OMF settings for the menu command `id`.
pub fn open(app: &mut FilmcraftApp, ctx: &egui::Context, id: &str) -> Result<Value, String> {
    let omf = id == "file.exportOmf";
    let title = app.session.state.active_sequence.and_then(|s| app.session.project.item(s)).map(|i| i.name.clone()).unwrap_or_default();
    let sr = app.session.active_sequence().map(|q| q.settings.sample_rate).filter(|r| RATES.contains(r)).unwrap_or(48_000);
    // The sequence the settings are for: the export writes it even when another one is made active meanwhile.
    let sequence = app.session.state.active_sequence.map(|s| s.0);
    let key = if omf { "omfExport" } else { "aafExport" };
    let available = craft::host::Host::try_of_ctx(ctx).is_some_and(|host| {
        let files = host.files();
        files.can_pick() || files.browser_saves()
    });
    let default_title = title.clone();
    let form = HostedParamDialog::new(ctx, key, DialogFields::new(), move |fields| {
        let mut rows = Vec::new();
        if omf {
            rows.push(Param::new("title", tl!("OMF Title:"), ParamKind::text(title.clone())));
        } else {
            // Production's uncaptioned check boxes stood in the control column, under the radio groups.
            rows.push(Param::new("mixdownVideo", tl!("Mixdown video"), ParamKind::bool(false)).check_caption(""));
        }
        let audio = if omf {
            vec![("embedded".into(), tl!("Encapsulate").into()), ("separate".into(), tl!("Separate Audio").into())]
        } else {
            vec![("embedded".into(), tl!("Embed").into()), ("separate".into(), tl!("Separate Files").into()), ("linked".into(), tl!("Link to Media").into())]
        };
        rows.push(Param::new("audio", tl!("Audio:"), ParamKind::radio(audio, Some("embedded".into()))).options_after_caption());
        let mut formats = vec![("wav".into(), "Broadcast Wave".into()), ("aiff".into(), "AIFF".into())];
        if !omf {
            formats.push(("mxf".into(), "OP-Atom MXF".into()));
        }
        rows.push(
            Param::new("audioFormat", tl!("Audio File Format:"), ParamKind::radio(formats, Some("wav".into())))
                .options_after_caption()
                .enabled_when("audio", "separate"),
        );
        rows.push(
            Param::new(
                "sampleRate",
                tl!("Sample Rate:"),
                ParamKind::radio(RATES.into_iter().map(|r| (r.to_string(), r.to_string().into())).collect(), Some(sr.to_string())),
            )
            .options_after_caption(),
        );
        rows.push(
            Param::new(
                "bitDepth",
                tl!("Bits per Sample:"),
                ParamKind::radio([16, 24].into_iter().map(|b| (b.to_string(), b.to_string().into())).collect(), Some("16".into())),
            )
            .options_after_caption(),
        );
        rows.push(
            Param::new("trimAudio", tl!("Trim audio files"), ParamKind::bool(omf))
                .check_caption(tl!("Rendering:"))
                .enabled_when_in("audio", ["embedded", "separate"]),
        );
        let mut handles =
            Param::new("handles", tl!("Handle Frames:"), ParamKind::int(Some(0), Some(10_000), if omf { 30 } else { 0 })).enabled_when("trimAudio", true);
        if fields.text("audio") == Some("linked") {
            handles = handles.disabled();
        }
        rows.push(handles);
        rows.push(
            Param::new("renderAudioEffects", tl!("Render audio clip effects"), ParamKind::bool(false))
                .check_caption("")
                .enabled_when_in("audio", ["embedded", "separate"]),
        );
        rows.push(Param::new("breakoutToMono", tl!("Breakout to mono"), ParamKind::bool(false)).check_caption(""));
        // Production's rows stood 30 px apart.
        ParamDialog::new(key, if omf { tl!("OMF Export Settings") } else { tl!("AAF Export Settings") }, rows)
            .row_gap(craft::ui::contract::Gap::Stack)
            // Production's captions stood at the row start, "Audio File Format:" and the rest left-aligned.
            .env(|values| {
                values.set(craft::ui::contract::CaptionAlign::Start);
            })
            // Production accented OK after Cancel.
            .accent_ok(true)
    });
    command_forms::open(app, ctx, form, Box::new(Owner { omf, available, title: default_title, sequence }))
}

struct Owner {
    omf: bool,
    available: bool,
    title: String,
    sequence: Option<u64>,
}

impl FormOwner for Owner {
    fn accept(&mut self, app: &mut FilmcraftApp, ctx: &egui::Context, result: &ParamResult) -> Accepted {
        let fields = &result.fields;
        if !self.available {
            app.ui.status = "no save dialog available: run the command with a `path`".into();
            return Accepted::Close;
        }
        let title = fields.text("title").unwrap_or(&self.title).to_owned();
        let stem = if title.is_empty() { "Sequence".to_string() } else { title.replace(['/', '\\', ':'], "_") };
        let (ext, filter) = if self.omf { ("omf", "OMF") } else { ("aaf", "AAF") };
        let request = PickRequest::save("interchange").filter(filter, &[ext]).file_name(format!("{stem}.{ext}")).suggested_extension(ext);
        let audio = fields.text("audio").unwrap_or("embedded").to_owned();
        let mut params = json!({
            "breakoutToMono": fields.bool("breakoutToMono").unwrap_or(false),
            "audio": audio,
            "audioFormat": fields.text("audioFormat").unwrap_or("wav"),
            "sampleRate": fields.text("sampleRate").and_then(|s| s.parse::<u32>().ok()).unwrap_or(48_000),
            "bitDepth": fields.text("bitDepth").and_then(|s| s.parse::<u16>().ok()).unwrap_or(16),
            "trimAudio": fields.bool("trimAudio").unwrap_or(false) && audio != "linked",
            "handles": fields.int("handles").unwrap_or(0),
            "renderAudioEffects": fields.bool("renderAudioEffects").unwrap_or(false) && audio != "linked",
        });
        if self.omf {
            params["title"] = json!(title);
        } else {
            params["mixdownVideo"] = json!(fields.bool("mixdownVideo").unwrap_or(false));
        }
        if let Some(sequence) = self.sequence {
            params["sequence"] = json!(sequence);
        }
        let cmd = if self.omf { "file.exportOmf" } else { "file.exportAaf" };
        // The browser's save panel takes bytes, not a path: the export is written where the web host downloads it.
        if let Some(path) = crate::native_dialogs::browser_export_path(ctx, &format!("{stem}.{ext}")) {
            export(app, cmd, params, path);
            return Accepted::Close;
        }
        app.pick_ui(request, move |app, picked| {
            let Some(path) = picked.first_path() else { return };
            export(app, cmd, params, path.to_string_lossy().into_owned());
        });
        Accepted::Close
    }
}

/// Runs the export `cmd` with the settings `params` to `path`.
fn export(app: &mut FilmcraftApp, cmd: &str, mut params: Value, path: String) {
    params["path"] = json!(path);
    match app.session.execute(cmd, params) {
        Ok(v) => app.ui.status = tlf!("Exported {path}", path = v["path"].as_str().unwrap_or_default()),
        Err(e) => app.ui.status = e.to_string(),
    }
}
