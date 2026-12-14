//! Information about the selected item and active sequence.

use craft::ui::contract::{CaptionInk, Gap, LabelGap, Pad, Props as _, Scroll, Show as _, ShowContainer as _};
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

/// Shows the selected item's metadata, sequence and UI statistics.
pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    let target = super::metadata::target(app);
    let item = target.and_then(|id| app.session.project.item(id)).cloned();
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
                    if let Some(item) = &item {
                        Text::new(item.name.clone()).elide(Elide::End).automation_key("info.item").show(ui);
                        line(ui, tl!("Type"), crate::i18n::t(item.type_label()).to_owned());
                        if let Some(media) = media {
                            if let Some(video) = &media.info.video {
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
                                    line(ui, crate::i18n::t(filmcraft_engine::dolby_vision::CAPTION), dv.label(|base| crate::i18n::t(base).to_owned()));
                                }
                            }
                            if let Some(audio) = media.info.audio() {
                                line(ui, tl!("Audio"), format!("{} Hz - {} ch - {}", audio.sample_rate, audio.channels, audio.codec));
                            }
                            // audio streams placement leaves out because nothing decodes them (#2758)
                            let skipped: Vec<String> = media
                                .info
                                .audio_streams
                                .iter()
                                .enumerate()
                                .filter(|(_, a)| !a.can_decode())
                                .map(|(k, a)| format!("#{} ({})", k.saturating_add(1), a.codec))
                                .collect();
                            if !skipped.is_empty() {
                                line(ui, tl!("Audio not decodable"), skipped.join(", "));
                            }
                        }
                        line(ui, tl!("Duration"), format_time(item.duration(), rate, false, super::time_display::current(app), 48000));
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
                        line(
                            ui,
                            tl!("Playhead"),
                            format_time(app.session.playhead(), seq.settings.frame_rate, seq.settings.drop_frame, seq.settings.display, 48000),
                        );
                        for (i, track) in seq.video_tracks.iter().enumerate().rev() {
                            line(ui, tlf!("Video {n}", n = i + 1), track.item_at(app.session.playhead()).map(|clip| clip.name.clone()).unwrap_or_default());
                        }
                        for (i, track) in seq.audio_tracks.iter().enumerate() {
                            line(ui, tlf!("Audio {n}", n = i + 1), track.item_at(app.session.playhead()).map(|clip| clip.name.clone()).unwrap_or_default());
                        }
                    }
                    Divider::horizontal().show(ui);
                    let (fps, queued) = app.holds.perf.unwrap_or((app.fps, app.frames.queue_len()));
                    line(ui, tl!("UI"), tlf!("{fps} fps · {n} frames queued", fps = format!("{fps:.0}"), n = queued));
                });
            },
        );
    });
}
