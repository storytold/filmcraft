#[cfg(not(target_arch = "wasm32"))]
use super::play_ahead;
use super::{AUDIO_RETRY_S, AUDIO_STALL_S, FilmcraftApp, Tick, json, panels, shuttle};
use crate::state;
#[cfg(test)]
use filmcraft_engine::Session;
use filmcraft_project::marked_end;

#[cfg(not(target_arch = "wasm32"))]
impl crate::Playback {
    /// Desktop audio reports the end of a block when it fills that block. A
    /// late UI poll may observe several blocks at once. Never spread a large
    /// jump over more than 10 ms or borrow time from the next callback.
    fn observe_program_block(&mut self, frames: u64, sample_rate: u32) {
        let samples = frames.saturating_sub(self.audio_seen.0);
        self.program_audio_block = if sample_rate == 0 { Tick::ZERO } else { Tick::from_seconds_f64((samples as f64 / f64::from(sample_rate)).min(0.010)) };
    }

    /// Interpolate only when a block spans more than a picture. Each callback
    /// supplies a new absolute end time, so observation jitter cannot accumulate.
    fn block_picture(&self, before: Tick, audio: Tick, now: f64, rate: filmcraft_time::FrameRate) -> Option<Tick> {
        let block = self.program_audio_block;
        if block <= rate.frame_duration() {
            return None;
        }
        let advanced = Tick::from_seconds_f64((now - self.audio_seen.1).max(0.0)).min(block);
        let picture = audio - (block - advanced);
        Some(picture.max(before).min(audio))
    }
}

impl FilmcraftApp {
    // ---------------------------------------------------------------- playback

    /// Finish editing/recording transport before entering read-only Export preview.
    pub(crate) fn set_mode(&mut self, mode: state::Mode) {
        if mode == state::Mode::Export && self.ui.mode != mode {
            self.stop();
            self.stop_source();
        }
        self.ui.mode = mode;
    }

    pub fn toggle_play(&mut self, speed: f64) {
        if self.playback.playing {
            self.stop();
        } else {
            self.play(speed);
        }
    }

    pub fn play(&mut self, speed: f64) {
        // a live switching pass held open at the last stop ends before the next play records
        panels::multicam::end_held_pass(self);
        self.stop_source();
        if self.session.active_sequence().is_none() {
            return;
        }
        // restart from the end → from the start (Settings ▸ Timeline ▸ "At playback end, return to
        // beginning when restarting playback")
        let dur = self.session.active_sequence().map(|q| q.duration()).unwrap_or_default();
        // (not while a voice-over take starts: it was put exactly where the take must begin, e.g. on empty timeline past the end)
        if speed > 0.0
            && self.session.prefs.timeline.return_to_beginning
            && !self.session.voiceover.recording()
            && self.session.playhead() >= dur - self.session.sequence_rate().frame_duration()
        {
            self.session.set_playhead(Tick::ZERO);
        }
        // A loop restart keeps counting into the same meter.
        if !self.playback.playing || self.playback.speed != speed {
            self.playback.meter.start(speed);
        }
        self.playback.playing = true;
        self.playback.speed = speed;
        self.playback.anchor_tick = self.session.playhead();
        // A loop also enters play() again, even at unchanged speed.
        #[cfg(all(not(target_arch = "wasm32"), feature = "linked-preview"))]
        if let Some(g) = self.gpu.as_mut() {
            g.link.reset_clock(Some(self.playback.anchor_tick));
        }
        self.playback.anchor_time = -1.0; // set when the preroll ends
        self.playback.smooth_playhead = None;
        self.playback.preroll = Some(-1.0);
        self.playback.preroll_ready = false;
        if let Some(a) = self.audio.as_mut() {
            a.stop();
        }
        self.playback.audio_clock = false;
        self.playback.audio_retry_at = 0.0;
    }

    /// Start the clock (and audio) once the first frames are ready or the preroll timed out.
    fn end_preroll(&mut self, now: f64) {
        self.playback.preroll = None;
        self.playback.anchor_time = now;
        self.playback.anchor_tick = self.session.playhead();
        self.playback.audio_seen = (0, now);
        self.start_audio(now);
        // Export preview is read-only: never arm editing/recording passes from its transport.
        if self.ui.mode != state::Mode::Export {
            // Audio Track Mixer: an automation pass runs while playing forward in real time
            if (self.playback.speed - 1.0).abs() < 1e-9 && !self.session.mixrec.active() {
                let t = self.session.playhead();
                let _ = self.session.execute("mixer.recordStart", json!({"time": t.0}));
            }
            // Multi-Camera view: playing records live cuts (keys 1–9 / clicking angles)
            panels::multicam::on_play(self);
            // voice-over: the capture starts with the audio clock
            panels::voiceover::on_play(self);
        }
    }

    /// Play the last Text to Speech preview (`Session::tts_preview`) on the audio output, stopping
    /// timeline playback first. Starting playback again takes the output back.
    pub fn play_tts_preview(&mut self) -> Result<f64, String> {
        let audio = self.session.tts_preview.clone().ok_or("nothing to preview")?;
        if self.playback.playing {
            self.stop();
        }
        self.release_scrub_output();
        let a = self.audio.as_mut().ok_or("no audio output (check Settings > Audio Hardware)")?;
        let sr = a.sample_rate().max(1);
        a.stop();
        let step = f64::from(audio.sample_rate.max(1)) / f64::from(sr);
        let seconds = audio.seconds();
        let mut pos = 0.0f64;
        let fill = Box::new(move |buf: &mut [f32], ch: usize| {
            for frame in buf.chunks_mut(ch.max(1)) {
                let i = pos as usize;
                let f = (pos - i as f64) as f32;
                let x0 = audio.samples.get(i).copied().unwrap_or(0.0);
                let x1 = audio.samples.get(i + 1).copied().unwrap_or(0.0);
                frame.fill(x0 + (x1 - x0) * f);
                pos += step;
            }
        });
        a.start(fill)?;
        self.playback.audio_clock = false;
        self.playback.tts_preview = true;
        Ok(seconds)
    }

    /// Whether [`FilmcraftApp::stop`] has a transport to stop: Program or Source playback, a
    /// preroll, or a recording that runs one. A press that only moves the playhead uses this so it
    /// does not close an audio stream that is already open (#2633): dropping the output stream
    /// makes the next scrub grain open the device again, and on WASAPI that open is slow.
    pub fn transport_running(&self) -> bool {
        self.playback.playing
            // A panel that panicked clears `playing` but leaves the output playing, and the clock
            // stays on: the press still has that stream to stop.
            || self.playback.audio_clock
            || self.source_playback.clock.playing
            || self.playback.preroll.is_some()
            || self.session.mixrec.active()
            || self.session.mcrec.active()
            || self.session.voiceover.recording()
    }

    pub fn stop(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(worker) = self.gpu.as_ref().and_then(|gpu| gpu.worker.as_ref()) {
            worker.reset();
        }
        self.playback.playing = false;
        #[cfg(all(not(target_arch = "wasm32"), feature = "linked-preview"))]
        if let Some(g) = self.gpu.as_mut() {
            g.link.reset_clock(None);
        }
        self.playback.tts_preview = false;
        self.playback.stop_at = None;
        self.playback.rest_at = None;
        self.playback.preroll = None;
        self.playback.meter.finish();
        self.frames.stop_prefetch();
        if let Some(a) = self.audio.as_mut() {
            a.stop();
        }
        if let Some(out) = self.scrub_out.as_mut() {
            out.stop();
        }
        self.scrub.device_stopped();
        self.playback.audio_clock = false;
        self.playback.audio_retry_at = 0.0;
        if self.session.mixrec.active() {
            let t = self.session.playhead();
            if let Err(e) = self.session.execute("mixer.recordStop", json!({"time": t.0})) {
                self.ui.status = e.to_string();
            }
        }
        panels::multicam::on_stop(self);
        panels::voiceover::on_stop(self);
    }

    /// [`stop`](Self::stop) where playback ends by itself (its end or a stop point) rather than at a
    /// press. A slow frame can carry the clock there while camera keys pressed before the stop
    /// showed are still on their way in, so a live switching pass stays open for them.
    fn stop_by_itself(&mut self, ctx: &egui::Context) {
        self.playback.stopping_by_itself = Some(ctx.cumulative_frame_nr());
        self.stop();
        self.playback.stopping_by_itself = None;
        self.playback.stop_end = None;
    }

    /// [`stop`](Self::stop) for a press or drag that moves the playhead (a scrub bar, a ruler).
    /// With nothing playing or recording there is nothing to stop, and stopping the output would
    /// close the scrub stream (see `scrub.rs`) that the drag keeps open, once per move. A take
    /// that records while stopped and a Text to Speech preview still end here, as they do in `stop`.
    pub(crate) fn stop_for_scrub(&mut self) {
        if self.transport_running() || self.playback.tts_preview {
            self.stop();
        }
    }

    /// The playhead was moved while playback runs (`playhead.set`): re-base the playback clock
    /// on the new position (`now` = the frame's time), so the next tick continues from it instead
    /// of snapping back to the old anchor — the pump sets the playhead every frame and would
    /// otherwise overwrite the move (#1622). The drawn playhead is dropped so the Timeline shows
    /// the move at once, including a short backward step below the smoothing's jump threshold.
    /// Does nothing while stopped, or during the preroll: the clock then starts from wherever
    /// the playhead is.
    pub(crate) fn reanchor_playback(&mut self, now: f64) {
        if !self.playback.playing || self.playback.preroll.is_some() {
            return;
        }
        self.playback.anchor_tick = self.session.playhead();
        self.playback.anchor_time = now;
        // Show the session position again: smoothing would otherwise keep the old drawn position
        // for a backward move under its 250 ms jump threshold (#1622).
        self.playback.smooth_playhead = None;
        if self.playback.audio_clock {
            // re-aim the audio stream at the new position; its played-frame count restarts there
            self.playback.audio_seen = (0, now);
            self.start_audio(now);
        }
    }

    /// Give the scrub output's device back before playback opens its own stream (#2633). The scrub
    /// stream lingers for a few seconds after the last grain, and a device that takes one stream
    /// at a time (a raw ALSA `hw:` device, an exclusive-mode output) would refuse playback's.
    /// A stream still opening can outlast the release's wait, so its grain ends first: its first
    /// callback must not sound over playback.
    pub(crate) fn release_scrub_output(&mut self) {
        if let Some(out) = self.scrub_out.as_mut() {
            self.scrub.end_grain();
            out.release();
            self.scrub.device_stopped();
        }
    }

    pub(super) fn start_audio(&mut self, now: f64) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            // Includes seeks, loop restarts and a replacement audio device.
            self.playback.program_audio_block = Tick::ZERO;
        }
        let Some(seq_id) = self.session.state.active_sequence else { return };
        let start_tick = self.session.playhead();
        self.release_scrub_output();
        let Some(a) = self.audio.as_mut() else { return };
        let sr = a.sample_rate();
        // Output frames still follow the accelerated timeline. The pitch preference selects
        // either the original rate conversion or pitch-corrected program audio.
        let Some((mix_rate, mix)) = shuttle::mix(&self.session, seq_id, sr, self.playback.speed) else {
            a.stop();
            self.playback.audio_retry_at = 0.0;
            return;
        };
        let cursor = start_tick.to_units_floor(i64::from(mix_rate));
        // the old stream stops before the new mixer resets the underrun counters
        a.stop();
        // Desktop: mix ahead on a thread so the device callback never waits on decoding.
        #[cfg(not(target_arch = "wasm32"))]
        let fill = play_ahead::spawn(mix, cursor, sr, a.channels(), self.playback.audio_stats.clone());
        #[cfg(target_arch = "wasm32")]
        let fill = {
            let (mut mix, mut cursor) = (mix, cursor);
            Box::new(move |buf: &mut [f32], ch: usize| {
                mix(cursor, buf, ch);
                cursor += (buf.len() / ch.max(1)) as i64;
            })
        };
        match a.start(fill) {
            Ok(_) => {
                self.playback.audio_clock = true;
                self.playback.audio_retry_at = 0.0;
                if let Some(note) = self.audio.as_ref().and_then(|audio| audio.note()) {
                    self.ui.status = note;
                }
            }
            Err(e) => {
                log::warn!("audio output unavailable: {e}");
                self.playback.audio_clock = false;
                self.playback.audio_retry_at = now + AUDIO_RETRY_S;
            }
        }
    }

    /// Where the Timeline draws the playhead: the smoothed playback clock while playing, else the
    /// session playhead.
    pub(crate) fn shown_playhead(&self) -> Tick {
        match self.playback.smooth_playhead {
            Some((t, _)) if self.playback.playing => t,
            _ => self.session.playhead(),
        }
    }

    /// The drawn playhead for a playback clock at `clock`: the last drawn one moved on by the wall
    /// time since, plus a tenth of how far that is from the clock. It never steps back against
    /// the direction of play; a jump (loop, seek) more than a quarter second away is taken at once.
    fn smooth_playhead(&self, clock: Tick, now: f64) -> Tick {
        let Some((drawn, at)) = self.playback.smooth_playhead else { return clock };
        let speed = self.playback.speed;
        let predicted = drawn.seconds() + (now - at).max(0.0) * speed;
        let error = clock.seconds() - predicted;
        if !predicted.is_finite() || error.abs() > 0.25 {
            return clock;
        }
        let next = predicted + error * 0.1;
        let next = if speed >= 0.0 { next.max(drawn.seconds()) } else { next.min(drawn.seconds()) };
        Tick::from_seconds_f64(next)
    }

    // Only ordinary forward playback can use the prediction window.
    // End points, audio health, recording and the cursor keep the raw clock.
    #[cfg(not(target_arch = "wasm32"))]
    fn program_picture_time(&mut self, before: Tick, t: Tick, now: f64, rate: filmcraft_time::FrameRate) -> Tick {
        if self.playback.audio_clock
                && self.playback.speed == 1.0
                && self.ui.mode != state::Mode::Export
                && !self.session.voiceover.recording()
                // A pass is open on every normal play, even with no armed lanes.
                && self.session.mixrec.gestures.is_empty()
                && !self.session.mcrec.active()
                && !self.playback.hidden
                && crate::panels::monitor_view::uses_gpu_compositor(self, crate::panels::monitor::Which::Program, &self.ui.program)
                && let Some(g) = self.gpu.as_mut()
        {
            #[cfg(all(not(target_arch = "wasm32"), feature = "linked-preview"))]
            if g.link.active() || g.link.suspended() {
                return g.link.picture_time(before, t, rate);
            }
            // Do not also retain an intervening frame against a clock already
            // interpolating within the current callback.
            if let Some(picture) = self.playback.block_picture(before, t, now, rate) {
                return picture;
            }
            if rate.frames_between(before, t) == 2
                && let Some(worker) = &g.worker
                && let Some(shown) = self.program_shown
                && shown.frame == rate.frame_at(before)
                && shown.revision == self.session.render_revision()
                && matches!(shown.target, crate::frames::Target::SequencePlan(id, _) if Some(id) == self.session.state.active_sequence)
            {
                return worker.picture_time(shown, self.session.document_epoch, t, rate);
            }
            t
        } else {
            t
        }
    }

    fn finish_at_stop(&mut self, ctx: &egui::Context, end: Tick, hi: Tick) {
        self.finish_playback_tail(if self.session.voiceover.recording() { end } else { end.min(hi) });
        let rest = self.playback.rest_at;
        self.session.set_playhead(rest.unwrap_or(end));
        self.playback.stop_end = rest.is_none().then_some(end);
        self.stop_by_itself(ctx);
    }

    // Called before moving to a rest frame or restarting a loop. The forward
    // stop is exclusive. Reverse playback includes the frame at the lower bound.
    fn finish_playback_tail(&mut self, boundary: Tick) {
        let speed = self.playback.speed;
        if self.playback.hidden || self.playback.preroll.is_some() || !speed.is_finite() || (speed.abs() > 1.0 && speed.fract() != 0.0) {
            self.playback.meter.finish();
            return;
        }
        let rate = self.session.sequence_rate();
        let last = if speed > 0.0 { Tick(boundary.0.saturating_sub(1)) } else { boundary };
        self.playback.meter.finish_through(rate.frame_at(self.session.playhead()), rate.frame_at(last));
    }

    /// Advance the Program playhead only while playing; owns preroll completion, audio-clock anchoring, output retry and the fallback to wall time when audio
    /// is lost or stalls.
    pub(crate) fn advance_playback(&mut self, ctx: &egui::Context) {
        if !self.playback.playing {
            self.playback.smooth_playhead = None;
            return;
        }
        // Range edits can exclude the current frame in either playback direction, even
        // while preroll is waiting. Stop before the old clock or buffered audio advances.
        if self.ui.mode == state::Mode::Export
            && let Some((first, last)) = panels::export_mode::preview_bounds(self)
        {
            let rate = self.session.sequence_rate();
            let frame = rate.frame_at(self.session.playhead());
            let bounded = frame.clamp(first, last);
            if frame != bounded {
                self.stop();
                self.session.set_playhead(rate.tick_of(bounded));
                self.playback.smooth_playhead = None;
                ctx.request_repaint();
                return;
            }
        }
        let now = self.now();
        if let Some(since) = self.playback.preroll {
            let since = if since < 0.0 { now } else { since };
            self.playback.preroll = Some(since);
            if self.playback.preroll_ready || now - since >= self.session.prefs.playback.start_wait() {
                self.end_preroll(now);
            } else {
                // Native frame workers wake egui. Keep only a timeout wake
                // while the first picture is pending. Web workers need a pump.
                let remaining = (self.session.prefs.playback.start_wait() - (now - since)).clamp(0.0, 0.1);
                let wait = if cfg!(target_arch = "wasm32") { remaining.min(0.016) } else { remaining };
                ctx.request_repaint_after(std::time::Duration::from_secs_f64(wait));
                return;
            }
        }
        if self.playback.anchor_time < 0.0 {
            self.playback.anchor_time = now;
        }
        if !self.playback.audio_clock && self.playback.audio_retry_at > 0.0 && now >= self.playback.audio_retry_at {
            // The output failed mid-play: open it again where the wall clock got to (what
            // pause/play does by hand), so a recovering device brings the sound back.
            self.playback.audio_retry_at = now + AUDIO_RETRY_S;
            self.playback.anchor_tick = self.session.playhead();
            self.playback.anchor_time = now;
            self.playback.audio_seen = (0, now);
            self.start_audio(now);
        }
        let rate = self.session.sequence_rate();
        if self.playback.audio_clock
            && let Some(audio) = self.audio.as_mut()
        {
            audio.recover();
        }
        let reading = if self.playback.audio_clock { self.audio.as_ref().and_then(|a| a.played_frames().map(|f| (f, a.sample_rate()))) } else { None };
        if self.playback.audio_clock && reading.is_none() {
            // A device error relinquishes its clock immediately. Resume from the displayed
            // frame, rather than jumping to the old wall-clock anchor after buffered playback.
            self.playback.anchor_tick = self.session.playhead();
            self.playback.anchor_time = now;
            self.playback.audio_clock = false;
            self.playback.audio_retry_at = now + AUDIO_RETRY_S;
            if let Some(audio) = self.audio.as_mut() {
                audio.stop();
            }
            log::warn!("audio output lost its playback clock; playing without sound");
            self.ui.status = tl!("Audio output failed: playing without sound (check Settings > Audio Hardware)").into();
        }
        if let Some((f, sr)) = reading {
            if f != self.playback.audio_seen.0 {
                #[cfg(not(target_arch = "wasm32"))]
                self.playback.observe_program_block(f, sr);
                self.playback.audio_seen = (f, now);
            } else if now - self.playback.audio_seen.1 >= AUDIO_STALL_S {
                // the device stopped consuming samples: continue from where the audio got to on
                // the wall clock, without sound
                let played = if sr > 0 { f as f64 / sr as f64 } else { 0.0 };
                self.playback.anchor_tick += Tick::from_seconds_f64(played * self.playback.speed);
                self.playback.anchor_time = now;
                self.playback.audio_clock = false;
                if let Some(a) = self.audio.as_mut() {
                    a.stop();
                }
                log::warn!("audio output stalled (no samples consumed for {AUDIO_STALL_S} s); playing without sound");
                self.ui.status = tl!("Audio output is not responding: playing without sound (check Settings > Audio Hardware)").into();
            }
        }
        let elapsed = match reading {
            Some((f, sr)) if self.playback.audio_clock && sr > 0 => f as f64 / sr as f64,
            _ => now - self.playback.anchor_time,
        };
        let t = self.playback.anchor_tick + Tick::from_seconds_f64(elapsed * self.playback.speed);
        let seq = self.session.active_sequence();
        let dur = seq.map(|q| q.duration()).unwrap_or_default();
        let exporting = self.ui.mode == state::Mode::Export;
        let looping = self.playback.looping && !exporting;
        let (lo, hi) = if exporting {
            panels::export_mode::preview_bounds(self)
                .map(|(first, last)| (rate.tick_of(first), rate.tick_of(last.saturating_add(1))))
                .unwrap_or((Tick::ZERO, dur))
        } else if looping {
            (seq.and_then(|q| q.mark_in).unwrap_or(Tick::ZERO), marked_end(seq.and_then(|q| q.mark_out), rate).unwrap_or(dur))
        } else {
            (Tick::ZERO, dur)
        };
        let reverse_end = if exporting { lo } else { Tick::ZERO };
        if let Some(end) = self.playback.stop_at.filter(|e| !exporting && t >= *e && self.playback.speed > 0.0 && !looping) {
            self.finish_at_stop(ctx, end, hi);
        } else if t >= hi && self.playback.speed > 0.0 && (exporting || looping || !self.session.voiceover.recording()) {
            // a voice-over take keeps playing (and recording) into the empty timeline past the end
            self.finish_playback_tail(hi);
            if looping {
                self.session.set_playhead(lo);
                self.play(self.playback.speed);
            } else {
                self.session.set_playhead(hi - rate.frame_duration());
                self.stop_by_itself(ctx);
            }
        } else if t <= reverse_end && self.playback.speed < 0.0 {
            self.finish_playback_tail(reverse_end);
            self.session.set_playhead(reverse_end);
            self.stop_by_itself(ctx);
        } else {
            #[cfg(not(target_arch = "wasm32"))]
            let before = self.session.playhead();
            #[cfg(not(target_arch = "wasm32"))]
            let picture = self.program_picture_time(before, t, now, rate);
            #[cfg(target_arch = "wasm32")]
            let picture = t;
            self.session.set_playhead(picture);
            #[cfg(all(not(target_arch = "wasm32"), feature = "linked-preview"))]
            if let Some(g) = self.gpu.as_mut() {
                g.link.advance_clock(before, self.session.playhead(), self.playback.speed);
            }
            self.playback.smooth_playhead = Some((self.smooth_playhead(t, now), now));
        }
        ctx.request_repaint();
    }
}

#[cfg(test)]
mod export_recording_tests {
    use super::*;

    #[test]
    fn export_preview_never_arms_or_writes_mixer_automation() {
        let mut session = Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        session.execute("mixer.setStrip", json!({"strip": "A1", "mode": "Write"})).unwrap();
        let mut app = FilmcraftApp::new(session, &egui::Context::default());
        app.audio = None;
        app.set_mode(state::Mode::Export);
        app.ui.export.range = "custom".into();
        app.ui.export.custom_end = 1.0;
        let before = serde_json::to_value(&app.session.project).unwrap();
        let undo = app.session.undo_mark();
        let revision = app.session.revision;
        let ctx = egui::Context::default();
        panels::export_mode::preview_command(&mut app, "export.preview.toggle", &json!({})).unwrap();
        app.end_preroll(0.0);
        assert!(!app.session.mixrec.active(), "Export must not start a Write automation pass");
        app.set_now_for_test(2.0);
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| app.advance_playback(ui.ctx()));
        output.textures_delta.clear();
        assert!(!app.playback.playing);
        assert_eq!(serde_json::to_value(&app.session.project).unwrap(), before);
        assert_eq!(app.session.undo_mark(), undo);
        assert_eq!(app.session.revision, revision);
    }

    #[test]
    fn entering_export_finishes_an_existing_voiceover_take_and_editing_pass() {
        let mut session = Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        session.execute("audio.voiceover.settings", json!({"prerollSeconds": 0.0})).unwrap();
        let mut app = FilmcraftApp::new(session, &egui::Context::default());
        app.audio = None;
        app.ui.mode = state::Mode::Edit;
        panels::voiceover::toggle(&mut app, None).unwrap();
        app.end_preroll(0.0);
        assert!(app.playback.playing && app.session.voiceover.recording());
        assert!(app.session.mixrec.active(), "normal Edit playback still records automation");
        let ctx = egui::Context::default();
        crate::menus::invoke(&mut app, &ctx, "mode.export", json!({})).unwrap();
        assert_eq!(app.ui.mode, state::Mode::Export);
        assert!(!app.playback.playing);
        assert!(!app.session.voiceover.recording());
        assert!(!app.session.mixrec.active());
    }
}

#[cfg(test)]
mod clock_tests {
    use super::*;

    /// The egui clock starts at the integration's beginning, which can precede `clock_start`.
    /// Applying the captured offset to host time keeps hidden logic moving instead of freezing at
    /// the last UI time and then jumping when the next UI pass arrives.
    #[test]
    fn now_applies_the_ui_clock_offset_and_keeps_the_test_override_first() {
        let mut app = FilmcraftApp::new(Session::default(), &egui::Context::default());
        app.ui_clock = 123.0;
        app.ui_clock_offset = Some(1_000.0);
        assert!(app.now() >= 1_000.0, "the captured offset moves the host clock to egui time");
        app.ui_clock = 2_000.0;
        assert_eq!(app.now(), 2_000.0, "an egui clock ahead of host+offset still wins");
        app.set_now_for_test(7.0);
        assert_eq!(app.now(), 7.0, "the deterministic test override keeps precedence");
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod program_clock_tests {
    use super::*;
    use filmcraft_time::FrameRate;

    #[test]
    fn fast_program_pictures_advance_between_audio_callbacks_without_drift() {
        let mut clock = crate::Playback::default();
        let rate = FrameRate::new(240, 1);
        let mut before = Tick::ZERO;
        // A 300 Hz monitor poll and 100 Hz device callbacks over several seconds.
        // Each callback accounts for two or three pictures.
        for poll in 0..900 {
            let now = f64::from(poll) / 300.0;
            if poll % 3 == 0 {
                let samples = clock.audio_seen.0 + 480;
                clock.observe_program_block(samples, 48_000);
                clock.audio_seen = (samples, now);
            }
            let audio = Tick::from_units(clock.audio_seen.0 as i64, 48_000);
            let picture = clock.block_picture(before, audio, now, rate).unwrap();
            assert!(picture >= before && picture <= audio);
            assert!(rate.frames_between(before, picture) <= 1, "skipped a picture at poll {poll}");
            assert_eq!(rate.frame_at(picture), rate.frame_at(Tick::from_seconds_f64(now)));
            before = rate.snap(picture);
        }
    }

    #[test]
    fn program_picture_waits_for_audio_and_catches_up_after_a_missed_poll() {
        let mut clock = crate::Playback::default();
        let rate = FrameRate::new(240, 1);
        let audio = Tick::from_seconds_f64(1.0);
        // Missing many callbacks cannot put the picture a second behind, nor
        // does a stalled device let the picture advance past its last sample.
        clock.observe_program_block(48_000, 48_000);
        clock.audio_seen = (48_000, 2.0);
        let near = clock.block_picture(Tick::ZERO, audio, 2.0, rate).unwrap();
        assert!(near > audio - rate.tick_of(3));
        assert_eq!(clock.block_picture(near, audio, 2.5, rate), Some(audio));
        assert_eq!(clock.block_picture(audio, audio, 2.0, rate), Some(audio));
        assert_eq!(clock.block_picture(near, audio, 2.0, FrameRate::new(60, 1)), None);
        clock.observe_program_block(0, 48_000);
        assert_eq!(clock.block_picture(audio, Tick::ZERO, 3.0, rate), None, "a restarted device has no block");
        clock.audio_seen = (0, 3.0);
        clock.observe_program_block(96, 48_000);
        assert_eq!(clock.block_picture(audio, audio, 3.0, rate), None, "shorter blocks already resolve every frame");
    }
}

#[cfg(test)]
mod preroll_tests {
    use super::*;

    /// The UI clock starts after the configured wait when no frame is ready.
    #[test]
    fn play_starts_its_clock_at_the_start_cap_when_no_frame_is_ready() {
        for cap in [0.5, 0.1] {
            let mut session = Session::default();
            session.execute("file.openDemoProject", json!({})).unwrap();
            session.execute("prefs.set", json!({"key": "playback.startWaitSeconds", "value": cap})).unwrap();
            let ctx = egui::Context::default();
            let mut app = FilmcraftApp::new(session, &ctx);
            app.audio = None;
            app.play(1.0);
            let mut frames = 0;
            while app.playback.preroll.is_some() && frames < 120 {
                app.set_now_for_test(10.0 + f64::from(frames) / 60.0);
                app.advance_playback(&ctx);
                frames += 1;
            }
            assert!(app.playback.preroll.is_none(), "the clock never started");
            let waited = f64::from(frames - 1) / 60.0;
            assert!(waited >= cap && waited < cap + 2.0 / 60.0, "cap {cap}, waited {waited:.3} s");
        }
    }
}

#[cfg(test)]
mod audio_recovery_tests;

#[cfg(test)]
mod voiceover_playback_tests {
    use super::*;

    /// A voice-over take into an empty timeline past the end keeps playing and recording.
    #[test]
    fn a_voice_over_take_records_into_the_empty_timeline_past_the_end() {
        let mut session = Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        session.execute("audio.voiceover.settings", json!({"prerollSeconds": 0.0})).unwrap();
        session.prefs.timeline.return_to_beginning = true;
        let ctx = egui::Context::default();
        let mut app = FilmcraftApp::new(session, &egui::Context::default());
        app.audio = None;
        let dur = app.session.active_sequence().map(|q| q.duration()).unwrap();
        let from = app.session.sequence_rate().snap(dur + Tick::from_seconds_f64(60.0));
        app.session.set_playhead(from);
        panels::voiceover::toggle(&mut app, None).unwrap();
        // play() keeps the record point instead of returning to the beginning
        assert!(app.playback.playing);
        assert_eq!(app.session.playhead(), from);
        app.end_preroll(0.0);
        // and one second later the take is still playing and recording, not stopped at the end
        app.set_now_for_test(1.0);
        let mut output = ctx.run_ui(egui::RawInput { time: Some(1.0), ..Default::default() }, |ui| app.advance_playback(ui.ctx()));
        output.textures_delta.clear();
        assert!(app.playback.playing);
        assert!(app.session.voiceover.recording());
        assert!(app.session.playhead() > from, "{:?} <= {from:?}", app.session.playhead());
        app.session.execute("audio.voiceover.stop", json!({"discard": true})).unwrap();
        app.stop();
    }
}

#[cfg(test)]
mod smooth_playhead_tests {
    use super::*;

    fn playing_at(now: f64) -> FilmcraftApp {
        let mut session = Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        let mut app = FilmcraftApp::new(session, &egui::Context::default());
        app.playback.playing = true;
        app.playback.speed = 1.0;
        app.playback.anchor_tick = Tick::ZERO;
        app.playback.anchor_time = 0.0;
        app.set_now_for_test(now);
        app.advance_playback(&egui::Context::default());
        app
    }

    #[test]
    fn playback_tail_uses_the_exclusive_stop_before_resting_and_ignores_hidden_time() {
        for (hidden, extra_tick, misses) in [(false, 0, 2), (false, 1, 3), (true, 0, 0)] {
            let mut app = playing_at(0.0);
            let rate = app.session.sequence_rate();
            app.playback.meter.start(1.0);
            app.playback.meter.refresh(0, true);
            app.playback.hidden = hidden;
            app.playback.stop_at = Some(rate.tick_of(3) + Tick(extra_tick));
            app.playback.rest_at = Some(rate.tick_of(1));
            app.set_now_for_test(rate.tick_of(5).seconds());
            app.advance_playback(&egui::Context::default());
            assert!(!app.playback.playing);
            assert_eq!(app.session.playhead(), rate.tick_of(1));
            assert_eq!(app.playback.meter.counts(), (1, misses));
            assert_eq!(app.playback.meter.no_refresh, misses);
        }
    }

    /// The playhead line follows the playback clock between frame boundaries, so it glides at the
    /// display's refresh rate instead of jumping a whole frame at a time. The session playhead
    /// still names the frame shown.
    #[test]
    fn the_drawn_playhead_moves_between_frames_while_playing() {
        let frame = playing_at(0.0).session.sequence_rate().frame_duration().seconds();
        let mid = frame * 1.5;
        let app = playing_at(mid);
        assert_eq!(app.session.playhead(), app.session.sequence_rate().tick_of(1), "the frame shown");
        let drawn = app.shown_playhead().seconds();
        assert!((drawn - mid).abs() < 1e-6, "drawn at the clock time {mid}, not the frame boundary: {drawn}");
        let later = playing_at(mid + frame * 0.25).shown_playhead().seconds();
        assert!(later > drawn, "it keeps moving inside the same frame: {drawn} -> {later}");
    }

    /// A device that reports its clock once per 1024-sample buffer.
    struct BufferedDevice(std::sync::Arc<std::sync::atomic::AtomicU64>);

    impl crate::AudioOut for BufferedDevice {
        fn sample_rate(&self) -> u32 {
            48_000
        }
        fn start(&mut self, _: Box<dyn FnMut(&mut [f32], usize) + Send>) -> Result<u32, String> {
            Ok(48_000)
        }
        fn stop(&mut self) {}
        fn played_frames(&self) -> Option<u64> {
            Some(self.0.load(std::sync::atomic::Ordering::Relaxed))
        }
    }

    /// Played on the audio clock and drawn at 60 Hz, the playhead only ever moves forward, by
    /// about one display frame's worth of time each frame. It used to step back a few points and
    /// then jump ahead every half second or so.
    #[test]
    fn on_the_audio_clock_the_drawn_playhead_never_steps_back() {
        let mut session = Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        let mut app = FilmcraftApp::new(session, &egui::Context::default());
        let played = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        app.audio = Some(Box::new(BufferedDevice(played.clone())));
        app.playback.playing = true;
        app.playback.speed = 1.0;
        app.playback.audio_clock = true;
        app.playback.anchor_tick = Tick::ZERO;
        let ctx = egui::Context::default();
        let mut last: Option<f64> = None;
        for frame in 0..240 {
            let now = frame as f64 / 60.0;
            played.store((now * 48_000.0 / 1024.0).floor() as u64 * 1024, std::sync::atomic::Ordering::Relaxed);
            app.set_now_for_test(now);
            app.advance_playback(&ctx);
            let drawn = app.shown_playhead().seconds();
            if let Some(prev) = last.filter(|_| frame > 30) {
                let step = drawn - prev;
                assert!(step >= 0.0, "frame {frame}: stepped back {:.4} s ({prev:.4} -> {drawn:.4})", -step);
                assert!((0.5 / 60.0..1.5 / 60.0).contains(&step), "frame {frame}: uneven step {step:.4} s");
                assert!((drawn - now).abs() < 0.05, "frame {frame}: drawn {drawn:.4} drifted from the clock {now:.4}");
            }
            last = Some(drawn);
        }
    }
}
