//! The Text panel: Transcript / Captions / Graphics / Search tabs. The Graphics tab lists the text of every
//! text layer in the sequence's graphics (#1487), with a search; clicking an entry goes to its clip
//! and selects the layer, and the text edits in place (`graphics.set`). The Captions tab lists the caption
//! segments of a caption track with editable in/out timecodes and text, a toolbar (add, split,
//! merge, delete), track choice and the track style. Every edit dispatches a `captions.*` engine
//! command; every widget registers an automation id (`text.*`). The Transcript tab shows the
//! sequence transcript as speaker paragraphs of clickable words (click, Shift+click to extend);
//! the selection marks In/Out and can be extracted or lifted (`transcript.*` commands). The Search
//! tab finds spoken words in every transcribed source of the project, used in a sequence or not, and
//! opens a result in the Source monitor (`transcript.search` with `scope: project`).

use egui::Rect;
use filmcraft_time::{TimeDisplay, format_time};
use serde_json::{Value, json};

use crate::FilmcraftApp;

mod captions;
mod graphics;
pub(crate) mod search;
pub(crate) mod transcript;

/// The Text panel's engine commands that take a range or a file, which no key can bind: the transcript strip's
/// Extract, Lift and Export Transcript and the Captions tab's Import Captions.
pub(crate) const PANEL_COMMANDS: &[&str] = &["transcript.extract", "transcript.lift", "captions.import", "transcript.export"];

/// The transcript strip's commands and their glyphs, as production drew the strip.
pub(crate) const TRANSCRIPT_GLYPHS: &[(&str, &str)] = &[
    ("transcript.extract", "razor"),
    ("transcript.lift", "trash"),
    ("transcript.removeFillers", "link"),
    ("transcript.removePauses", "pause"),
    ("transcript.createCaptions", "captions"),
    ("transcript.export", "export"),
];

/// The Captions tab's tool commands and their glyphs, as production drew its tool row.
pub(crate) const CAPTION_GLYPHS: &[(&str, &str)] =
    &[("captions.add", "plus"), ("captions.split", "razor"), ("captions.merge", "link"), ("captions.delete", "trash"), ("captions.export", "export")];

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum TextTab {
    Transcript,
    Captions,
    Graphics,
    Search,
}

impl TextTab {
    fn name(self) -> &'static str {
        match self {
            Self::Transcript => "Transcript",
            Self::Captions => "Captions",
            Self::Graphics => "Graphics",
            Self::Search => "Search",
        }
    }
}

/// The tab a saved name stands for; anything but Transcript, Captions and Search is Graphics.
fn tab_of(name: &str) -> TextTab {
    match name {
        "Transcript" => TextTab::Transcript,
        "Captions" => TextTab::Captions,
        "Search" => TextTab::Search,
        _ => TextTab::Graphics,
    }
}

const TEXT_TABS: [TextTab; 4] = [TextTab::Transcript, TextTab::Captions, TextTab::Graphics, TextTab::Search];

struct TextTabs;

impl craft::behavior::DisplayOrder<usize> for TextTabs {
    fn len(&self) -> usize {
        TEXT_TABS.len()
    }
    fn key(&self, at: usize) -> usize {
        at
    }
}

impl craft::behavior::ItemSource<usize> for TextTabs {}

pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    use craft::behavior::SelectionChange;
    use craft::ui::contract::{CollectionEvent, Pad, Props as _, ShowCollection as _, ShowContainer as _};
    use craft::ui::layout_components::Stack;
    use craft::ui::tabs::{Tab, TabKind, TabStrip, TextTabLook};

    let shown = tab_of(&app.ui.text_tab);
    let current = TEXT_TABS.iter().position(|tab| *tab == shown).unwrap_or(2);
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
    Stack::new().fill().show(&mut child, |ui, _| {
        // The panel's inner tabs read as text tabs, inset by a panel's regular padding as a `Panel` body insets its
        // strip (Essential Sound); the tab bodies below keep the panel's full width.
        let tabs = Stack::new().pad(Pad::Regular).fill_width().show(ui, |ui, _| {
            // Production's shown inner tab was semibold over an underline in the text colour: the strong text-tab look,
            // scoped to this strip.
            let strip = TabStrip::new(tl!("Text").to_string()).kind(TabKind::Text).spacing(craft::ui::tabs::TabSpacing::Wide);
            craft::ui::runtime::env::with_env(
                ui,
                |overrides| {
                    overrides.values.set(TextTabLook::Strong);
                },
                |ui| {
                    strip.shown(current).show_items(ui, &TextTabs, &mut |at, _| {
                        let tab = TEXT_TABS[*at];
                        let label = match tab {
                            TextTab::Transcript => tl!("Transcript"),
                            TextTab::Captions => tl!("Captions"),
                            TextTab::Graphics => tl!("Graphics"),
                            TextTab::Search => tl!("Search"),
                        };
                        Tab::new(label.to_string()).automation_key(format!("text.tab.{}", tab.name()))
                    })
                },
            )
        });
        for event in tabs.inner.into_iter().flat_map(|tabs| tabs.response.events) {
            if let CollectionEvent::Selection { change: SelectionChange::Set(keys), .. } = event
                && let Some(tab) = keys.into_iter().last().and_then(|at| TEXT_TABS.get(at))
            {
                app.ui.text_tab = tab.name().to_string();
            }
        }
        let body = ui.available_rect_before_wrap();
        let tab = tab_of(&app.ui.text_tab);
        if tab != TextTab::Graphics {
            graphics::track_selection(app, ui);
        }
        match tab {
            TextTab::Captions => captions::show(app, ui, body),
            TextTab::Transcript => transcript::show(app, ui, body),
            TextTab::Graphics => graphics::show(app, ui, body),
            TextTab::Search => search::show(app, ui, body),
        }
    });
}

/// Whether a caption of the active sequence is selected.
pub fn caption_selected(app: &FilmcraftApp) -> bool {
    app.session.active_sequence().is_some_and(|q| app.session.state.caption_selection.iter().any(|c| q.find_caption(*c).is_some()))
}

/// The Properties panel for the first selected caption (#1846): its text and in/out timecodes,
/// edited with the same `captions.*` commands as the Captions tab. The style belongs to the caption
/// track and stays in the Captions tab.
pub fn caption_properties(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    use craft::behavior::EditEvent;
    use craft::timeline::{TimeFormat, ui::TimecodeField};
    use craft::ui::contract::{Bind, FieldLayout, LabelScheme, Pad, Props as _, Show as _, ShowContainer as _, Sizing};
    use craft::ui::display::Text;
    use craft::ui::form::{Field, FieldGroup};
    use craft::ui::layout_components::Stack;
    use craft::ui::patterns::panels::Inspector;
    use craft::ui::primitives::SubmitKey;
    use craft::ui::style::TypeRole;
    use craft::ui::text::TextField;

    let project = app.session.project.clone();
    let Some(seq) = app.session.state.active_sequence.and_then(|id| project.sequence(id)) else { return };
    let Some((track_id, c)) = app.session.state.caption_selection.iter().find_map(|id| seq.find_caption(*id)) else { return };
    let track_idx = seq.caption_tracks.iter().position(|tr| tr.id == track_id).unwrap_or(0);
    let track_name = seq.caption_tracks.get(track_idx).map(|tr| tr.name.as_str()).unwrap_or_default();
    let (rate, df) = (seq.settings.frame_rate, seq.settings.drop_frame);
    let tc = |x: filmcraft_time::Tick| format_time(x, rate, df, TimeDisplay::Timecode, 48_000);
    let mut actions: Vec<(String, Value)> = Vec::new();
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).id_salt("props-caption"));
    // An inspector leaves its inset to its host: the docked Properties pads it by the panel padding, as the clip and
    // graphic Properties do and as production kept the caption's header and rows in from the panel's edges.
    Stack::new().pad(Pad::Regular).sizing(Sizing::Fill).show(&mut child, |ui, _| {
        Inspector::new(tl!("Properties")).target(c.id.0).header(format!("C{} · {}", track_idx + 1, track_name)).show(ui, |ui, _| {
            Field::new(tl!("Text")).layout(FieldLayout::Above).show(ui, |ui, _| {
                let out = TextField::new(tl!("Text"), Bind::given(c.text.clone()))
                    .lines(3)
                    .submits()
                    .submit_key(SubmitKey::Enter)
                    .sizing(Sizing::FillWidth)
                    .automation_key("properties.caption.text")
                    // Escape leaves the field keeping the typed text, as the caption's text always did
                    .escape_keeps()
                    .show(ui);
                if out.submitted {
                    out.response.ctx.memory_mut(|m| {
                        if let Some(focused) = m.focused() {
                            m.surrender_focus(focused);
                        }
                    });
                }
                for event in &out.events {
                    if let EditEvent::Commit { after, .. } | EditEvent::Set { after, .. } = event
                        && *after != c.text
                    {
                        actions.push(("captions.setText".into(), json!({"caption": c.id.0, "text": after})));
                    }
                }
            });
            // The times stand under the text as an inspector's rows, their names in a column before fields of their own
            // width, as production's.
            FieldGroup::new(tl!("Times")).labels(LabelScheme::Inspector).show(ui, |ui, _| {
                let format = TimeFormat::timecode(rate).drop_frame(df).display(seq.settings.display);
                for (edge, label, val) in [("in", tl!("In"), c.start), ("out", tl!("Out"), c.end())] {
                    Field::new(label).show(ui, |ui, _| {
                        let out = TimecodeField::new(label, Bind::given(val), format)
                            .sizing(Sizing::Content)
                            .automation_key(format!("properties.caption.{edge}"))
                            .show(ui);
                        for event in &out.events {
                            if let EditEvent::Commit { after, .. } | EditEvent::Set { after, .. } = event
                                && *after != val
                            {
                                let key = if edge == "in" { "startTime" } else { "endTime" };
                                actions.push(("captions.setTimes".into(), json!({"caption": c.id.0, key: after.0})));
                            }
                        }
                    });
                }
                let duration = tc(c.duration);
                Field::new(tl!("Duration")).value(duration.clone()).show(ui, |ui, _| {
                    Text::new(duration.clone()).role(TypeRole::Mono).show(ui);
                });
            });
        });
    });
    run(app, ui, actions);
}

fn run(app: &mut FilmcraftApp, ui: &egui::Ui, actions: Vec<(String, Value)>) {
    let ctx = ui.ctx().clone();
    for (cmd, p) in actions {
        if let Err(e) = crate::menus::invoke(app, &ctx, &cmd, p) {
            app.ui.status = e;
        }
    }
}
