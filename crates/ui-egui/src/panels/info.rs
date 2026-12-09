//! Information about the selected item and active sequence.

use craft::ui::contract::{CaptionInk, Gap, LabelGap, Pad, Props as _, Scroll, Show as _, ShowContainer as _};
use craft::ui::display::{Divider, Elide, Text};
use craft::ui::form::{Field, FieldGroup};
use craft::ui::layout_components::Stack;
use craft::ui::runtime::env::with_env;
use filmcraft_project::ItemKind;
use filmcraft_time::{TimeDisplay, format_time};

use crate::FilmcraftApp;

fn line(ui: &mut egui::Ui, label: impl Into<craft::ui::runtime::env::Label>, value: String) {
    Field::new(label).value(value.clone()).show(ui, |ui, _| {
        Text::new(value.clone()).show(ui);
    });
}

/// Shows the selected item's metadata, sequence and UI statistics.
pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    let item = super::metadata::target(app).and_then(|id| app.session.project.item(id)).cloned();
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
                        let media = match &item.kind {
                            ItemKind::Subclip { parent, .. } => app.session.project.item(*parent).and_then(|parent| parent.as_media()),
                            _ => item.as_media(),
                        };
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
                            }
                            if let Some(audio) = media.info.audio() {
                                line(ui, tl!("Audio"), format!("{} Hz - {} ch - {}", audio.sample_rate, audio.channels, audio.codec));
                            }
                        }
                        line(ui, tl!("Duration"), format_time(item.duration(), item.frame_rate(), false, TimeDisplay::Timecode, 48000));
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
                            format_time(app.session.playhead(), seq.settings.frame_rate, seq.settings.drop_frame, TimeDisplay::Timecode, 48000),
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
