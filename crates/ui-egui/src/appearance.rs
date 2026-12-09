//! The window's theme, fonts and root environment, from the suite's selection.
//!
//! The suite theme store is the one theme source: [`open_follow`] opens FilmCraft's [`SuiteFollow`] over the copy the
//! app saved in its preferences (`appearance.lastSuite`, which the store shows until it has read the suite folder),
//! [`save_accepted`] keeps that copy current, and [`root_env`] builds the window's [`RootEnv`] with what stays the
//! app's own; the follow puts mode, theme, contrast, motion, size and text size on it. The retired appearance
//! preferences pin the look the app showed before as its own choice through [`SuiteFollow::adopt`] ([`shown_before`]); [`drop_legacy`] removes them once the suite holds that.

use std::sync::{Arc, LazyLock};

use craft::theme::{AppDefaults, AppId, AppSizes, ComponentSet, ContrastChoice, Mode, ModeChoice, MotionChoice, Rgba, Size, ThemeId, ThemePair};
use craft::theme::SuiteChoice;
use craft::theme_store::{Accepted, AppearanceAction, ShownBefore, StoreOptions, SuiteClient, SuiteDir, SuiteWatch};
use craft::timeline::ui::{HeaderLayout, Letterbox, MarkerNames, MarkerPlacement, SwitchFaces};
use craft::ui::bars::BreadcrumbLook;
use craft::ui::buttons::{ActiveLook, LinkLook, PushButtonLook, SwitchTones, TextToggleLook};
use craft::ui::choice::ChoiceLook;
use craft::ui::contract::{FormControls, HeadCaptionColon, UncaptionedRows};
use craft::ui::controls::disclosure::DropdownArrow;
use craft::ui::dialog::{DialogHeaderLook, DialogTitleAlign, PromptLook, RevertAnswerLook, SaveQuestionLook};
use craft::ui::fonts::{EmbeddedFace, Family, FontRef, I18nScripts, SEMIBOLD, UiFonts};
use craft::ui::list::{ChosenOption, CommandHighlight};
use craft::ui::menu::{ContextMenuShortcuts, MenuIcons, ValueMark};
use craft::ui::patterns::form_dialogs::FormLook;
use craft::ui::patterns::form_dialogs::{GuideOrientationChoice, OrientationControl, OrientationOrder};
use craft::ui::patterns::panels::InspectorEmptyLook;
use craft::ui::rails::FlyoutReleaseAway;
use craft::ui::runtime::env::{RootEnv, SignSpacing};
use craft::ui::runtime::focus::DialogFocus;
use craft::ui::sections::{DialogButtonLook, DialogFooterLook, SectionHeaderLook};
use craft::ui::shell::SuiteFollow;
use craft::ui::style::{HandleHover, InlineHover, ModalBackdrop};
use craft::ui::tabs::{DialogTabLook, DocumentTabLook};
use craft::ui::text::{NumberLook, NumberPrecision};
use craft::ui::value_drag::DialLook;
use filmcraft_engine::settings::{AppearancePrefs, DEFAULT_HIGHLIGHT, LegacyAppearance};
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
/// the light look in light mode, dark mode, the compact sizes and the creative component set.
pub(crate) fn defaults() -> AppDefaults {
    AppDefaults {
        theme: ThemePair { light: theme_id(PRO), dark: theme_id(STUDIO) },
        mode: ModeChoice::Dark,
        size: Size::Compact,
        sizes: (**SIZES).clone(),
        set: ComponentSet::Creative,
    }
}

/// The root environment's parts that stay FilmCraft's own, with the saved highlight colour
/// (`appearance.highlightColor`) as the accent ([`accent`]), the app's component set and sizes, held shortcut keys
/// that repeat, FilmCraft's document tabs (the Timeline's sequence tabs): labels on the panel surface, the shown one
/// underlined, as production drew them, and number fields that write their step's decimals in full ("0.0", "1.00"),
/// and marker flags whose names show in their tooltips, as production did. The mode, theme, contrast, motion, size and
/// text size are the suite follow's ([`SuiteFollow::apply`]).
pub fn root_env(highlight: &str) -> RootEnv {
    let mut env = RootEnv::new().set(defaults().set).accent(accent(highlight));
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
    // Production's Import page stands a page margin from the window's edges (q842).
    env.values.set(craft::ui::shell::GreetingInset::PageMargin);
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
    system: Option<Arc<dyn egui::FontProvider>>,
}

impl Default for FontSource {
    /// The faces this build embedded and the system's own fallback faces.
    fn default() -> Self {
        Self { craft: CRAFT_FACES.as_slice(), system: None }
    }
}

impl FontSource {
    /// A source of the craft faces `craft` whose system fallback faces come from `system`: a
    /// machine with other fonts installed.
    pub fn with(craft: &'static [EmbeddedFace], system: Arc<dyn egui::FontProvider>) -> Self {
        Self { craft, system: Some(system) }
    }

    /// The interface fonts for the interface language `ui_language` (a saved code such as
    /// `pt-br`): Inter leads the proportional, medium and semibold families, JetBrains Mono the
    /// monospace one, then the source's craft faces, ordered for every offered language, then the
    /// source's system faces.
    pub fn fonts<'a>(&self, scripts: &'a I18nScripts, ui_language: &str) -> UiFonts<'a> {
        let fonts = fonts_with(scripts, ui_language, self.craft);
        match &self.system {
            Some(system) => fonts.system_provider(Arc::clone(system)),
            None => fonts,
        }
    }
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
        .languages(languages.as_slice())
        .ui_language(ui_language)
}

/// Whether the fonts installed in `ctx` (the craft faces and the system's) can draw the language
/// `code`: switching to a language they cannot draw is refused.
pub fn covers_language(ctx: &egui::Context, code: &str) -> bool {
    craft::ui::fonts::covers_language(ctx, code, true)
}

/// FilmCraft's three looks as the control channel's `ui.set {theme}` names them: the command suffix, the saved name
/// the retired preferences used ([`shown_before`] reads it) and the English label. [`theme_for`] gives each
/// name's suite theme and mode.
pub const COLOR_THEMES: [(&str, &str, &str); 3] = [("dark", "darkest", "Darkest"), ("medium", "dark", "Dark"), ("light", "light", "Light")];

/// The saved Color Theme name a theme's given name stands for: a [`COLOR_THEMES`] command suffix
/// (`dark`, `medium`, `light`, as the control channel's `ui.set {theme}` names them), or one of production's other names for them (`darkest`, `grey`, `gray`), in any case.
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

/// The selection the app saved (`appearance.lastSuite`); `Null` or a value that is no selection
/// reads as nothing accepted.
fn saved_accepted(saved: &serde_json::Value) -> Accepted {
    Accepted::deserialize(saved).unwrap_or_default()
}

/// The root environment as the window shows it: [`root_env`] with the followed values applied.
pub fn app_root_env(app: &FilmcraftApp, ctx: &egui::Context) -> RootEnv {
    let mut env = root_env(&app.session.prefs.appearance.highlight_color);
    app.follow.apply(ctx, &mut env);
    env
}

/// FilmCraft's id in the suite.
#[expect(clippy::expect_used, reason = "a fixed literal in the id form; every app start parses it, so any test that opens the app catches a bad one")]
pub fn app_id() -> AppId {
    AppId::parse(APP_ID).expect("FilmCraft's app id has the id form")
}

/// Opens the suite store over the app's saved copy of its selection (`appearance.lastSuite`), which the store shows
/// until the suite folder has been read and while that file is damaged or from a newer build. `isolated`: a session
/// with no persisted preferences keeps its selection in memory.
fn open_store(saved: &serde_json::Value, ctx: &egui::Context, isolated: bool) -> SuiteClient {
    let options = StoreOptions::new(concat!("filmcraft ", env!("CARGO_PKG_VERSION"))).last_accepted(saved_accepted(saved));
    let ctx = ctx.clone();
    SuiteClient::new(SuiteWatch::open(&SuiteDir::resolve(isolated), options, move || ctx.request_repaint()))
}

/// FilmCraft's follow of the suite: its own choice over the suite's, its [`defaults`] for the rest. Every start
/// adopts the suite with what the app showed before ([`shown_before`]); `prefs_file_existed`: the preferences file was
/// on disk when the app started.
pub fn open_follow(prefs: &AppearancePrefs, prefs_file_existed: bool, ctx: &egui::Context, isolated: bool) -> SuiteFollow {
    start_follow(open_store(&prefs.last_suite, ctx, isolated), prefs, prefs_file_existed)
}

/// The follow over `client`, adopted with what the app showed before.
fn start_follow(client: SuiteClient, prefs: &AppearancePrefs, prefs_file_existed: bool) -> SuiteFollow {
    let mut follow = SuiteFollow::new(client, app_id(), defaults());
    follow.adopt(shown_before(prefs, prefs_file_existed));
    follow
}

/// What FilmCraft showed before it followed the suite. A profile with a saved selection (`lastSuite`) showed the
/// suite's choice. Otherwise the retired preferences chose the look: the mode, the dark theme, contrast and motion
/// they name, the rest FilmCraft's defaults; a preferences file with none of them showed the defaults. No file: the
/// app never ran here and follows the suite.
fn shown_before(prefs: &AppearancePrefs, prefs_file_existed: bool) -> ShownBefore {
    let legacy = &prefs.legacy;
    if !prefs.last_suite.is_null() {
        return ShownBefore::Suite;
    }
    if legacy.is_empty() {
        return if prefs_file_existed { ShownBefore::Own(SuiteChoice::default()) } else { ShownBefore::Nothing };
    }
    let mode = LegacyAppearance::text(&legacy.appearance_mode).and_then(|mode| match mode {
        "auto" => Some(ModeChoice::System),
        "light" => Some(ModeChoice::Light),
        "dark" => Some(ModeChoice::Dark),
        _ => None,
    });
    let theme_dark = LegacyAppearance::text(&legacy.dark_theme).map(|name| theme_for(name).0);
    let flag = |field: &Option<serde_json::Value>| field.as_ref().and_then(serde_json::Value::as_bool);
    ShownBefore::Own(SuiteChoice {
        mode,
        theme_dark,
        contrast: flag(&legacy.accessible_contrast).map(|high| if high { ContrastChoice::High } else { ContrastChoice::Standard }),
        motion: flag(&legacy.animations).map(|full| if full { MotionChoice::Full } else { MotionChoice::Reduced }),
        ..SuiteChoice::default()
    })
}

/// Removes the retired appearance keys once the suite holds the adoption ([`SuiteFollow::adopted`]): until then the
/// file keeps them, so a start that did not reach the suite adopts again from them. The favourites go into the
/// suite's. The preferences are saved at once, so the keys leave the file.
pub fn drop_legacy(app: &mut FilmcraftApp) {
    if app.session.prefs.appearance.legacy.is_empty() || !app.follow.adopted() {
        return;
    }
    let legacy = app.session.prefs.appearance.take_legacy();
    for name in legacy.favorites() {
        let id = theme_for(&name).0;
        if !app.follow.client().accepted().favorites.contains(&id) {
            app.follow.run(AppearanceAction::Favorite(id, true));
        }
    }
    if let Some(path) = &app.session.prefs_path
        && let Err(e) = app.session.prefs.save(path)
    {
        log::warn!("the preferences could not be saved after the appearance keys were dropped: {e}");
    }
}

/// Writes the app's saved copy of the suite selection (`appearance.lastSuite`) when the store
/// accepted a different one.
pub fn save_accepted(app: &mut FilmcraftApp) {
    let accepted = app.follow.client().accepted();
    if *accepted == saved_accepted(&app.session.prefs.appearance.last_suite) {
        return;
    }
    match serde_json::to_value(accepted) {
        Ok(value) => app.session.prefs.appearance.last_suite = value,
        Err(e) => {
            log::warn!("the suite theme selection could not be saved: {e}");
            return;
        }
    }
    if let Some(path) = &app.session.prefs_path
        && let Err(e) = app.session.prefs.save(path)
    {
        log::warn!("the suite theme selection could not be saved: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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

    #[test]
    fn sizes_json_parses() {
        let sizes = AppSizes::parse(include_bytes!("sizes.json")).map_err(|e| e.0.iter().map(ToString::to_string).collect::<Vec<_>>());
        assert!(sizes.as_ref().is_ok_and(|s| !s.is_empty()), "{sizes:?}");
    }

    /// The tokens of `theme` in `mode` with FilmCraft's pins, resolved as the window resolves them.
    fn tokens(theme: &str, mode: Mode) -> craft::theme::Tokens {
        use craft::theme::{Appearance, Contrast, TextSize, builtins, resolve};
        let app = app_id();
        let themes = builtins();
        let env = root_env(DEFAULT_HIGHLIGHT).theme(theme_id(theme));
        let def = themes.iter().find(|def| &def.id == env.theme_id()).unwrap_or_else(|| panic!("{theme} is a built-in theme"));
        let appearance = Appearance { mode, contrast: Contrast::Standard, size: Size::Compact, text_size: TextSize::default(), reduced_motion: false };
        resolve(def, appearance, Some(&app)).tokens
    }

    /// Production drew a guide being dragged out of a ruler or moved in the guides' own colour, in every
    /// look, not a dark line apart from them (row 1837).
    #[test]
    fn a_dragged_guide_takes_the_guide_colour_in_every_look() {
        for (look, theme, mode) in [("Light", PRO, Mode::Light), ("Darkest", STUDIO, Mode::Dark), ("Dark", PRO, Mode::Dark)] {
            let overlay = tokens(theme, mode).color.overlay;
            assert_eq!(overlay.guide_drag, overlay.guide, "{look}'s dragged guide is drawn as its guides are");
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

    /// The retired keys pin the look FilmCraft showed as its own choice, every field set; the favourites go into the
    /// suite's and the keys leave the preferences once the suite holds the adoption.
    #[test]
    fn legacy_values_become_the_apps_own_choice() {
        use filmcraft_engine::Session;
        use serde_json::json;
        let ctx = egui::Context::default();
        let mut session = Session::default();
        session.prefs.appearance.legacy = LegacyAppearance {
            appearance_mode: Some(json!("light")),
            dark_theme: Some(json!("dark")),
            accessible_contrast: Some(json!(true)),
            animations: Some(json!(false)),
            favorite_themes: Some(json!(["light"])),
            ..LegacyAppearance::default()
        };
        let mut app = FilmcraftApp::new(session, &ctx);
        for _ in 0..200 {
            app.follow.sync();
            drop_legacy(&mut app);
            if app.session.prefs.appearance.legacy.is_empty() && !app.follow.client().is_pending() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        app.follow.sync();
        let selection = app.follow.selection();
        assert_eq!((selection.mode, selection.contrast, selection.motion), (ModeChoice::Light, ContrastChoice::High, MotionChoice::Reduced));
        assert_eq!(selection.theme.dark, theme_for("dark").0);
        assert_eq!(app.follow.view().own, SuiteChoice::from(selection.clone()), "every field is the app's own");
        assert!(app.follow.view().suite.is_empty(), "the suite's own choice is untouched");
        assert!(app.follow.client().accepted().favorites.contains(&theme_for("light").0));
        assert!(app.session.prefs.appearance.legacy.is_empty(), "the keys are taken, so the next save drops them");
    }

    /// A follow of the suite in `dir` as FilmCraft starts it, over `prefs`.
    fn follow_in(dir: &std::path::Path, prefs: &AppearancePrefs, prefs_file_existed: bool) -> SuiteFollow {
        use craft::theme_store::Store;
        let watch = SuiteWatch::inline(Store::open(&SuiteDir::at(dir), StoreOptions::new("filmcraft test")), || {});
        let mut follow = start_follow(SuiteClient::new(watch), prefs, prefs_file_existed);
        follow.sync();
        follow
    }

    /// Another app's All Apps pick in the shared selection doesn't change what FilmCraft showed before: its saved
    /// suite copy (a build that followed the suite) or its retired keys.
    #[test]
    fn another_apps_all_apps_pick_keeps_filmcrafts_earlier_look() {
        use craft::theme_store::{Scope, SelectionChange, Store};
        let dir = tempfile::tempdir().expect("a temp dir");
        let mut other = Store::open(&SuiteDir::at(dir.path()), StoreOptions::new("another app"));
        other.load_selection().expect("a readable selection");
        let base = other.accepted().clone();
        other
            .update(&base, Scope::Suite, SelectionChange { mode: Some(ModeChoice::Light), size: Some(Size::Comfortable), ..SelectionChange::default() })
            .expect("the selection written");

        let mut prefs = AppearancePrefs::default();
        prefs.legacy.appearance_mode = Some(serde_json::json!("dark"));
        let follow = follow_in(dir.path(), &prefs, true);
        let shown = follow.selection();
        assert_eq!((shown.mode, shown.size), (ModeChoice::Dark, Size::Compact), "FilmCraft's earlier mode and its default size");
        assert!(follow.adopted());
    }

    /// A fresh profile shows the shipped defaults and holds no choice of its own.
    #[test]
    fn a_fresh_profile_shows_the_shipped_defaults() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let follow = follow_in(dir.path(), &AppearancePrefs::default(), false);
        assert_eq!(follow.selection().mode, ModeChoice::Dark);
        assert!(follow.view().own.is_empty());
        assert!(follow.adopted());
    }
}
