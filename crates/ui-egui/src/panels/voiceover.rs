//! Voice-over recording from the timeline: the audio track header's microphone button and the
//! Voice-Over Record Settings dialog. Recording itself is the engine's `audio.voiceover.*`
//! commands; this module ties them to playback (start from the capture start, restart the capture
//! when the audio clock really starts, stop with playback or after the post-roll past the Out
//! point) and draws the countdown.
//!
//! Automation ids: `timeline.track.<A1…>.voiceover` (click: record on that track / stop; right-
//! click: menu), `timeline.track.<A1…>.voiceover.settings` (menu entry), and in the dialog
//! `voiceover.source`, `voiceover.source.<device name>`, `voiceover.input`, `voiceover.input.<i>`,
//! `voiceover.name`, `voiceover.countdown`, `voiceover.preroll`, `voiceover.postroll`,
//! `voiceover.ok`, `voiceover.cancel`; the countdown overlay is `voiceover.countdown.overlay`.
//! UI commands: `voiceover.recordToggle {track?}` and `voiceover.settingsDialog`.

use std::collections::HashMap;

use craft::theme::variant::Tone;
use craft::timeline::{ActionId, TrackAction};
use craft::ui::contract::{Bind, Props as _};
use craft::ui::display::StatusCard;
use craft::ui::patterns::form_dialogs::{DialogFields, FieldValue, HostedParamDialog, Param, ParamDialog, ParamKind, ParamResult};
use craft::ui::runtime::env::UnitKind;
use craft::ui::sections::{DialogRole, FooterButton};
use craft::ui::style::TypeRole;
use filmcraft_project::{TrackId, TrackKind};
use filmcraft_time::Tick;
use serde_json::{Value, json};

use super::command_forms::{self, Accepted, ActionDone, FormOwner};
use crate::FilmcraftApp;

/// Start recording on `track` (None = the engine's choice), or stop the recording in progress.
pub fn toggle(app: &mut FilmcraftApp, track: Option<u64>) -> Result<Value, String> {
    if app.session.voiceover.recording() {
        if app.playback.playing {
            app.stop(); // runs `audio.voiceover.stop` (see `on_stop`)
            return Ok(json!({"recording": false}));
        }
        return stop(app);
    }
    if app.playback.playing {
        app.stop();
    }
    let p = match track {
        Some(t) => json!({"track": t}),
        None => json!({}),
    };
    let r = app.session.execute("audio.voiceover.start", p).map_err(|e| e.to_string())?;
    let from = Tick(r["captureStart"].as_i64().unwrap_or(0));
    app.session.set_playhead(from);
    app.play(1.0);
    app.ui.status = tl!("Recording voice-over…").into();
    Ok(r)
}

fn stop(app: &mut FilmcraftApp) -> Result<Value, String> {
    let t = app.session.playhead();
    let r = app.session.execute("audio.voiceover.stop", json!({"time": t.0})).map_err(|e| e.to_string())?;
    app.ui.status = match r["path"].as_str() {
        Some(p) => tlf!("Voice-over recorded: {p}", p),
        None => tl!("Voice-over recording stopped (nothing recorded)").into(),
    };
    Ok(r)
}

/// Playback (and the audio clock) really started: capture from here.
pub fn on_play(app: &mut FilmcraftApp) {
    if app.session.voiceover.recording() {
        let t = app.session.playhead();
        if let Err(e) = app.session.execute("audio.voiceover.sync", json!({"time": t.0})) {
            app.ui.status = e.to_string();
        }
    }
}

/// Playback stopped: finish the take.
pub fn on_stop(app: &mut FilmcraftApp) {
    if app.session.voiceover.recording()
        && let Err(e) = stop(app)
    {
        app.ui.status = e;
    }
}

/// Countdown cue beeps of the recording in progress, for an output at `sr`: (start sample, tone).
pub fn cues(s: &filmcraft_engine::Session, sr: u32) -> (Vec<i64>, Vec<f32>) {
    match &s.voiceover.rec {
        Some(rec) if s.prefs.voice_over.countdown_sound_cues => {
            let at = filmcraft_engine::voiceover::cue_times(rec.capture_start, rec.record_start).into_iter().map(|t| t.to_units_floor(sr as i64)).collect();
            (at, filmcraft_engine::voiceover::cue_tone(sr))
        }
        _ => (Vec::new(), Vec::new()),
    }
}

/// Add the cue beeps that fall in the output block starting at device sample `cursor`.
pub fn mix_cues(buf: &mut [f32], ch: usize, cursor: i64, cues: &(Vec<i64>, Vec<f32>)) {
    let (at, tone) = cues;
    for &c in at {
        mix_cue(buf, ch, cursor, c, tone.iter().copied());
    }
}

fn mix_cue(buf: &mut [f32], ch: usize, cursor: i64, at: i64, tone: impl ExactSizeIterator<Item = f32>) {
    // Most callbacks fall outside every cue. Skip them before the tone is generated, which would
    // otherwise run the whole cue for each past beep on the device thread.
    let end = at.saturating_add(i64::try_from(tone.len()).unwrap_or(i64::MAX));
    if at >= cursor.saturating_add(i64::try_from(buf.len() / ch.max(1)).unwrap_or(i64::MAX)) || end <= cursor {
        return;
    }
    let cue_offset = usize::try_from(cursor.saturating_sub(at).max(0)).unwrap_or(usize::MAX);
    let frame_offset = usize::try_from(at.saturating_sub(cursor).max(0)).unwrap_or(usize::MAX);
    for (frame, x) in buf.chunks_exact_mut(ch.max(1)).skip(frame_offset).zip(tone.skip(cue_offset)) {
        for s in frame {
            *s += x;
        }
    }
}

/// Apply capture mute and countdown cues to the frames the device is about to play.
pub(crate) fn playback_output(s: &filmcraft_engine::Session, timeline_rate: u32, device_rate: u32) -> impl Fn(i64, &mut [f32], usize) + Send + 'static + use<> {
    let mute = s.prefs.audio.mute_sequence_playback_during_recording;
    let capture = s.voiceover.playback_cues();
    move |cursor, buf, ch| {
        let Some((first, count)) = capture() else { return };
        if mute {
            buf.fill(0.0);
        }
        let mut at = first.to_units_floor(i64::from(timeline_rate));
        for _ in 0..count {
            mix_cue(buf, ch, cursor, at, filmcraft_engine::voiceover::cue_samples(device_rate));
            at = at.saturating_add(i64::from(timeline_rate));
        }
    }
}

/// UI commands `voiceover.recordToggle {track?}` and `voiceover.settingsDialog`. The settings
/// dialog opens only for the menu (`dialogs`); from `engine.execute` (#1540) the command answers
/// the voice-over settings instead, as `audio.voiceover.settings` does.
pub fn route(app: &mut FilmcraftApp, ctx: &egui::Context, id: &str, p: &Value, dialogs: bool) -> Option<Result<Value, String>> {
    match id {
        "voiceover.recordToggle" => {
            let track = match p.get("track") {
                None => None,
                Some(v) => {
                    let seq = app.session.active_sequence()?;
                    match filmcraft_engine::mixer::strip_ref(seq, v) {
                        Some(t) => Some(t.0),
                        None => return Some(Err(format!("no audio track {v}"))),
                    }
                }
            };
            Some(toggle(app, track))
        }
        "voiceover.settingsDialog" if !dialogs => Some(app.session.execute("audio.voiceover.settings", json!({})).map_err(|e| e.to_string())),
        "voiceover.settingsDialog" => Some(open_settings(app, ctx)),
        _ => None,
    }
}

/// The `source` field holds the device name itself ("" is the default input), so a saved device
/// that is no longer listed never collides with an option id.
struct SettingsOwner {
    channels: HashMap<String, u16>,
    /// The Source choices' devices by choice id: `0` is Default Input (no device name), then the devices.
    sources: Vec<String>,
}

/// The device of the Source choice `fields` holds: choice ids are the numbers the automation keys
/// (`voiceover.source.<i>`) have always used, `0` for Default Input.
fn source_of<'a>(sources: &'a [String], fields: &DialogFields) -> &'a str {
    fields.text("source").and_then(|id| id.parse::<usize>().ok()).and_then(|i| sources.get(i)).map_or("", String::as_str)
}

impl SettingsOwner {
    fn count(&self, fields: &DialogFields) -> u16 {
        self.channels.get(source_of(&self.sources, fields)).copied().unwrap_or(1).clamp(1, 64)
    }
}

impl FormOwner for SettingsOwner {
    fn edited(&mut self, _app: &mut FilmcraftApp, form: &mut HostedParamDialog, keys: &[String]) {
        if keys.iter().any(|key| key == "source") {
            let input = form.fields().text("input").and_then(|v| v.parse::<u16>().ok()).unwrap_or(0);
            let input = input.min(self.count(form.fields()) - 1);
            form.set_field("input", FieldValue::Text(input.to_string()));
        }
    }

    fn action(&mut self, app: &mut FilmcraftApp, form: &mut HostedParamDialog, id: &str) -> ActionDone {
        if id != "discard" {
            return ActionDone::Stay;
        }
        match app.session.execute("audio.voiceover.stop", json!({"discard": true})) {
            Ok(_) => {
                if app.playback.playing {
                    app.stop();
                }
                app.ui.status = tl!("Voice-over take discarded").into();
                ActionDone::Close
            }
            Err(e) => {
                let message = e.to_string();
                app.ui.status = message.clone();
                form.refuse(Some(message.into()));
                ActionDone::Stay
            }
        }
    }

    fn accept(&mut self, app: &mut FilmcraftApp, _: &egui::Context, result: &ParamResult) -> Accepted {
        let fields = &result.fields;
        let p = json!({
            "source": source_of(&self.sources, fields),
            "inputChannel": fields.text("input").and_then(|v| v.parse::<u32>().ok()).unwrap_or(0),
            "name": fields.text("name").unwrap_or(""),
            "countdownSoundCues": fields.bool("countdown").unwrap_or(false),
            "prerollSeconds": fields.number("preroll").unwrap_or(0.0),
            "postrollSeconds": fields.number("postroll").unwrap_or(0.0),
        });
        match app.session.execute("audio.voiceover.settings", p) {
            Ok(_) => Accepted::Close,
            Err(e) => {
                let message = e.to_string();
                app.ui.status = message.clone();
                Accepted::Refused(message)
            }
        }
    }
}

/// Open the Voice-Over settings dialog.
pub(crate) fn open_settings(app: &mut FilmcraftApp, ctx: &egui::Context) -> Result<Value, String> {
    let v = app.session.execute("audio.voiceover.settings", json!({})).map_err(|e| e.to_string())?;
    let prefs = app.session.prefs.voice_over.clone();
    let devices: Vec<String> = v["devices"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect()).unwrap_or_default();
    let default = app.session.prefs.audio_hardware.default_input.clone();
    let mut channels = HashMap::new();
    if let Some(input) = app.session.voiceover.input.as_ref() {
        channels.insert(String::new(), input.channels(&default));
        channels.extend(input.device_channels(&devices));
    }
    channels.insert(prefs.source.clone(), v["channels"].as_u64().unwrap_or(0).min(u64::from(u16::MAX)) as u16);
    // Default Input, the devices, and a saved device that is not connected now, which stays chosen
    let mut sources = vec![String::new()];
    sources.extend(devices.iter().cloned());
    if !sources.contains(&prefs.source) {
        sources.push(prefs.source.clone());
    }
    let chosen = sources.iter().position(|s| *s == prefs.source).unwrap_or(0);
    let mut fields = DialogFields::new();
    fields.set("source", chosen.to_string());
    fields.set("input", prefs.input_channel.min(63).to_string());
    let owner = SettingsOwner { channels: channels.clone(), sources: sources.clone() };
    let form = HostedParamDialog::new(ctx, "voiceover", fields, move |fields| {
        let count = channels.get(source_of(&sources, fields)).copied().unwrap_or(1).clamp(1, 64);
        let current = fields.text("input").and_then(|v| v.parse::<u16>().ok()).unwrap_or(0).min(63);
        let sources: Vec<_> = sources
            .iter()
            .enumerate()
            .map(|(i, name)| (i.to_string(), if name.is_empty() { tl!("Default Input").into() } else { name.clone().into() }))
            .collect();
        let inputs = (0..count.max(current + 1)).map(|c| (c.to_string(), tlf!("Channel {n}", n = c + 1).into())).collect();
        ParamDialog::new(
            "voiceover",
            tl!("Voice-Over Record Settings"),
            vec![
                Param::new("name", tl!("Name"), ParamKind::text(prefs.name.clone())),
                Param::new("source", tl!("Source"), ParamKind::choice(sources, Some("0".into()))),
                Param::new("input", tl!("Input"), ParamKind::choice(inputs, Some("0".into()))),
                Param::new("countdown", tl!("Countdown Sound Cues"), ParamKind::bool(prefs.countdown_sound_cues)),
                Param::number("preroll", tl!("Pre-roll"), prefs.preroll_seconds, 0.1, 1).bounds(Some(0.0), Some(60.0)).unit(UnitKind::Seconds),
                Param::number("postroll", tl!("Post-roll"), prefs.postroll_seconds, 0.1, 1).bounds(Some(0.0), Some(60.0)).unit(UnitKind::Seconds),
                Param::read_only_text(
                    "help",
                    "",
                    tl!("Playback starts the pre-roll before the playhead (or the In point); with In/Out marked, recording punches in and out there."),
                )
                .full_width(),
            ],
        )
        .values(Bind::bound(fields))
        // Production's row: Discard take (while recording), Cancel, then the accented OK.
        .extra_buttons(vec![("discard".to_owned(), FooterButton::new(tl!("Discard take"), DialogRole::Other).stays_open(true).start_place(0))])
        .button_places(2, 1)
        .accent_ok(true)
    });
    command_forms::open(app, ctx, form, Box::new(owner))
}

/// Update the discard action on the open settings form.
pub(crate) fn poll(app: &mut FilmcraftApp, ctx: &egui::Context) {
    super::dialogs::host(ctx).with(|host| {
        if let Some(id) = host.open_dialogs().into_iter().find(|dialog| dialog.key.as_deref() == Some("voiceover")).map(|dialog| dialog.id)
            && let Some(form) = host.get_dyn_mut(id).and_then(|dialog| dialog.downcast_mut::<HostedParamDialog>())
        {
            form.set_action_shown("discard", app.voiceover_shown_recording());
        }
    });
}

/// The voice-over record button as an owned `TrackAction`.
pub(crate) struct TrackActionData {
    /// The action's id.
    pub id: craft::timeline::ActionId,
    /// The action's icon.
    pub icon: &'static str,
    /// The action's label.
    pub label: &'static str,
    /// Whether the action is on.
    pub on: Option<bool>,
    /// The one-item menu.
    pub menu: [(craft::timeline::ActionId, &'static str); 1],
}

impl TrackActionData {
    /// The borrowed action for `TrackInfo::actions`.
    pub(crate) fn action(&self) -> craft::timeline::TrackAction<'_> {
        let action = TrackAction::new(self.id, self.icon, self.label).menu(&self.menu).kind(craft::timeline::ActionKind::Record);
        if let Some(on) = self.on { action.on(on) } else { action }
    }
}

/// The voice-over record action of `track`.
pub(crate) fn track_action(app: &FilmcraftApp, track: TrackId) -> Option<TrackActionData> {
    if !app.session.active_sequence()?.track(track).is_some_and(|t| t.kind == TrackKind::Audio) {
        return None;
    }
    let on = app.session.voiceover.rec.as_ref().is_some_and(|rec| rec.track == track) || app.holds.voiceover.is_some_and(|hold| hold.track == track);
    Some(TrackActionData {
        id: ActionId::new("voiceover"),
        // Production's track header microphone: an outlined capsule on its stand, filling the button.
        icon: "track_mic",
        label: if on { tl!("Stop Voice-over Recording") } else { tl!("Voice-over Record") },
        on: Some(on),
        menu: [(ActionId::new("voiceover.settings"), tl!("Voice-Over Record Settings…"))],
    })
}

/// Runs the reported action `action` of `track`.
pub(crate) fn on_action(app: &mut FilmcraftApp, ctx: &egui::Context, track: TrackId, action: craft::timeline::ActionId) {
    let result = if action == ActionId::new("voiceover") {
        toggle(app, Some(track.0))
    } else if action == ActionId::new("voiceover.settings") {
        open_settings(app, ctx)
    } else {
        return;
    };
    if let Err(e) = result {
        app.ui.status = e;
    }
}

/// Every frame: the countdown and the punch-out stop.
pub(crate) fn step(app: &mut FilmcraftApp) {
    if app.holds.voiceover.is_some() {
        return;
    }
    let Some(rec) = app.session.voiceover.rec.as_ref() else { return };
    if app.session.voiceover.input.as_ref().and_then(|input| input.error()).is_some() {
        app.stop();
        return;
    }
    if app.playback.playing
        && rec.punch_out.is_some_and(|out| app.session.playhead() >= out + Tick::from_seconds_f64(app.session.prefs.voice_over.postroll_seconds))
    {
        app.stop();
    }
}

/// The countdown overlay at the top of the Program monitor, whose panel is `body`.
pub(crate) fn overlay(app: &mut FilmcraftApp, ui: &mut egui::Ui, body: egui::Rect) {
    // The countdown's digit is large; the phase words are a title, as production's 20-point phase line.
    let (text, role) = if let Some(hold) = app.holds.voiceover {
        match hold.phase {
            crate::control_holds::Phase::Countdown(n) => (n.to_string(), TypeRole::Display),
            crate::control_holds::Phase::Recording => (tl!("● Recording").into(), TypeRole::Title),
            crate::control_holds::Phase::Postroll => (tl!("Post-roll").into(), TypeRole::Title),
        }
    } else {
        let Some(rec) = app.session.voiceover.rec.as_ref().filter(|_| app.playback.playing) else { return };
        let now = app.session.playhead();
        if now < rec.record_start {
            (((rec.record_start - now).seconds().ceil().max(1.0) as i64).to_string(), TypeRole::Display)
        } else if rec.punch_out.is_some_and(|out| now >= out) {
            (tl!("Post-roll").into(), TypeRole::Title)
        } else {
            (tl!("● Recording").into(), TypeRole::Title)
        }
    };
    // One card through every phase: it keeps the room of a digit and of the phases' words, so it does not jump as the
    // count runs out.
    StatusCard::new(text)
        .tone(Tone::Bad)
        .role(role)
        .reserve(TypeRole::Display, ["0"])
        .reserve(TypeRole::Title, [tl!("● Recording"), tl!("Post-roll")])
        .automation_key("voiceover.countdown.overlay")
        .show_over(ui, body, egui::Align2::CENTER_TOP);
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::mix_cue;

    /// A cue tone that counts the samples the callback asks it to generate.
    struct Counted<'a>(std::ops::Range<usize>, &'a Cell<usize>);

    impl Iterator for Counted<'_> {
        type Item = f32;
        fn next(&mut self) -> Option<f32> {
            self.1.set(self.1.get() + 1);
            self.0.next().map(|_| 0.5)
        }
        fn size_hint(&self) -> (usize, Option<usize>) {
            self.0.size_hint()
        }
    }

    impl ExactSizeIterator for Counted<'_> {}

    #[test]
    fn cues_outside_the_callback_cost_nothing_and_overlapping_ones_mix_the_overlap() {
        let generated = Cell::new(0);
        let mut buf = [0.0; 8];
        // already finished, and still to come
        mix_cue(&mut buf, 2, 10_000, 0, Counted(0..4800, &generated));
        mix_cue(&mut buf, 2, 0, 10_000, Counted(0..4800, &generated));
        assert_eq!(generated.get(), 0, "a cue that does not overlap the block must not be generated");
        assert!(buf.iter().all(|x| *x == 0.0));

        // the last two frames of a four-frame cue land on the first two frames of the block
        mix_cue(&mut buf, 2, 100, 98, Counted(0..4, &generated));
        assert_eq!(buf, [0.5, 0.5, 0.5, 0.5, 0.0, 0.0, 0.0, 0.0]);
    }
}
