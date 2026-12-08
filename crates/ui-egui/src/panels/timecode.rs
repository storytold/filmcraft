//! Timecode readouts for the active, program and source monitors.

use craft::timeline::ui::{TimecodePanel, TimecodePanelSettings, TimecodeShown, TimecodeSource, TimecodeText};
use craft::ui::contract::{Bind, Props as _, Show as _};
use craft::ui::display::Text;
use craft::ui::text::TextField;
use egui::{Rect, pos2};
use filmcraft_project::ItemKind;
use filmcraft_time::{FrameRate, Tick, TimeDisplay, format_time};

use crate::FilmcraftApp;
use crate::dock::PanelKind;
use crate::panels::panel_state::{TcMode, TcSource, TimecodeRow};

fn in_out_duration(marks: (Option<Tick>, Option<Tick>), duration: Tick) -> Tick {
    (marks.1.unwrap_or(duration) - marks.0.unwrap_or(Tick::ZERO)).max(Tick::ZERO)
}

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
        media: Option<(Tick, FrameRate)>,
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
            let sr = it.as_media().and_then(|m| m.info.audio()).map(|a| a.sample_rate as i64).unwrap_or(48000);
            View {
                name: it.name.clone(),
                rate: it.frame_rate(),
                df: false,
                t: s.state.source_playhead,
                dur: it.duration(),
                marks,
                media: Some((start + s.state.source_playhead, it.frame_rate())),
                sample_rate: sr,
            }
        }),
        _ => s.active_sequence().map(|q| {
            let t = s.playhead();
            let media = q.video_tracks.iter().rev().find_map(|tr| tr.item_at(t).filter(|c| c.enabled)).and_then(|c| {
                let m = s.project.item(c.item)?.as_media()?;
                let rate = m.frame_rate();
                let start = m.info.start_timecode.map(|f| rate.tick_of(f)).unwrap_or_default();
                Some((start + c.source_time_at(t), rate))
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
    let b = v.marks.1.unwrap_or(v.dur);
    let value = match row.mode {
        TcMode::Current => fmt(v.t, v.rate, v.df),
        TcMode::Media => v.media.map_or_else(|| "--:--:--:--".into(), |(t, r)| fmt(t, r, false)),
        TcMode::Duration => fmt(v.dur, v.rate, v.df),
        TcMode::InOut => fmt(in_out_duration(v.marks, v.dur), v.rate, v.df),
        TcMode::Remaining => fmt((b - v.t).max(Tick::ZERO), v.rate, v.df),
    };
    TimecodeShown::new(value).subject(v.name).monitor(Some(monitor))
}

/// Shows and saves the timecode panel's settings.
pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    let mut settings = TimecodePanelSettings::new(app.ui.panels.timecode.rows.iter().copied().map(Into::into).collect());
    settings.captions = app.ui.panels.timecode.show_name;
    let (panel_rect, target_rect) = if rect.height() >= 56.0 {
        let boundary = rect.max.y - 30.0;
        (Rect::from_min_max(rect.min, pos2(rect.max.x, boundary)), Some(Rect::from_min_max(pos2(rect.min.x + 8.0, boundary), rect.max)))
    } else {
        (rect, None)
    };
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(panel_rect));
    let output = TimecodePanel::new(tl!("Timecode"), Bind::bound(&mut settings), TimecodeText::new(|row| row_text(app, &(*row).into())))
        .automation_key("timecode")
        // Production's first row fills the panel's width.
        .scale(craft::timeline::ui::TimecodeScale::FillWidth)
        .show(&mut child);
    if output.settings_changed {
        app.ui.panels.timecode.rows = settings.rows.into_iter().map(Into::into).collect();
        app.ui.panels.timecode.show_name = settings.captions;
    }
    if let Some(rect) = target_rect {
        let mut footer = ui.new_child(egui::UiBuilder::new().max_rect(rect).id_salt("target-frames"));
        footer.set_clip_rect(ui.clip_rect().intersect(rect));
        show_target(app, &mut footer);
    }
}

fn show_target(app: &FilmcraftApp, ui: &mut egui::Ui) {
    let target_id = egui::Id::new("timecode-program-target-frames");
    let mut target = ui.ctx().data_mut(|data| data.get_temp::<String>(target_id)).unwrap_or_default();
    ui.horizontal(|ui| {
        let old_target = target.clone();
        TextField::new(tl!("Target frames"), Bind::bound(&mut target))
            .placeholder(tl!("Target frames"))
            .tooltip(tl!("Target duration in Program frames"))
            .width_chars(12)
            .automation_key("timecode.targetFrames")
            .show(ui);
        if target != old_target {
            ui.ctx().data_mut(|data| data.insert_temp(target_id, target.clone()));
        }
        if let (Ok(goal), Some(q)) = (target.trim().parse::<i64>(), app.session.active_sequence())
            && goal >= 0
        {
            let frames = q.settings.frame_rate.frame_at(in_out_duration((q.mark_in, q.mark_out), q.duration()));
            let diff = frames - goal;
            let text = if diff > 0 { format!("+{diff}") } else { diff.to_string() };
            Text::new(text).tooltip(tl!("Program In/Out duration minus target, in frames")).automation_key("timecode.targetDifference").show(ui);
        }
    });
}
