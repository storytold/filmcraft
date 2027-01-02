//! The window's theme, fonts and root environment, from the suite's accepted selection.
//!
//! The suite theme store is the one theme source: [`open_store`] opens it over the copy the app
//! saved in its preferences (`appearance.lastSuite`), [`save_accepted`] keeps that copy current,
//! and [`root_env`] turns the accepted selection into the window's [`RootEnv`]. The old appearance
//! preferences (`appearanceMode`, `darkTheme`, `lightTheme`, `accessibleContrast`) are read once,
//! as the seed of a store that holds no choice yet.

use std::sync::{Arc, LazyLock};

use craft::theme::{AppDefaults, AppSizes, ComponentSet, ContrastChoice, Mode, ModeChoice, MotionChoice, Rgba, Size, SuiteChoice, ThemeId, ThemePair};
use craft::theme_store::{Accepted, Scope, SelectionChange, StoreOptions, SuiteClient, SuiteDir, SuiteWatch};
use craft::timeline::ui::{HeaderLayout, Letterbox, MarkerNames, MarkerPlacement, SwitchFaces};
use craft::ui::bars::BreadcrumbLook;
use craft::ui::buttons::{ActiveLook, LinkLook, PushButtonLook, SwitchTones, TextToggleLook};
use craft::ui::choice::ChoiceLook;
use craft::ui::contract::{FormControls, HeadCaptionColon, UncaptionedRows};
use craft::ui::controls::disclosure::DropdownArrow;
use craft::ui::dialog::{DialogHeaderLook, DialogTitleAlign, PromptLook, RevertAnswerLook, SaveQuestionLook};
use craft::ui::fonts::{EmbeddedFace, Family, FontFetcher, FontRef, I18nScripts, SEMIBOLD, ServedFace, UiFonts};
use craft::ui::list::{ChosenOption, CommandHighlight};
use craft::ui::menu::{ContextMenuShortcuts, MenuIcons, ValueMark};
use craft::ui::patterns::form_dialogs::FormLook;
use craft::ui::patterns::form_dialogs::{GuideOrientationChoice, OrientationControl, OrientationOrder};
use craft::ui::patterns::panels::InspectorEmptyLook;
use craft::ui::rails::FlyoutReleaseAway;
use craft::ui::runtime::env::{RootEnv, SignSpacing, SystemState};
use craft::ui::runtime::focus::DialogFocus;
use craft::ui::sections::{DialogButtonLook, DialogFooterLook, SectionHeaderLook};
use craft::ui::style::{HandleHover, InlineHover, ModalBackdrop};
use craft::ui::tabs::{DialogTabLook, DocumentTabLook};
use craft::ui::text::{NumberLook, NumberPrecision};
use craft::ui::value_drag::DialLook;
use filmcraft_engine::settings::{AppearancePrefs, DEFAULT_HIGHLIGHT};
use serde::Deserialize as _;

use crate::FilmcraftApp;

/// FilmCraft's id in a theme's per-app pins (`apps.filmcraft`).
pub const APP_ID: &str = "filmcraft";

/// The suite theme FilmCraft's Darkest look pins: FilmCraft Dark.
const STUDIO: &str = "craft.studio";
/// The suite theme FilmCraft's Dark (Medium) and Light looks pin.
const PRO: &str = "craft.pro";

/// The egui family the medium-weight labels draw with.
const MEDIUM: &str = "medium";

/// The font stack's names of the app's own faces.
const INTER: &str = "inter";
const INTER_MEDIUM_FACE: &str = "inter-medium";
const INTER_SEMIBOLD_FACE: &str = "inter-semibold";
const JBMONO: &str = "jbmono";

/// The app's size overrides (`sizes.json`), parsed once; a bad file is logged and ignored
/// (`sizes_json_parses` fails CI on one).
static SIZES: LazyLock<Arc<AppSizes>> = LazyLock::new(|| Arc::new(AppSizes::parse_or_default(include_bytes!("sizes.json"))));

/// The craft-fonts faces this build embedded (empty without `CRAFT_FONTS_DIR`), as the font stack
/// takes them.
static CRAFT_FACES: LazyLock<Vec<EmbeddedFace>> = LazyLock::new(|| {
    filmcraft_text::fonts::CRAFT_FONTS
        .iter()
        .map(|f| EmbeddedFace { family: f.family, style: f.style, scripts: f.scripts, index: 0, bytes: f.bytes, role: None })
        .collect()
});

/// A theme id of the crate's own constants; an id that does not parse is the suite default.
fn theme_id(id: &str) -> ThemeId {
    ThemeId::parse(id).unwrap_or_else(|_| ThemeId::suite_default())
}

/// What FilmCraft shows for every field the suite has not chosen: FilmCraft Dark in dark mode,
/// the light look in light mode, dark mode, the compact sizes and the creative component set (the
/// defaults of the old `darkTheme`, `lightTheme` and `appearanceMode`).
fn defaults() -> AppDefaults {
    AppDefaults {
        theme: ThemePair { light: theme_id(PRO), dark: theme_id(STUDIO) },
        mode: ModeChoice::Dark,
        size: Size::Compact,
        sizes: (**SIZES).clone(),
        set: ComponentSet::Creative,
    }
}

/// The root environment for the suite store's accepted selection, the system's appearance and the
/// saved highlight colour (`appearance.highlightColor`): the chosen fields over FilmCraft's
/// defaults, the theme of the mode shown (a `System` mode with no answer from the OS shows light,
/// as `RootEnv::resolved_for` resolves it), the highlight as the accent ([`accent`]), the app's
/// sizes, held shortcut keys that repeat, FilmCraft's document tabs (the Timeline's sequence
/// tabs): labels on the panel surface, the shown one underlined, as production drew them, and
/// number fields that write their step's decimals in full ("0.0", "1.00"), and marker flags whose
/// names show in their tooltips, as production did.
pub fn root_env(selection: &Accepted, system: &SystemState, highlight: &str) -> RootEnv {
    let defaults = defaults();
    let chosen = selection.suite.with_defaults(&defaults);
    let mode = match chosen.mode {
        ModeChoice::Light => Mode::Light,
        ModeChoice::Dark => Mode::Dark,
        ModeChoice::System => system.appearance.mode.unwrap_or(Mode::Light),
    };
    let theme = slot_theme(&chosen.theme, mode, &defaults);
    let mut env = RootEnv::new().mode(chosen.mode).contrast(chosen.contrast).density(chosen.size).theme(theme).set(chosen.set).accent(accent(highlight));
    env.motion = chosen.motion;
    env.text_size = chosen.text_size;
    env.sizes = Arc::clone(&SIZES);
    env.shortcuts_repeat = true;
    // Production's dialogs open with nothing focused, except the few that ask for their field (a rename).
    env.dialog_focus = DialogFocus::Unfocused;
    // Production's pages and canvases stand on a plain surface, with no pattern over the surround.
    env.canvas_pattern = false;
    env.values.set(DocumentTabLook::Underline);
    // Production titled a group of options with a bare bold caption (Working Color Space, Synchronize Point, Audio,
    // Camera Names); Interpret's one plain caption with a colon follows that one way.
    env.values.set(HeadCaptionColon::Bare);
    // A dialog's categories are filled tabs, apart from the underlined tabs of the panels.
    env.values.set(DialogTabLook::Filled);
    // Production's Add Guide offered the orientation as radio buttons, Vertical first.
    env.values.set(craft::ui::canvas_controls::GuideDragLine::GuideColor);
    env.values.set(GuideOrientationChoice::new(OrientationControl::Radios, OrientationOrder::VerticalFirst));
    // Production's safe graphics notice was a small window: its title in the body weight over the message, a little
    // more room above the buttons, and the buttons in the field's well with its edge.
    env.values.set(craft::ui::notices::NoticeCardLook::Window);
    // The status bar's message reads small and quiet under the panels.
    env.values.set(craft::ui::bars::StatusMessageLook::Caption);
    // Production's Events rows lay straight on the panel, with no well under them.
    env.values.set(craft::ui::list::LogListLook::Plain);
    // Production's gap between docked panels was plain at rest, its line showing only under the pointer.
    env.values.set(craft::ui::docking::SplitterRest::Clear);
    env.values.set(NumberPrecision::Stepped);
    // Production wrote a space before its percent and degree signs, as before its other units ("100 %", "0.0 °").
    env.values.set(SignSpacing::Spaced);
    env.values.set(MarkerNames::Tooltip);
    // Production drew the marker flags in the Timeline's ruler and on the monitors' scrub bars, over the work-area bar's
    // top edge, where a press took the marker (L-marker).
    env.values.set(MarkerPlacement::InRuler);
    // Production's monitors (Reference, Trim, Slip) stood their frames on the panel surface, with no black bars.
    env.values.set(Letterbox::Surface);
    // Each scope's plot fills its cell, its name over the plot.
    env.values.set(craft::imaging::ui::ScopeCells::Plot);
    // Production's vectorscopes: a ring ticked in degrees, a half ring and the axes, hairline targets.
    env.values.set(craft::imaging::ui::VectorscopeGraticule::Degrees);
    // Production's monitor rulers wrote their left numbers upright, cut at the strip's edge.
    env.values.set(craft::ui::canvas::RulerNumbers::Upright);
    // Production's canvases showed no values beside the pointer while a shape was drawn or moved.
    env.values.set(craft::ui::canvas::ShowReadouts(false));
    // The timeline's and the monitors' zoom bars had a round grip at each end of the thumb.
    env.values.set(craft::ui::style::ZoomEnds::Grips);
    // Production's scroll areas showed a solid bar, its thumb the bar's whole thickness on a tinted track, at rest too.
    env.values.set(craft::ui::style::ScrollBarRest::Solid);
    // Production's sliders showed the groove alone, with no fill up to the thumb.
    env.values.set(craft::ui::style::TrackFill::Plain);
    // Production's colour wells were desktop colour buttons, wider than high (Effect Controls, Label Colors).
    env.values.set(craft::ui::choice::SwatchWidth::Wide);
    // Production wrote a colour's hex with its '#' in the field ("#2f6bdf").
    env.values.set(craft::ui::text::HexPrefix::Hash);
    // Its hex field asked for six digits: three ("FF8") were no colour yet.
    env.values.set(craft::ui::text::HexShorthand::Refused);
    // Production's transform box had small handles and a ringed reference point.
    env.values.set(craft::draw::ui::transform::BoxHandles::Fine);
    // Production's mask paths drew 8 px vertices, and their feather and expansion marks 8 px across on short stems.
    env.values.set(craft::draw::ui::PathHandles::Fine);
    // Production's canvas handles (mask vertices, transform handles) kept their white fill under the pointer (row 1812).
    env.values.set(HandleHover::Plain);
    // Production's property graphs drew X in blue, Y in green and the velocity in amber.
    env.values.set(craft::timeline::ui::GraphInks::Video);
    // Mute lights green, Solo yellow and Record red, as production's track headers, mixer strips and transport did, and
    // the track headers letter Mute and Solo (M, S).
    env.values.set(SwitchTones::Status);
    env.values.set(SwitchFaces::Letters);
    // Production's targeting switch shows the track's label (V1, A1), filled while targeted, with the track's name
    // muted under the header's switches.
    env.values.set(HeaderLayout::LabelTarget);
    // Production's path names its current place in the plain text of its ancestors.
    env.values.set(BreadcrumbLook::Plain);
    // Production's start page stands a page margin from the window's edges (q842).
    env.values.set(craft::ui::shell::GreetingInset::PageMargin);
    // Production's menus and pick lists opened from the status bar's and the monitors' small controls had the rows of
    // every other menu, not the small controls' (row 1832).
    env.values.set(craft::ui::runtime::env::LayerSize::Root);
    // A point picker beside its fields takes the width they leave, down to the square that grabs the point, as the
    // mixer's 5.1 pad stays a strip wide.
    env.values.set(craft::ui::value_drag::PointPickerLeast::Grab);
    // A row counts a column or a captioned field in it at the width it asks for, so a narrow bin footer moves its
    // actions below its view modes and slider rather than past the panel's edge.
    env.values.set(craft::ui::layout::RowUnitCount::Asked);
    // Production's Project list kept the label chips in a strip of their own before the Name column, so a name had the
    // column's whole width.
    env.values.set(craft::ui::table::LabelChips::Strip);
    // Production's inspectors with nothing selected show only their quiet message in the middle, with no header.
    env.values.set(InspectorEmptyLook::Caption);
    // An icon toggle or a segment that is on shows the pressed fill with its glyph in the text colour, as most of
    // FilmCraft's toggles and switchers did.
    env.values.set(ActiveLook::Pressed);
    // A toggle with a text label that is on (a pinned edge, Comparison View) is a solid accent tile with its label in
    // the ink that reads on it, and its label alone while off, as production's labelled toggles were.
    env.values.set(TextToggleLook::new(ActiveLook::Solid).flat());
    // Production's controls: check boxes and radio buttons a dark well whose mark alone shows the state, small filled
    // buttons, numbers written with their unit in the interface face, the filled dropdown triangle, a grey menu
    // highlight, the chosen entry of an open choice list filled with the accent (egui's selection) where a list's
    // selected rows stay grey, dialogs with a centred title over an undimmed window, form headings in plain text with
    // their notes muted, a form's check boxes and uncaptioned rows at the row start, under the captions, and a form's
    // selects and text fields filling the width their captions leave.
    env.values.set(ChoiceLook::Well);
    env.values.set(ChosenOption::Accent);
    env.values.set(PushButtonLook::Filled);
    env.values.set(DialogButtonLook::Filled);
    env.values.set(NumberLook::Inline);
    env.values.set(DropdownArrow::Triangle);
    env.values.set(CommandHighlight::Hover);
    env.values.set(DialogTitleAlign::Centre);
    // Production's dialogs were egui windows: the title on a title bar of the hover fill with a rule under it across the
    // window, the body a row under it, and Cancel then OK at the start of the foot, OK in the look of the others.
    env.values.set(DialogHeaderLook::Band);
    env.values.set(DialogFooterLook::Start);
    // Production's dials (the mixer's pan knobs): an open ring and a pointer in its ink, brighter under the pointer.
    env.values.set(DialLook::Ring);
    env.values.set(ModalBackdrop::Clear);
    env.values.set(FormLook::Plain);
    env.values.set(UncaptionedRows::Start);
    // Production's hot numbers took no hover fill: the pointer lit their text and underlined it (L-sync7a).
    env.values.set(InlineHover::Plain);
    env.values.set(FormControls::Fill);
    // Production's right-click menus show no shortcut column; its menu bar's menus do.
    env.values.set(ContextMenuShortcuts::Hidden);
    // Production's menus are text only: no row shows an icon (row 240).
    env.values.set(MenuIcons::Hidden);
    // A value menu marks its current value with the chosen option's fill and no glyph, as production's did.
    env.values.set(ValueMark::Fill);
    // FilmCraft's panels, windows and wells take the theme's colours: egui's own style follows the theme.
    env.values.set(craft::ui::runtime::egui::style::EguiStyle::Theme);
    // A focused part takes Delete only when it declares it, so Delete after a click on a timeline clip stays the app's command.
    env.values.set(craft::ui::runtime::focus::DeleteRouting::Declared);
    // Production's Project panel set its header rows tight under the tabs and its footer against the list.
    env.values.set(craft::browse::ui::MediaBinChrome::Tight);
    // Production's History greyed the steps Redo would bring back in its weak ink, far below the done steps.
    env.values.set(craft::ui::patterns::panels::RedoStepInk::Disabled);
    // Production's section headers were one wide button a control high: the whole row took the hover fill.
    env.values.set(SectionHeaderLook::Row);
    // Production's prompts were message boxes apart from its form dialogs: the title at the start, roomier, wider.
    env.values.set(PromptLook::Message);
    // Its save question (Save Project) was one of its form dialogs, the title on the centre (row 1582).
    env.values.set(SaveQuestionLook::Dialog);
    // Its Revert question was a plain No beside an accented Yes, with nothing focused (row 1840).
    env.values.set(RevertAnswerLook::Accent);
    // A drag-opened tool flyout stays open when the press is released away from it, as production's.
    env.values.set(FlyoutReleaseAway::StaysOpen);
    // Production's links (the About tab's, the contributors' names, Import's community links) were accent text alone.
    env.values.set(LinkLook::Plain);
    // Production's preset menus named a built-in preset by its name alone (Essential Sound's "Podcast Voice").
    env.values.set(craft::ui::patterns::presets::BuiltInMark::Untagged);
    // Production's Label Color Presets row ended with Delete, after the file buttons.
    env.values.set(craft::ui::patterns::presets::NamedPresetIconOrder::DeleteLast);
    // Production drew a disabled primary button (Add to timeline with no text) as a disabled plain one (q836).
    env.values.set(craft::ui::style::DisabledSolidLook::Neutral);
    // Production's voice-over card said its phase words ('● Recording', 'Post-roll') at 20 px, the 14 px title at 143%.
    env.values.set(craft::ui::display::StatusCardTitleSize::new(143));
    // Production's Progress panel ended a running job's bar with a cross a tool glyph wide, in the icon ink.
    env.values.set(craft::timeline::ui::JobCancelGlyph::Large);
    // Production's job status read 'Exporting… 40%' before its bar, then the cancel cross.
    env.values.set(craft::ui::bars::StatusProgressLayout::Caption);
    // Production's menus set a row's shortcut at its label's size, as a native menu does.
    env.values.set(craft::ui::menu::MenuShortcutType::Label);
    // Its pick lists headed a group with a muted caption, as its menus did.
    env.values.set(craft::ui::pickers::PickListHeading::Caption);
    // A dialog's paragraphs ran across the width other content gave the dialog, not the line length.
    env.values.set(craft::ui::layout::ParagraphSpan::Column);
    // Its panel menus named what a command acts on: Undock Panel, Close Panel Group.
    env.values.set(craft::ui::docking::DockCommandNames::Panel);
    // A collapsible section's automation key names its disclosure, the part a click toggles.
    env.values.set(craft::ui::sections::SectionKeyOn::Disclosure);
    // The update dialog's head: the app's mark beside both lines, and "v1 to v2".
    // the updater (and its dialogs) is native only: the web build has no `update` feature
    #[cfg(not(target_arch = "wasm32"))]
    env.values.set(craft::update::stack_dialogs::UpdateHeadLook::Thumbnail);
    // Production's timeline: the focus-ink playhead with a pentagon head on the ticks, the grey work-area bar, a fit
    // with room past the end, a docked zoom bar, a marching-ants marquee, thick light clip outlines, names in a top band.
    env.values.set(craft::timeline::ui::TimelineLook::Video);
    // Production's locked tracks still let a click or the menu pick a clip; only its drags were refused.
    env.values.set(craft::timeline::ui::LockedClips::Pickable);
    // Production's transport: its own media glyphs, larger than a tool strip's on roomier buttons set apart, lit toggles in
    // the accent ink, a More menu when narrow.
    env.values.set(craft::timeline::ui::TransportLook::Media);
    // Production's meters: a green that shades up to the warning level, one black well holding the bars and the small
    // faint scale, the names centred under the bars and the loudness values in figures against the readout's end.
    env.values.set(craft::audio::ui::meter::MeterLook::Video);
    // Production's export queue: names wrap over the status, Up, Down, Cancel or Retry and Remove under each item.
    env.values.set(craft::timeline::ui::RenderQueueLook::Stacked);
    // Production's property graphs drew a dragged key where the pointer took it, reading its value, until the drop.
    env.values.set(craft::timeline::ui::GraphKeyDrag::Preview);
    // Production's keyframes: small grey diamonds, filled-triangle navigators, an accent diamond at a key, a stopwatch.
    env.values.set(craft::timeline::ui::KeyframeLook::Video);
    // Production's effect switches: the large `fx` beside each effect's name in Effect Controls.
    env.values.set(craft::timeline::ui::GateGlyph::Large);
    // Production's timecode fields gave up the focus on Enter, and its Timecode panel captions named the monitor first.
    env.values.set(craft::timeline::ui::TimecodeLook::Video);
    // Production's canvases drew the lines a transform box snapped to themselves, over the picture.
    env.values.set(craft::draw::ui::transform::BoxSnapLines::Canvas);
    // Production's monitor rulers, their zero point locked, showed no "+" in the corner.
    env.values.set(craft::ui::canvas::LockedZeroMark::Hidden);
    // A monitor's picture holds no momentary Hand: Space reaches Play.
    env.values.set(craft::ui::canvas::MomentaryKeys::PassedOn);
    // Production's title editor filled its selection translucent over the canvas text, the letters reading through it.
    env.values.set(craft::text::ui::editor::EditorSelectionFill::ReadThrough);
    env
}

/// The accent seed the saved highlight colour (`appearance.highlightColor`, `#rrggbb`) asks for:
/// `None` for the default highlight, which keeps the theme's own accent, and for a value that is
/// no colour.
pub fn accent(highlight: &str) -> Option<Rgba> {
    if highlight.eq_ignore_ascii_case(DEFAULT_HIGHLIGHT) {
        return None;
    }
    Rgba::from_hex(highlight)
}

/// Where the interface fonts come from: the craft-fonts faces and the system's fallback faces. The
/// app holds one, set when it is made ([`FilmcraftApp::with_font_source`]); every language change
/// installs the fonts for that language from it, so whether a language can be drawn depends on
/// the source alone.
#[derive(Clone)]
pub struct FontSource {
    craft: &'static [EmbeddedFace],
    served: &'static [ServedFace],
    system: Option<Arc<dyn egui::FontProvider>>,
    fetcher: Option<Arc<dyn FontFetcher>>,
    /// The Simplified Chinese face the web build fetched on demand (see [`Self::set_web_chinese`]).
    /// It is kept here, not in the craft faces, so every language change installs it again.
    web_chinese: Option<Arc<Vec<u8>>>,
}

/// The sample a Simplified Chinese face must draw before it is installed.
const CHINESE_SAMPLE: &str = "简体中文界面文件编辑";

/// The name the fetched Chinese face is installed under.
const WEB_CHINESE_FACE: &str = "web-chinese";

/// The largest fetched language font accepted, in bytes.
pub const MAX_WEB_FONT_BYTES: usize = 20 * 1024 * 1024;

impl Default for FontSource {
    /// The faces this build embedded, the web build's served fallback faces, and the system's own
    /// fallback faces.
    fn default() -> Self {
        Self {
            craft: CRAFT_FACES.as_slice(),
            #[cfg(target_arch = "wasm32")]
            served: filmcraft_text::fonts::SERVED_FONTS,
            #[cfg(not(target_arch = "wasm32"))]
            served: &[],
            system: None,
            fetcher: None,
            web_chinese: None,
        }
    }
}

impl FontSource {
    /// A source of the craft faces `craft` whose system fallback faces come from `system`: a
    /// machine with other fonts installed.
    pub fn with(craft: &'static [EmbeddedFace], system: Arc<dyn egui::FontProvider>) -> Self {
        Self { craft, served: &[], system: Some(system), fetcher: None, web_chinese: None }
    }

    /// Whether a fetched Simplified Chinese face is installed.
    pub fn has_web_chinese(&self) -> bool {
        self.web_chinese.is_some()
    }

    /// Keep a Simplified Chinese face the web build fetched, once it parses and draws the Chinese
    /// sample. A face that fails the check is refused and nothing changes.
    pub fn set_web_chinese(&mut self, bytes: Vec<u8>) -> Result<(), String> {
        if bytes.len() > MAX_WEB_FONT_BYTES || !filmcraft_text::fonts::font_bytes_cover(&bytes, CHINESE_SAMPLE) {
            return Err("the Chinese font is invalid or does not draw Chinese".into());
        }
        self.web_chinese = Some(Arc::new(bytes));
        Ok(())
    }

    /// Attach a fetcher for served fallback faces (`served_faces`).
    pub fn with_fetcher(mut self, fetcher: Arc<dyn FontFetcher>) -> Self {
        self.fetcher = Some(fetcher);
        self
    }

    /// The interface fonts for the interface language `ui_language` (a saved code such as
    /// `pt-br`): Inter leads the proportional, medium and semibold families, JetBrains Mono the
    /// monospace one, then the source's craft faces (and on web builds, served fallback faces),
    /// ordered for every offered language, then the source's system faces. The default source reads
    /// an installed face for a script no other face has (Devanagari in a Hindi file name on a
    /// build without craft-fonts) the first time one of its characters is drawn.
    pub fn fonts<'a>(&self, scripts: &'a I18nScripts, ui_language: &str) -> UiFonts<'a> {
        let mut fonts = fonts_with(scripts, ui_language, self.craft);
        if !self.served.is_empty() {
            fonts = fonts.served_faces(self.served);
        }
        if let Some(bytes) = &self.web_chinese {
            // Added after the app's own faces: Han draws in the text families, Inter has no Han.
            let face = egui::FontData::from_owned(bytes.to_vec());
            fonts = fonts.app_face(WEB_CHINESE_FACE, face, &[FontRef::proportional(), FontRef::named(MEDIUM), FontRef::named(SEMIBOLD)]);
        }
        if let Some(fetcher) = &self.fetcher {
            fonts = fonts.fetcher(Arc::clone(fetcher));
        }
        match &self.system {
            Some(system) => fonts.system_provider(Arc::clone(system)),
            None => with_installed_faces(fonts),
        }
    }
}

/// `fonts` with installed faces registered on demand ([`craft::ui::fonts::SystemCandidates`]); the web has none.
fn with_installed_faces(fonts: UiFonts<'_>) -> UiFonts<'_> {
    #[cfg(not(target_arch = "wasm32"))]
    return fonts.on_demand(Arc::new(craft::ui::fonts::SystemCandidates));
    #[cfg(target_arch = "wasm32")]
    fonts
}

/// The interface fonts over the craft faces `craft` ([`FontSource::fonts`]).
pub(crate) fn fonts_with<'a>(scripts: &'a I18nScripts, ui_language: &str, craft: &[EmbeddedFace]) -> UiFonts<'a> {
    use filmcraft_text::fonts::{INTER_MEDIUM, INTER_REGULAR, INTER_SEMIBOLD, JETBRAINS_MONO_REGULAR};
    let languages: Vec<&str> = crate::i18n::LANGUAGES.iter().map(|(code, _)| *code).collect();
    UiFonts::new(scripts)
        .app_face(INTER, egui::FontData::from_static(INTER_REGULAR), &[FontRef::proportional()])
        .app_face(INTER_MEDIUM_FACE, egui::FontData::from_static(INTER_MEDIUM), &[FontRef::named(MEDIUM)])
        .app_face(INTER_SEMIBOLD_FACE, egui::FontData::from_static(INTER_SEMIBOLD), &[FontRef::named(SEMIBOLD)])
        .app_face(JBMONO, egui::FontData::from_static(JETBRAINS_MONO_REGULAR), &[FontRef::monospace()])
        .family(Family::named(MEDIUM).weight(500))
        .family(Family::named(SEMIBOLD).weight(600))
        .craft_faces(craft)
        .prefer("Jpan", "BIZ UDPGothic")
        .languages(languages.as_slice())
        .ui_language(ui_language)
}

/// Whether the fonts installed in `ctx` (the craft faces and the system's) can draw the language
/// `code`: switching to a language they cannot draw is refused.
pub fn covers_language(ctx: &egui::Context, code: &str) -> bool {
    craft::ui::fonts::covers_language(ctx, code, true)
}

/// The Color Themes FilmCraft offers, in menu order: the `view.theme.<suffix>` command suffix, the
/// saved name (`appearance.darkTheme`, `appearance.lightTheme`, `appearance.favoriteThemes`) and the
/// English label. View ▸ Appearance and Settings ▸ Appearance list this table; [`theme_for`] gives
/// each name's suite theme and mode.
pub const COLOR_THEMES: [(&str, &str, &str); 3] = [("dark", "darkest", "Darkest"), ("medium", "dark", "Dark"), ("light", "light", "Light")];

/// The saved Color Theme name a theme's given name stands for: a [`COLOR_THEMES`] command suffix
/// (`dark`, `medium`, `light`, as the control channel's `ui.set {theme}` and `view.theme.<suffix>`
/// name them), or one of production's other names for them (`darkest`, `grey`, `gray`), in any case.
pub fn saved_theme_name(name: &str) -> Option<&'static str> {
    let name = name.to_ascii_lowercase();
    let suffix = match name.as_str() {
        "darkest" => "dark",
        "grey" | "gray" => "medium",
        other => other,
    };
    COLOR_THEMES.iter().find(|(command, ..)| *command == suffix).map(|(_, saved, _)| *saved)
}

/// The suite theme and mode a saved Color Theme name of [`COLOR_THEMES`] stands for; any other
/// value is the default Color Theme, `darkest`.
pub fn theme_for(saved: &str) -> (ThemeId, Mode) {
    match saved {
        "dark" => (theme_id(PRO), Mode::Dark),
        "light" => (theme_id(PRO), Mode::Light),
        _ => (theme_id(STUDIO), Mode::Dark),
    }
}

/// The theme and mode FilmCraft shows for `choice`, with its own theme and mode where the choice names none; `None`
/// while it follows the system.
pub fn fixed_theme(choice: &SuiteChoice) -> Option<(ThemeId, Mode)> {
    let defaults = defaults();
    let chosen = choice.with_defaults(&defaults);
    let mode = match chosen.mode {
        ModeChoice::Light => Mode::Light,
        ModeChoice::Dark => Mode::Dark,
        ModeChoice::System => return None,
    };
    Some((slot_theme(&chosen.theme, mode, &defaults), mode))
}

/// The theme of `themes` for `mode`, with FilmCraft's own in place of the app-default ID.
fn slot_theme(themes: &ThemePair, mode: Mode, defaults: &AppDefaults) -> ThemeId {
    let slot = themes.slot(mode);
    if slot.is_app_default() { defaults.theme.slot(mode).clone() } else { slot.clone() }
}

/// The selection the app saved (`appearance.lastSuite`); `Null` or a value that is no selection
/// reads as nothing accepted.
fn saved_accepted(saved: &serde_json::Value) -> Accepted {
    Accepted::deserialize(saved).unwrap_or_default()
}

/// Opens the suite theme store over the app's saved copy of its selection (`appearance.lastSuite`),
/// which it shows until the suite folder has been read. The store's worker repaints `ctx` when the
/// suite's selection changes, so a theme another suite app picks shows in an idle window too.
///
/// An `isolated` app (one whose preferences are not persisted, such as a test harness's) keeps its
/// selection in memory: it neither follows the suite folder nor writes its own theme picks there,
/// where every other suite app on the machine would take them up.
pub fn open_store(saved: &serde_json::Value, ctx: &egui::Context, isolated: bool) -> SuiteClient {
    let options = StoreOptions::new(concat!("filmcraft ", env!("CARGO_PKG_VERSION"))).last_accepted(saved_accepted(saved));
    let ctx = ctx.clone();
    SuiteClient::new(SuiteWatch::open(&SuiteDir::resolve(isolated), options, move || ctx.request_repaint()))
}

/// Takes a change of the `appearanceMode` preference that came after the start (a script's `prefs.set`) to the
/// suite's mode, as production's header and theme followed that preference: Auto syncs with the system.
pub fn follow_mode_pref(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let id = egui::Id::unique("filmcraft.appearanceModePref");
    let now = app.session.prefs.appearance.appearance_mode.clone();
    let last: Option<String> = ctx.data(|d| d.get_temp(id));
    if last.as_deref() == Some(now.as_str()) {
        return;
    }
    ctx.data_mut(|d| d.insert_temp(id, now.clone()));
    if last.is_none() {
        return;
    }
    let mode = match now.as_str() {
        "auto" => ModeChoice::System,
        "light" => ModeChoice::Light,
        _ => ModeChoice::Dark,
    };
    app.theme.change(Scope::Suite, SelectionChange::mode(mode));
    ctx.request_repaint();
}

/// The change that seeds a store with no choice from the old appearance prefs: `appearanceMode`
/// (`auto`, `light`, `dark`), the dark and light themes through [`theme_for`],
/// `accessibleContrast`, and `animations` off as reduced motion (on, the old default, leaves the
/// suite's default, which follows the OS).
fn seed_change(prefs: &AppearancePrefs) -> SelectionChange {
    let mode = match prefs.appearance_mode.as_str() {
        "auto" => ModeChoice::System,
        "light" => ModeChoice::Light,
        _ => ModeChoice::Dark,
    };
    let dark = match theme_for(&prefs.dark_theme) {
        (id, Mode::Dark) => id,
        _ => theme_id(STUDIO),
    };
    let light = match theme_for(&prefs.light_theme) {
        (id, Mode::Light) => id,
        _ => theme_id(PRO),
    };
    let contrast = if prefs.accessible_contrast { ContrastChoice::High } else { ContrastChoice::Standard };
    let change =
        SelectionChange::mode(mode).then(SelectionChange::theme_dark(dark)).then(SelectionChange::theme_light(light)).then(SelectionChange::contrast(contrast));
    if prefs.animations { change } else { change.then(SelectionChange::motion(MotionChoice::Reduced)) }
}

/// The root values `app`'s window installs each frame ([`root_env`] of the suite's accepted selection and the
/// saved highlight), before its scale and library theme.
pub fn app_root_env(app: &FilmcraftApp, system: &SystemState) -> RootEnv {
    root_env(app.theme.accepted(), system, &app.session.prefs.appearance.highlight_color)
}

/// The suite selection of the default appearance prefs, motion following the system: what Settings ▸ Appearance's
/// Reset Section puts back.
pub(crate) fn default_selection() -> SelectionChange {
    seed_change(&AppearancePrefs::default()).then(SelectionChange::motion(MotionChoice::System))
}

/// Writes the app's saved copy of the suite selection (`appearance.lastSuite`) when the store
/// accepted one it does not hold, and saves the preferences file itself: `prefs.set` refuses an
/// object slot. While neither the store nor the saved copy holds a choice, it seeds the store once
/// from the old appearance prefs; the seed's acceptance then fills the saved copy, which ends the
/// seeding. A failed seed is not sent again. Called once per frame, after the client is synced.
pub fn save_accepted(app: &mut FilmcraftApp) {
    let accepted = app.theme.accepted();
    let appearance = &app.session.prefs.appearance;
    if *accepted != saved_accepted(&appearance.last_suite) {
        match serde_json::to_value(accepted) {
            Ok(value) => app.session.prefs.appearance.last_suite = value,
            Err(e) => {
                log::warn!("the suite theme selection could not be saved: {e}");
                return;
            }
        }
        if let Err(e) = app.session.save_prefs() {
            log::warn!("the suite theme selection could not be saved: {e}");
        }
        return;
    }
    let client = &app.theme;
    let unseeded = appearance.last_suite.is_null() && accepted.suite.is_empty();
    if unseeded && client.selection_read() && !client.is_pending() && client.failure().is_none() {
        let change = seed_change(appearance);
        app.theme.change(Scope::Suite, change);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft::theme::SuiteChoice;
    use craft::ui::fonts::SystemFonts;

    /// A selection of `theme` for `mode`, both chosen.
    fn chosen(theme: &str, mode: Mode) -> Accepted {
        let id = Some(theme_id(theme));
        let suite = match mode {
            Mode::Dark => SuiteChoice { theme_dark: id, mode: Some(ModeChoice::Dark), ..SuiteChoice::default() },
            Mode::Light => SuiteChoice { theme_light: id, mode: Some(ModeChoice::Light), ..SuiteChoice::default() },
        };
        Accepted { suite, ..Accepted::default() }
    }

    /// The theme choice of another app of the suite, saved without a click, leaves preferences alone that could not be
    /// read at the start.
    #[test]
    fn an_accepted_selection_is_not_saved_over_unread_preferences() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("preferences.json");
        std::fs::write(&file, b"the user's settings").unwrap();
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default(), &egui::Context::default());
        app.session.prefs_path = Some(file.clone());
        app.session.unread_files.push(filmcraft_engine::user_files::UnreadFile::left(&file, "locked"));
        let older = serde_json::json!({"suite": {"mode": "light"}});
        app.session.prefs.appearance.last_suite = older.clone();
        save_accepted(&mut app);
        assert_eq!(std::fs::read(&file).unwrap(), b"the user's settings");

        app.session.unread_files.clear();
        app.session.prefs.appearance.last_suite = older;
        save_accepted(&mut app);
        assert_ne!(std::fs::read(&file).unwrap(), b"the user's settings", "premise: there was a selection to save");
    }

    /// Only a highlight of one's own replaces the theme's accent: the saved default, in any case, and
    /// a value that is no colour keep it.
    #[test]
    fn the_default_highlight_keeps_the_theme_accent() {
        assert_eq!(accent(DEFAULT_HIGHLIGHT), None, "the default highlight keeps the theme's own accent");
        assert_eq!(accent(&DEFAULT_HIGHLIGHT.to_uppercase()), None, "in any case");
        assert_eq!(accent("not a colour"), None);
        assert!(accent("#e0457b").is_some(), "a colour of one's own is an accent");
    }

    /// The control channel's `dark` is production's Darkest look, not the saved name `dark` (the medium
    /// Dark look), and a name it does not know is refused.
    #[test]
    fn control_theme_names_are_productions() {
        assert_eq!(theme_for(saved_theme_name("dark").unwrap_or_default()), theme_for("darkest"));
        assert_eq!(theme_for(saved_theme_name("Gray").unwrap_or_default()), theme_for("dark"));
        assert_ne!(theme_for("darkest"), theme_for("dark"), "the two dark looks differ");
        assert_eq!(saved_theme_name("sepia"), None);
    }

    /// A build without craft-fonts still leads every family with FilmCraft's own face.
    #[test]
    fn works_without_craft_fonts() {
        let stack = fonts_with(&I18nScripts, "en", &[]).system_fonts(SystemFonts::Off).stack();
        for family in [FontRef::proportional(), FontRef::named(MEDIUM), FontRef::named(SEMIBOLD), FontRef::monospace()] {
            assert!(!stack.chain(&family).is_empty(), "a family has no face to lead with");
        }
    }

    /// Hindi file, clip and font names draw with craft-fonts' Devanagari face: every proportional
    /// family falls back to it, whatever the interface language. Skipped without craft-fonts.
    #[test]
    fn every_text_family_falls_back_to_the_devanagari_face() {
        if !CRAFT_FACES.iter().any(|f| f.scripts.contains(&"Deva")) {
            eprintln!("skipped: no craft-fonts Devanagari face");
            return;
        }
        for language in ["en", "ja"] {
            let stack = fonts_with(&I18nScripts, language, &CRAFT_FACES).system_fonts(SystemFonts::Off).stack();
            for family in [FontRef::proportional(), FontRef::named(MEDIUM), FontRef::named(SEMIBOLD)] {
                let chain = stack.chain(&family);
                assert!(chain.iter().any(|name| name.contains("Devanagari")), "{language} {family:?}: {chain:?}");
            }
        }
    }

    /// Japanese text in every text family draws with BIZ UDPGothic before the other Japanese
    /// craft faces, whatever the interface language. Skipped without craft-fonts.
    #[test]
    fn japanese_leads_with_biz_udpgothic() {
        let japanese: Vec<&str> = CRAFT_FACES.iter().filter(|f| f.scripts.contains(&"Jpan")).map(|f| f.family).collect();
        if !japanese.iter().any(|family| family.starts_with("BIZ UDPGothic")) {
            eprintln!("skipped: no craft-fonts BIZ UDPGothic face");
            return;
        }
        for language in ["en", "ja"] {
            let stack = fonts_with(&I18nScripts, language, &CRAFT_FACES).system_fonts(SystemFonts::Off).stack();
            for family in [FontRef::proportional(), FontRef::named(MEDIUM), FontRef::named(SEMIBOLD)] {
                let chain = stack.chain(&family);
                let first = chain.iter().find(|name| japanese.iter().any(|j| name.starts_with(j)));
                assert!(first.is_some_and(|name| name.starts_with("BIZ UDPGothic")), "{language} {family:?}: {chain:?}");
            }
        }
    }

    /// The characters of `text` that draw as the replacement glyph in each text family of `ctx`,
    /// after a few passes that show `text` so faces registered on demand are in place.
    fn undrawn(ctx: &egui::Context, text: &str) -> Vec<(String, char)> {
        let families = [egui::FontFamily::Proportional, egui::FontFamily::Name(MEDIUM.into()), egui::FontFamily::Name(SEMIBOLD.into())];
        for _ in 0..4 {
            ctx.run_ui(egui::RawInput::default(), |ui| {
                for family in &families {
                    ui.label(egui::RichText::new(text).font(egui::FontId::new(13.0, family.clone())));
                }
            })
            .textures_delta
            .clear();
        }
        let mut undrawn = Vec::new();
        ctx.fonts_mut(|f| {
            for family in &families {
                let font = egui::FontId::new(13.0, family.clone());
                let replacement = f.layout_no_wrap("\u{fffd}".into(), font.clone(), egui::Color32::WHITE);
                let replacement = replacement.rows[0].glyphs[0].uv_rect;
                let galley = f.layout_no_wrap(text.into(), font, egui::Color32::WHITE);
                for glyph in galley.rows.iter().flat_map(|r| &r.glyphs).filter(|g| !g.chr.is_whitespace()) {
                    if glyph.uv_rect == replacement {
                        undrawn.push((format!("{family:?}"), glyph.chr));
                    }
                }
            }
        });
        undrawn
    }

    /// Without craft-fonts, Hindi file, clip and font names draw with an installed Devanagari face
    /// in every text family: the default source reads one on demand. Skipped with a craft-fonts
    /// Devanagari face, or with no installed Devanagari font.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn hindi_draws_with_an_installed_face_without_craft_fonts() {
        use craft::ui::fonts::{FontCandidates as _, SystemCandidates};
        const HINDI: &str = "नमस्ते दुनिया";
        if CRAFT_FACES.iter().any(|f| f.scripts.contains(&"Deva")) {
            eprintln!("skipped: built with a craft-fonts Devanagari face");
            return;
        }
        if SystemCandidates.files("Deva", None).is_empty() {
            eprintln!("skipped: no installed Devanagari font");
            return;
        }
        let without = egui::Context::default();
        fonts_with(&I18nScripts, "en", &[]).install(&without);
        assert!(!undrawn(&without, HINDI).is_empty(), "Hindi draws without an installed face");
        let ctx = egui::Context::default();
        FontSource { craft: &[], served: &[], system: None, fetcher: None, web_chinese: None }.fonts(&I18nScripts, "en").install(&ctx);
        let undrawn = undrawn(&ctx, HINDI);
        assert!(undrawn.is_empty(), "undrawn: {undrawn:?}");
    }

    /// Hindi ("नमस्ते दुनिया") and Thai ("สวัสดี") resolve through `UiFonts::served_faces`, keep
    /// in-flight fetches deduplicated, retry after an initial fetch failure once backoff elapses,
    /// and render across every text family without reload or system fallback.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn hindi_and_thai_resolve_and_recover_via_served_faces() {
        use craft::ui::fonts::{FetchDone, FetchWake, FontCandidates as _, SystemCandidates};
        use std::sync::Mutex;

        /// Coverage descriptor covering every Unicode scalar (as used in craft-ui's served-face tests).
        const ALL_COVERAGE: &[u8] = &[0, 0xFF, 0xFF, 0x43];

        struct FakeFetcher {
            bytes: Vec<u8>,
            now: Mutex<f64>,
            requested: Mutex<Vec<&'static str>>,
            pending: Mutex<Vec<FetchDone>>,
            wakes: Mutex<Vec<FetchWake>>,
        }
        impl FakeFetcher {
            fn fail_all(&self) {
                let pending = std::mem::take(&mut *self.pending.lock().expect("lock pending"));
                for done in pending {
                    done(Err("HTTP 503".into()));
                }
            }
            fn deliver_all(&self) {
                let pending = std::mem::take(&mut *self.pending.lock().expect("lock pending"));
                for done in pending {
                    done(Ok(self.bytes.clone()));
                }
            }
            fn fire_wakes(&self) {
                let wakes = std::mem::take(&mut *self.wakes.lock().expect("lock wakes"));
                for wake in wakes {
                    wake();
                }
            }
            fn request_count(&self, url: &str) -> usize {
                self.requested.lock().expect("lock requested").iter().filter(|u| **u == url).count()
            }
        }
        impl FontFetcher for FakeFetcher {
            fn fetch(&self, url: &'static str, _integrity: &'static str, done: FetchDone) {
                self.requested.lock().expect("lock requested").push(url);
                // Queue completion instead of calling `done` synchronously inside `font_for`, where
                // egui holds its fonts lock (the browser's fetch resolves asynchronously between frames).
                self.pending.lock().expect("lock pending").push(done);
            }
            fn now(&self) -> f64 {
                *self.now.lock().expect("lock now")
            }
            fn after(&self, _seconds: f64, wake: FetchWake) {
                self.wakes.lock().expect("lock wakes").push(wake);
            }
        }

        let cases = [
            ("Noto Sans Devanagari", "Deva", "fonts/ui/noto-sans-devanagari/NotoSansDevanagari-Regular.ttf", "नमस्ते दुनिया", 'न'),
            ("Noto Sans Thai", "Thai", "fonts/ui/noto-sans-thai/NotoSansThai.ttf", "สวัสดี", 'ส'),
        ];

        for (family, script, url, text, probe) in cases {
            let bytes: Vec<u8> = if let Some(face) = CRAFT_FACES.iter().find(|f| f.scripts.contains(&script)) {
                face.bytes.to_vec()
            } else {
                let Some(bytes) = SystemCandidates
                    .files(script, None)
                    .into_iter()
                    .filter_map(|p| std::fs::read(p).ok())
                    .find(|b| filmcraft_text::fonts::bytes_cover_text(b, text))
                else {
                    eprintln!("skipped {script}: no craft-fonts or system font covering {text}");
                    continue;
                };
                bytes
            };

            let served: &'static [ServedFace] = Box::leak(Box::new([ServedFace {
                family,
                style: "Regular",
                scripts: Box::leak(Box::new([script])),
                index: 0,
                url,
                size: bytes.len() as u64,
                integrity: "",
                coverage: ALL_COVERAGE,
            }]));

            let no_system: Arc<dyn egui::FontProvider> = Arc::new(|_: &egui::FallbackRequest<'_>| -> Option<egui::FontInsert> { None });
            let fetcher = Arc::new(FakeFetcher {
                bytes,
                now: Mutex::new(0.0),
                requested: Mutex::new(Vec::new()),
                pending: Mutex::new(Vec::new()),
                wakes: Mutex::new(Vec::new()),
            });
            let source =
                FontSource { craft: &[], served, system: Some(no_system), fetcher: Some(Arc::clone(&fetcher) as Arc<dyn FontFetcher>), web_chinese: None };

            let stack = source.fonts(&I18nScripts, "en").stack();
            let downloads = stack.downloads_for(&FontRef::proportional(), probe);
            assert!(downloads.iter().any(|f| f.url == url), "{script}: expected {url} in {downloads:?}");

            let ctx = egui::Context::default();
            source.fonts(&I18nScripts, "en").install(&ctx);

            // First render queues one deduplicated fetch; while in flight it is not re-requested.
            assert!(!undrawn(&ctx, text).is_empty(), "{script}: expected missing glyphs before fetch");
            assert_eq!(fetcher.request_count(url), 1, "{script}: expected single in-flight request");

            // Fail the first fetch; before backoff elapses no retry fires.
            fetcher.fail_all();
            *fetcher.now.lock().expect("lock now") = 1.0;
            assert!(!undrawn(&ctx, text).is_empty(), "{script}: expected missing glyphs after failed fetch");
            assert_eq!(fetcher.request_count(url), 1, "{script}: must not retry before backoff elapses");

            // Advance past backoff, fire scheduled wake, retry succeeds, and text recovers without reload.
            *fetcher.now.lock().expect("lock now") = 2.0;
            fetcher.fire_wakes();
            let _ = undrawn(&ctx, text);
            assert_eq!(fetcher.request_count(url), 2, "{script}: expected retry after backoff");
            fetcher.deliver_all();
            let missing = undrawn(&ctx, text);
            assert!(missing.is_empty(), "{script}: undrawn after retry: {missing:?}");
        }
    }

    #[test]
    fn sizes_json_parses() {
        let sizes = AppSizes::parse(include_bytes!("sizes.json")).map_err(|e| e.0.iter().map(ToString::to_string).collect::<Vec<_>>());
        assert!(sizes.as_ref().is_ok_and(|s| !s.is_empty()), "{sizes:?}");
    }

    /// The tokens of `theme` in `mode` with FilmCraft's pins, resolved as the window resolves them.
    fn tokens(theme: &str, mode: Mode) -> craft::theme::Tokens {
        use craft::theme::{AppId, Appearance, Contrast, TextSize, builtins, resolve};
        let app = AppId::parse(APP_ID).expect("FilmCraft's app id has the id form");
        let themes = builtins();
        let system = craft::ui::runtime::env::system_appearance(&egui::Context::default());
        let env = root_env(&chosen(theme, mode), &system, DEFAULT_HIGHLIGHT);
        let def = themes.iter().find(|def| &def.id == env.theme_id()).unwrap_or_else(|| panic!("{theme} is a built-in theme"));
        let appearance = Appearance { mode, contrast: Contrast::Standard, size: Size::Compact, text_size: TextSize::default(), reduced_motion: false };
        resolve(def, appearance, Some(&app)).tokens
    }

    /// Production drew a guide being dragged out of a ruler or moved in the guides' own colour, in every
    /// look, not a dark line apart from them (row 1837).
    #[test]
    fn a_dragged_guide_takes_the_guide_colour_in_every_look() {
        use craft::ui::canvas_controls::GuideDragLine;
        use craft::ui::runtime::env::{Env, system_appearance};
        use craft::ui::testing::Fixture;
        let system = system_appearance(&egui::Context::default());
        for (theme, mode) in [(PRO, Mode::Light), (STUDIO, Mode::Dark), (PRO, Mode::Dark)] {
            let env = root_env(&chosen(theme, mode), &system, DEFAULT_HIGHLIGHT);
            let mut fixture = Fixture::new(|ui| assert_eq!(Env::of(ui).get::<GuideDragLine>(), GuideDragLine::GuideColor));
            fixture.root(env).settle();
        }
    }

    /// The Light look's chrome, lanes, wells and pressed fills are lighter than both dark looks', and
    /// on Light the grips and icons stay darker than the wells and pressed fills they sit on: FilmCraft's
    /// pins in the suite themes, resolved as the window resolves them.
    #[test]
    fn light_theme_has_light_chrome_and_plot_surfaces() {
        use craft::theme::{Tokens, relative_luminance};
        let light = tokens(PRO, Mode::Light);
        let darks = [("Darkest", tokens(STUDIO, Mode::Dark)), ("Dark", tokens(PRO, Mode::Dark))];
        let surfaces = |t: &Tokens| {
            let c = &t.color;
            [
                ("panel", c.surface.panel),
                ("chrome", c.surface.chrome),
                ("canvas", c.surface.canvas),
                ("lane", c.surface.lane),
                ("well", c.surface.sunken),
                ("control", c.surface.control),
                ("pressed", c.state.pressed),
            ]
        };
        for (look, dark) in &darks {
            for ((name, lit), (_, unlit)) in surfaces(&light).into_iter().zip(surfaces(dark)) {
                assert!(relative_luminance(lit) > relative_luminance(unlit), "Light's {name} is lighter than {look}'s");
            }
        }
        let c = &light.color;
        assert!(relative_luminance(c.line.grip) < relative_luminance(c.surface.sunken), "a grip stands out darker on Light's well");
        assert!(relative_luminance(c.text.normal) < relative_luminance(c.state.pressed), "an icon stays darker than Light's pressed fill");
    }

    /// The saved copy reads back as the selection written, and a missing or damaged copy as nothing
    /// accepted, so an old preferences file opens the store with no choice.
    #[test]
    fn the_saved_copy_reads_back_as_the_accepted_selection() {
        let accepted = Accepted { revision: 4, library_revision: 2, ..chosen(PRO, Mode::Light) };
        let saved = serde_json::to_value(&accepted).expect("a selection serializes");
        assert_eq!(saved_accepted(&saved), accepted);
        for damaged in [serde_json::Value::Null, serde_json::json!("pro"), serde_json::json!({"suite": 3})] {
            assert_eq!(saved_accepted(&damaged), Accepted::default(), "{damaged}");
        }
    }
}
