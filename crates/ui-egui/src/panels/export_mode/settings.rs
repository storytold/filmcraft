use super::{
    AudioCodec, BitrateMode, ExportSettings, ExrCompression, FieldOrder, FilmcraftApp, Format, FrameRate, GpuRendering, H264Profile, HardwareEncoding,
    Multiplexer, MxfVideoCodec, Placement, SampleFormat, TextOverlay, UncompressedPixelFormat, apply_preset,
};
use craft::behavior::EditEvent;
use craft::host::PickRequest;
use craft::theme::variant::Tone;
use craft::ui::buttons::{Button, Link};
use craft::ui::choice::Checkbox;
use craft::ui::contract::clicked;
use craft::ui::contract::{Bind, Entry, LabelKind, Politeness, Props as _, Show as _, ShowContainer as _, SideLabel, Sizing, UncaptionedRows, announce};
use craft::ui::display::{Elide, Text};
use craft::ui::form::{Field, FieldGroup};
use craft::ui::layout_components::Row;
use craft::ui::patterns::form_dialogs::PathRow;
use craft::ui::patterns::presets::{PickerField, PresetFns, PresetKey, PresetListStyle, PresetPicker, PresetRow, PresetSource, PresetView};
use craft::ui::pickers::Select;
use craft::ui::runtime::env::Env;
use craft::ui::sections::Section;
use craft::ui::style::TypeRole;
use craft::ui::text::{NumberField, TextField};
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------------------------
// middle: settings
// ---------------------------------------------------------------------------------------------

/// A row with no visible label whose content starts in the control column; `name` still names it.
fn unlabelled(name: &str) -> Field<'static> {
    Field::new(name.to_owned()).side(SideLabel::new().kind(LabelKind::Hidden))
}

/// Shows `field` and returns the number it was edited to, for a stored number of another type or scale.
fn edited(ui: &mut egui::Ui, field: NumberField<'_>) -> Option<f64> {
    field.show(ui).value().copied().flatten()
}

fn select_reasons(
    ui: &mut egui::Ui,
    label: &str,
    key: &str,
    selected: &str,
    choices: &[(String, Option<&str>)],
    description: impl Fn(usize) -> Option<&'static str>,
) -> Option<usize> {
    select_listing(ui, label, key, selected, choices, description, (Listing::Capped, Width::Own))
}

/// How wide a select of the settings column is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Width {
    /// As wide as its widest choice: production gave each of its settings lists a width of its own (Field Order,
    /// Level, Channels), so they did not all reach the column's edge.
    Own,
    /// The value column's width, as production's Preset and Format.
    Column,
}

/// How far a select's open list runs.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Listing {
    /// The dropdown's standard share of the window, then it scrolls.
    Capped,
    /// Every option down to the screen's edge: production listed the Format and Frame Rate choices whole (q841).
    Whole,
}

fn select_listing(
    ui: &mut egui::Ui,
    label: &str,
    key: &str,
    selected: &str,
    choices: &[(String, Option<&str>)],
    description: impl Fn(usize) -> Option<&'static str>,
    (listing, width): (Listing, Width),
) -> Option<usize> {
    let entries: Vec<_> = choices
        .iter()
        .enumerate()
        .map(|(index, (choice, reason))| {
            let mut entry = Entry::new(index, crate::i18n::t(choice).to_string()).key(format!("option.{index}"));
            if let Some(reason) = reason {
                entry = entry.disabled_reason(reason.to_string());
            }
            if let Some(text) = description(index) {
                entry = entry.description(text);
            }
            entry
        })
        .collect();
    // a current value that is none of the choices (a custom aspect, an unlisted rate) is an index past the entries,
    // which the face shows as the placeholder
    let listed = choices.iter().position(|(choice, _)| choice == selected);
    let mut select = Select::new(label.to_owned(), Bind::given(listed.unwrap_or(choices.len())), &entries).automation_key(key.to_owned());
    if listed.is_none() {
        select = select.placeholder(crate::i18n::t(selected).to_string());
    }
    if listing == Listing::Whole {
        select = select.lists_every_option();
    }
    if width == Width::Own {
        select = select.sizing(Sizing::Content);
    }
    select.show(ui).value().copied()
}

fn select_enabled(
    ui: &mut egui::Ui,
    label: &str,
    key: &str,
    selected: &str,
    choices: &[(String, bool)],
    description: impl Fn(usize) -> Option<&'static str>,
) -> Option<usize> {
    let reasons: Vec<_> =
        choices.iter().map(|(choice, enabled)| (choice.clone(), (!*enabled).then_some(tl!("Not supported by FilmCraft's encoders yet")))).collect();
    select_reasons(ui, label, key, selected, &reasons, description)
}

/// Why a format cannot be exported on this machine, or None when it can. H.265 and AV1 have no
/// software encoder: without a hardware one (NVENC on NVIDIA, VideoToolbox on macOS) they are
/// greyed out with the reason, instead of failing at export time.
fn unavailable_why(format: Format) -> Option<&'static str> {
    if filmcraft_engine::export::available(format) {
        return None;
    }
    Some(match format {
        Format::Hevc => tl!(
            "H.265 (HEVC) needs a hardware encoder (NVENC on NVIDIA GPUs, VideoToolbox on macOS); none was found on this machine, and FilmCraft has no software H.265 encoder yet. Choose H.264 or ProRes instead."
        ),
        Format::Av1 => tl!("AV1 needs a hardware encoder; none was found on this machine, and FilmCraft has no software AV1 encoder yet."),
        _ => tl!("Not supported by FilmCraft's encoders yet"),
    })
}

fn opts(labels: &[&str]) -> Vec<(String, bool)> {
    labels.iter().map(|l| (l.to_string(), true)).collect()
}

fn section(ui: &mut egui::Ui, open: &mut Vec<String>, key: &str, title: &str, mut body: impl FnMut(&mut egui::Ui)) {
    let mut expanded = open.iter().any(|entry| entry == key);
    // The page's sections are headings of one settings page, with no rule between them, as production's.
    Section::new(title.to_string()).quiet_header().open(Bind::bound(&mut expanded)).automation_key(format!("export.section.{key}")).show(ui, |ui, _| body(ui));
    if expanded {
        if !open.iter().any(|entry| entry == key) {
            open.push(key.to_owned());
        }
    } else {
        open.retain(|entry| entry != key);
    }
}

/// Video > Frame Rate when Match Source is off: up to the high rates a sequence can have (119.88, 120).
const RATES: [(&str, FrameRate); 13] = [
    ("10", FrameRate { num: 10, den: 1 }),
    ("12", FrameRate { num: 12, den: 1 }),
    ("15", FrameRate { num: 15, den: 1 }),
    ("23.976", FrameRate::FPS_23_976),
    ("24", FrameRate::FPS_24),
    ("25", FrameRate::FPS_25),
    ("29.97", FrameRate::FPS_29_97),
    ("30", FrameRate::FPS_30),
    ("50", FrameRate::FPS_50),
    ("59.94", FrameRate::FPS_59_94),
    ("60", FrameRate::FPS_60),
    ("119.88", FrameRate::FPS_119_88),
    ("120", FrameRate::FPS_120),
];

pub(crate) const PARS: [(&str, Option<(u32, u32)>); 6] = [
    ("Square Pixels (1.0)", None),
    ("D1/DV NTSC (0.9091)", Some((10, 11))),
    ("D1/DV PAL (1.0940)", Some((59, 54))),
    ("HD Anamorphic 1080 (1.333)", Some((4, 3))),
    ("DVCPRO HD (1.5)", Some((3, 2))),
    ("Anamorphic 2:1 (2.0)", Some((2, 1))),
];

#[derive(craft::ui::contract::MemoProps)]
struct PresetInputs {
    entries: Vec<(String, String, bool)>,
}

/// Which row of the preset picker a preset is: a favourite is listed twice, in Favorites and in its category, and
/// each copy needs a key of its own.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, craft::ui::contract::MemoProps)]
pub(super) enum PresetCopy {
    /// The copy in the Favorites group.
    Favorite(String),
    /// The copy in the preset's category.
    Listed(String),
}

impl PresetCopy {
    fn name(self) -> String {
        match self {
            PresetCopy::Favorite(name) | PresetCopy::Listed(name) => name,
        }
    }
}

fn preset_rows(inputs: &PresetInputs, _: &Env) -> Vec<PresetRow<PresetKey<PresetCopy>>> {
    let mut rows = Vec::new();
    if inputs.entries.iter().any(|(_, _, favorite)| *favorite) {
        rows.push(PresetRow::group(PresetKey::group(["Favorites"]), tl!("Favorites"), 0));
        for (name, category, favorite) in &inputs.entries {
            if *favorite {
                let key = PresetKey::item(PresetCopy::Favorite(name.clone()));
                rows.push(PresetRow::item(key, crate::i18n::t(name).to_string(), 1).keywords([category.clone()]));
            }
        }
    }
    let mut category = "";
    for (name, next, _) in &inputs.entries {
        if next != category {
            category = next;
            rows.push(PresetRow::group(PresetKey::group([category]), crate::i18n::t(category).to_string(), 0));
        }
        let key = PresetKey::item(PresetCopy::Listed(name.clone()));
        rows.push(PresetRow::item(key, crate::i18n::t(name).to_string(), 1).keywords([next.clone()]));
    }
    rows
}

/// `text` with the middle of each very long word (a file name without spaces) left out: a line cannot break in one, and
/// the page would grow as wide as the name. The end stays, with the version number.
fn short_words(text: &str) -> String {
    const START: usize = 24;
    const END: usize = 14;
    let short = |word: &str| {
        let letters: Vec<char> = word.chars().collect();
        if letters.len() <= START + END + 1 {
            return word.to_owned();
        }
        letters[..START].iter().chain(&['…']).chain(&letters[letters.len() - END..]).collect()
    };
    text.split(' ').map(short).collect::<Vec<_>>().join(" ")
}

pub(super) fn settings_column(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    let mut open_manager = false;
    let mut chosen_preset: Option<String> = None;
    let (seq_w, seq_h, seq_sr) =
        app.session.active_sequence().map(|q| (q.settings.width, q.settings.height, q.settings.sample_rate)).unwrap_or((1920, 1080, 48_000));
    let has_captions = app.session.active_sequence().is_some_and(|q| !q.caption_tracks.is_empty());
    // an HDR sequence exports HDR (H.265 Main 10 where the hardware encoder has it) unless SDR is asked for
    let seq_hdr = app.session.active_sequence().is_some_and(|q| q.settings.color.working.is_hdr());
    let all_presets = app.session.export_presets.all();
    let inputs =
        PresetInputs { entries: all_presets.iter().map(|p| (p.name.clone(), p.category.clone(), app.session.export_presets.is_favorite(&p.name))).collect() };
    let source = PresetSource::new(inputs, PresetFns::new(preset_rows));
    let (version, refused) = match super::version_preview(app) {
        Some(Ok(version)) => (Some(version), None),
        Some(Err(reason)) => (None, Some(reason)),
        None => (None, None),
    };
    let replaces = version.as_ref().and_then(|version| version.replaces.as_deref());
    let is_refused = refused.is_some();
    // The line under Version Number: why there is no file, or which file is written over.
    let notice = match (refused, replaces) {
        (Some(reason), _) => Some((short_words(&reason), "export.versionNumber.refused")),
        (None, Some(name)) => Some((short_words(&tlf!("Replaces the existing file {name}", name)), "export.versionNumber.warning")),
        (None, None) => None,
    };
    let version_ticked = super::is_version_ticked(app);
    let ex = &mut app.ui.export;
    // The focus is in the number or on the box: a new line is told to a screen reader, once. Here and not where the
    // line is drawn, as a layout can run its content more than once in a frame.
    let line = notice.as_ref().map_or("", |(text, _)| text.as_str());
    if ex.version_announced != line {
        ex.version_announced = line.to_owned();
        if !line.is_empty() {
            announce(ui.ctx(), line, Politeness::Polite);
        }
    }
    Text::new(tl!("Media File")).role(TypeRole::Title).show(ui);
    // One label column down the page, through every section, as production's settings grid had. Its check boxes and
    // uncaptioned rows (More presets…, Render at Maximum Depth, Export Audio) stand in the control column, under the
    // controls, as production's did, apart from the app's dialogs, whose rows start under their captions.
    // Production wrote the captions bare ("Format"), centred in their column.
    let column = |overrides: &mut craft::ui::runtime::env::Overrides| {
        overrides.values.set(UncaptionedRows::ControlColumn);
        overrides.values.set(craft::ui::contract::CaptionAlign::Centre);
        overrides.values.set(craft::ui::contract::CaptionColon::Bare);
        // Production's caption column stood about 140 points wide, its values well clear of the longest caption.
        overrides.values.set(craft::ui::contract::FormLabelColumn::at_least(EXPORT_CAPTIONS));
    };
    craft::ui::runtime::env::with_env(ui, column, |ui| {
        FieldGroup::new(tl!("Media File")).show(ui, |ui, _| {
            Field::new(tl!("File Name")).show(ui, |ui, _| {
                TextField::with_codec(tl!("File Name"), Bind::bound(&mut ex.file_name), super::NonBlank)
                    .placeholder(tl!("Sequence name"))
                    .automation_key("export.fileName")
                    .show(ui);
            });
            // With Version Number on, the name is the one the export would write now: none while the number is refused.
            let name = version
                .as_ref()
                .and_then(|version| std::path::Path::new(&version.path).file_name().map(|name| name.to_string_lossy().into_owned()))
                .unwrap_or_else(|| super::output_file_name(ex));
            if !is_refused && name.rsplit_once('.').is_some_and(|(stem, _)| stem != ex.file_name) {
                unlabelled(tl!("Export filename")).show(ui, |ui, _| {
                    Text::new(tlf!("Will save as {name}", name)).elide(Elide::Middle).show(ui);
                });
            }
            // Version Number stands under the name it changes: the box, and while it is ticked the number. The next
            // free number shows as a derived value until one is typed; an emptied field is the next free one again.
            let sequence = ex.settings.is_image_sequence();
            // Its own id: the "Will save as" row above comes and goes with the box, and must not move the box's focus.
            unlabelled(tl!("Version Number")).id_salt("export.versionNumber").enabled(!sequence).show(ui, |ui, _| {
                Row::new().show(ui, |ui, _| {
                    let check = Checkbox::new(Bind::given(version_ticked)).label(tl!("Version Number")).automation_key("export.versionNumber").show(ui);
                    if let Some(on) = check.value().copied() {
                        ex.version_number = Some(on);
                    }
                    if version_ticked && !sequence {
                        let shown = ex.version_typed.or(version.as_ref().and_then(|version| version.number)).map(f64::from);
                        let field = NumberField::new(tl!("Version Number: number"), Bind::given(shown))
                            .range(1.0..=9999.0)
                            .scrub_step(1.0)
                            .fixed_decimals(0)
                            .whole_only(true)
                            .derived(ex.version_typed.is_none())
                            .automation_key("export.versionNumber.number");
                        for event in field.show(ui).events.iter() {
                            match event {
                                EditEvent::Begin { .. } => ex.version_before_edit = ex.version_typed,
                                // Only a cancel that has a value to put back: a typing run cut short as the page goes away has
                                // none, and keeps what was typed. Not that value itself: for an automatic number it is the
                                // number shown.
                                EditEvent::Cancel { before: Some(_), .. } => ex.version_typed = ex.version_before_edit,
                                event => {
                                    if let Some(number) = event.value() {
                                        ex.version_typed = number.map(|number| number as u32);
                                    }
                                }
                            }
                        }
                    }
                });
            });
            if sequence && version_ticked {
                Text::new(super::version_sequence_reason()).role(TypeRole::Caption).automation_key("export.versionNumber.reason").show(ui);
            }
            if let Some((text, key)) = &notice {
                Text::new(text.clone()).role(TypeRole::Caption).tone(Tone::Bad).automation_key(*key).show(ui);
            }
            Field::new(tl!("Location")).show(ui, |ui, _| {
                let result = PathRow::new(tl!("Location"), Bind::given(ex.location.clone()))
                    .button("…")
                    .placeholder(tl!("Folder"))
                    .pick(PickRequest::folder("exportLocation").title(tl!("Choose folder")))
                    .automation_key("export.location")
                    .show(ui);
                if let Some(value) = result.edit.value().filter(|value| !value.trim().is_empty()) {
                    ex.location = value.clone();
                    ex.location_uses_default = false;
                }
                if let Some(path) = result.picked {
                    ex.location = path;
                    ex.location_uses_default = false;
                }
            });
            Field::new(tl!("Preset")).show(ui, |ui, _| {
                let current = (ex.preset != super::CUSTOM).then(|| PresetKey::item(PresetCopy::Listed(ex.preset.clone())));
                let result = PresetPicker::new(tl!("Preset"), Bind::given(current), &source, Bind::bound(&mut ex.picker))
                    .placeholder(tl!("Custom"))
                    .field(PickerField::Name)
                    // Production's: the presets' names under their groups' captions, no pictures.
                    .view(PresetView::List)
                    .list_style(PresetListStyle::Names)
                    .action_rows([tl!("More presets…").into()])
                    .automation_key("export.preset")
                    .show(ui);
                if let Some(PresetKey::Item(copy)) = result.picked {
                    chosen_preset = Some(copy.name());
                }
                open_manager |= result.action == Some(0);
            });
            unlabelled(tl!("More presets…")).show(ui, |ui, _| {
                if clicked(&Link::new(tl!("More presets…")).automation_key("export.preset.more").show(ui)) {
                    open_manager = true;
                }
            });
            Field::new(tl!("Format")).show(ui, |ui, _| {
                // a format without an encoder here says why: H.265 and AV1 have hardware encoders only
                let labels: Vec<(String, Option<&str>)> = Format::ALL.iter().map(|f| (f.label().to_string(), unavailable_why(*f))).collect();
                if let Some(i) =
                    select_listing(ui, tl!("Format"), "export.format", ex.settings.format.label(), &labels, |_| None, (Listing::Whole, Width::Column))
                {
                    let f = Format::ALL[i];
                    if f != ex.settings.format {
                        switch_format(&mut ex.settings, f);
                    }
                }
            });
            // a preset can name a format this machine cannot encode (an H.265 preset without a hardware
            // encoder): say so where the format is chosen, before the export fails
            if let Some(why) = unavailable_why(ex.settings.format) {
                Text::new(why).role(TypeRole::Caption).tone(Tone::Bad).automation_key("export.format.unavailable").show(ui);
            }
            let s = &mut ex.settings;
            if s.has_video() {
                section(ui, &mut ex.open_sections, "video", tl!("Video"), |ui| {
                    video_section(ui, s, seq_w, seq_h, seq_hdr);
                });
            }
            if (s.has_audio()
                || !s.has_video()
                || s.format.is_mp4_video()
                || matches!(s.format, Format::ProRes | Format::DnxHr | Format::Apv | Format::Mjpeg | Format::Uncompressed)
                || s.format.is_mxf())
                && !s.is_image_sequence()
                && s.format != Format::Gif
            {
                section(ui, &mut ex.open_sections, "audio", tl!("Audio"), |ui| {
                    audio_section(ui, s, seq_sr);
                });
            }
            if matches!(s.format, Format::H264 | Format::Hevc | Format::Av1 | Format::ProRes | Format::Mjpeg) {
                section(ui, &mut ex.open_sections, "multiplexer", tl!("Multiplexer"), |ui| {
                    Field::new(tl!("Multiplexer")).show(ui, |ui, _| {
                        let choices: Vec<(&str, Multiplexer)> = match s.format {
                            Format::H264 | Format::Hevc => {
                                vec![("MP4", Multiplexer::Mp4), ("QuickTime", Multiplexer::Mov), ("Matroska (MKV)", Multiplexer::Mkv)]
                            }
                            Format::Av1 => vec![("MP4", Multiplexer::Mp4), ("Matroska (MKV)", Multiplexer::Mkv)],
                            _ => vec![("QuickTime", Multiplexer::Mov), ("Matroska (MKV)", Multiplexer::Mkv)],
                        };
                        let cur = choices.iter().find(|(_, m)| *m == s.effective_multiplexer()).map_or("", |(label, _)| *label);
                        let labels = opts(&choices.iter().map(|(label, _)| *label).collect::<Vec<_>>());
                        if let Some(i) = select_enabled(ui, tl!("Multiplexer"), "export.multiplexer", cur, &labels, |_| None)
                            && let Some((_, mux)) = choices.get(i)
                        {
                            s.multiplexer = *mux;
                        }
                    });
                });
            }
            if s.has_video() {
                section(ui, &mut ex.open_sections, "captions", tl!("Captions"), |ui| {
                    if !has_captions {
                        Text::new(tl!("The sequence has no caption track.")).role(TypeRole::Caption).show(ui);
                    }
                    Field::new(tl!("Export Options")).show(ui, |ui, _| {
                        let modes = [tl!("None"), tl!("Burn Captions Into Video"), tl!("Create Sidecar File")];
                        let cur = if s.burn_captions {
                            modes[1]
                        } else if s.caption_sidecar.is_some() {
                            modes[2]
                        } else {
                            modes[0]
                        };
                        if let Some(i) = select_enabled(ui, tl!("Export Options"), "export.captions.mode", cur, &opts(&modes), |_| None) {
                            s.burn_captions = i == 1;
                            s.caption_sidecar = (i == 2).then(|| s.caption_sidecar.clone().unwrap_or_else(|| "srt".into()));
                        }
                    });
                    if let Some(kind) = s.caption_sidecar.clone() {
                        Field::new(tl!("File Format")).show(ui, |ui, _| {
                            let formats = [tl!("SubRip Subtitle (.srt)"), tl!("WebVTT (.vtt)")];
                            let cur = if kind == "vtt" { formats[1] } else { formats[0] };
                            if let Some(i) = select_enabled(ui, tl!("File Format"), "export.captions.format", cur, &opts(&formats), |_| None) {
                                s.caption_sidecar = Some(if i == 0 { "srt" } else { "vtt" }.into());
                            }
                        });
                    }
                });
            }
            {
                // Production's effect switches (Image Overlay, Video Limiter…) stood at the form's start, not under the
                // controls as its Export Audio box did.
                let open = &mut ex.open_sections;
                craft::ui::runtime::env::with_env(
                    ui,
                    |overrides| {
                        overrides.values.set(UncaptionedRows::Start);
                    },
                    |ui| section(ui, open, "effects", tl!("Effects"), |ui| effects_section(ui, s)),
                );
            }
            if matches!(
                s.format,
                Format::H264 | Format::Hevc | Format::Av1 | Format::ProRes | Format::DnxHr | Format::Apv | Format::Mjpeg | Format::Uncompressed
            ) {
                // Matroska writes only the segment title (the rest need Tags, which the muxer
                // does not write), so hide the fields it would silently drop.
                let mkv = s.effective_multiplexer() == Multiplexer::Mkv;
                section(ui, &mut ex.open_sections, "metadata", tl!("Metadata"), |ui| {
                    let m = &mut s.metadata;
                    let mut rows = vec![("title", tl!("Title"), &mut m.title)];
                    if !mkv {
                        rows.extend([
                            ("creator", tl!("Creator"), &mut m.creator),
                            ("copyright", tl!("Copyright"), &mut m.copyright),
                            ("description", tl!("Description"), &mut m.description),
                            ("comment", tl!("Comment"), &mut m.comment),
                        ]);
                    }
                    for (key, label, v) in rows {
                        Field::new(label).show(ui, |ui, _| {
                            TextField::new(label.to_string(), Bind::bound(&mut *v)).automation_key(format!("export.metadata.{key}")).show(ui);
                        });
                    }
                });
            }
        })
    });
    if let Some(name) = chosen_preset {
        apply_preset(app, &name);
    }
    if open_manager {
        super::presets::open(app, ui.ctx());
    }
}

fn video_section(ui: &mut egui::Ui, s: &mut ExportSettings, seq_w: u32, seq_h: u32, seq_hdr: bool) {
    // frame size
    Field::new(tl!("Frame Size")).show(ui, |ui, _| {
        Row::new().show(ui, |ui, _| {
            if let Some(matched) =
                Checkbox::new(Bind::given(s.frame_size.is_none())).label(tl!("Match Source")).automation_key("export.video.matchSize").show(ui).value().copied()
            {
                s.frame_size = if matched { None } else { Some((seq_w, seq_h)) };
            }
        });
    });
    if let Some((w, h)) = s.frame_size.as_mut() {
        unlabelled(tl!("Frame Size")).show(ui, |ui, _| {
            Row::new().show(ui, |ui, _| {
                let width = NumberField::new(tl!("Width"), Bind::given(Some(f64::from(*w))))
                    .range(16.0..=8192.0)
                    .fixed_decimals(0)
                    .automation_key("export.video.width");
                if let Some(value) = edited(ui, width) {
                    *w = value.round() as u32;
                }
                Text::new("×").show(ui);
                let height = NumberField::new(tl!("Height"), Bind::given(Some(f64::from(*h))))
                    .range(16.0..=8192.0)
                    .fixed_decimals(0)
                    .automation_key("export.video.height");
                if let Some(value) = edited(ui, height) {
                    *h = value.round() as u32;
                }
            });
        });
    }
    // frame rate
    Field::new(tl!("Frame Rate")).show(ui, |ui, _| {
        Row::new().show(ui, |ui, _| {
            if let Some(matched) =
                Checkbox::new(Bind::given(s.frame_rate.is_none())).label(tl!("Match Source")).automation_key("export.video.matchRate").show(ui).value().copied()
            {
                s.frame_rate = if matched { None } else { Some(FrameRate::FPS_29_97) };
            }
            if let Some(r) = s.frame_rate {
                let cur = RATES.iter().find(|(_, x)| *x == r).map(|(l, _)| l.to_string()).unwrap_or_else(|| r.label());
                let labels: Vec<(String, Option<&str>)> = RATES.iter().map(|(l, _)| (l.to_string(), None)).collect();
                if let Some(i) = select_listing(ui, tl!("Frame Rate"), "export.video.fps", &cur, &labels, |_| None, (Listing::Whole, Width::Own)) {
                    s.frame_rate = Some(RATES[i].1);
                }
            }
        });
    });
    Field::new(tl!("Field Order")).show(ui, |ui, _| {
        let o = [FieldOrder::Progressive, FieldOrder::UpperFirst, FieldOrder::LowerFirst];
        let labels: Vec<(String, bool)> = o.iter().map(|f| (f.label().to_string(), *f == FieldOrder::Progressive)).collect();
        if let Some(i) = select_enabled(ui, tl!("Field Order"), "export.video.fieldOrder", s.field_order.label(), &labels, |_| None) {
            s.field_order = o[i];
        }
    });
    Field::new(tl!("Aspect")).show(ui, |ui, _| {
        let cur = PARS.iter().find(|(_, p)| *p == s.pixel_aspect).map(|(l, _)| l.to_string()).unwrap_or_else(|| tl!("Custom").into());
        let labels: Vec<(String, bool)> = PARS.iter().map(|(l, _)| (l.to_string(), true)).collect();
        if let Some(i) = select_enabled(ui, tl!("Aspect"), "export.video.aspect", &cur, &labels, |_| None) {
            s.pixel_aspect = PARS[i].1;
        }
    });
    if s.format.is_mxf() {
        Field::new(tl!("Video Codec")).show(ui, |ui, _| {
            let labels: Vec<(String, bool)> = MxfVideoCodec::ALL.iter().map(|c| (c.label().to_string(), true)).collect();
            if let Some(i) = select_enabled(ui, tl!("Video Codec"), "export.video.mxfCodec", s.mxf_video_codec.label(), &labels, |_| None) {
                s.mxf_video_codec = MxfVideoCodec::ALL[i];
            }
        });
    }
    if s.supports_alpha() {
        // in a row, the check box shows its own text beside the field's label, as production's did
        Field::new(tl!("Alpha")).show(ui, |ui, _| {
            Row::new().show(ui, |ui, _| {
                Checkbox::new(Bind::bound(&mut s.alpha)).label(tl!("Include Alpha Channel")).automation_key("export.video.alpha").show(ui);
            });
        });
        if s.format == Format::Gif {
            unlabelled(tl!("When enabled, GIF transparency is on/off: alpha below 128 is transparent; 128 and above is opaque.")).show(ui, |ui, _| {
                let hint = tl!("When enabled, GIF transparency is on/off: alpha below 128 is transparent; 128 and above is opaque.");
                Text::new(hint).role(TypeRole::Caption).automation_key("export.video.alpha.hint").show(ui);
            });
        }
    }
    match s.video_format() {
        f @ (Format::H264 | Format::Hevc | Format::Av1) => {
            // H.265 and AV1: hardware encoders only (one profile, level chosen by the encoder)
            let hevc = f != Format::H264;
            let cqp_before = offers_hw_rate_control(s, seq_hdr);
            if hevc {
                if f == Format::Av1 {
                    Field::new(tl!("Profile")).value(tl!("Main (8-bit)")).show(ui, |ui, _| {
                        readout(ui, tl!("Main (8-bit)"));
                    });
                    Field::new(tl!("Encoder")).value(tl!("Hardware (AV1 has no software encoder)")).show(ui, |ui, _| {
                        readout(ui, tl!("Hardware (AV1 has no software encoder)"));
                    });
                } else {
                    // the hardware encoder writes Main (8-bit 4:2:0), or Main 10 for HDR sequences where it can; level chosen by the encoder
                    let label = match (filmcraft_engine::export::hdr_available(Format::Hevc), seq_hdr && !s.sdr) {
                        (true, true) => tl!("Main 10 (10-bit, HDR)"),
                        (true, false) => tl!("Main (8-bit; Main 10 for HDR sequences)"),
                        (false, _) => tl!("Main (8-bit)"),
                    };
                    Field::new(tl!("Profile")).value(label).show(ui, |ui, _| {
                        readout(ui, label);
                    });
                    Field::new(tl!("Encoder")).value(tl!("Hardware (H.265 has no software encoder)")).show(ui, |ui, _| {
                        readout(ui, tl!("Hardware (H.265 has no software encoder)"));
                    });
                }
            } else {
                Field::new(tl!("Profile")).show(ui, |ui, _| {
                    let o = [H264Profile::Baseline, H264Profile::Main, H264Profile::High, H264Profile::High10];
                    let labels: Vec<(String, Option<&str>)> = o.iter().map(|p| (p.label().to_string(), None)).collect();
                    let tip = |i: usize| (o.get(i) == Some(&H264Profile::High10)).then(|| tl!("10-bit color"));
                    if let Some(i) = select_reasons(ui, tl!("Profile"), "export.video.profile", s.h264_profile.label(), &labels, tip) {
                        s.h264_profile = o[i];
                    }
                });
                Field::new(tl!("All Intra")).show(ui, |ui, _| {
                    Row::new().show(ui, |ui, _| {
                        Checkbox::new(Bind::bound(&mut s.h264_intra_only))
                            .label(tl!("Every frame a keyframe (edit-friendly, larger files)"))
                            .automation_key("export.video.intraOnly")
                            .show(ui);
                    });
                });
                Field::new(tl!("Level")).show(ui, |ui, _| {
                    let levels: [Option<u8>; 13] =
                        [None, Some(30), Some(31), Some(32), Some(40), Some(41), Some(42), Some(50), Some(51), Some(52), Some(60), Some(61), Some(62)];
                    let lab = |l: &Option<u8>| l.map(|l| format!("{}.{}", l / 10, l % 10)).unwrap_or_else(|| tl!("Auto").into());
                    let labels: Vec<(String, bool)> = levels.iter().map(|l| (lab(l), true)).collect();
                    if let Some(i) = select_enabled(ui, tl!("Level"), "export.video.level", &lab(&s.h264_level), &labels, |_| None) {
                        s.h264_level = levels[i];
                    }
                });
            }
            let hw_rate_control = offers_hw_rate_control(s, seq_hdr);
            Field::new(tl!("Bitrate Encoding")).show(ui, |ui, _| {
                // a hardware encoder has one pass and no constant-quality mode: H.265 / AV1 offer neither
                let o = [BitrateMode::Cbr, BitrateMode::Vbr1Pass, BitrateMode::Vbr2Pass, BitrateMode::Crf, BitrateMode::Cqp];
                let labels: Vec<(String, Option<&str>)> = o
                    .iter()
                    .map(|m| {
                        let reason = match m {
                            BitrateMode::Vbr2Pass | BitrateMode::Crf if hevc => {
                                Some(tl!("Hardware encoders support neither two-pass encoding nor constant quality mode"))
                            }
                            BitrateMode::Cqp if !hw_rate_control => Some(tl!("Constant QP needs a hardware encoder that takes these settings")),
                            _ => None,
                        };
                        (m.label().to_string(), reason)
                    })
                    .collect();
                if let Some(i) = select_reasons(ui, tl!("Bitrate Encoding"), "export.video.bitrateMode", s.bitrate_mode.label(), &labels, |_| None) {
                    s.bitrate_mode = o[i];
                }
            });
            if s.bitrate_mode == BitrateMode::Crf {
                Field::new(tl!("Quality (CRF)")).show(ui, |ui, _| {
                    let crf = if s.crf.is_finite() { f64::from(s.crf) } else { f64::from(filmcraft_engine::export::DEFAULT_CRF) };
                    let field = NumberField::new(tl!("Quality"), Bind::given(Some(crf)))
                        .range(0.0..=51.0)
                        .scrub_step(0.1)
                        .unit("")
                        .fixed_decimals(0)
                        .automation_key("export.video.crf");
                    if let Some(crf) = edited(ui, field) {
                        s.crf = crf.round() as f32;
                    }
                });
            } else if s.bitrate_mode == BitrateMode::Cqp {
                Field::new(tl!("Quantizer (QP)")).show(ui, |ui, _| {
                    let field = NumberField::new(tl!("Quantizer"), Bind::given(Some(f64::from(s.qp.unwrap_or(23)))))
                        .range(0.0..=51.0)
                        .scrub_step(1.0)
                        .unit("")
                        .fixed_decimals(0)
                        .automation_key("export.video.qp");
                    if let Some(qp) = edited(ui, field) {
                        s.qp = Some(qp.round() as u32);
                    }
                });
            } else if let Some(bpp) = s.adaptive_bitrate {
                // the adaptive rate and its Set button share the row, as production's
                Field::new(tl!("Target Bitrate")).show(ui, |ui, _| {
                    Row::new().show(ui, |ui, _| {
                        Text::new(tlf!("Adaptive ({bpp} bits per pixel)", bpp)).show(ui);
                        if clicked(&Button::new(tl!("Set")).automation_key("export.video.fixedBitrate").show(ui)) {
                            s.adaptive_bitrate = None;
                        }
                    });
                });
            } else {
                Field::new(tl!("Target Bitrate")).show(ui, |ui, _| {
                    let field = NumberField::new(tl!("Target"), Bind::given(Some(s.bitrate_kbps as f64 / 1000.0)))
                        .range(0.1..=800.0)
                        .scrub_step(0.1)
                        .unit("Mbps")
                        .fixed_decimals(1)
                        .automation_key("export.video.target");
                    if let Some(mbps) = edited(ui, field) {
                        s.bitrate_kbps = (mbps * 1000.0).round() as u32;
                    }
                });
                if s.bitrate_mode != BitrateMode::Cbr {
                    Field::new(tl!("Maximum Bitrate")).show(ui, |ui, _| {
                        let mbps = s.max_bitrate_kbps.unwrap_or(s.bitrate_kbps * 3 / 2) as f64 / 1000.0;
                        let field = NumberField::new(tl!("Max"), Bind::given(Some(mbps)))
                            .range(0.1..=1000.0)
                            .scrub_step(0.1)
                            .unit("Mbps")
                            .fixed_decimals(1)
                            .automation_key("export.video.max");
                        if let Some(mbps) = edited(ui, field) {
                            s.max_bitrate_kbps = Some((mbps * 1000.0).round() as u32);
                        }
                    });
                }
            }
            Field::new(tl!("Key Frame Distance")).enabled(hevc || !s.h264_intra_only).show(ui, |ui, _| {
                Row::new().show(ui, |ui, _| {
                    // production's check box has no text of its own: the field's label names it
                    if let Some(on) =
                        Checkbox::new(Bind::given(s.keyframe_distance.is_some())).automation_key("export.video.keyframeOn").show(ui).value().copied()
                    {
                        s.keyframe_distance = on.then_some(48);
                    }
                    if let Some(k) = s.keyframe_distance.as_mut() {
                        let field = NumberField::new(tl!("Key Frame Distance"), Bind::given(Some(f64::from(*k))))
                            .range(1.0..=600.0)
                            .scrub_step(1.0)
                            .unit("frames")
                            .fixed_decimals(0)
                            .automation_key("export.video.keyframe");
                        if let Some(frames) = edited(ui, field) {
                            *k = frames as u32;
                        }
                    }
                });
            });
            // the hardware rate controls, where the hardware encoder runs a bitrate mode (not constant QP, CRF or software two-pass)
            if hw_rate_control && !matches!(s.bitrate_mode, BitrateMode::Cqp | BitrateMode::Crf | BitrateMode::Vbr2Pass) {
                Field::new(tl!("Multipass")).show(ui, |ui, _| {
                    Row::new().show(ui, |ui, _| {
                        Checkbox::new(Bind::bound(&mut s.multipass))
                            .label(tl!("Enable hardware two-pass / multipass rate control"))
                            .automation_key("export.video.multipass")
                            .show(ui);
                    });
                });
                Field::new(tl!("Spatial AQ")).show(ui, |ui, _| {
                    Row::new().show(ui, |ui, _| {
                        Checkbox::new(Bind::bound(&mut s.spatial_aq))
                            .label(tl!("Enable spatial adaptive quantization"))
                            .automation_key("export.video.spatialAq")
                            .show(ui);
                    });
                });
                Field::new(tl!("Lookahead")).show(ui, |ui, _| {
                    Row::new().show(ui, |ui, _| {
                        if let Some(on) = Checkbox::new(Bind::given(s.lookahead.is_some()))
                            .label(tl!("Enable lookahead frame analysis"))
                            .automation_key("export.video.lookaheadOn")
                            .show(ui)
                            .value()
                            .copied()
                        {
                            s.lookahead = on.then_some(16);
                        }
                        if let Some(la) = s.lookahead.as_mut() {
                            // NVENC bounds lookahead by the B-frames it keeps
                            let has_bframes = if hevc { s.keyframe_distance.is_none_or(|k| k > 2) } else { s.h264_profile != H264Profile::Baseline };
                            let max_la: u32 = if has_bframes { 30 } else { 31 };
                            let field = NumberField::new(tl!("Lookahead"), Bind::given(Some(f64::from((*la).min(max_la)))))
                                .range(1.0..=f64::from(max_la))
                                .scrub_step(1.0)
                                .unit("frames")
                                .fixed_decimals(0)
                                .automation_key("export.video.lookaheadFrames");
                            if let Some(frames) = edited(ui, field) {
                                *la = (frames as u32).clamp(1, max_la);
                            }
                        }
                    });
                });
            }
            // The system's hardware encoder where there is one (VideoToolbox on macOS, NVENC on NVIDIA
            // GPUs on Windows, VA-API on Linux); everything it does not take (two-pass, HDR, MXF) and
            // every machine without one keeps the built-in encoder.
            // H.265 and AV1 have only hardware encoders: choosing the format is the opt-in.
            if !hevc {
                Field::new("Hardware Encoding").show(ui, |ui, _| {
                    Row::new().show(ui, |ui, _| {
                        if let Some(on) = Checkbox::new(Bind::given(s.hardware_encoding == HardwareEncoding::Auto))
                            .label("Use the hardware encoder when available")
                            .automation_key("export.video.hardwareEncoding")
                            .show(ui)
                            .value()
                            .copied()
                        {
                            s.hardware_encoding = if on { HardwareEncoding::Auto } else { HardwareEncoding::Off };
                        }
                    });
                });
            }
            // A change that takes constant QP away (hardware encoding off, High 10, all-intra) leaves a mode the
            // export takes; a stored CQP the controls did not change stays.
            if s.bitrate_mode == BitrateMode::Cqp && cqp_before && !offers_hw_rate_control(s, seq_hdr) {
                s.bitrate_mode = BitrateMode::Vbr1Pass;
            }
        }
        Format::ProRes => {
            Field::new(tl!("Profile")).show(ui, |ui, _| {
                let keys = ["proxy", "lt", "standard", "hq", "4444", "4444xq"];
                let labels =
                    ["Apple ProRes 422 Proxy", "Apple ProRes 422 LT", "Apple ProRes 422", "Apple ProRes 422 HQ", "Apple ProRes 4444", "Apple ProRes 4444 XQ"];
                let cur = keys.iter().position(|k| *k == s.prores_profile).unwrap_or(3);
                if let Some(i) = select_enabled(ui, tl!("Profile"), "export.video.proresProfile", labels[cur], &opts(&labels), |_| None) {
                    s.prores_profile = keys[i].into();
                }
            });
        }
        Format::DnxHr => {
            Field::new(tl!("Profile")).show(ui, |ui, _| {
                let keys = ["lb", "sq", "hq", "hqx"];
                let labels = ["DNxHR LB", "DNxHR SQ", "DNxHR HQ", "DNxHR HQX (10-bit)"];
                let cur = keys.iter().position(|k| *k == s.dnx_profile).unwrap_or(2);
                if let Some(i) = select_enabled(ui, tl!("Profile"), "export.video.dnxProfile", labels[cur], &opts(&labels), |_| None) {
                    s.dnx_profile = keys[i].into();
                }
            });
        }
        Format::Apv => {
            Field::new(tl!("Profile")).show(ui, |ui, _| {
                let keys = ["422-10", "422-12", "444-10", "444-12"];
                let labels = ["APV 422-10", "APV 422-12", "APV 444-10", "APV 444-12"];
                let cur = keys.iter().position(|k| *k == s.apv_profile).unwrap_or(0);
                if let Some(i) = select_enabled(ui, tl!("Profile"), "export.video.apvProfile", labels[cur], &opts(&labels), |_| None) {
                    s.apv_profile = keys[i].into();
                }
            });
        }
        Format::Uncompressed => {
            let label = tl!("Pixel Format");
            Field::new(label).show(ui, |ui, _| {
                let labels: Vec<&str> = UncompressedPixelFormat::ALL.iter().map(|&p| p.label()).collect();
                let current = s.uncompressed_pixel_format.label();
                if let Some(i) = select_enabled(ui, label, "export.video.uncompressedPixelFormat", current, &opts(&labels), |_| None) {
                    s.uncompressed_pixel_format = UncompressedPixelFormat::ALL[i];
                }
            });
        }
        Format::ExrSequence => {
            Field::new(tl!("Compression")).show(ui, |ui, _| {
                // every mode is lossless; RLE and the ZIP variants shrink the files
                let label = |c: ExrCompression| match c {
                    ExrCompression::None => tl!("None"),
                    ExrCompression::Rle => "RLE",
                    ExrCompression::Zips => tl!("ZIP (1 scan line)"),
                    ExrCompression::Zip => tl!("ZIP (16 scan lines)"),
                };
                let labels: Vec<&str> = ExrCompression::ALL.iter().map(|&c| label(c)).collect();
                if let Some(i) = select_enabled(ui, tl!("Compression"), "export.video.exrCompression", label(s.exr_compression), &opts(&labels), |_| None) {
                    s.exr_compression = ExrCompression::ALL[i];
                }
            });
        }
        Format::Mjpeg | Format::JpegSequence => {
            Field::new(tl!("Quality")).show(ui, |ui, _| {
                let field = NumberField::new(tl!("Quality"), Bind::given(Some(f64::from(s.quality))))
                    .range(1.0..=100.0)
                    .scrub_step(1.0)
                    .unit("")
                    .fixed_decimals(0)
                    .automation_key("export.video.quality");
                if let Some(quality) = edited(ui, field) {
                    s.quality = quality as u8;
                }
            });
        }
        _ => {}
    }
    // Composite the picture on the GPU (filmcraft-gpu) instead of the CPU reference renderer;
    // Auto falls back to the CPU wherever the GPU cannot render the frame.
    Field::new(tl!("GPU Rendering")).show(ui, |ui, _| {
        Row::new().show(ui, |ui, _| {
            if let Some(on) = Checkbox::new(Bind::given(s.gpu_rendering == GpuRendering::Auto))
                .label(tl!("Composite on the GPU when available"))
                .automation_key("export.gpuRendering")
                .show(ui)
                .value()
                .copied()
            {
                s.gpu_rendering = if on { GpuRendering::Auto } else { GpuRendering::Off };
            }
        });
    });
    // a check box row of a form starts in the control column on its own
    Checkbox::new(Bind::bound(&mut s.render_at_max_depth)).label(tl!("Render at Maximum Depth")).automation_key("export.video.maxDepth").show(ui);
    Checkbox::new(Bind::bound(&mut s.max_render_quality)).label(tl!("Use Maximum Render Quality")).automation_key("export.video.maxQuality").show(ui);
}

/// Whether constant QP and the hardware rate controls are on offer: they need a hardware encoder that takes these
/// settings, and the hardware encoder declines 10-bit, all-intra and HDR H.264.
fn offers_hw_rate_control(s: &ExportSettings, seq_hdr: bool) -> bool {
    let hevc = s.video_format() != Format::H264;
    let h264_declined_by_hw = !hevc && (s.h264_profile == H264Profile::High10 || s.h264_intra_only || (seq_hdr && !s.sdr));
    (hevc || s.hardware_encoding == HardwareEncoding::Auto) && !h264_declined_by_hw && filmcraft_engine::export::cqp_available(s.format)
}

fn audio_section(ui: &mut egui::Ui, s: &mut ExportSettings, seq_sr: u32) {
    let audio_only = !s.has_video();
    if !audio_only {
        Checkbox::new(Bind::bound(&mut s.include_audio)).label(tl!("Export Audio")).automation_key("export.audio.include").show(ui);
        if !s.include_audio {
            return;
        }
    }
    let fixed = audio_only || s.format.is_mxf();
    let cur = match s.audio_codec() {
        AudioCodec::Aac => "AAC",
        AudioCodec::Mp3 => "MP3",
        AudioCodec::Flac => tl!("FLAC (lossless)"),
        _ => tl!("Uncompressed (PCM)"),
    };
    let mut audio_field = Field::new(tl!("Audio Format"));
    if fixed {
        audio_field = audio_field.value(cur);
    }
    audio_field.show(ui, |ui, _| {
        // MP4 takes AAC or FLAC; QuickTime any of the three
        let labels = vec![
            ("AAC".to_string(), !audio_only),
            (tl!("Uncompressed (PCM)").to_string(), !s.format.is_mp4_with(s.effective_multiplexer())),
            (tl!("FLAC (lossless)").to_string(), true),
        ];
        if fixed {
            readout(ui, cur);
        } else if let Some(i) = select_enabled(ui, tl!("Audio Format"), "export.audio.codec", cur, &labels, |_| None) {
            s.audio.codec = [AudioCodec::Aac, AudioCodec::Pcm, AudioCodec::Flac][i.min(2)];
        }
    });
    Field::new(tl!("Sample Rate")).show(ui, |ui, _| {
        let rates: [Option<u32>; 5] = [None, Some(32_000), Some(44_100), Some(48_000), Some(96_000)];
        let lab = |r: &Option<u32>| r.map(|r| format!("{r} Hz")).unwrap_or_else(|| tlf!("Match Source ({seq_sr} Hz)", seq_sr));
        let labels: Vec<(String, bool)> = rates.iter().map(|r| (lab(r), true)).collect();
        if let Some(i) = select_enabled(ui, tl!("Sample Rate"), "export.audio.sampleRate", &lab(&s.audio.sample_rate), &labels, |_| None) {
            s.audio.sample_rate = rates[i];
        }
    });
    Field::new(tl!("Channels")).show(ui, |ui, _| {
        let names = [tl!("Mono"), tl!("Stereo"), "5.1"];
        let cur = match s.audio.channels {
            1 => names[0],
            6 => names[2],
            _ => names[1],
        };
        if let Some(i) = select_enabled(ui, tl!("Channels"), "export.audio.channels", cur, &opts(&names), |_| None) {
            s.audio.channels = [1, 2, 6][i.min(2)];
        }
    });
    if matches!(s.audio_codec(), AudioCodec::Aac | AudioCodec::Mp3) {
        Field::new(tl!("Audio Bitrate")).show(ui, |ui, _| {
            // MP3 bit rates are Layer III's (16-24 kHz streams stop at 160 kbps)
            let rates: &[u32] = if s.audio_codec() == AudioCodec::Mp3 { &[64, 96, 128, 160, 192, 256, 320] } else { &[128, 160, 192, 256, 320] };
            let labels: Vec<(String, bool)> = rates.iter().map(|r| (format!("{r} kbps"), true)).collect();
            if let Some(&r) = select_enabled(ui, tl!("Audio Bitrate"), "export.audio.bitrate", &format!("{} kbps", s.audio.bitrate_kbps), &labels, |_| None)
                .and_then(|i| rates.get(i))
            {
                s.audio.bitrate_kbps = r;
            }
        });
    } else {
        Field::new(tl!("Sample Size")).show(ui, |ui, _| {
            // every size, the ones this codec and container cannot store greyed out; a size the
            // audio format no longer takes (float after switching to FLAC) becomes 32-bit integer
            if !s.supports_sample_format(s.audio.sample_format()) {
                s.audio.set_sample_format(SampleFormat::Int32);
            }
            let sizes = [tl!("16 bit"), tl!("24 bit"), tl!("32 bit"), tl!("32 bit float")];
            let why = |f: SampleFormat| match (s.supports_sample_format(f), s.audio_codec()) {
                (true, _) => None,
                (false, AudioCodec::Flac) => Some(tl!("FLAC stores whole-number samples only")),
                (false, _) if s.format.is_mxf() => Some(tl!("MXF export writes integer PCM only")),
                (false, _) => Some(tl!("Not supported by FilmCraft's encoders yet")),
            };
            let labels: Vec<(String, Option<&str>)> = SampleFormat::ALL.iter().zip(sizes).map(|(&f, l)| (l.to_string(), why(f))).collect();
            let cur = SampleFormat::ALL.iter().position(|&f| f == s.audio.sample_format()).and_then(|i| sizes.get(i).copied()).unwrap_or(sizes[0]);
            if let Some(&f) = select_reasons(ui, tl!("Sample Size"), "export.audio.bits", cur, &labels, |_| None).and_then(|i| SampleFormat::ALL.get(i)) {
                s.audio.set_sample_format(f);
            }
        });
    }
    if s.audio_codec() == AudioCodec::Flac {
        // every level is lossless: higher levels take longer for smaller files
        Field::new(tl!("Compression Level")).show(ui, |ui, _| {
            let field = NumberField::new(tl!("Compression Level"), Bind::given(Some(f64::from(s.audio.flac_level.min(8)))))
                .range(0.0..=8.0)
                .scrub_step(0.05)
                .unit("")
                .fixed_decimals(0)
                .automation_key("export.audio.flacLevel");
            if let Some(level) = edited(ui, field) {
                s.audio.flac_level = level.round() as u8;
            }
            Text::new(tl!("0 fastest, 8 smallest")).role(TypeRole::Caption).show(ui);
        });
    }
}

fn placement_combo(ui: &mut egui::Ui, id: &str, p: &mut Placement) {
    let labels: Vec<(String, bool)> = Placement::ALL.iter().map(|x| (x.label().to_string(), true)).collect();
    if let Some(i) = select_enabled(ui, tl!("Position"), id, p.label(), &labels, |_| None) {
        *p = Placement::ALL[i];
    }
}

fn text_overlay(ui: &mut egui::Ui, key: &str, o: &mut TextOverlay, text_label: &str) {
    Field::new(text_label.to_string()).show(ui, |ui, _| {
        TextField::new(text_label.to_string(), Bind::bound(&mut o.text)).automation_key(format!("export.effects.{key}.text")).show(ui);
    });
    Field::new(tl!("Position")).show(ui, |ui, _| placement_combo(ui, &format!("export.effects.{key}.position"), &mut o.placement));
    Field::new(tl!("Size / Opacity")).show(ui, |ui, _| {
        Row::new().show(ui, |ui, _| {
            NumberField::named(tl!("Size"), Bind::bound(&mut o.size_percent))
                .range(1.0..=50.0)
                .scrub_step(0.2)
                .unit("%")
                .fixed_decimals(1)
                .automation_key(format!("export.effects.{key}.size"))
                .show(ui);
            NumberField::named(tl!("Opacity"), Bind::bound(&mut o.opacity))
                .range(0.0..=100.0)
                .unit("%")
                .fixed_decimals(0)
                .automation_key(format!("export.effects.{key}.opacity"))
                .show(ui);
        });
    });
}

/// The least width of the export form's caption column, as production's settings grid stood.
const EXPORT_CAPTIONS: f32 = 140.0;

/// A row's value written as text, centred in a control's height as production's grid stood its read-only values level
/// with the selects of the rows round them.
fn readout(ui: &mut egui::Ui, text: impl Into<craft::ui::runtime::env::Label>) {
    let text: craft::ui::runtime::env::Label = text.into();
    // A control's pad above and below the text, so the row stands as high as the selects round it and its caption
    // level with the text.
    craft::ui::layout_components::Stack::new().pad(craft::ui::contract::Pad::Control).pad_edges(craft::ui::contract::PadEdges::Block).show(ui, |ui, _| {
        Text::new(text.clone()).show(ui);
    });
}

fn effects_section(ui: &mut egui::Ui, s: &mut ExportSettings) {
    let audio = s.has_audio() || !s.has_video();
    let video = s.has_video();
    let fx = &mut s.effects;
    if video {
        Checkbox::new(Bind::bound(&mut fx.image_overlay.enabled)).label(tl!("Image Overlay")).automation_key("export.effects.imageOverlay").show(ui);
        if fx.image_overlay.enabled {
            let o = &mut fx.image_overlay;
            Field::new(tl!("Image")).show(ui, |ui, _| {
                let result = PathRow::new(tl!("Image"), Bind::bound(&mut o.path))
                    .button(tl!("Browse…"))
                    .placeholder(tl!("PNG or JPEG file"))
                    .pick(PickRequest::open("exportOverlayImage").title(tl!("Image")).filter(tl!("Image"), &["png", "jpg", "jpeg"]))
                    .automation_key("export.effects.imageOverlay.path")
                    .browse_key("export.effects.imageOverlay.browse")
                    .show(ui);
                if let Some(path) = result.picked {
                    o.path = path;
                    o.enabled = true;
                }
            });
            Field::new(tl!("Position")).show(ui, |ui, _| placement_combo(ui, "export.effects.imageOverlay.position", &mut o.placement));
            Field::new(tl!("Size / Opacity")).show(ui, |ui, _| {
                Row::new().show(ui, |ui, _| {
                    NumberField::named(tl!("Size"), Bind::bound(&mut o.size_percent))
                        .range(1.0..=100.0)
                        .scrub_step(0.5)
                        .unit("%")
                        .fixed_decimals(1)
                        .automation_key("export.effects.imageOverlay.size")
                        .show(ui);
                    NumberField::named(tl!("Opacity"), Bind::bound(&mut o.opacity))
                        .range(0.0..=100.0)
                        .unit("%")
                        .fixed_decimals(0)
                        .automation_key("export.effects.imageOverlay.opacity")
                        .show(ui);
                });
            });
        }
        Checkbox::new(Bind::bound(&mut fx.name_overlay.enabled)).label(tl!("Name Overlay")).automation_key("export.effects.nameOverlay").show(ui);
        if fx.name_overlay.enabled {
            text_overlay(ui, "nameOverlay", &mut fx.name_overlay, tl!("Name"));
        }
        Checkbox::new(Bind::bound(&mut fx.timecode_overlay.enabled)).label(tl!("Timecode Overlay")).automation_key("export.effects.timecodeOverlay").show(ui);
        if fx.timecode_overlay.enabled {
            text_overlay(ui, "timecodeOverlay", &mut fx.timecode_overlay, tl!("Prefix"));
        }
        Checkbox::new(Bind::bound(&mut fx.video_limiter.enabled)).label(tl!("Video Limiter")).automation_key("export.effects.videoLimiter").show(ui);
        if fx.video_limiter.enabled {
            Field::new(tl!("Luma Min / Max")).show(ui, |ui, _| {
                Row::new().show(ui, |ui, _| {
                    NumberField::named(tl!("Min"), Bind::bound(&mut fx.video_limiter.min_percent))
                        .range(0.0..=50.0)
                        .scrub_step(0.5)
                        .unit("%")
                        .fixed_decimals(1)
                        .automation_key("export.effects.videoLimiter.min")
                        .show(ui);
                    NumberField::named(tl!("Max"), Bind::bound(&mut fx.video_limiter.max_percent))
                        .range(50.0..=100.0)
                        .scrub_step(0.5)
                        .unit("%")
                        .fixed_decimals(1)
                        .automation_key("export.effects.videoLimiter.max")
                        .show(ui);
                });
            });
        }
    }
    if audio {
        Checkbox::new(Bind::bound(&mut fx.loudness.enabled)).label(tl!("Loudness Normalization")).automation_key("export.effects.loudness").show(ui);
        if fx.loudness.enabled {
            Field::new(tl!("Target Loudness")).show(ui, |ui, _| {
                let field = NumberField::new(tl!("Target"), Bind::given(Some(fx.loudness.target_lufs)))
                    .range(-40.0..=-5.0)
                    .scrub_step(0.1)
                    .unit("LUFS")
                    .fixed_decimals(1)
                    .automation_key("export.effects.loudness.target");
                if let Some(lufs) = edited(ui, field) {
                    fx.loudness.target_lufs = lufs;
                }
            });
            Field::new(tl!("True Peak Limit")).show(ui, |ui, _| {
                let field = NumberField::new(tl!("True Peak"), Bind::given(Some(fx.loudness.true_peak_dbtp)))
                    .range(-9.0..=0.0)
                    .scrub_step(0.1)
                    .unit("dBTP")
                    .fixed_decimals(1)
                    .automation_key("export.effects.loudness.truePeak");
                if let Some(dbtp) = edited(ui, field) {
                    fx.loudness.true_peak_dbtp = dbtp;
                }
            });
        }
    }
}

/// A format switch starts from that format's defaults (keeping size / rate / effects / metadata),
/// so a Multiplexer chosen for the old format (Matroska) is not carried to one that has none.
pub(crate) fn switch_format(settings: &mut ExportSettings, f: Format) {
    let keep = std::mem::take(settings);
    *settings = ExportSettings {
        format: f,
        frame_size: keep.frame_size,
        frame_rate: keep.frame_rate,
        effects: keep.effects,
        metadata: keep.metadata,
        ..Default::default()
    };
}

#[cfg(test)]
mod switch_tests {
    use super::*;

    #[test]
    fn switching_from_matroska_to_wav_leaves_no_matroska_behind() {
        let mut s = ExportSettings { format: Format::H264, multiplexer: Multiplexer::Mkv, ..Default::default() };
        assert!(s.validate().is_ok());
        switch_format(&mut s, Format::Wav);
        assert!(s.validate().is_ok());
        assert_ne!(s.multiplexer, Multiplexer::Mkv);
        let summary = s.summary(64, 36, filmcraft_time::FrameRate::FPS_24, 48_000, filmcraft_time::Tick(filmcraft_time::TICKS_PER_SECOND));
        assert!(!summary.format.contains("Matroska"), "{}", summary.format);
    }
}
