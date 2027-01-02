//! Timecode readouts for the active, program and source monitors.

use craft::timeline::ui::{TimecodePanel, TimecodePanelSettings, TimecodeShown, TimecodeSource, TimecodeText};
use craft::ui::contract::{Bind, Props as _, Show as _};
use craft::ui::display::Text;
use craft::ui::text::TextField;
use egui::{Rect, pos2};
use filmcraft_engine::clip_ops::source_view;
use filmcraft_project::{MediaClip, marked_end};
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
        /// Where a missing In and Out stand: the ends of the monitor's time ruler.
        span: (Tick, Tick),
        /// The media's own timecode there, its rate, and whether the media counts it drop-frame.
        media: Option<(Tick, FrameRate, bool)>,
        sample_rate: i64,
    }
    let view = match source {
        // The rows read what the Source monitor shows (`source_view`): a subclip's rate is its media's, and its marks and
        // ruler are its range of that media; its timecode and sound are those of the media its chain of subclips ends in.
        TcSource::Source => s.state.source_item.and_then(|i| Some((s.project.item(i)?, source_view(s, i)?))).map(|(it, shown)| {
            let media = s.project.resolve_media(it.id).map(|(_, m, _)| m);
            let start = media.map_or(Tick::ZERO, MediaClip::timecode_start);
            let sr = media.and_then(|m| m.info.audio()).map(|a| a.sample_rate as i64).unwrap_or(48000);
            View {
                name: it.name.clone(),
                rate: shown.rate,
                df: false,
                t: s.state.source_playhead,
                dur: it.duration(),
                marks: (shown.mark_in, shown.mark_out),
                span: (shown.start, shown.end),
                media: Some((start + s.state.source_playhead, shown.rate, media.is_some_and(|m| m.info.drop_frame_timecode))),
                sample_rate: sr,
            }
        }),
        _ => s.active_sequence().map(|q| {
            let t = s.playhead();
            let media = q.video_tracks.iter().rev().find_map(|tr| tr.item_at(t).filter(|c| c.enabled)).and_then(|c| {
                // a clip of a subclip plays the media its chain of subclips ends in, in that media's time
                let (_, m, _) = s.project.resolve_media(c.item)?;
                Some((m.timecode_start() + c.source_time_at(t), m.frame_rate(), m.info.drop_frame_timecode))
            });
            View {
                name: s.state.active_sequence.and_then(|i| s.project.item(i)).map(|i| i.name.clone()).unwrap_or_default(),
                rate: q.settings.frame_rate,
                df: q.settings.drop_frame,
                t,
                dur: q.duration(),
                marks: (q.mark_in, q.mark_out),
                span: (Tick::ZERO, q.duration()),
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
    let (a, b) = (v.marks.0.unwrap_or(v.span.0), marked_end(v.marks.1, v.rate).unwrap_or(v.span.1));
    let value = match row.mode {
        TcMode::Current => fmt(v.t, v.rate, v.df),
        // the media's own timecode, counted as the media counts it (drop-frame when it does)
        TcMode::Media => v.media.map_or_else(|| "--:--:--:--".into(), |(t, r, df)| fmt(t, r, df)),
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
    let target_id = egui::Id::unique("timecode-program-target-frames");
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
            let rate = q.settings.frame_rate;
            let end = marked_end(q.mark_out, rate).unwrap_or_else(|| q.duration());
            let frames = rate.frame_at((end - q.mark_in.unwrap_or(Tick::ZERO)).max(Tick::ZERO));
            let diff = frames - goal;
            let text = if diff > 0 { format!("+{diff}") } else { diff.to_string() };
            Text::new(text).tooltip(tl!("Program In/Out duration minus target, in frames")).automation_key("timecode.targetDifference").show(ui);
        }
    });
}
