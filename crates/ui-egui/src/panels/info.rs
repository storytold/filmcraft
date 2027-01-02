//! Information about the selected item and active sequence.

use craft::ui::contract::{CaptionInk, Gap, LabelGap, MemoView, Pad, Props as _, Scroll, Show as _, ShowContainer as _};
use craft::ui::display::{Divider, Elide, Text};
use craft::ui::form::{Field, FieldGroup};
use craft::ui::layout_components::Stack;
use craft::ui::runtime::env::with_env;
use filmcraft_time::format_time;

use crate::FilmcraftApp;

fn line(ui: &mut egui::Ui, label: impl Into<craft::ui::runtime::env::Label>, value: String) {
    Field::new(label).value(value.clone()).show(ui, |ui, _| {
        Text::new(value.clone()).show(ui);
    });
}

/// As [`line`], but the layout reserves the width of `sample`: a value that changes width every
/// pass (the playhead, the fps) otherwise re-lays-out the window each pass, and the discard pass
/// that follows re-runs the whole UI.
fn line_sampled(ui: &mut egui::Ui, label: impl Into<craft::ui::runtime::env::Label>, value: String, sample: String) {
    Field::new(label).value(value.clone()).show(ui, |ui, _| {
        Text::new(value.clone()).sample(sample.clone()).show(ui);
    });
}

fn clip_names(tracks: &[filmcraft_project::Track], at: filmcraft_time::Tick) -> Vec<&str> {
    tracks.iter().map(|track| track.item_at(at).map_or("", |clip| clip.name.as_str())).collect()
}

/// Shows the selected item's metadata, sequence and UI statistics.
pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    let target = super::metadata::target(app);
    let item = target.and_then(|id| app.session.project.item(id));
    // A subclip has no media of its own: its rows describe the media its chain of subclips ends in, as the Metadata
    // panel's do. Its Duration reads at that media's rate too; a subclip item's own rate is the default.
    let media = target.and_then(|id| app.session.project.resolve_media(id)).map(|(_, media, _)| media);
    let rate = target.map(|id| app.session.project.item_rate(id)).unwrap_or_default();
    let sequence = app.session.active_sequence();
    Stack::new().fill().pad(Pad::Regular).scroll(Scroll::vertical()).show(ui, |ui, _| {
        // One group holds every block, so their captions share one column, and the values stand in a column of their
        // own apart from the names, as a property list's. Production's captions stood back from the values in a quieter
        // ink, and its lines stood closer than a form's.
        with_env(
            ui,
            |overrides| {
                overrides.values.set(LabelGap::Section);
                overrides.values.set(CaptionInk::Faint);
            },
            |ui| {
                FieldGroup::new(tl!("Info")).gap(Gap::Row).show(ui, |ui, _| {
                    // These optional captions share the track rows' label column. Its width
                    // can change even when the playhead and all track names stay put.
                    let (mut has_video, mut has_dolby, mut has_audio) = (false, false, false);
                    if let Some(item) = item {
                        Text::new(item.name.clone()).elide(Elide::End).automation_key("info.item").show(ui);
                        line(ui, tl!("Type"), crate::i18n::t(item.type_label()).to_owned());
                        if let Some(media) = media {
                            if let Some(video) = &media.info.video {
                                has_video = true;
                                line(
                                    ui,
                                    tl!("Video"),
                                    format!(
                                        "{} fps, {} x {} ({:.4})",
                                        video.frame_rate.label(),
                                        video.width,
                                        video.height,
                                        video.par.0 as f32 / video.par.1 as f32
                                    ),
                                );
                                line(ui, tl!("Codec"), video.codec.clone());
                                if let Some(dv) = &video.dolby_vision {
                                    has_dolby = true;
                                    line(ui, crate::i18n::t(filmcraft_engine::dolby_vision::CAPTION), dv.label(|base| crate::i18n::t(base).to_owned()));
                                }
                            }
                            if let Some(audio) = media.info.audio() {
                                has_audio = true;
                                line(ui, tl!("Audio"), format!("{} Hz - {} ch - {}", audio.sample_rate, media.info.shown_channels(), audio.codec));
                            }
                        }
                        // counted as the media counts its timecode, drop-frame when it does, as the Metadata panel's Media Duration
                        let df = media.is_some_and(|m| m.info.drop_frame_timecode);
                        line(ui, tl!("Duration"), format_time(item.duration(), rate, df, super::time_display::current(app), 48000));
                    }
                    if let Some(seq) = sequence {
                        if item.is_some() {
                            Divider::horizontal().show(ui);
                        }
                        let name =
                            app.session.state.active_sequence.and_then(|id| app.session.project.item(id)).map(|item| item.name.clone()).unwrap_or_default();
                        Text::new(name).elide(Elide::End).automation_key("info.sequence").show(ui);
                        line(
                            ui,
                            tl!("Settings"),
                            format!(
                                "{}x{} · {} fps · {} Hz",
                                seq.settings.width,
                                seq.settings.height,
                                seq.settings.frame_rate.label(),
                                seq.settings.sample_rate
                            ),
                        );
                        let at = app.session.playhead();
                        let playhead = format_time(at, seq.settings.frame_rate, seq.settings.drop_frame, seq.settings.display, 48000);
                        // '4' is the widest digit in the bundled Inter face ('8' and '0' are narrower),
                        // so the sample is never narrower than the value it reserves room for.
                        let playhead_sample = playhead.chars().map(|c| if c.is_ascii_digit() { '4' } else { c }).collect::<String>();
                        line_sampled(ui, tl!("Playhead"), playhead, playhead_sample);
                        // Keep the timecode and performance counters live. Replay only unchanged track rows.
                        // Using the displayed names also catches renames with the playhead parked.
                        let captions = (item.is_some(), has_video, has_dolby, has_audio);
                        let rows = (clip_names(&seq.video_tracks, at), clip_names(&seq.audio_tracks, at), crate::i18n::generation(), captions);
                        let _ = MemoView::new("info.tracks", rows, |(video, audio, _, _), ui| {
                            for (i, name) in video.iter().enumerate().rev() {
                                line(ui, tlf!("Video {n}", n = i + 1), (*name).to_owned());
                            }
                            for (i, name) in audio.iter().enumerate() {
                                line(ui, tlf!("Audio {n}", n = i + 1), (*name).to_owned());
                            }
                        })
                        .shown_out_of_view()
                        .show(ui);
                    }
                    Divider::horizontal().show(ui);
                    let (fps, queued) = app.holds.perf.unwrap_or((app.fps, app.frames.queue_len()));
                    let ui_value = tlf!("{fps} fps · {n} frames queued", fps = format!("{fps:.0}"), n = queued);
                    // Widest-digit template with headroom: fps clamps at 480, and a stalled queue can
                    // reach five digits, so both stay inside the reservation.
                    let ui_sample = tlf!("{fps} fps · {n} frames queued", fps = "4444", n = 44444);
                    line_sampled(ui, tl!("UI"), ui_value, ui_sample);
                });
            },
        );
    });
}
