//! The Captions tab: the caption list with editable times and text, the tool bar, the track choice, the
//! empty state and the track style strip.

use super::{FilmcraftApp, Rect, Value, json, run};
use craft::behavior::{DisplayOrder, EditEvent, ItemSource, Selection, SelectionChange};
use craft::font_catalog::Catalog;
use craft::font_manager::picker::FontPicker;
use craft::timeline::{TimeFormat, ui::TimecodeField};
use craft::ui::bars::{Bar, BarItem, BarItems, BarKind};
use craft::ui::contract::{Bind, CollectionEvent, Entry, Pad, Props as _, Show as _, ShowCollection as _, ShowContainer as _};
use craft::ui::layout_components::{Row, Stack};
use craft::ui::list::{LeadAlign, LeadColumn, List, ListRow, RowEvent};
use craft::ui::pickers::Select;
use craft::ui::style::SurfaceKind;
use craft::ui::text::{FieldLook, TextField};
use filmcraft_project::{CaptionAlign, CaptionAnchor, CaptionAnimation, CaptionAnimationMode, CaptionDirection, CaptionFormat};

/// Shows the track font picker and returns a committed family.
pub(super) fn font_picker(ui: &mut egui::Ui, font: &str) -> Option<String> {
    FontPicker::new(tl!("Caption font"), Bind::given(font.to_owned()), Catalog::global()).automation_key("text.captions.style.font").show(ui).picked
}

#[derive(Clone, Debug, PartialEq)]
enum TrackPick {
    Track(filmcraft_project::TrackId),
    New(CaptionFormat),
}

fn format_label(format: CaptionFormat) -> &'static str {
    match format {
        CaptionFormat::Subtitle => tl!("Subtitle"),
        CaptionFormat::Cea608 => tl!("CEA-608"),
        CaptionFormat::Cea708 => tl!("CEA-708"),
        CaptionFormat::Teletext => tl!("Teletext"),
    }
}

struct CaptionRows<'a>(&'a [filmcraft_project::Caption]);

impl DisplayOrder<filmcraft_project::ClipId> for CaptionRows<'_> {
    fn len(&self) -> usize {
        self.0.len()
    }
    fn key(&self, at: usize) -> filmcraft_project::ClipId {
        self.0[at].id
    }
    fn index_of(&self, key: &filmcraft_project::ClipId) -> Option<usize> {
        self.0.iter().position(|caption| caption.id == *key)
    }
}
impl ItemSource<filmcraft_project::ClipId> for CaptionRows<'_> {}

pub(super) fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    let project = app.session.project.clone();
    let Some(seq) = app.session.state.active_sequence.and_then(|id| project.sequence(id)) else {
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
        crate::panels::empty_state(tl!("Open a sequence to work with captions")).show(&mut child);
        return;
    };
    if seq.caption_tracks.is_empty() {
        use craft::behavior::IconId;
        use craft::ui::notices::{NoticeAction, NoticeIcon};
        use craft::ui::primitives::IconSpec;

        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
        let notice = crate::panels::empty_state(tl!("Create a caption track or import a caption file."))
            .icon(NoticeIcon::Custom(IconSpec::svg(IconId::new("captions"))))
            .title(tl!("Add captions"))
            .action(NoticeAction::command("captions.newTrack").part("newTrack"))
            .action(NoticeAction::command("captions.import").part("import"))
            .automation_key("text.captions");
        crate::panels::show_feature_empty_state(notice, &mut child);
        return;
    }
    let format = TimeFormat::timecode(seq.settings.frame_rate).drop_frame(seq.settings.drop_frame).display(seq.settings.display);
    // the track shown: the one picked in the track list, else the one holding the first selected caption, else C1
    let sel = app.session.state.caption_selection.clone();
    let track_idx = sel.first().and_then(|c| seq.caption_tracks.iter().position(|tr| tr.caption(*c).is_some())).unwrap_or(0);
    let track_idx = app.ui.caption_track.and_then(|id| seq.caption_tracks.iter().position(|track| track.id == id)).unwrap_or(track_idx);
    let track = &seq.caption_tracks[track_idx];

    let ph = app.session.playhead();
    let styles = StyleMenu {
        presets: app.session.caption_style_presets.all().iter().map(|preset| preset.name.clone()).collect(),
        can_paste: app.session.caption_style_clipboard.is_some(),
    };
    let mut footer_actions = Vec::<(String, Value)>::new();
    let mut actions = Vec::<(String, Value)>::new();
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
    Stack::new()
        .fill()
        .footer(|ui, _| {
            Stack::new()
                .fill_width()
                .room_height(rect.height() * 0.5)
                .scroll(craft::ui::contract::Scroll::vertical())
                .show(ui, |ui, _| style_strip(ui, track, &styles, &mut footer_actions));
        })
        .show(&mut child, |ui, _| {
            Bar::new(tl!("Caption tools"), BarKind::Tool).show(ui, |ui, _| {
                TextField::search(tl!("Search captions"), Bind::bound(&mut app.ui.caption_search))
                    .placeholder(tl!("Search"))
                    // Production's search was about 150 px wide, so the tools beside the track picker kept their room.
                    .width_chars(16)
                    .doc_key(craft::behavior::DocKey::new("filmcraft.find-text"))
                    .automation_key("text.captions.search")
                    .show(ui);
                let mut entries: Vec<Entry<TrackPick>> = seq
                    .caption_tracks
                    .iter()
                    .enumerate()
                    // Production named a track by its place and name, without its format.
                    .map(|(i, tr)| Entry::new(TrackPick::Track(tr.id), format!("C{} · {}", i + 1, tr.name)))
                    .collect();
                entries.push(Entry::separator());
                entries.extend(
                    CaptionFormat::ALL.into_iter().map(|format| Entry::new(TrackPick::New(format), tlf!("New {format} track", format = format_label(format)))),
                );
                if let Some(picked) =
                    Select::new(tl!("Caption track"), Bind::given(TrackPick::Track(track.id)), &entries).automation_key("text.captions.track").show(ui).value()
                {
                    match picked {
                        TrackPick::Track(id) => app.ui.caption_track = Some(*id),
                        TrackPick::New(format) => actions.push(("captions.newTrack".into(), json!({"format": format.label()}))),
                    }
                }
                let under = track.caption_at(ph).filter(|c| c.start < ph).map(|c| c.id);
                let tools = [
                    ("captions.add", "text.captions.add", track.caption_at(ph).is_none(), json!({"track": track.id.0})),
                    ("captions.split", "text.captions.split", under.is_some(), json!({"caption": under.map(|c| c.0), "time": ph.0})),
                    ("captions.merge", "text.captions.merge", sel.len() > 1, json!({})),
                    ("captions.delete", "text.captions.delete", !sel.is_empty(), json!({})),
                    ("captions.export", "text.captions.export", !track.captions.is_empty(), json!({"track": track.id.0})),
                ];
                let items = tools
                    .into_iter()
                    .enumerate()
                    .map(|(section, (command, key, enabled, params))| {
                        BarItem::new(craft::keymap::CommandRef::with_params(command, params)).section(section as u16).automation_key(key).enabled(enabled)
                    })
                    .collect();
                BarItems::new(items).label(tl!("Caption tools")).show(ui);
            });
            let current = track.caption_at(ph).map(|c| c.id);
            if current.is_none() {
                app.ui.caption_followed = None;
            }
            let reveal = current.filter(|id| app.ui.caption_followed != Some(*id) && !crate::framework::field_focused(ui.ctx(), None));
            if let Some(id) = reveal {
                app.ui.caption_followed = Some(id);
            }
            let picked = Selection::new(sel.clone(), sel.last().copied(), sel.first().copied());
            let pending = std::rc::Rc::new(std::cell::RefCell::new(Vec::<(String, Value)>::new()));
            let search = &app.ui.caption_search;
            // The rows sit in a sunken well under the toolbar, as production set them apart from the panel (as the
            // Graphics and Transcript tabs do). The list is built in the well's body, so each run of the body shows
            // the whole list, its reveal included.
            let mut shown = None;
            Stack::new().fill().surface(SurfaceKind::Sunken).pad(Pad::Control).show(ui, |ui, _| {
                let mut list = List::new(tl!("Captions"))
                    // Production set the captions on one well and lifted every second caption on a band (row 1780).
                    .striped(true)
                    .selection(Bind::given(picked.clone()))
                    .current(current)
                    .empty(if search.is_empty() { tl!("No captions on this track. Press + to add one at the playhead.") } else { tl!("No matching captions.") })
                    .filter(search, |id| {
                        track.caption(*id).map(|c| vec![c.text.clone().into(), c.speaker.clone().unwrap_or_default().into()]).unwrap_or_default()
                    });
                if let Some(id) = reveal {
                    list = list.reveal(id);
                }
                shown = Some(list.show_items(ui, &CaptionRows(&track.captions), &mut |id, cx| {
                    let Some((index, c)) = track.captions.iter().enumerate().find(|(_, caption)| caption.id == *id) else {
                        return ListRow::new("");
                    };
                    // The number heads the caption's stack of times, and the text stands at the row's top beside it.
                    let mut lead = LeadColumn::new("00:00:00:00").align(LeadAlign::Top).text(format!("{}", index + 1));
                    for (edge, label, val) in [("in", tl!("Caption in"), c.start), ("out", tl!("Caption out"), c.end())] {
                        let actions = pending.clone();
                        let caption = c.id;
                        let field = TimecodeField::new(label, Bind::given(val), format)
                            // Production framed each time in a small box of its own.
                            .automation_key(format!("text.captions.{}.{edge}", c.id.0));
                        lead = lead.field(field, move |out| {
                            for event in &out.events {
                                if let EditEvent::Commit { after, .. } | EditEvent::Set { after, .. } = event
                                    && *after != val
                                {
                                    let key = if edge == "in" { "startTime" } else { "endTime" };
                                    actions.borrow_mut().push(("captions.setTimes".into(), json!({"caption": caption.0, key: after.0})));
                                }
                            }
                        });
                    }
                    let actions = pending.clone();
                    let caption = c.id;
                    let selected = sel.contains(&caption);
                    let original = c.text.clone();
                    let field = TextField::new(tl!("Caption text"), Bind::given(original.clone()))
                        .lines(1)
                        .max_lines(8)
                        .look(FieldLook::Inline)
                        .automation_key(format!("text.captions.{}.text", c.id.0));
                    let mut row = ListRow::new(c.text.clone())
                        .state(cx.row.clone())
                        .lead_column(lead)
                        .lead_key(format!("text.captions.{}.goto", c.id.0))
                        .automation_key(format!("text.captions.{}.row", c.id.0))
                        .label_field(field, move |out| {
                            if out.response.gained_focus() && !selected {
                                actions.borrow_mut().push(("captions.select".into(), json!({"captions": [caption.0]})));
                            }
                            for event in &out.events {
                                if let EditEvent::Commit { after, .. } | EditEvent::Set { after, .. } = event
                                    && *after != original
                                {
                                    actions.borrow_mut().push(("captions.setText".into(), json!({"caption": caption.0, "text": after})));
                                }
                            }
                        });
                    if let Some(speaker) = &c.speaker {
                        row = row.lines(speaker.clone());
                    }
                    row
                }));
            });
            let Some(output) = shown else { return };
            let lead_clicked = output.events.iter().any(|event| matches!(event, CollectionEvent::Item(_, RowEvent::LeadClicked { .. })));
            for event in output.events {
                match event {
                    CollectionEvent::Selection { .. } if lead_clicked => {}
                    CollectionEvent::Selection { change: SelectionChange::Set(ids), .. } => {
                        actions.push(("captions.select".into(), json!({"captions": ids.iter().map(|id| id.0).collect::<Vec<_>>() })));
                    }
                    CollectionEvent::Selection { change: SelectionChange::Toggle(id), .. } => {
                        let mut ids = sel.clone();
                        if let Some(at) = ids.iter().position(|selected| *selected == id) {
                            ids.remove(at);
                        } else {
                            ids.push(id);
                        }
                        actions.push(("captions.select".into(), json!({"captions": ids.iter().map(|id| id.0).collect::<Vec<_>>() })));
                    }
                    CollectionEvent::Selection { change: SelectionChange::Clear, .. } => {
                        actions.push(("captions.select".into(), json!({"captions": []})));
                    }
                    CollectionEvent::Item(id, RowEvent::LeadClicked { mods, .. }) => {
                        if mods.cmd || mods.shift {
                            actions.push(("captions.select".into(), json!({"captions": [id.0], "add": true})));
                        } else {
                            actions.push(("captions.goTo".into(), json!({"caption": id.0})));
                        }
                    }
                    _ => {}
                }
            }
            actions.extend(pending.borrow_mut().drain(..));
        });
    actions.extend(footer_actions);
    let (save, actions): (Vec<_>, Vec<_>) = actions.into_iter().partition(|(cmd, _)| cmd == OPEN_PRESET_SAVE);
    if let Some((_, p)) = save.into_iter().next_back() {
        open_preset_save(app, ui.ctx(), p["track"].as_u64().unwrap_or_default());
    }
    run(app, ui, actions);
}

/// The style strip's own action: open the Save Caption Style Preset form for a track.
const OPEN_PRESET_SAVE: &str = "text.captions.stylePreset.openSave";

/// What the style strip's Style menu lists: the saved presets, and whether a copied track style can be pasted.
struct StyleMenu {
    presets: Vec<String>,
    can_paste: bool,
}

/// The Save Caption Style Preset form, bound to the track it was opened for: picking another track meanwhile does not
/// change what it saves. Automation keys `text.captions.style.preset.name`, `.ok`, `.cancel`.
fn open_preset_save(app: &mut FilmcraftApp, ctx: &egui::Context, track: u64) {
    use crate::panels::command_forms::{self, Accepted, ActionDone, FormOwner};
    use craft::ui::patterns::form_dialogs::{DialogFields, HostedParamDialog, Param, ParamDialog, ParamKind, ParamResult};

    /// The track the form saves, in the document (`Session::document_epoch`) it was opened in: another project opened
    /// meanwhile closes the form, even one with a caption track of the same id.
    struct SavePreset {
        track: u64,
        epoch: u64,
    }
    impl FormOwner for SavePreset {
        fn each_pass(&mut self, app: &mut FilmcraftApp, _: &egui::Context, _: &mut HostedParamDialog) -> ActionDone {
            if app.session.document_epoch == self.epoch { ActionDone::Stay } else { ActionDone::Close }
        }
        fn accept(&mut self, app: &mut FilmcraftApp, _: &egui::Context, result: &ParamResult) -> Accepted {
            if app.session.document_epoch != self.epoch {
                return Accepted::Close;
            }
            let name = result.fields.text("name").unwrap_or_default().trim().to_owned();
            if name.is_empty() {
                return Accepted::Refused(tl!("Name the preset").into());
            }
            match app.session.execute("captions.stylePreset.save", json!({"track": self.track, "name": name})) {
                Ok(_) => Accepted::Close,
                Err(e) => Accepted::Refused(e.to_string()),
            }
        }
    }
    let form = HostedParamDialog::new(ctx, "text.captions.style.preset", DialogFields::new(), |_| {
        ParamDialog::new("text.captions.style.preset", tl!("Save Caption Style Preset"), vec![Param::new("name", tl!("Preset name"), ParamKind::text(""))])
            .ok_label(tl!("Save").into())
    });
    if let Err(e) = command_forms::open(app, ctx, form, Box::new(SavePreset { track, epoch: app.session.document_epoch })) {
        app.ui.status = e;
    }
}

/// The Style menu: copy and paste a track's style, save it as a preset, and apply or delete a saved preset.
fn style_menu(ui: &mut egui::Ui, tr: &filmcraft_project::CaptionTrack, menu: &StyleMenu, actions: &mut Vec<(String, Value)>) {
    use craft::ui::buttons::Button;
    use craft::ui::contract::Trigger;
    use craft::ui::menu::{Menu, MenuItem};

    let track = tr.id.0;
    let opener = Button::new(tl!("Style")).tooltip(tl!("Caption style actions and presets")).automation_key("text.captions.style.menu").show(ui);
    Menu::new(tl!("Caption style actions and presets")).opened_by(&opener.response, Trigger::Click).show(ui, |ui, _| {
        if MenuItem::new(tl!("Copy Track Style")).automation_key("text.captions.style.copy").show(ui).ran {
            actions.push(("captions.copyStyle".into(), json!({"track": track})));
        }
        if MenuItem::new(tl!("Paste Track Style")).enabled(menu.can_paste).automation_key("text.captions.style.paste").show(ui).ran {
            actions.push(("captions.pasteStyle".into(), json!({"track": track})));
        }
        craft::ui::display::Divider::horizontal().show(ui);
        if MenuItem::new(tl!("Save Current Style as Preset…")).automation_key("text.captions.style.preset.openSave").show(ui).ran {
            actions.push((OPEN_PRESET_SAVE.into(), json!({"track": track})));
        }
        if !menu.presets.is_empty() {
            craft::ui::display::Divider::horizontal().show(ui);
            for (index, name) in menu.presets.iter().enumerate() {
                if MenuItem::new(name.clone()).automation_key(format!("text.captions.style.preset.{index}.apply")).show(ui).ran {
                    actions.push(("captions.stylePreset.apply".into(), json!({"track": track, "name": name})));
                }
            }
            Menu::submenu_row(ui, tl!("Delete Preset"), |ui, _| {
                for (index, name) in menu.presets.iter().enumerate() {
                    if MenuItem::new(name.clone()).automation_key(format!("text.captions.style.preset.{index}.delete")).show(ui).ran {
                        actions.push(("captions.stylePreset.delete".into(), json!({"name": name})));
                    }
                }
            });
        }
    });
}

/// The animated caption style's name in the interface language.
fn animation_label(animation: CaptionAnimation) -> &'static str {
    match animation {
        CaptionAnimation::Highlight => tl!("Word highlight"),
        CaptionAnimation::Karaoke => tl!("Karaoke"),
        CaptionAnimation::Pop => tl!("Pop"),
        CaptionAnimation::Reveal => tl!("Reveal"),
        CaptionAnimation::Pulse => tl!("Pulse"),
        CaptionAnimation::Bounce => tl!("Bounce"),
        CaptionAnimation::Pill => tl!("Pill"),
        CaptionAnimation::Typewriter => tl!("Typewriter"),
        CaptionAnimation::Slide => tl!("Slide in"),
        CaptionAnimation::Zoom => tl!("Zoom"),
        CaptionAnimation::Shake => tl!("Shake"),
        CaptionAnimation::Glow => tl!("Glow"),
        CaptionAnimation::Underline => tl!("Animated underline"),
        CaptionAnimation::Spin => tl!("Spin"),
        CaptionAnimation::Rainbow => tl!("Rainbow"),
    }
}

/// The side a sliding word enters from, in the interface language.
fn direction_label(direction: CaptionDirection) -> &'static str {
    match direction {
        CaptionDirection::Bottom => tl!("From bottom"),
        CaptionDirection::Top => tl!("From top"),
        CaptionDirection::Left => tl!("From left"),
        CaptionDirection::Right => tl!("From right"),
    }
}

/// Whether a word's animation runs over its whole duration or only on entry, in the interface language.
fn mode_label(mode: CaptionAnimationMode) -> &'static str {
    match mode {
        CaptionAnimationMode::Continuous => tl!("Continuous"),
        CaptionAnimationMode::Entry => tl!("Entry"),
    }
}

/// The track style controls, wrapping at the width of the panel.
fn style_strip(ui: &mut egui::Ui, tr: &filmcraft_project::CaptionTrack, menu: &StyleMenu, actions: &mut Vec<(String, Value)>) {
    let st = &tr.style;
    Bar::new(tl!("Caption style"), BarKind::Options).wrap().show(ui, |ui, _| {
        style_menu(ui, tr, menu, actions);
        if let Some(font) = font_picker(ui, &st.font) {
            actions.push(("captions.setStyle".into(), json!({"track": tr.id.0, "font": font})));
        }
        let styles: Vec<Entry<String>> = Catalog::global().styles(&st.font).into_iter().map(|face| Entry::new(face.style.clone(), face.style)).collect();
        if let Some(style) =
            Select::new(tl!("Caption font style"), Bind::given(st.font_style.clone()), &styles).automation_key("text.captions.style.fontStyle").show(ui).value()
        {
            actions.push(("captions.setStyle".into(), json!({"track": tr.id.0, "fontStyle": style})));
        }
        let size = craft::ui::text::NumberField::new(tl!("Caption size"), Bind::given(Some(f64::from(st.size))))
            .range(8.0..=200.0)
            // production's size dragged half a pixel per point
            .scrub_step(0.5)
            // Production wrote the size with one decimal ("54.0 px").
            .fixed_decimals(1)
            .unit("px")
            .automation_key("text.captions.style.size")
            .show(ui);
        for event in &size.events {
            // a drag back to where it started is no edit (#5479)
            if let EditEvent::Commit { after: Some(after), .. } | EditEvent::Set { after: Some(after), .. } = event
                && after.is_finite()
                && *after != f64::from(st.size)
            {
                actions.push(("captions.setStyle".into(), json!({"track": tr.id.0, "size": after})));
            }
        }
        let [r, g, b, _] = st.color;
        let color = craft::theme::Srgba::rgb(f32::from(r) / 255.0, f32::from(g) / 255.0, f32::from(b) / 255.0);
        let picked = craft::color_ui::ui::ColorPopover::new(tl!("Text colour"), Bind::given(craft::color_ui::ui::PickedColor::rgb(color)))
            .automation_key("text.captions.style.color")
            .picker(|picker| picker.automation_key("text.captions.style.color.picker"))
            .show(ui);
        for event in &picked.events {
            if let EditEvent::Commit { after, .. } | EditEvent::Set { after, .. } = event {
                let [r, g, b, _] = after.color.to_rgba().0;
                actions.push(("captions.setStyle".into(), json!({"track": tr.id.0, "color": [r, g, b, st.color[3]]})));
            }
        }
        let bg = craft::ui::choice::Checkbox::new(Bind::given(st.background)).label(tl!("Box")).automation_key("text.captions.style.background").show(ui);
        for event in &bg.events {
            if let EditEvent::Commit { after, .. } | EditEvent::Set { after, .. } = event {
                actions.push(("captions.setStyle".into(), json!({"track": tr.id.0, "background": after})));
            }
        }
        // animated captions: the word being spoken lights up in its own colour
        let animate = craft::ui::choice::Checkbox::new(Bind::given(st.highlight.is_some()))
            .label(tl!("Word by word"))
            .automation_key("text.captions.style.highlight")
            .show(ui);
        for event in &animate.events {
            if let EditEvent::Commit { after, .. } | EditEvent::Set { after, .. } = event {
                let highlight = if *after { json!("#ffc800") } else { json!("none") };
                actions.push(("captions.setStyle".into(), json!({"track": tr.id.0, "highlight": highlight})));
            }
        }
        if let Some([r, g, b, a]) = st.highlight {
            let channel = |v: u8| f32::from(v) / 255.0;
            let color = craft::theme::Srgba::new(channel(r), channel(g), channel(b), channel(a));
            let picked = craft::color_ui::ui::ColorPopover::new(tl!("Highlight colour"), Bind::given(craft::color_ui::ui::PickedColor::rgb(color)))
                .automation_key("text.captions.style.highlightColor")
                .picker(|picker| picker.automation_key("text.captions.style.highlightColor.picker"))
                .show(ui);
            for event in &picked.events {
                if let EditEvent::Commit { after, .. } | EditEvent::Set { after, .. } = event {
                    let [r, g, b, _] = after.color.to_rgba().0;
                    actions.push(("captions.setStyle".into(), json!({"track": tr.id.0, "highlight": format!("#{r:02x}{g:02x}{b:02x}{a:02x}")})));
                }
            }
            let animations: Vec<Entry<CaptionAnimation>> =
                CaptionAnimation::ALL.iter().map(|&animation| Entry::new(animation, animation_label(animation))).collect();
            if let Some(animation) =
                Select::new(tl!("Animation"), Bind::given(st.animation), &animations).automation_key("text.captions.style.animation").show(ui).value()
            {
                actions.push(("captions.setStyle".into(), json!({"track": tr.id.0, "animation": animation.name()})));
            }
            let intensity = craft::ui::text::NumberField::new(tl!("Animation intensity"), Bind::given(Some(f64::from(st.animation_intensity))))
                .range(0.0..=3.0)
                .scrub_step(0.05)
                .fixed_decimals(2)
                .unit("×")
                .automation_key("text.captions.style.animationIntensity")
                .show(ui);
            for event in &intensity.events {
                if let EditEvent::Commit { after: Some(after), .. } | EditEvent::Set { after: Some(after), .. } = event
                    && after.is_finite()
                    && *after != f64::from(st.animation_intensity)
                {
                    actions.push(("captions.setStyle".into(), json!({"track": tr.id.0, "animationIntensity": after})));
                }
            }
            let speed = craft::ui::text::NumberField::new(tl!("Animation speed"), Bind::given(Some(f64::from(st.animation_speed))))
                .range(0.1..=5.0)
                .scrub_step(0.05)
                .fixed_decimals(2)
                .unit("×")
                .automation_key("text.captions.style.animationSpeed")
                .show(ui);
            for event in &speed.events {
                if let EditEvent::Commit { after: Some(after), .. } | EditEvent::Set { after: Some(after), .. } = event
                    && after.is_finite()
                    && *after != f64::from(st.animation_speed)
                {
                    actions.push(("captions.setStyle".into(), json!({"track": tr.id.0, "animationSpeed": after})));
                }
            }
            let directions: Vec<Entry<CaptionDirection>> =
                CaptionDirection::ALL.iter().map(|&direction| Entry::new(direction, direction_label(direction))).collect();
            if let Some(direction) = Select::new(tl!("Animation direction"), Bind::given(st.animation_direction), &directions)
                .automation_key("text.captions.style.animationDirection")
                .show(ui)
                .value()
            {
                actions.push(("captions.setStyle".into(), json!({"track": tr.id.0, "animationDirection": direction.name()})));
            }
            let modes: Vec<Entry<CaptionAnimationMode>> = CaptionAnimationMode::ALL.iter().map(|&mode| Entry::new(mode, mode_label(mode))).collect();
            if let Some(mode) =
                Select::new(tl!("Animation mode"), Bind::given(st.animation_mode), &modes).automation_key("text.captions.style.animationMode").show(ui).value()
            {
                actions.push(("captions.setStyle".into(), json!({"track": tr.id.0, "animationMode": mode.name()})));
            }
        }
        outline_controls(ui, tr, actions);
        // Production's strip: a caption before each group, its segments by their letters, the full word as each
        // segment's hover text and description.
        let aligns = [
            Entry::new(CaptionAlign::Left, tl!("L")).description(tl!("Align left")).full_key("text.captions.style.align.left"),
            Entry::new(CaptionAlign::Center, tl!("C")).description(tl!("Align center")).full_key("text.captions.style.align.center"),
            Entry::new(CaptionAlign::Right, tl!("R")).description(tl!("Align right")).full_key("text.captions.style.align.right"),
        ];
        // Each caption is its buttons' field, so the bar wraps the two as one member: a caption never ends a line
        // whose next line starts with its buttons. No output when the bar has not shown the field this frame.
        let align = craft::ui::form::Field::new(tl!("Align"))
            .show(ui, |ui, _| craft::ui::choice::Segmented::new(tl!("Align"), Bind::given(st.align), &aligns).show(ui))
            .inner;
        for event in align.iter().flat_map(|out| &out.events) {
            if let EditEvent::Commit { after, .. } | EditEvent::Set { after, .. } = event {
                let name = match after {
                    CaptionAlign::Left => "left",
                    CaptionAlign::Center => "center",
                    CaptionAlign::Right => "right",
                };
                actions.push(("captions.setStyle".into(), json!({"track": tr.id.0, "align": name})));
            }
        }
        let anchors = [
            Entry::new(CaptionAnchor::Top, tl!("T")).description(tl!("Position: top")).full_key("text.captions.style.anchor.top"),
            Entry::new(CaptionAnchor::Middle, tl!("M")).description(tl!("Position: middle")).full_key("text.captions.style.anchor.middle"),
            Entry::new(CaptionAnchor::Bottom, tl!("B")).description(tl!("Position: bottom")).full_key("text.captions.style.anchor.bottom"),
        ];
        let anchor = craft::ui::form::Field::new(tl!("Position"))
            .show(ui, |ui, _| craft::ui::choice::Segmented::new(tl!("Position"), Bind::given(st.anchor), &anchors).show(ui))
            .inner;
        for event in anchor.iter().flat_map(|out| &out.events) {
            if let EditEvent::Commit { after, .. } | EditEvent::Set { after, .. } = event {
                let name = match after {
                    CaptionAnchor::Top => "top",
                    CaptionAnchor::Middle => "middle",
                    CaptionAnchor::Bottom => "bottom",
                };
                actions.push(("captions.setStyle".into(), json!({"track": tr.id.0, "anchor": name})));
            }
        }
    });
}

/// The track's subtitle outline (#5479): a switch, its width and its colour. Off is an outline of 0; turning it on
/// takes the default width. The width and colour stay shown, greyed out, while the outline is off. A drag on the width
/// is one edit, committed where it ends (the field's gesture: Escape cancels it).
fn outline_controls(ui: &mut egui::Ui, tr: &filmcraft_project::CaptionTrack, actions: &mut Vec<(String, Value)>) {
    const DEFAULT_WIDTH: f32 = 2.0;
    let st = &tr.style;
    let track = tr.id.0;
    let enabled = st.outline > 0.0;
    let width = if enabled { st.outline } else { DEFAULT_WIDTH };
    let on = craft::ui::choice::Checkbox::new(Bind::given(enabled)).label(tl!("Outline")).automation_key("text.captions.style.outline").show(ui);
    for event in &on.events {
        if let EditEvent::Commit { after, .. } | EditEvent::Set { after, .. } = event {
            let outline = if *after { width } else { 0.0 };
            actions.push(("captions.setStyle".into(), json!({"track": track, "outline": outline})));
        }
    }
    let field = craft::ui::text::NumberField::new(tl!("Outline Width"), Bind::given(Some(f64::from(width))))
        .range(0.1..=40.0)
        // a fine scrub, as production's outline width dragged 0.2 px per point
        .scrub_step(0.2)
        .fixed_decimals(1)
        .unit("px")
        .enabled(enabled)
        .automation_key("text.captions.style.outlineWidth")
        .show(ui);
    for event in &field.events {
        if let EditEvent::Commit { after: Some(after), .. } | EditEvent::Set { after: Some(after), .. } = event
            && after.is_finite()
            && *after != f64::from(width)
        {
            actions.push(("captions.setStyle".into(), json!({"track": track, "outline": after})));
        }
    }
    let [r, g, b, a] = st.outline_color;
    let channel = |v: u8| f32::from(v) / 255.0;
    let color = craft::theme::Srgba::new(channel(r), channel(g), channel(b), channel(a));
    // The popover has no enabled prop of its own: the scope greys it out while there is no outline. An egui scope
    // opens where the cursor is, which a wrapping bar does not measure, so a row holds it: the bar moves the row to
    // a new line when the swatch does not fit the rest of this one. No output when the bar has not shown it.
    let picked = Row::new()
        .show(ui, |ui, _| {
            ui.add_enabled_ui(enabled, |ui| {
                craft::color_ui::ui::ColorPopover::new(tl!("Outline Color"), Bind::given(craft::color_ui::ui::PickedColor::rgb(color)))
                    .automation_key("text.captions.style.outlineColor")
                    .picker(|picker| picker.alpha(true).automation_key("text.captions.style.outlineColor.picker"))
                    .show(ui)
            })
            .inner
        })
        .inner;
    for event in picked.iter().flat_map(|out| &out.events) {
        if let EditEvent::Commit { after, .. } | EditEvent::Set { after, .. } = event {
            actions.push(("captions.setStyle".into(), json!({"track": track, "outlineColor": after.color.to_rgba().0})));
        }
    }
}
