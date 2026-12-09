//! Timecode readouts for the active, program and source monitors.

use craft::timeline::ui::{TimecodePanel, TimecodePanelSettings, TimecodeShown, TimecodeSource, TimecodeText};
use craft::ui::contract::Bind;
use egui::Rect;
use filmcraft_project::ItemKind;
use filmcraft_time::{FrameRate, Tick, TimeDisplay, format_time};

use crate::FilmcraftApp;
use crate::dock::PanelKind;
use crate::panels::panel_state::{TcMode, TcSource, TimecodeRow};

/// Resolves the monitor and media under its playhead for one readout.
pub fn row_text(app: &FilmcraftApp, row: &TimecodeRow) -> TimecodeShown {
    let s = &app.session;
    let source = match row.source {
        TcSource::Active if matches!(app.ui.focused, PanelKind::Source) && s.state.source_item.is_some() => TcSource::Source,
        TcSource::Active => TcSource::Program,
        x => x,
    };
    struct View {
        name: String,
        rate: FrameRate,
        df: bool,
        t: Tick,
        dur: Tick,
        marks: (Option<Tick>, Option<Tick>),
        /// The media timecode at `t` (None = no clip there).
        media: Option<(Tick, FrameRate, i64)>,
        sample_rate: i64,
    }
    let view = match source {
        TcSource::Source => s.state.source_item.and_then(|i| s.project.item(i)).map(|it| {
            let start = it.as_media().and_then(|m| m.info.start_timecode).map(|f| it.frame_rate().tick_of(f)).unwrap_or_default();
            let marks = match &it.kind {
                ItemKind::Media(m) => (m.mark_in, m.mark_out),
                ItemKind::Sequence(q) => (q.mark_in, q.mark_out),
                _ => (None, None),
            };
            let (rate, df, sr) = match &it.kind {
                ItemKind::Sequence(q) => (q.settings.frame_rate, q.settings.drop_frame, q.settings.sample_rate as i64),
                _ => (it.frame_rate(), false, it.as_media().and_then(|m| m.info.audio()).map(|a| a.sample_rate as i64).unwrap_or(48000)),
            };
            View {
                name: it.name.clone(),
                rate,
                df,
                t: s.state.source_playhead,
                dur: it.duration(),
                marks,
                media: Some((start + s.state.source_playhead, rate, sr)),
                sample_rate: sr,
            }
        }),
        _ => s.active_sequence().map(|q| {
            let t = s.playhead();
            let media = q.video_tracks.iter().rev().find_map(|tr| tr.item_at(t).filter(|c| c.enabled)).and_then(|c| {
                let m = s.project.item(c.item)?.as_media()?;
                let rate = m.frame_rate();
                let start = m.info.start_timecode.map(|f| rate.tick_of(f)).unwrap_or_default();
                let sample_rate = m.info.audio().map(|a| a.sample_rate as i64).unwrap_or(q.settings.sample_rate as i64);
                Some((start + c.source_time_at(t), rate, sample_rate))
            });
            View {
                name: s.state.active_sequence.and_then(|i| s.project.item(i)).map(|i| i.name.clone()).unwrap_or_default(),
                rate: q.settings.frame_rate,
                df: q.settings.drop_frame,
                t,
                dur: q.duration(),
                marks: (q.mark_in, q.mark_out),
                media,
                sample_rate: q.settings.sample_rate as i64,
            }
        }),
    };
    let Some(v) = view else {
        // Nothing to read: an Active row names no monitor, only what is missing.
        let shown = TimecodeShown::new("--:--:--:--").subject(if source == TcSource::Source { tl!("no clip") } else { tl!("no sequence") });
        return if row.source == TcSource::Active { shown.monitor(None) } else { shown };
    };
    let monitor = if source == TcSource::Source { TimecodeSource::Source } else { TimecodeSource::Program };
    let display = row.display.unwrap_or_else(|| s.active_sequence().map_or(TimeDisplay::Timecode, |q| q.settings.display));
    let fmt = |t: Tick, rate: FrameRate, df: bool| format_time(t, rate, df, display, v.sample_rate);
    let (a, b) = (v.marks.0.unwrap_or(Tick::ZERO), v.marks.1.unwrap_or(v.dur));
    let value = match row.mode {
        TcMode::Current => fmt(v.t, v.rate, v.df),
        TcMode::Media => v.media.map_or_else(
            || "--:--:--:--".into(),
            |(t, r, sample_rate)| format_time(t, r, source == TcSource::Source && v.df, display, sample_rate),
        ),
        TcMode::Duration => fmt(v.dur, v.rate, v.df),
        TcMode::InOut => fmt((b - a).max(Tick::ZERO), v.rate, v.df),
        TcMode::Remaining => fmt((b - v.t).max(Tick::ZERO), v.rate, v.df),
    };
    TimecodeShown::new(value).subject(v.name).monitor(Some(monitor))
}

/// Shows and saves the timecode panel's settings.
pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    let mut settings = TimecodePanelSettings::new(app.ui.panels.timecode.rows.iter().copied().map(Into::into).collect());
    settings.captions = app.ui.panels.timecode.show_name;
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
    let output = TimecodePanel::new(tl!("Timecode"), Bind::bound(&mut settings), TimecodeText::new(|row| row_text(app, &(*row).into())))
        .automation_key("timecode")
        // Production's first row fills the panel's width.
        .scale(craft::timeline::ui::TimecodeScale::FillWidth)
        .show(&mut child);
    if output.settings_changed {
        app.ui.panels.timecode.rows = settings.rows.into_iter().map(Into::into).collect();
        app.ui.panels.timecode.show_name = settings.captions;
    }
}
