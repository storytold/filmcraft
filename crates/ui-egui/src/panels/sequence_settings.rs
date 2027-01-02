//! Hosted forms for sequence settings and new sequences.

use craft::ui::contract::{Bind, Politeness, announce};
use craft::ui::patterns::form_dialogs::{DialogFields, HostedParamDialog, Param, ParamDialog, ParamKind, ParamResult, ParamTab};
use filmcraft_color::{HlgSdr, WorkingSpace};
use filmcraft_project::{AudioChannels, SequenceSettings};
use filmcraft_time::{FrameRate, TimeDisplay};
use serde_json::{Map, Value, json};

use super::command_forms::{self, Accepted, ActionDone, FormOwner};
use crate::{FilmcraftApp, i18n::t};

const NOT_YET: &str = "Not supported in FilmCraft yet";
const LINEAR: &str = "FilmCraft always composites in linear light";
/// The Timebase list (frames per second as num/den), Premiere's common rates.
const TIMEBASES: [(i64, i64); 15] = [
    (10, 1),
    (12, 1),
    (25, 2),
    (15, 1),
    (24_000, 1001),
    (24, 1),
    (25, 1),
    (30_000, 1001),
    (30, 1),
    (48, 1),
    (50, 1),
    (60_000, 1001),
    (60, 1),
    (120_000, 1001),
    (120, 1),
];
const SAMPLE_RATES: [u32; 5] = [32_000, 44_100, 48_000, 88_200, 96_000];
const MIXES: [&str; 4] = ["Stereo", "Mono", "5.1", "Adaptive"];

fn mix_name(c: AudioChannels) -> &'static str {
    match c {
        AudioChannels::Mono => "Mono",
        AudioChannels::Stereo => "Stereo",
        AudioChannels::Surround51 => "5.1",
        AudioChannels::Adaptive => "Adaptive",
    }
}

#[derive(Clone)]
struct SettingsValues {
    name: String,
    bin: Option<u64>,
    video_tracks: u32,
    audio_tracks: u32,
    fps_num: i64,
    fps_den: i64,
    width: u32,
    height: u32,
    scale_motion: bool,
    drop_frame: bool,
    preserve_drop_frame: bool,
    display: TimeDisplay,
    mix: String,
    sample_rate: u32,
    max_render_quality: bool,
    working_space: String,
    wide_gamut: bool,
    auto_tone_map: bool,
    hlg_sdr: String,
}

impl SettingsValues {
    fn from_fields(f: &DialogFields, cur: &SequenceSettings, bin: Option<u64>) -> Self {
        let rate = parse_rate(f.text("timebase").unwrap_or(""), cur.frame_rate);
        let video = f.text("videoDisplay").unwrap_or("tc");
        let display = match video {
            "feet16" => TimeDisplay::Feet16,
            "feet35" => TimeDisplay::Feet35,
            "frames" => TimeDisplay::Frames,
            _ => TimeDisplay::Timecode,
        };
        Self {
            name: f.text("name").unwrap_or("").into(),
            bin,
            video_tracks: f.int("tracks.video").unwrap_or(3).max(0) as u32,
            audio_tracks: f.int("tracks.audio").unwrap_or(3).max(0) as u32,
            fps_num: rate.num,
            fps_den: rate.den,
            width: f.int("width").unwrap_or(i64::from(cur.width)).max(0) as u32,
            height: f.int("height").unwrap_or(i64::from(cur.height)).max(0) as u32,
            scale_motion: f.bool("scaleMotion").unwrap_or(true),
            drop_frame: match video {
                "df" => true,
                "ndf" | "tc" => false,
                _ => cur.drop_frame,
            },
            preserve_drop_frame: !matches!(video, "df" | "ndf" | "tc"),
            display,
            mix: f.text("channelFormat").unwrap_or(mix_name(cur.audio_master)).into(),
            sample_rate: f.text("sampleRate").and_then(|v| v.parse().ok()).unwrap_or(cur.sample_rate),
            max_render_quality: f.bool("maxRenderQuality").unwrap_or(cur.max_render_quality),
            working_space: f.text("workingSpace").unwrap_or(cur.color.working.id()).into(),
            wide_gamut: f.bool("wideGamut").unwrap_or(cur.color.wide_gamut),
            auto_tone_map: f.bool("autoToneMap").unwrap_or(cur.color.auto_tone_map),
            hlg_sdr: f.text("hlgSdr").unwrap_or(cur.color.hlg_sdr.id()).into(),
        }
    }
}

fn parse_rate(value: &str, fallback: FrameRate) -> FrameRate {
    value.split_once('/').and_then(|(n, d)| Some(FrameRate { num: n.parse().ok()?, den: d.parse().ok()? }.sane())).unwrap_or(fallback)
}
fn rate(d: &SettingsValues) -> FrameRate {
    FrameRate { num: d.fps_num, den: d.fps_den }.sane()
}
/// "16:9" for a frame size, or "1.90:1" when the reduced ratio has no small integer form.
fn aspect(w: u32, h: u32) -> String {
    let g = gcd(w, h).max(1);
    let (a, b) = (w / g, h / g);
    if a <= 64 && b <= 64 {
        format!("{a}:{b}")
    } else if h > 0 {
        format!("{:.2}:1", f64::from(w) / f64::from(h))
    } else {
        String::new()
    }
}
/// The width a `w` x `h` frame with `par` pixels shows at, in square pixels (rounded).
fn display_width(w: u32, h: u32, par: (u32, u32)) -> u32 {
    let dw = filmcraft_project::conformed_size((w, h), par, (1, 1)).0.round();
    if dw >= f64::from(u32::MAX) { u32::MAX } else { dw.max(0.0) as u32 }
}
fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}
fn timebase_label(r: FrameRate) -> String {
    tlf!("{rate} frames/second", rate = r.label())
}
/// The Video Display Format choices for a timebase: drop-frame / non-drop-frame timecode for the
/// NTSC rates, plain timecode otherwise (`(id, label)`).
fn timecode_formats(r: FrameRate) -> Vec<(&'static str, String)> {
    if r.supports_drop_frame() {
        vec![("df", tlf!("{rate} fps Drop-Frame Timecode", rate = r.label())), ("ndf", tlf!("{rate} fps Non Drop-Frame Timecode", rate = r.label()))]
    } else {
        vec![("tc", tlf!("{rate} fps Timecode", rate = r.label()))]
    }
}
fn par_label(par: (u32, u32)) -> String {
    if par.0 == par.1 {
        tl!("Square Pixels (1.0)").into()
    } else if par.1 > 0 {
        tlf!("Custom ({ratio})", ratio = format!("{:.4}", f64::from(par.0) / f64::from(par.1)))
    } else {
        tl!("Custom").into()
    }
}

/// The parameters for `sequence.settings` that differ from `cur` (and the sequence's name
/// `cur_name`); empty when nothing changed. A blank name keeps the current one.
fn changes(d: &SettingsValues, cur: &SequenceSettings, cur_name: &str) -> Map<String, Value> {
    let mut p = Map::new();
    let name = d.name.trim();
    if !name.is_empty() && name != cur_name {
        p.insert("name".into(), json!(name));
    }
    let r = rate(d);
    if r != cur.frame_rate {
        p.insert("fps".into(), json!(r.as_f64()));
    }
    if (d.width, d.height) != (cur.width, cur.height) {
        p.insert("width".into(), json!(d.width));
        p.insert("height".into(), json!(d.height));
        p.insert("scaleMotion".into(), json!(d.scale_motion));
    }
    let df = d.drop_frame && r.supports_drop_frame();
    if !d.preserve_drop_frame && df != (cur.drop_frame && cur.frame_rate.supports_drop_frame()) {
        p.insert("dropFrame".into(), json!(df));
    }
    if d.display != cur.display {
        p.insert("videoDisplay".into(), json!(d.display.id()));
    }
    if d.mix != mix_name(cur.audio_master) {
        p.insert("mix".into(), json!(d.mix));
    }
    if d.sample_rate != cur.sample_rate {
        p.insert("sampleRate".into(), json!(d.sample_rate));
    }
    if d.max_render_quality != cur.max_render_quality {
        p.insert("maxRenderQuality".into(), json!(d.max_render_quality));
    }
    if d.working_space != cur.color.working.id() {
        p.insert("workingSpace".into(), json!(d.working_space));
    }
    if d.wide_gamut != cur.color.wide_gamut {
        p.insert("wideGamut".into(), json!(d.wide_gamut));
    }
    if d.auto_tone_map != cur.color.auto_tone_map {
        p.insert("autoToneMap".into(), json!(d.auto_tone_map));
    }
    if d.hlg_sdr != cur.color.hlg_sdr.id() {
        p.insert("hlgSdr".into(), json!(d.hlg_sdr));
    }
    p
}
fn new_sequence_params(d: &SettingsValues) -> (Map<String, Value>, Map<String, Value>) {
    let mut p = Map::new();
    let name = d.name.trim();
    if !name.is_empty() {
        p.insert("name".into(), json!(name));
    }
    p.insert("width".into(), json!(d.width));
    p.insert("height".into(), json!(d.height));
    p.insert("fps".into(), json!(rate(d).as_f64()));
    p.insert("sampleRate".into(), json!(d.sample_rate));
    p.insert("mix".into(), json!(d.mix));
    if let Some(bin) = d.bin {
        p.insert("bin".into(), json!(bin));
    }
    p.insert("video".into(), json!(d.video_tracks.min(256)));
    p.insert("audio".into(), json!(d.audio_tracks.min(256)));
    let after = SequenceSettings { frame_rate: rate(d), width: d.width, height: d.height, sample_rate: d.sample_rate, ..Default::default() };
    let mut rest = changes(d, &after, name);
    rest.retain(|k, _| matches!(k.as_str(), "dropFrame" | "videoDisplay" | "maxRenderQuality"));
    (p, rest)
}

struct Owner {
    ctx: egui::Context,
    cur: SequenceSettings,
    name: String,
    bin: Option<u64>,
    new_sequence: bool,
    /// The drop-frame choice the edits made, apart from the display: a new timebase or a picked
    /// timecode format sets it, and a film display chosen after keeps it. `None` while untouched.
    drop_frame: Option<bool>,
    /// The sequence the form edits (`sequence.settings` edits the active one): none for a new sequence.
    sequence: Option<u64>,
}
impl FormOwner for Owner {
    fn edited(&mut self, _app: &mut FilmcraftApp, form: &mut HostedParamDialog, keys: &[String]) {
        if keys.iter().any(|k| k == "timebase") {
            let r = parse_rate(form.fields().text("timebase").unwrap_or(""), self.cur.frame_rate);
            self.drop_frame = Some(r.supports_drop_frame());
            if matches!(form.fields().text("videoDisplay"), Some("df" | "ndf" | "tc")) {
                form.set_field("videoDisplay", if r.supports_drop_frame() { "df" } else { "tc" }.to_string().into());
            }
        }
        if keys.iter().any(|k| k == "videoDisplay") {
            match form.fields().text("videoDisplay") {
                Some("df") => self.drop_frame = Some(true),
                Some("ndf") => self.drop_frame = Some(false),
                _ => {}
            }
        }
    }
    fn action(&mut self, _: &mut FilmcraftApp, form: &mut HostedParamDialog, id: &str) -> ActionDone {
        if id == "swapDimensions" {
            let width = form.fields().int("height").unwrap_or(i64::from(self.cur.height));
            let height = form.fields().int("width").unwrap_or(i64::from(self.cur.width));
            form.set_field("width", width.into());
            form.set_field("height", height.into());
            announce(&self.ctx, tlf!("Frame size: {width} by {height} pixels", width, height), Politeness::Polite);
        }
        ActionDone::Stay
    }
    fn accept(&mut self, app: &mut FilmcraftApp, _: &egui::Context, result: &ParamResult) -> Accepted {
        // The form compares its fields with the sequence it opened for; another one made active meanwhile would take
        // the difference.
        if !self.new_sequence && app.session.state.active_sequence.map(|s| s.0) != self.sequence {
            return Accepted::Refused(tlf!(
                "These are the settings of “{name}”, which is no longer the active sequence. Cancel and open Sequence Settings again.",
                name = self.name
            ));
        }
        let fields = &result.fields;
        let mut d = SettingsValues::from_fields(fields, &self.cur, self.bin);
        // a film display keeps the drop-frame choice the edits made before it
        if d.preserve_drop_frame
            && let Some(drop_frame) = self.drop_frame
        {
            d.drop_frame = drop_frame;
            d.preserve_drop_frame = false;
        }
        let result = if self.new_sequence {
            let (p, rest) = new_sequence_params(&d);
            // the settings `file.newSequence` has no parameter for go on the new sequence in the
            // same undo step: one Undo takes the whole New Sequence back
            app.session.edit_group("New Sequence", |session| {
                session
                    .execute("file.newSequence", Value::Object(p))
                    .and_then(|_| if rest.is_empty() { Ok(Value::Null) } else { session.execute("sequence.settings", Value::Object(rest)) })
            })
        } else {
            let p = changes(&d, &self.cur, &self.name);
            if p.is_empty() { Ok(Value::Null) } else { app.session.execute("sequence.settings", Value::Object(p)) }
        };
        match result {
            Ok(_) => Accepted::Close,
            Err(e) => Accepted::Refused(e.to_string()),
        }
    }
}

fn make_form(app: &mut FilmcraftApp, ctx: &egui::Context, cur: SequenceSettings, name: String, bin: Option<u64>, new_sequence: bool) {
    let mut rates = TIMEBASES.to_vec();
    if !rates.contains(&(cur.frame_rate.num, cur.frame_rate.den)) {
        rates.insert(0, (cur.frame_rate.num, cur.frame_rate.den));
    }
    let mut samples = SAMPLE_RATES.to_vec();
    if !samples.contains(&cur.sample_rate) {
        samples.insert(0, cur.sample_rate);
    }
    let mut fields = DialogFields::new();
    fields.set("name", name.clone());
    fields.set("timebase", format!("{}/{}", cur.frame_rate.num, cur.frame_rate.den));
    fields.set(
        "videoDisplay",
        if cur.display == TimeDisplay::Timecode {
            if cur.frame_rate.supports_drop_frame() { if cur.drop_frame { "df" } else { "ndf" } } else { "tc" }
        } else {
            cur.display.id()
        },
    );
    let audio_samples = app.session.project.settings.audio_display_samples;
    let build_cur = cur.clone();
    let form = HostedParamDialog::command(ctx, "sequenceSettings", fields, move |fields| {
        let r = parse_rate(fields.text("timebase").unwrap_or(""), build_cur.frame_rate);
        let mut formats: Vec<_> = timecode_formats(r).into_iter().map(|(id, label)| (id.to_string(), label.into())).collect();
        formats
            .extend([TimeDisplay::Feet16, TimeDisplay::Feet35, TimeDisplay::Frames].into_iter().map(|d| (d.id().to_string(), t(d.label()).to_string().into())));
        let fixed = |key, label, value: String| Param::read_only_text(key, label, value).disabled().tooltip(t(NOT_YET).to_string());
        let width = fields.int("width").unwrap_or(i64::from(build_cur.width)).max(0) as u32;
        let height = fields.int("height").unwrap_or(i64::from(build_cur.height)).max(0) as u32;
        let channels = match fields.text("channelFormat").unwrap_or(mix_name(build_cur.audio_master)) {
            "Mono" => "1",
            "5.1" => "6",
            "Adaptive" => "—",
            _ => "2",
        };
        let general = vec![
            Param::new("name", tl!("Sequence Name"), ParamKind::text("")),
            fixed("editingMode", tl!("Editing Mode"), tl!("Custom").into()),
            Param::new(
                "timebase",
                tl!("Timebase"),
                ParamKind::choice(rates.iter().map(|&(num, den)| (format!("{num}/{den}"), timebase_label(FrameRate { num, den }).into())).collect(), None),
            )
            // Production lists every rate in the open Timebase list (q841).
            .lists_every_option(),
            // Production framed each group's rows in a box with its title.
            Param::framed(tl!("Video")),
            // Keep the labels after the numbers and the changing ratio on the swap button's row.
            Param::new("width", tl!("Frame Size"), ParamKind::int(Some(1), Some(i64::from(filmcraft_project::MAX_FRAME_SIDE)), i64::from(build_cur.width))),
            Param::content_line("width.label", tl!("horizontal")).beside_previous(),
            Param::new(
                "height",
                tl!("vertical frame size"),
                ParamKind::int(Some(1), Some(i64::from(filmcraft_project::MAX_FRAME_SIDE)), i64::from(build_cur.height)),
            )
            .hide_caption()
            .beside_previous(),
            Param::content_line("height.label", tl!("vertical")).beside_previous(),
            Param::read_only_text("aspect", tl!("Display Aspect Ratio"), aspect(display_width(width, height, build_cur.par), height))
                .action("swapDimensions", tl!("Swap Width and Height")),
            Param::new("scaleMotion", tl!("Scale motion effects proportionally when changing frame size"), ParamKind::bool(true)),
            fixed("par", tl!("Pixel Aspect Ratio"), par_label(build_cur.par)),
            fixed("fields", tl!("Fields"), tl!("No Fields (Progressive Scan)").into()),
            Param::new("videoDisplay", tl!("Display Format"), ParamKind::choice(formats, None)),
            Param::framed(tl!("Audio")),
            Param::new(
                "channelFormat",
                tl!("Channel Format"),
                ParamKind::choice(MIXES.iter().map(|m| (m.to_string(), t(m).to_string().into())).collect(), Some(mix_name(build_cur.audio_master).into())),
            ),
            fixed("channels", tl!("Number of Channels"), channels.into()).beside_previous(),
            Param::new(
                "sampleRate",
                tl!("Sample Rate"),
                ParamKind::choice(samples.iter().map(|hz| (hz.to_string(), format!("{hz} Hz").into())).collect(), Some(build_cur.sample_rate.to_string())),
            ),
            fixed("audioDisplay", tl!("Display Format"), if audio_samples { tl!("Audio Samples") } else { tl!("Milliseconds") }.into()),
            Param::framed(tl!("Video Previews")),
            // Configure… and Reset sit after their rows' values, disabled with the rows: FilmCraft has no
            // preview codec options to configure nor a preview size apart from the frame size to reset.
            fixed("previewFormat", tl!("Preview File Format"), "QuickTime".into()).action("configurePreview", tl!("Configure…")),
            fixed("previewCodec", tl!("Codec"), build_cur.preview_codec.clone()),
            fixed("previewWidth", tl!("Width"), width.to_string()),
            fixed("previewHeight", tl!("Height"), height.to_string()).action("resetPreviewSize", tl!("Reset")),
            Param::new("maxBitDepth", tl!("Maximum Bit Depth"), ParamKind::bool(build_cur.max_bit_depth)).disabled().tooltip(t(NOT_YET).to_string()),
            // Production set the two preview checks on one row.
            Param::new("maxRenderQuality", tl!("Maximum Render Quality"), ParamKind::bool(build_cur.max_render_quality)).beside_previous(),
            Param::new("linearColor", tl!("Composite in Linear Color"), ParamKind::bool(true)).disabled().tooltip(t(LINEAR).to_string()),
            Param::section_end("previewsEnd"),
        ];
        let mut tabs = vec![ParamTab::new(tl!("General"), general).key("general")];
        if new_sequence {
            tabs.push(
                ParamTab::new(
                    tl!("Tracks"),
                    vec![
                        Param::new("tracks.video", tl!("Video"), ParamKind::int(Some(0), Some(256), 3)).unit_label(tl!("tracks")),
                        Param::new("tracks.audio", tl!("Audio"), ParamKind::int(Some(0), Some(256), 3)).unit_label(tl!("tracks")),
                    ],
                )
                .key("tracks"),
            );
        } else {
            tabs.push(
                ParamTab::new(
                    tl!("Color Management"),
                    vec![
                        Param::new(
                            "workingSpace",
                            tl!("Working Color Space"),
                            ParamKind::choice(
                                WorkingSpace::ALL.into_iter().map(|w| (w.id().to_string(), t(w.label()).to_string().into())).collect(),
                                Some(build_cur.color.working.id().into()),
                            ),
                        ),
                        Param::new("wideGamut", tl!("Wide gamut color (composite in BT.2020)"), ParamKind::bool(build_cur.color.wide_gamut)),
                        Param::new("autoToneMap", tl!("Auto Tone Map Media (HDR and log into SDR)"), ParamKind::bool(build_cur.color.auto_tone_map)),
                        Param::new(
                            "hlgSdr",
                            tl!("HLG to SDR"),
                            ParamKind::choice(
                                HlgSdr::ALL.into_iter().map(|h| (h.id().to_string(), t(h.label()).to_string().into())).collect(),
                                Some(build_cur.color.hlg_sdr.id().into()),
                            ),
                        ),
                    ],
                )
                .key("color"),
            );
            tabs.push(
                ParamTab::new(
                    tl!("VR Properties"),
                    vec![
                        fixed("vr.projection", tl!("Projection"), tl!("None").into()),
                        fixed("vr.layout", tl!("Layout"), tl!("Monoscopic").into()),
                        // Production's one row: "Captured View: [0°] Horizontal [0°] Vertical".
                        fixed("vr.horizontal", tl!("Captured View"), "0°".into()),
                        Param::content_line("vr.horizontal.label", tl!("Horizontal")).disabled().beside_previous(),
                        fixed("vr.vertical", "", "0°".into()).beside_previous(),
                        Param::content_line("vr.vertical.label", tl!("Vertical")).disabled().beside_previous(),
                    ],
                )
                .key("vr")
                .read_only(None),
            );
        }
        ParamDialog::command("sequenceSettings", if new_sequence { tl!("New Sequence") } else { tl!("Sequence Settings") }, Vec::<Param>::new())
            .shaped(command_forms::width(craft::ui::contract::LeastWidth::Points(560)))
            .tabs(tabs)
            .values(Bind::bound(fields))
    });
    // The menu route answers for the opener; a refused open leaves nothing to show.
    let sequence = if new_sequence { None } else { app.session.state.active_sequence.map(|s| s.0) };
    let _ = command_forms::open(app, ctx, form, Box::new(Owner { ctx: ctx.clone(), cur, name, bin, new_sequence, sequence, drop_frame: None }));
}

/// Open settings for the active sequence.
pub fn open(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let Some(sequence) = app.session.active_sequence() else { return };
    let cur = sequence.settings.clone();
    let name = app.session.state.active_sequence.and_then(|id| app.session.project.item(id)).map(|i| i.name.clone()).unwrap_or_default();
    make_form(app, ctx, cur, name, None, false)
}
/// Open the new sequence form in the selected bin.
pub fn open_new(app: &mut FilmcraftApp, ctx: &egui::Context, bin: Option<Option<u64>>) {
    let name = format!("Sequence {:02}", app.session.project.sequences().count() + 1);
    let bin = bin.unwrap_or_else(|| crate::panels::project::shown_bin(app));
    make_form(app, ctx, SequenceSettings::default(), name, bin, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A drop-frame rate offers drop-frame and non-drop-frame timecode, drop-frame first; any
    /// other rate offers its one timecode.
    #[test]
    fn display_formats_follow_the_timebase() {
        let _english = crate::i18n::English::hold();
        let film = timecode_formats(FrameRate::FPS_23_976);
        assert_eq!(film.iter().map(|(id, _)| *id).collect::<Vec<_>>(), ["tc"]);
        assert!(film[0].1.contains("23.976"), "{film:?}");
        let ntsc = timecode_formats(FrameRate::FPS_29_97);
        assert_eq!(ntsc.iter().map(|(id, _)| *id).collect::<Vec<_>>(), ["df", "ndf"]);
        assert!(ntsc[0].1.contains("29.97") && ntsc[0].1.contains("Drop-Frame") && !ntsc[0].1.contains("Non"), "{ntsc:?}");
    }

    #[test]
    fn aspect_labels() {
        assert_eq!(aspect(1920, 1080), "16:9");
        assert_eq!(aspect(640, 360), "16:9");
        assert_eq!(aspect(1080, 1920), "9:16");
        assert_eq!(aspect(1440, 1080), "4:3");
        assert_eq!(aspect(4096, 2160), "1.90:1");
        assert_eq!(aspect(display_width(1440, 1080, (4, 3)), 1080), "16:9");
        assert_eq!(aspect(display_width(1280, 1080, (3, 2)), 1080), "16:9");
        assert_eq!(display_width(u32::MAX, 1, (8, 1)), u32::MAX);
        assert_eq!(display_width(1440, 1080, (0, 0)), 1440);
    }
    #[test]
    fn new_sequence_sends_its_settings_to_the_command() {
        let cur = SequenceSettings::default();
        let mut f = DialogFields::new();
        f.set("name", " Shorts ");
        f.set("width", 1080_i64);
        f.set("height", 1920_i64);
        f.set("tracks.video", 2_i64);
        f.set("tracks.audio", 4_i64);
        let (p, rest) = new_sequence_params(&SettingsValues::from_fields(&f, &cur, Some(7)));
        assert_eq!(
            Value::Object(p),
            json!({"name":"Shorts","width":1080,"height":1920,"fps":24_000.0/1001.0,"sampleRate":48_000,"mix":"Stereo","video":2,"audio":4,"bin":7})
        );
        assert!(rest.is_empty());
        f.set("name", " ");
        f.set("timebase", "30000/1001");
        f.set("videoDisplay", "df");
        f.set("maxRenderQuality", true);
        let (p, rest) = new_sequence_params(&SettingsValues::from_fields(&f, &cur, None));
        assert!(p.get("name").is_none());
        assert_eq!(Value::Object(rest), json!({"dropFrame":true,"maxRenderQuality":true}));
    }
    #[test]
    fn only_changed_settings_are_sent() {
        let cur = SequenceSettings::default();
        let mut f = DialogFields::new();
        assert!(changes(&SettingsValues::from_fields(&f, &cur, None), &cur, "").is_empty());
        f.set("name", " ");
        f.set("width", 1280_i64);
        f.set("height", 720_i64);
        f.set("maxRenderQuality", true);
        let p = changes(&SettingsValues::from_fields(&f, &cur, None), &cur, "Sequence");
        assert_eq!(Value::Object(p), json!({"width":1280,"height":720,"scaleMotion":true,"maxRenderQuality":true}));
        let mut f = DialogFields::new();
        f.set("videoDisplay", "df");
        assert!(changes(&SettingsValues::from_fields(&f, &cur, None), &cur, "").is_empty());
        f.set("timebase", "30000/1001");
        assert_eq!(Value::Object(changes(&SettingsValues::from_fields(&f, &cur, None), &cur, "")), json!({"fps":30_000.0/1001.0,"dropFrame":true}));
        let drop_cur = SequenceSettings { frame_rate: FrameRate::FPS_29_97, drop_frame: true, ..cur.clone() };
        f.set("timebase", "25/1");
        f.set("videoDisplay", "frames");
        let film = changes(&SettingsValues::from_fields(&f, &drop_cur, None), &drop_cur, "");
        assert!(!film.contains_key("dropFrame"), "film displays preserve the existing drop-frame choice");
        let mut f = DialogFields::new();
        f.set("name", "  Rough Cut  ");
        let d = SettingsValues::from_fields(&f, &cur, None);
        assert_eq!(Value::Object(changes(&d, &cur, "Sequence 01")), json!({"name":"Rough Cut"}));
        assert!(changes(&d, &cur, "Rough Cut").is_empty());
        f.set("name", "   ");
        assert!(changes(&SettingsValues::from_fields(&f, &cur, None), &cur, "Sequence 01").is_empty());
    }
}
