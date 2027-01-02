//! Audio during scrubbing (#211): Settings ▸ Audio ▸ "Play audio while scrubbing in Source and
//! Program Monitors" (`audio.scrubAudio`, Shift+S), off by default. With it off, holding Alt (Option on a Mac) while the
//! playhead is dragged plays the sound for as long as the key is held; Shift snaps the playhead.
//!
//! While a playhead moves with a mouse button down (the Timeline ruler, a monitor's scrub bar,
//! a dragged timecode) and playback is stopped, a short grain of sound plays from the new position:
//! the sequence's, or for the Source playhead the sound of the Source monitor's clip. One output stream stays open for the whole scrub: each move only re-aims it,
//! so the device is not reopened every frame. The stream closes when the button is released and
//! the grain has played, or when playback starts. With the setting on, a step by whole frames (the arrow keys, a
//! monitor's step buttons) plays a grain too (#5258).
//!
//! The grain plays on [`ScrubOut`], a separate output from playback's: opening an output stream
//! starts the OS audio engine, which can take most of a second (0.5-1 s measured on WASAPI,
//! #2633), and `cpal::Stream` is `!Send`. An implementation opens the stream on a thread that
//! keeps owning it and returns at once, so a press or a drag never waits for the device.

use std::sync::{Arc, Mutex, PoisonError};

use filmcraft_project::ItemId;
use filmcraft_time::Tick;

use crate::FilmcraftApp;
use crate::panels::monitor::Which;

/// Length of the grain played after each move.
pub const GRAIN_S: f64 = 0.08;
/// Fade in / out at the grain's ends, so it doesn't click.
const RAMP_S: f64 = 0.004;
/// How long the stream stays open after the last move once the button is up.
const LINGER_S: f64 = 0.25;
/// How long, in seconds, a [`ScrubOut`] keeps its stream open after the last command it is sent: a
/// [`play`](ScrubOut::play), or the [`stop`](ScrubOut::stop) the UI sends once the button is up.
pub const KEEP_S: u64 = 5;
/// How long an open stream goes without another `play` while it is moved: well under [`KEEP_S`], so a long drag never
/// meets a stream that has closed. After a longer silence the stream may have closed, and the next grain plays again.
const REFRESH_S: f64 = KEEP_S as f64 / 2.0;

/// The scrub grain's output, separate from playback's.
///
/// Opening a device stream can take most of a second (WASAPI starts the audio engine; 0.5-1 s
/// measured on Realtek, #2633), and `cpal::Stream` is `!Send`, so an implementation opens it on a
/// thread that then owns it. [`play`](ScrubOut::play) must return at once: it is called from the
/// frame that moves the playhead.
pub trait ScrubOut {
    /// The rate the grain is mixed at, known without opening the stream.
    fn sample_rate(&self) -> u32;
    /// Play `fill`, opening the output if needed, until the next one; the stream closes [`KEEP_S`] seconds after the
    /// last command it gets. Returns at once.
    fn play(&mut self, fill: Box<dyn FnMut(&mut [f32], usize) + Send>);
    /// The device may be given back; the output closes when its own linger ends.
    fn stop(&mut self);
    /// Give the device back now: playback is about to open its own stream, and a device that
    /// takes one stream at a time (a raw ALSA `hw:` device, an exclusive-mode output) must be
    /// free by then. May wait briefly for the stream to close.
    fn release(&mut self) {
        self.stop();
    }
    /// Apply Settings ▸ Audio Hardware: the next grain opens the new device.
    fn configure(&mut self, _hw: &filmcraft_engine::settings::AudioHardwarePrefs, _document_rate: Option<u32>) {}
}

/// What the audio callback plays next: `left` of `total` frames from `cursor`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Grain {
    cursor: i64,
    left: i64,
    total: i64,
}

impl Grain {
    /// Ends it: one not heard yet is dropped, and one under way fades out over `ramp` frames.
    fn end(&mut self, ramp: i64) {
        let done = self.total - self.left;
        self.left = if done == 0 { 0 } else { self.left.min(ramp) };
        self.total = done + self.left;
    }
}

/// The active sequence and the Source clip, each with its playhead.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Playheads {
    sequence: (Option<ItemId>, Tick),
    source: (Option<ItemId>, Tick),
}

/// A step by whole frames: the monitor it was in, and where it left the playheads.
#[derive(Clone, Copy, Debug)]
struct Step {
    monitor: Which,
    at: Playheads,
}

/// What a scrub plays.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Sound {
    Sequence(ItemId),
    Source(ItemId),
}

#[derive(Default)]
pub struct ScrubAudio {
    grain: Arc<Mutex<Grain>>,
    /// The scrub stream is open.
    open: bool,
    /// What the open stream plays, and when it was last told to.
    sound: Option<(Sound, f64)>,
    /// The frames a grain fades over.
    ramp: i64,
    last_tick: Option<Tick>,
    last_source: Option<(ItemId, Tick)>,
    last_move: f64,
    /// The last step, for as long as the playheads stay where it left them.
    stepped: Option<Step>,
    /// A grain of the Source clip that did not decode, for the status line.
    failure: Arc<Mutex<Option<String>>>,
}

impl ScrubAudio {
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// The output device was stopped under the stream: the next grain reopens it.
    pub(crate) fn device_stopped(&mut self) {
        self.open = false;
    }

    /// Ends the current grain: an output still opening must not play it late.
    pub(crate) fn end_grain(&self) {
        self.grain.lock().unwrap_or_else(PoisonError::into_inner).end(self.ramp);
    }
}

impl FilmcraftApp {
    /// Once a frame: play a grain when a playhead was stepped or moved under a held mouse button, with the setting on
    /// or Alt held.
    pub(crate) fn scrub_audio(&mut self, ctx: &egui::Context) {
        // The linger counts frames' own time (egui's clock), not the host clock, so a slow
        // frame cannot close a stream the next press would reuse.
        let (now, down, alt) = ctx.input(|i| (i.time, i.pointer.any_down(), i.modifiers.alt));
        if self.scrub_tick(now, down, alt) {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(LINGER_S));
        }
    }

    /// A command just stepped the playhead of `monitor` by whole frames.
    pub(crate) fn note_step(&mut self, monitor: Which) {
        self.scrub.stepped = Some(Step { monitor, at: self.playheads() });
    }

    /// The monitor of the last step, if the playheads are still where it left them. Its sound ends when they are not.
    fn stepped_monitor(&mut self) -> Option<Which> {
        let step = self.scrub.stepped?;
        if step.at == self.playheads() {
            return Some(step.monitor);
        }
        self.scrub.stepped = None;
        self.scrub.end_grain();
        None
    }

    fn playheads(&self) -> Playheads {
        let state = &self.session.state;
        Playheads { sequence: (state.active_sequence, self.session.playhead()), source: (state.source_item, state.source_playhead) }
    }

    /// `FilmcraftApp::scrub_audio` with the clock, the button and the hold key's state given. Returns whether
    /// the scrub stream is still open.
    pub fn scrub_tick(&mut self, now: f64, down: bool, hold: bool) -> bool {
        let ph = self.session.playhead();
        let prev = self.scrub.last_tick.replace(ph);
        let source = self.session.state.source_item.map(|item| (item, self.session.state.source_playhead));
        let prev_source = std::mem::replace(&mut self.scrub.last_source, source);
        let stepped = self.stepped_monitor();
        if self.playback.playing || self.source_playback.clock.playing {
            // playback (Program or Source) owns the playback output: it stopped the scrub stream
            // when it started, and the scrub must not stop it when the button is released. The
            // scrub's own output (a separate device) is closed here (#2633).
            if self.scrub.open {
                self.scrub.open = false;
                if let Some(out) = self.scrub_out.as_mut() {
                    out.stop();
                }
            }
            return false;
        }
        if let Some(error) = self.scrub.failure.lock().unwrap_or_else(PoisonError::into_inner).take() {
            self.ui.status = error;
        }
        let on = self.session.prefs.audio.scrub_audio || hold;
        if !on {
            self.scrub.end_grain();
        } else if (down || stepped == Some(Which::Program)) && prev.is_some_and(|p| p != ph) {
            if let Some(sequence) = self.session.state.active_sequence {
                self.scrub_grain(Sound::Sequence(sequence), ph, now);
            }
        } else if (down || stepped == Some(Which::Source))
            && let (Some((was, from)), Some((item, at))) = (prev_source, source)
            && was == item
            && from != at
        {
            self.scrub_grain(Sound::Source(item), at, now);
        }
        // Letting go of the hold key sends nothing, so the stream stays open, silent, for up to KEEP_S (the output's
        // own timeout) and the next move after that opens it again; it is stopped here once the button is up.
        if self.scrub.open && !down && now - self.scrub.last_move >= LINGER_S {
            if let Some(out) = self.scrub_out.as_mut() {
                out.stop();
            } else if let Some(a) = self.audio.as_mut() {
                a.stop();
            }
            self.scrub.open = false;
        }
        self.scrub.open
    }

    /// Aim the scrub stream at `at` of `sound` (opening it if needed) and play one grain.
    fn scrub_grain(&mut self, sound: Sound, at: Tick, now: f64) {
        let sr = match self.scrub_out.as_ref() {
            Some(out) => out.sample_rate(),
            None => self.audio.as_ref().map_or(0, |a| a.sample_rate()),
        };
        if sr == 0 {
            return;
        }
        let warm = self.scrub.sound.is_some_and(|(playing, since)| {
            // playback's own output closes only when it is stopped
            playing == sound && (self.scrub_out.is_none() || now - since < REFRESH_S)
        });
        let total = ((GRAIN_S * sr as f64) as i64).max(1);
        let grain = Grain { cursor: at.to_units_floor(sr as i64), left: total, total };
        if self.scrub.open && warm {
            *self.scrub.grain.lock().unwrap_or_else(PoisonError::into_inner) = grain;
            self.scrub.last_move = now;
            return;
        }
        // The device can still call the previous mixer, even if this source has no audio.
        self.scrub.end_grain();
        let mix: Box<dyn FnMut(i64, &mut [f32], usize) + Send> = match sound {
            Sound::Sequence(id) => Box::new(crate::audio::scrub_mix(&self.session, id, sr)),
            Sound::Source(id) => {
                let failure = self.scrub.failure.clone();
                let failed = move |e: String| *failure.lock().unwrap_or_else(PoisonError::into_inner) = Some(e);
                match crate::source_playback::scrub_mix(&self.session, id, sr, failed) {
                    Ok(Some(mix)) => mix,
                    Ok(None) => return,
                    Err(e) => {
                        self.ui.status = e;
                        return;
                    }
                }
            }
        };
        self.scrub.grain = Arc::new(Mutex::new(grain));
        self.scrub.ramp = ((RAMP_S * sr as f64) as i64).max(1);
        self.scrub.last_move = now;
        self.scrub.sound = Some((sound, now));
        let fill = grain_fill(mix, self.scrub.grain.clone(), self.scrub.ramp);
        if let Some(out) = self.scrub_out.as_mut() {
            // Opens on the output's own thread: a cold device takes ~0.6 s, too long for this frame.
            self.scrub.open = true;
            out.play(fill);
        } else if let Some(a) = self.audio.as_mut() {
            a.stop();
            match a.start(fill) {
                Ok(_) => self.scrub.open = true,
                Err(e) => {
                    self.scrub.open = false;
                    log::warn!("audio output unavailable for scrubbing: {e}");
                }
            }
        }
    }
}

/// The scrub stream's callback: the rest of the current grain (faded at its ends), then silence.
fn grain_fill(mut mix: impl FnMut(i64, &mut [f32], usize) + Send + 'static, grain: Arc<Mutex<Grain>>, ramp: i64) -> Box<dyn FnMut(&mut [f32], usize) + Send> {
    Box::new(move |buf: &mut [f32], ch: usize| {
        let ch = ch.max(1);
        let n = (buf.len() / ch) as i64;
        let (g, take) = {
            let mut g = grain.lock().unwrap_or_else(PoisonError::into_inner);
            let now = *g;
            let take = g.left.clamp(0, n);
            g.cursor = g.cursor.saturating_add(take);
            g.left -= take;
            (now, take)
        };
        buf.fill(0.0);
        let Some(part) = buf.get_mut(..(take as usize).saturating_mul(ch)) else { return };
        if part.is_empty() {
            return;
        }
        mix(g.cursor, part, ch);
        let done = g.total - g.left;
        for (i, frame) in part.chunks_mut(ch).enumerate() {
            let pos = done + i as i64;
            let gain = (pos.min(g.total - 1 - pos) as f32 / ramp as f32).clamp(0.0, 1.0);
            frame.iter_mut().for_each(|s| *s *= gain);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dock::PanelKind;

    fn run(fill: &mut Box<dyn FnMut(&mut [f32], usize) + Send>, frames: usize) -> Vec<f32> {
        let mut buf = vec![9.0; frames * 2];
        fill(&mut buf, 2);
        buf
    }

    #[test]
    fn a_grain_plays_once_from_its_cursor_then_silence() {
        let grain = Arc::new(Mutex::new(Grain { cursor: 1000, left: 300, total: 300 }));
        let starts = Arc::new(Mutex::new(Vec::new()));
        let seen = starts.clone();
        let mix = move |c: i64, b: &mut [f32], _: usize| {
            seen.lock().unwrap().push(c);
            b.fill(1.0);
        };
        let mut fill = grain_fill(mix, grain.clone(), 10);
        let a = run(&mut fill, 256);
        let b = run(&mut fill, 256);
        let c = run(&mut fill, 256);
        assert_eq!(*starts.lock().unwrap(), vec![1000, 1256], "continues where it left off");
        assert_eq!(a[0], 0.0, "fades in");
        assert_eq!(a[200], 1.0);
        assert!(b[..44 * 2].iter().all(|s| *s < 1.0 + f32::EPSILON) && b[43 * 2 + 1] < 0.2, "fades out at its end");
        assert!(b[44 * 2..].iter().all(|s| *s == 0.0), "then silence");
        assert!(c.iter().all(|s| *s == 0.0));
        // a new move re-aims it
        *grain.lock().unwrap() = Grain { cursor: 5000, left: 300, total: 300 };
        run(&mut fill, 256);
        assert_eq!(starts.lock().unwrap().last(), Some(&5000));
    }

    type Fill = Box<dyn FnMut(&mut [f32], usize) + Send>;

    /// An output that keeps the callback it was started with.
    struct Out {
        fill: Arc<Mutex<Option<Fill>>>,
    }

    impl crate::AudioOut for Out {
        fn start(&mut self, fill: Fill) -> Result<u32, String> {
            *self.fill.lock().unwrap() = Some(fill);
            Ok(48_000)
        }
        fn stop(&mut self) {
            *self.fill.lock().unwrap() = None;
        }
        fn sample_rate(&self) -> u32 {
            48_000
        }
        fn played_frames(&self) -> Option<u64> {
            None
        }
    }

    fn app(scrub_audio: bool) -> (FilmcraftApp, Arc<Mutex<Option<Fill>>>) {
        let mut s = filmcraft_engine::Session::default();
        s.execute("file.openDemoProject", serde_json::json!({})).unwrap();
        s.prefs.audio.scrub_audio = scrub_audio;
        let mut app = FilmcraftApp::new(s, &egui::Context::default());
        let fill = Arc::new(Mutex::new(None));
        app.audio = Some(Box::new(Out { fill: fill.clone() }));
        (app, fill)
    }

    fn loudness(fill: &Arc<Mutex<Option<Fill>>>) -> f32 {
        let mut g = fill.lock().unwrap();
        let Some(f) = g.as_mut() else { return 0.0 };
        let mut buf = vec![0.0; 4096 * 2]; // more than a grain
        f(&mut buf, 2);
        buf.iter().map(|s| s.abs()).sum()
    }

    /// #2633: a sequence that becomes active while the scrub stream is open must not keep the fill
    /// the previous one built (an open stream only moves its grain cursor, it does not mix again):
    /// the next grain opens it for the sequence that is active now, at the same rate.
    #[test]
    fn a_sequence_change_reopens_an_open_scrub_stream() {
        let mut s = filmcraft_engine::Session::default();
        s.execute("file.newProject", serde_json::json!({"name": "two"})).unwrap();
        s.execute("file.newSequence", serde_json::json!({"name": "A", "video": 1, "audio": 1})).unwrap();
        let first = s.state.active_sequence.unwrap();
        s.execute("file.newSequence", serde_json::json!({"name": "B", "video": 1, "audio": 1})).unwrap();
        s.prefs.audio.scrub_audio = true;
        let mut app = FilmcraftApp::new(s, &egui::Context::default());
        app.apply_prefs(&egui::Context::default());
        let fill: Arc<Mutex<Option<Fill>>> = Arc::new(Mutex::new(None));
        app.audio = Some(Box::new(Out { fill }));
        let rate = app.session.sequence_rate();
        app.session.set_playhead(rate.tick_of(48));
        assert!(!app.scrub_tick(0.0, true, false), "pressing alone plays nothing");
        app.session.set_playhead(rate.tick_of(60));
        assert!(app.scrub_tick(0.02, true, false), "a move opens the stream");
        app.session.execute("sequence.open", serde_json::json!({"item": first.0})).unwrap();
        app.apply_prefs(&egui::Context::default());
        assert!(!app.scrub.is_open(), "the stream the other sequence opened is not reused");
    }

    /// #211: moving the playhead with the button down plays the sequence's sound at the new spot;
    /// releasing the button closes the stream.
    #[test]
    fn scrubbing_plays_a_grain_and_stops_after_release() {
        let (mut app, fill) = app(true);
        let rate = app.session.sequence_rate();
        app.session.set_playhead(rate.tick_of(48));
        assert!(!app.scrub_tick(0.0, true, false), "pressing alone plays nothing");
        app.session.set_playhead(rate.tick_of(60));
        assert!(app.scrub_tick(0.02, true, false), "a move opens the stream");
        assert!(loudness(&fill) > 0.0, "the demo's music is heard");
        assert_eq!(loudness(&fill), 0.0, "one grain, then silence");
        app.session.set_playhead(rate.tick_of(72));
        assert!(app.scrub_tick(0.04, true, false));
        assert!(loudness(&fill) > 0.0, "the next move plays again on the same stream");
        assert!(app.scrub_tick(0.05, false, false), "lingers briefly after release");
        assert!(!app.scrub_tick(0.05 + LINGER_S, false, false), "then closes");
        assert!(fill.lock().unwrap().is_none());
    }

    /// #5258: a step shows the sound at the new frame in the Audio Meters without an output, and plays it with the
    /// setting on. A jump that is no step does neither.
    #[test]
    fn a_step_shows_in_the_audio_meters_and_is_heard_with_the_setting_on() {
        let ctx = egui::Context::default();
        let (close, cover): (fn(&mut FilmcraftApp), fn(&mut FilmcraftApp)) = (
            |app| {
                app.apply_dock(craft::behavior::dock::Action::close(PanelKind::AudioMeters)).unwrap();
            },
            |app| app.ui.keys.maximized = Some(PanelKind::Timeline),
        );
        for (enabled, hide) in [(false, None), (true, None), (true, Some(close)), (false, Some(close)), (false, Some(cover))] {
            let (mut app, fill) = app(enabled);
            let shown = hide.is_none();
            if let Some(hide) = hide {
                hide(&mut app);
            }
            app.session.set_playhead(app.session.sequence_rate().tick_of(60));
            app.scrub_tick(0.0, false, false);
            let mut now = 0.0;
            let mut after = |app: &mut FilmcraftApp, command: &str| {
                now += 1.0;
                app.meters.clear();
                app.session.previews.live.take_meters();
                crate::menus::invoke(app, &ctx, command, serde_json::json!({"monitor": "program"})).unwrap();
                app.scrub_tick(now, false, false);
                let mut level = -90.0f32;
                while app.shows_step(0.0) && level == -90.0 {
                    crate::panels::meters::step(app, &ctx, 0.01);
                    level = app.meters.values().flatten().fold(level, |max, meter| max.max(meter.level));
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                let heard = loudness(&fill) > 0.0;
                app.scrub_tick(now + 0.5, false, false);
                while app.shows_step(0.5) {}
                (heard, level > -60.0)
            };
            for step in ["playhead.stepForward", "playhead.stepBack", "playhead.stepForward5", "playhead.stepBack5"] {
                assert_eq!(after(&mut app, step), (enabled, shown), "{step}, setting {enabled}, meters {shown}");
            }
            assert_eq!(after(&mut app, "playhead.nextEdit"), (false, false), "a jump");
            assert!(!app.scrub.is_open(), "the output closes");
        }
    }

    /// A jump right after a step, in the same frame, stays silent like any other jump; so does one after a step that
    /// was refused.
    #[test]
    fn a_jump_after_a_step_is_not_heard() {
        use crate::state::Mode;
        let (program, source) = (serde_json::json!({"monitor": "program"}), serde_json::json!({"monitor": "source"}));
        let in_program = ("playhead.stepForward", &program);
        let in_source = ("playhead.stepForward", &source);
        let at = |command: &'static str| (command, serde_json::json!({"seconds": 1.0, "time": Tick::from_seconds_f64(1.0).0, "frame": 30}));
        let cases = [
            (Mode::Edit, true, in_program, at("playhead.nextEdit")),
            (Mode::Edit, true, in_program, at("playhead.set")),
            (Mode::Edit, true, in_source, at("source.setPlayhead")),
            (Mode::Edit, true, ("src.stepFwd", &source), at("source.setPlayhead")),
            (Mode::Edit, false, in_source, at("playhead.set")),
            (Mode::Export, true, in_program, at("export.preview.seek")),
        ];
        for (mode, source_open, step, jump) in cases {
            let ctx = egui::Context::default();
            let (mut app, fill) = app(true);
            app.ui.mode = mode;
            if source_open {
                let clip = app.session.project.items.values().find(|i| i.as_media().is_some_and(|m| m.info.has_audio())).unwrap().id;
                app.session.execute("source.open", serde_json::json!({"item": clip.0})).unwrap();
            }
            app.session.set_playhead(app.session.sequence_rate().tick_of(60));
            app.scrub_tick(0.0, false, false);
            let stepped = match step.0 {
                "src.stepFwd" => crate::panels::monitor_transport::source_nav(&mut app, step.0).map_err(|e| e.to_string()),
                _ => crate::menus::invoke(&mut app, &ctx, step.0, step.1.clone()),
            };
            assert_eq!(stepped.is_ok(), source_open || step.1 == &program, "{step:?}: {stepped:?}");
            crate::menus::invoke(&mut app, &ctx, jump.0, jump.1.clone()).unwrap();
            app.scrub_tick(1.0, false, false);
            assert_eq!((loudness(&fill), app.scrub.is_open()), (0.0, false), "{step:?}, then {jump:?}");
        }
    }

    /// The jump comes a frame or two later, before the output has played the step.
    #[test]
    fn a_jump_ends_the_sound_of_the_step_before_it() {
        for jump in ["playhead.nextEdit", "playhead.start"] {
            let ctx = egui::Context::default();
            let (mut app, fill) = app(true);
            app.session.set_playhead(app.session.sequence_rate().tick_of(60));
            app.scrub_tick(0.0, false, false);
            crate::menus::invoke(&mut app, &ctx, "playhead.stepForward", serde_json::json!({"monitor": "program"})).unwrap();
            assert!(app.scrub_tick(0.01, false, false), "the step is heard");
            app.scrub_tick(0.02, false, false);
            assert!(app.scrub.grain.lock().unwrap().left > 0, "and goes on while the playhead stays");
            crate::menus::invoke(&mut app, &ctx, jump, serde_json::json!({"monitor": "program"})).unwrap();
            app.scrub_tick(0.03, false, false);
            assert_eq!(loudness(&fill), 0.0, "{jump}");
        }
    }

    #[test]
    fn a_step_in_one_monitor_does_not_sound_a_jump_in_the_other() {
        let ctx = egui::Context::default();
        let (mut app, _fill) = app(true);
        let clip = app.session.project.items.values().find(|i| i.as_media().is_some_and(|m| m.info.has_audio())).unwrap().id;
        app.session.execute("source.open", serde_json::json!({"item": clip.0})).unwrap();
        let sequence = app.session.state.active_sequence.unwrap();
        let monitors = [("source", "program", Sound::Source(clip)), ("program", "source", Sound::Sequence(sequence))];
        for (now, (stepped, jumped, sound)) in [(1.0, monitors[0]), (2.0, monitors[1])] {
            app.scrub_tick(now, false, false);
            let to = Tick::from_seconds_f64(now);
            match jumped {
                "program" => app.session.set_playhead(to),
                _ => drop(app.session.execute("source.setPlayhead", serde_json::json!({"time": to.0})).unwrap()),
            }
            crate::menus::invoke(&mut app, &ctx, "playhead.stepForward", serde_json::json!({"monitor": stepped})).unwrap();
            app.scrub_tick(now + 0.1, false, false);
            assert_eq!(app.scrub.sound.map(|(sound, _)| sound), Some(sound), "step in {stepped}, jump in {jumped}");
        }
    }

    /// A step into silence empties the meters of every strip, also while the output of the scrub sound is open.
    #[test]
    fn a_step_into_silence_empties_the_audio_meters() {
        let ctx = egui::Context::default();
        for enabled in [false, true] {
            let (mut app, _fill) = app(enabled);
            let rate = app.session.sequence_rate();
            let end = app.session.active_sequence().unwrap().duration();
            app.session.set_playhead(rate.tick_of(rate.frame_at(end) + 10));
            app.scrub_tick(0.0, false, false);
            let loud = craft::audio::ui::meter::ChannelLevel { level: 0.0, peak: Some(0.0) };
            let track = app.session.active_sequence().unwrap().audio_tracks[0].id.0;
            for strip in [filmcraft_render::mixer::MASTER.0, track] {
                app.meters.insert(strip, vec![loud; 2]);
            }
            crate::menus::invoke(&mut app, &ctx, "playhead.stepForward", serde_json::json!({"monitor": "program"})).unwrap();
            app.scrub_tick(1.0, false, false);
            assert_eq!(app.scrub.is_open(), enabled);
            let started = std::time::Instant::now();
            while app.meters.values().flatten().any(|meter| meter.level > -80.0) {
                assert!(started.elapsed().as_secs() < 20, "setting {enabled}: {:?}", app.meters);
                crate::panels::meters::step(&mut app, &ctx, 0.0);
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
    }

    /// A step's levels don't replace those of the frame the playhead was moved to in the meantime.
    #[test]
    fn the_levels_of_a_step_are_dropped_when_the_playhead_moves_on() {
        let ctx = egui::Context::default();
        let (mut app, _fill) = app(false);
        crate::menus::invoke(&mut app, &ctx, "playhead.stepForward", serde_json::json!({"monitor": "program"})).unwrap();
        assert!(app.shows_step(0.0));
        app.session.set_playhead(app.session.playhead() + app.session.sequence_rate().tick_of(40));
        assert!(!app.shows_step(0.0));
        while app.step_meters.is_mixing() {
            std::thread::yield_now();
        }
        assert_eq!(app.take_step(), None);
    }

    /// Nor those of a project opened in the meantime, with the same sequence and playhead.
    #[test]
    fn the_levels_of_a_step_are_dropped_when_another_project_opens() {
        let ctx = egui::Context::default();
        let (mut app, _fill) = app(false);
        crate::menus::invoke(&mut app, &ctx, "playhead.stepForward", serde_json::json!({"monitor": "program"})).unwrap();
        let (sequence, playhead) = (app.session.state.active_sequence, app.session.playhead());
        app.session.execute("file.openDemoProject", serde_json::json!({})).unwrap();
        app.session.set_playhead(playhead);
        assert_eq!(app.session.state.active_sequence, sequence);
        assert!(!app.shows_step(0.0));
    }

    /// A sound shows at its first frame and not before, at every frame rate, stepping there from either side.
    #[test]
    fn a_step_shows_only_the_sound_of_its_own_frame() {
        let ctx = egui::Context::default();
        for fps in [23.976, 24.0, 25.0, 29.97, 60.0] {
            let (mut app, _fill) = app(false);
            let tone = app.session.project.items.values().find(|i| !i.has_video() && i.has_audio() && i.as_media().is_some()).unwrap().id;
            app.session.execute("file.newSequence", serde_json::json!({"name": "Sound at 100", "fps": fps, "video": 1, "audio": 1})).unwrap();
            app.session.execute("timeline.place", serde_json::json!({"item": tone.0, "audioTrack": "A1", "frame": 100})).unwrap();
            let rate = app.session.sequence_rate();
            for (command, from) in [("playhead.stepForward", 94), ("playhead.stepBack", 104)] {
                app.session.set_playhead(rate.tick_of(from));
                for _ in 0..9 {
                    crate::menus::invoke(&mut app, &ctx, command, serde_json::json!({"monitor": "program"})).unwrap();
                    while app.step_meters.is_mixing() {
                        std::thread::yield_now();
                    }
                    let level = app.take_step().unwrap().into_iter().flat_map(|(_, channels)| channels).fold(0.0, f32::max);
                    let frame = rate.frame_at(app.session.playhead());
                    assert_eq!(level > 0.001, frame >= 100, "{fps} fps, {command} to frame {frame}: {level}");
                }
            }
        }
    }

    /// A fader held in the mixer counts for the levels of a step, as it does for the sound.
    #[test]
    fn the_levels_of_a_step_follow_a_held_fader() {
        let ctx = egui::Context::default();
        let (mut app, _fill) = app(false);
        let mut level_after_a_step = |held: Option<f64>| {
            app.session.execute("playhead.set", serde_json::json!({"seconds": 5})).unwrap();
            if let Some(volume) = held {
                app.session.previews.live.hold(filmcraft_render::mixer::MASTER, filmcraft_project::mixer::LANE_VOLUME, volume);
            }
            crate::menus::invoke(&mut app, &ctx, "playhead.stepForward", serde_json::json!({"monitor": "program"})).unwrap();
            while app.step_meters.is_mixing() {
                std::thread::yield_now();
            }
            let peaks = app.take_step().unwrap();
            let (_, master) = peaks.into_iter().find(|(strip, _)| *strip == filmcraft_render::mixer::MASTER.0).unwrap();
            master.into_iter().fold(0.0, f32::max)
        };
        let (full, held) = (level_after_a_step(None), level_after_a_step(Some(-20.0)));
        assert!(full > 0.0 && (held / full - 0.1).abs() < 0.01, "{full} {held}");
    }

    /// Export's seek command feeds the same per-frame pointer scrub path as the monitors.
    #[test]
    fn export_preview_seek_respects_the_shared_scrub_audio_preference() {
        for enabled in [false, true] {
            let (mut app, fill) = app(enabled);
            app.ui.mode = crate::state::Mode::Export;
            app.ui.export.range = "entire".into();
            app.session.set_playhead(app.session.sequence_rate().tick_of(48));
            app.scrub_tick(0.0, true, false);
            crate::panels::export_mode::preview_command(&mut app, "export.preview.seek", &serde_json::json!({"frame": 60})).unwrap();
            assert_eq!(app.scrub_tick(0.02, true, false), enabled);
            if enabled {
                assert!(loudness(&fill) > 0.0, "the export seek auditions the demo's sequence mix");
            } else {
                assert!(fill.lock().unwrap().is_none());
            }
            assert!(!app.scrub_tick(0.03 + LINGER_S, false, false));
            assert!(fill.lock().unwrap().is_none());
        }
    }

    #[test]
    fn nothing_plays_with_the_setting_off_or_while_playing() {
        let (mut app, fill) = app(false);
        let rate = app.session.sequence_rate();
        app.scrub_tick(0.0, true, false);
        app.session.set_playhead(rate.tick_of(60));
        assert!(!app.scrub_tick(0.02, true, false));
        assert!(fill.lock().unwrap().is_none());

        let (mut app, _) = self::app(true);
        app.playback.playing = true;
        app.scrub_tick(0.0, true, false);
        app.session.set_playhead(rate.tick_of(60));
        assert!(!app.scrub_tick(0.02, true, false), "playback owns the device");
    }

    /// With the setting off, the hold key plays the sound while it is down, and it can come and go within one drag.
    #[test]
    fn the_hold_key_plays_the_sound_with_the_setting_off() {
        let (mut app, fill) = app(false);
        let rate = app.session.sequence_rate();
        app.scrub_tick(0.0, true, false);
        let mut now = 0.0;
        for (frame, hold) in [(60, false), (72, true), (84, false), (96, true)] {
            now += 0.02;
            app.session.set_playhead(rate.tick_of(frame));
            app.scrub_tick(now, true, hold);
            assert_eq!(loudness(&fill) > 0.0, hold, "frame {frame}");
        }
        assert!(!app.scrub_tick(now + LINGER_S, false, true), "the release closes it, key held or not");
        assert!(fill.lock().unwrap().is_none());
    }

    /// Letting go of the hold key drops a grain an output still opening has not played, and fades one under way out.
    #[test]
    fn letting_go_of_the_hold_key_ends_its_grain() {
        let (mut app, fill) = app(false);
        let rate = app.session.sequence_rate();
        app.session.set_playhead(rate.tick_of(48));
        app.scrub_tick(0.0, true, false);
        app.session.set_playhead(rate.tick_of(60));
        assert!(app.scrub_tick(0.02, true, true), "the output opens");
        app.scrub_tick(0.04, true, false);
        assert_eq!(loudness(&fill), 0.0, "the key is up before the output plays");

        let before = Grain { cursor: 0, left: 3000, total: 4000 };
        let mut under_way = before;
        under_way.end(200);
        assert!(under_way.left < before.left, "a grain being heard fades out sooner");
        assert_eq!(before.total - before.left, under_way.total - under_way.left, "what was heard stays heard");
        let ended = under_way;
        under_way.end(200);
        assert_eq!(under_way, ended, "a second end changes nothing");
    }

    /// The Source playhead plays the clip in the Source monitor, whatever the sequence plays where it stands.
    #[test]
    fn scrubbing_the_source_plays_its_clip() {
        let (mut app, fill) = app(false);
        // with no sequence, only the clip can be heard
        app.session.state.active_sequence = None;
        let clips: Vec<ItemId> = app.session.project.items.values().filter(|i| i.as_media().is_some_and(|m| m.info.has_audio())).map(|i| i.id).collect();
        assert!(!clips.is_empty(), "the demo has clips with sound");
        let mut now = 0.0;
        let mut heard = 0;
        for clip in &clips {
            app.session.execute("source.open", serde_json::json!({"item": clip.0})).unwrap();
            let mut scrub = |app: &mut FilmcraftApp, seconds: f64, hold: bool| {
                now += 0.02;
                app.session.execute("source.setPlayhead", serde_json::json!({"time": Tick::from_seconds_f64(seconds).0})).unwrap();
                app.scrub_tick(now, true, hold);
                loudness(&fill)
            };
            assert_eq!(scrub(&mut app, 0.5, true), 0.0, "opening another clip is no scrub");
            heard += usize::from(scrub(&mut app, 1.0, true) > 0.0);
            assert_eq!(scrub(&mut app, 1.5, false), 0.0, "silent without the key");
        }
        assert_eq!(heard, clips.len(), "each clip is heard as it is scrubbed");
    }

    #[test]
    fn a_lingering_program_callback_cannot_consume_the_source_grain() {
        let (mut app, fill) = app(false);
        let clip = app.session.project.items.values().find(|i| i.as_media().is_some_and(|m| m.info.has_audio())).unwrap().id;
        app.session.execute("source.open", serde_json::json!({"item": clip.0})).unwrap();
        app.scrub_tick(0.0, true, false);
        app.session.set_playhead(app.session.sequence_rate().tick_of(60));
        assert!(app.scrub_tick(0.02, true, true));
        let mut program = fill.lock().unwrap().take().unwrap();

        app.session.execute("source.setPlayhead", serde_json::json!({"time": Tick::from_seconds_f64(1.0).0})).unwrap();
        assert!(app.scrub_tick(0.04, true, true));
        // The device can still call the previous mixer before its worker installs the replacement.
        assert!(run(&mut program, 4800).iter().all(|s| *s == 0.0), "the pending Program grain was cancelled");
        assert!(loudness(&fill) > 0.0, "the Source callback still has its grain");
    }

    #[test]
    fn scrubbing_a_video_only_clip_ends_the_pending_grain() {
        let (mut app, fill) = app(false);
        let items = &app.session.project.items;
        let audible = items.values().find(|i| i.as_media().is_some_and(|m| m.info.has_audio())).unwrap().id;
        let silent = items.values().find(|i| i.id != audible && i.as_media().is_some_and(|m| m.info.has_video())).unwrap().id;
        Arc::make_mut(&mut app.session.project).item_mut(silent).unwrap().as_media_mut().unwrap().info.audio_streams.clear();
        for (i, item) in [audible, silent].into_iter().enumerate() {
            app.session.execute("source.open", serde_json::json!({"item": item.0})).unwrap();
            let now = i as f64 * 0.1;
            app.scrub_tick(now, true, true);
            app.session.execute("source.setPlayhead", serde_json::json!({"time": Tick::from_seconds_f64(1.0).0})).unwrap();
            assert!(app.scrub_tick(now + 0.02, true, true));
        }
        assert_eq!(loudness(&fill), 0.0, "a late device callback must be silent on the video-only clip");
    }

    /// An output whose device opens only as it is released: the first callback runs then, and its samples are kept.
    struct OpensOnRelease {
        fill: Option<Fill>,
        heard: Arc<Mutex<Vec<f32>>>,
    }

    impl ScrubOut for OpensOnRelease {
        fn sample_rate(&self) -> u32 {
            48_000
        }
        fn play(&mut self, fill: Fill) {
            self.fill = Some(fill);
        }
        fn stop(&mut self) {}
        fn release(&mut self) {
            if let Some(mut fill) = self.fill.take() {
                self.heard.lock().unwrap().extend(run(&mut fill, 4096));
            }
        }
    }

    /// Source playback started while the scrub output is still opening: the grain it was to play must not sound over it.
    #[test]
    fn a_cold_callback_during_release_is_silent_under_source_playback() {
        let (mut app, playback) = app(false);
        let heard = Arc::new(Mutex::new(Vec::new()));
        app.scrub_out = Some(Box::new(OpensOnRelease { fill: None, heard: heard.clone() }));
        let clip = app.session.project.items.values().find(|i| i.as_media().is_some_and(|m| m.info.has_audio())).unwrap().id;
        app.session.execute("source.open", serde_json::json!({"item": clip.0})).unwrap();
        app.scrub_tick(0.0, true, true);
        app.session.execute("source.setPlayhead", serde_json::json!({"time": Tick::from_seconds_f64(1.0).0})).unwrap();
        assert!(app.scrub_tick(0.02, true, true), "a grain waits for the output to open");

        app.toggle_source_play().unwrap();
        let heard = heard.lock().unwrap();
        assert!(!heard.is_empty(), "the delayed callback ran during the release");
        assert!(heard.iter().all(|s| *s == 0.0), "the pending grain was ended before the release");
        assert!(playback.lock().unwrap().is_some(), "Source playback has its own stream");
        app.stop_source();
    }

    /// An output that counts how often it is told to play.
    struct Counts(Arc<Mutex<usize>>);

    impl ScrubOut for Counts {
        fn sample_rate(&self) -> u32 {
            48_000
        }
        fn play(&mut self, _: Fill) {
            *self.0.lock().unwrap() += 1;
        }
        fn stop(&mut self) {}
    }

    /// An output closes [`KEEP_S`] after the last time it was told to play, so a drag tells it again: one that goes on,
    /// and one that falls silent for longer than that and is heard again with the button still down.
    #[test]
    fn a_long_drag_keeps_the_output_open() {
        let (mut app, _) = app(false);
        let plays = Arc::new(Mutex::new(0));
        app.scrub_out = Some(Box::new(Counts(plays.clone())));
        let rate = app.session.sequence_rate();
        app.scrub_tick(0.0, true, false);
        let mut heard_at = |now: f64, hold: bool| {
            app.session.set_playhead(rate.tick_of(60 + (now * 20.0) as i64));
            app.scrub_tick(now, true, hold);
            *plays.lock().unwrap()
        };
        assert_eq!((heard_at(1.0, true), heard_at(1.1, true)), (1, 1), "one stream for the moves that follow each other");
        assert!(heard_at(1.0 + REFRESH_S, true) > 1, "told again before it closes");
        let before = heard_at(4.0, false);
        assert!(heard_at(4.0 + 2.0 * KEEP_S as f64, true) > before, "and after it closed");
    }

    /// Source monitor playback (added on main next to this feature) owns the device too: a scrub
    /// that was still lingering when Source playback started must not stop its sound on release.
    #[test]
    fn source_playback_owns_the_device() {
        let (mut app, fill) = app(true);
        let rate = app.session.sequence_rate();
        app.scrub_tick(0.0, true, false);
        app.session.set_playhead(rate.tick_of(60));
        assert!(app.scrub_tick(0.02, true, false), "a grain opened the scrub stream");
        // Source playback starts (it replaces the stream with its own)
        app.source_playback.clock.playing = true;
        let source_fill: Fill = Box::new(|buf: &mut [f32], _| buf.fill(0.5));
        *fill.lock().unwrap() = Some(source_fill);
        assert!(!app.scrub_tick(0.05 + LINGER_S, false, false));
        assert!(fill.lock().unwrap().is_some(), "the Source playback stream is still playing");
        assert!(!app.scrub.is_open());
    }
}
