//! Audio Meters: the Mix's channel levels and loudness.

use craft::audio::ui::meter::{ChannelLevel, LoudnessReadout, MeterBridge, MeterScale, ScaleSide};
use craft::ui::contract::{Props as _, Show as _, ShowContainer as _};
use craft::ui::sections::Panel;

use crate::FilmcraftApp;
use crate::dock::PanelKind;

/// Meter key of the recording input.
pub(crate) const INPUT_METER: u64 = u64::MAX - 1;

/// The bottom of the meters, in dBFS.
const FLOOR_DB: f32 = -90.0;

/// A channel at the bottom of its meter, with its peak line there too.
pub(crate) const SILENT: ChannelLevel = ChannelLevel { level: FLOOR_DB, peak: Some(FLOOR_DB) };

/// Updates meter sources and ballistics once per frame.
pub(crate) fn step(app: &mut FilmcraftApp, ctx: &egui::Context, dt: f32) {
    feed_loudness(app);
    let mut fresh: Vec<_> = app.session.previews.live.take_meters().into_iter().map(|(k, v)| (k.0, v)).collect();
    filmcraft_engine::voiceover::post_input_meter(&mut app.session);
    let input = app.session.previews.live.take_input_meter();
    if !input.is_empty() {
        fresh.push((INPUT_METER, input));
    }
    let live = app.playback.playing || app.session.voiceover.recording() || app.scrub.is_open();
    let (level_fall, peak_fall) = if live { (20.0, 6.0) } else { (360.0, 360.0) };
    let dt = dt.clamp(0.0, 0.1);
    for meter in app.meters.values_mut().flatten() {
        meter.level = (meter.level - level_fall * dt).max(FLOOR_DB);
        meter.peak = meter.peak.map(|peak| (peak - peak_fall * dt).max(FLOOR_DB));
    }
    if live {
        for (strip, samples) in fresh {
            let meters = app.meters.entry(strip).or_default();
            if meters.len() != samples.len() {
                *meters = vec![SILENT; samples.len()];
            }
            for (meter, sample) in meters.iter_mut().zip(samples) {
                let db = 20.0 * sample.max(1e-6).log10();
                meter.level = meter.level.max(db);
                meter.peak = Some(meter.peak.map_or(db, |peak| peak.max(db)));
            }
        }
    }
    if let Some(hold) = &app.holds.meters {
        for (strip, channels) in &hold.levels {
            app.meters.insert(*strip, channels.iter().map(|l| ChannelLevel { level: l[0], peak: Some(l[1]) }).collect());
        }
    }
    // repaint while the meters still move: live, or a strip the hold does not pin is above the floor (#1062)
    let above_floor = |db: f32| db.is_finite() && db > FLOOR_DB;
    let moving = |m: &ChannelLevel| above_floor(m.level) || m.peak.is_some_and(above_floor);
    let held = app.holds.meters.as_ref();
    if live || app.meters.iter().any(|(strip, channels)| !held.is_some_and(|h| h.levels.contains_key(strip)) && channels.iter().any(moving)) {
        ctx.request_repaint();
    }
}

/// Levels of a strip, including the voice-over input at [`INPUT_METER`].
pub(crate) fn levels(app: &FilmcraftApp, strip: u64) -> &[ChannelLevel] {
    app.meters.get(&strip).map_or(&[], Vec::as_slice)
}

/// Feed the loudness meter with exactly the programme audio played since the last frame
/// (consecutive, non-overlapping blocks, so gating and integration are correct). Seeks reset it.
pub(crate) fn feed_loudness(app: &mut FilmcraftApp) {
    if !app.playback.playing {
        return;
    }
    // Nobody reads the loudness while the Audio Meters panel is not in front: skip the re-mix on the UI
    // thread, and drop the meter so its next reading starts fresh instead of integrating across the gap (#5807).
    if !app.is_in_front(PanelKind::AudioMeters) {
        app.loudness = None;
        return;
    }
    let Some(seq) = app.session.active_sequence() else { return };
    let sr = seq.settings.sample_rate as i64;
    let now = app.session.playhead().to_units_floor(sr);
    let fresh = match &app.loudness {
        Some((_, next)) => now < *next || now - *next > sr,
        None => true,
    };
    if fresh {
        app.loudness = Some((filmcraft_audio_dsp::LoudnessMeter::new(sr as f64, 2), now));
        return;
    }
    let next = app.loudness.as_ref().map_or(now, |l| l.1);
    if now <= next {
        return;
    }
    let provider = app.session.media.provider(app.session.project.clone(), app.session.services.clone());
    let Some(seq_id) = app.session.state.active_sequence else { return };
    let buf = app.session.previews.mix(&app.session.project, seq_id, next, (now - next) as usize, &provider);
    if let Some((m, n)) = app.loudness.as_mut() {
        let chans: Vec<&[f32]> = buf.channels.iter().take(2).map(Vec::as_slice).collect();
        if chans.len() == 2 {
            m.process(&chans);
        } else if let Some(c) = chans.first() {
            m.process(&[c, c]);
        }
        *n = now;
    }
}

/// Shows the Mix meters and loudness readout.
pub(crate) fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    let nch = app.session.active_sequence().map(|q| filmcraft_render::mixer::width_of(q.settings.audio_master)).unwrap_or(2);
    let names: Vec<craft::ui::runtime::env::Label> =
        filmcraft_audio_dsp::channels::Layout::from_channels(nch).names().iter().map(|name| (*name).into()).collect();
    // One bar per channel of the current Mix: levels cached at another width (a stereo pass before a
    // switch to 5.1) are cut or padded with silence.
    let channels: Vec<ChannelLevel> = levels(app, filmcraft_render::mixer::MASTER.0).iter().copied().chain(std::iter::repeat(SILENT)).take(nch).collect();
    let held = app.holds.meters.as_ref().and_then(|hold| hold.loudness);
    let (momentary, short_term, integrated, true_peak) = held.map_or_else(
        || {
            app.loudness.as_ref().map_or((f64::NEG_INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY), |(l, _)| {
                (l.momentary(), l.short_term(), l.integrated(), l.true_peak_dbtp())
            })
        },
        |l| (l.momentary, l.short_term, l.integrated, l.true_peak),
    );
    let readout = LoudnessReadout { momentary, short_term, integrated, true_peak, true_peak_danger: -1.0 };
    Panel::new("Audio Meters").sizing(craft::ui::contract::Sizing::Fill).show(ui, |ui, _| {
        MeterBridge::new("Audio Meters", &channels)
            .automation_key("audioMeters")
            .names(names.clone())
            .scale(MeterScale { range: -57.0..=0.0, steps: &[3.0, 6.0, 12.0, 24.0], side: ScaleSide::End })
            .readout(readout)
            .sizing(craft::ui::contract::Sizing::Fill)
            .show(ui);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dock::LayoutExt as _;
    use egui_kittest::Harness;
    use serde_json::json;

    /// The playing demo project with the Audio Meters shown.
    fn playing() -> Harness<'static, FilmcraftApp> {
        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        let mut harness = Harness::builder().with_size(egui::vec2(1280.0, 800.0)).with_step_dt(1.0 / 60.0).build_eframe(move |cc| {
            crate::framework::install_headless(&cc.egui_ctx);
            FilmcraftApp::new(session, &cc.egui_ctx)
        });
        harness.step();
        assert!(harness.state().ui.dock.is_visible(PanelKind::AudioMeters), "the default layout shows the meters");
        harness.state_mut().play(1.0);
        harness
    }

    fn frames(harness: &mut Harness<'static, FilmcraftApp>, n: usize) {
        for _ in 0..n {
            harness.step();
        }
    }

    /// The position the loudness meter has been fed up to, if it exists.
    fn fed_to(harness: &Harness<'static, FilmcraftApp>) -> Option<i64> {
        harness.state().loudness.as_ref().map(|l| l.1)
    }

    /// With the meters closed, playing re-mixes nothing for the loudness readout; opening them feeds it again
    /// from the playhead, with a fresh meter.
    #[test]
    fn closed_meters_are_not_fed_and_start_fresh_when_shown() {
        let mut harness = playing();
        frames(&mut harness, 12);
        let shown = fed_to(&harness).expect("the shown meters are fed while playing");
        assert!(harness.state().playback.playing);

        harness.state_mut().apply_dock(craft::behavior::dock::Action::close(PanelKind::AudioMeters)).unwrap();
        frames(&mut harness, 12);
        assert!(harness.state().playback.playing, "playback goes on");
        assert!(!harness.state().ui.dock.is_visible(PanelKind::AudioMeters));
        assert!(fed_to(&harness).is_none(), "nothing is mixed for a loudness nobody sees");

        harness.state_mut().show_panel(PanelKind::AudioMeters);
        frames(&mut harness, 12);
        let again = fed_to(&harness).expect("the reopened meters are fed again");
        assert!(again > shown, "the new reading follows the playhead: {again} after {shown}");
        let sr = i64::from(harness.state().session.active_sequence().expect("sequence").settings.sample_rate);
        assert!(again <= harness.state().session.playhead().to_units_floor(sr), "no catch-up past the playhead");
    }

    /// Meters in a column collapsed to icons show while their frame is maximized across the width, which expands the
    /// column on screen only: the loudness is fed then, and no longer once the column is icons again. The dock area
    /// gets the same expanded workspace in every pass, so it reads no spec again.
    #[test]
    fn meters_of_a_collapsed_column_are_fed_while_widened() {
        use craft::behavior::dock::{Action, DockEdge, Layout, Node, SplitSize, Target};
        let mut harness = playing();
        let tabs = |panel| Node::tabs(vec![panel], 0);
        let row = Node::split(craft::behavior::flow::Axis::X, SplitSize::Ratio(0.5), tabs(PanelKind::Timeline), tabs(PanelKind::AudioMeters));
        let mut layout = Layout::new(Some(row), Vec::new());
        layout.apply(Action::move_group(PanelKind::AudioMeters, Target::new_dock(DockEdge::End))).unwrap();
        layout.apply(Action::set_iconic(PanelKind::AudioMeters, true)).unwrap();
        harness.state_mut().ui.dock = layout;
        frames(&mut harness, 12);
        assert!(fed_to(&harness).is_none(), "the collapsed meters are not fed");

        let toggle = |harness: &mut Harness<'static, FilmcraftApp>| {
            let ctx = harness.ctx.clone();
            crate::menus::invoke(harness.state_mut(), &ctx, "window.maximizeFrameWidth", json!({"panel": "AudioMeters"})).unwrap();
            frames(harness, 12);
        };
        toggle(&mut harness);
        assert!(harness.state().playback.playing && fed_to(&harness).is_some(), "the meters on screen are fed");
        let shown = |harness: &Harness<'static, FilmcraftApp>| harness.state().dock_widened.as_ref().map(|widened| widened.workspace.revision());
        let first = shown(&harness).expect("the column is widened");
        frames(&mut harness, 3);
        assert_eq!(shown(&harness), Some(first), "an unchanged layout keeps its widened workspace");

        toggle(&mut harness);
        assert!(shown(&harness).is_none() && fed_to(&harness).is_none(), "restored, the column is icons again and not fed");
    }

    /// Meters below a frame widened out of a collapsed column are fed through any change of the layout that leaves them on
    /// screen, and from the moment they are closed they are not, before the dock area is drawn again.
    #[test]
    fn closing_the_meters_below_a_widened_frame_stops_the_feed_at_once() {
        use craft::behavior::dock::{Action, DockEdge, DockPlacement, Layout, Node, SplitSize, Target};
        let mut harness = playing();
        let tabs = |panel| Node::tabs(vec![panel], 0);
        let row = Node::split(craft::behavior::flow::Axis::X, SplitSize::Ratio(0.5), tabs(PanelKind::Program), tabs(PanelKind::Timeline));
        let mut layout = Layout::new(Some(row), Vec::new());
        for action in [
            Action::move_group(PanelKind::Timeline, Target::new_dock(DockEdge::End)),
            Action::open_at(PanelKind::AudioMeters, PanelKind::Timeline, DockPlacement::group(true, None)),
            Action::open_at(PanelKind::Info, PanelKind::Program, DockPlacement::tab(None)),
            Action::set_iconic(PanelKind::Timeline, true),
        ] {
            layout.apply(action).unwrap();
        }
        harness.state_mut().ui.dock = layout;
        let ctx = harness.ctx.clone();
        crate::menus::invoke(harness.state_mut(), &ctx, "window.maximizeFrameWidth", json!({"panel": "Timeline"})).unwrap();
        frames(&mut harness, 12);
        assert!(fed_to(&harness).is_some(), "the meters below the widened Timeline are fed");

        let app = harness.state_mut();
        app.apply_dock(Action::activate(PanelKind::Program)).unwrap();
        feed_loudness(app);
        assert!(app.loudness.is_some(), "a tab picked elsewhere keeps the reading");
        app.apply_dock(Action::close(PanelKind::AudioMeters)).unwrap();
        feed_loudness(app);
        assert!(app.loudness.is_none(), "closed, they are not fed");
    }
}
