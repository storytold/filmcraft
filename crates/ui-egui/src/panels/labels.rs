//! Label colours as the Project panel and the Timeline show them.

use craft::theme::color::Srgba;
use filmcraft_engine::settings::LabelPrefs;
use filmcraft_project::{HexColor, Label};

/// The orange of a bin's folder glyph on its tile, in the Project panel and in the Media Browser: data, the one colour
/// every folder shows in, not a theme surface.
pub(crate) const FOLDER: Srgba = Srgba::rgb(237.0 / 255.0, 150.0 / 255.0, 58.0 / 255.0); // design: allow[raw-colour/const](the folder glyph's colour is data that every theme shows alike)

/// The colour of `label`, or of `custom` when it overrides the label's own.
pub(crate) fn rgba(labels: &LabelPrefs, label: Label, custom: Option<HexColor>) -> Srgba {
    let [r, g, b] = custom.map_or_else(|| labels.rgb(label), |c| c.0);
    Srgba::rgb(f32::from(r) / 255.0, f32::from(g) / 255.0, f32::from(b) / 255.0)
}

/// The framework's marker colour of `label`: its index in `Label::ALL`.
pub(crate) fn marker_color(label: Label) -> craft::timeline::MarkerColor {
    craft::timeline::MarkerColor(Label::ALL.iter().position(|l| *l == label).and_then(|i| u8::try_from(i).ok()).unwrap_or(0))
}

/// The label at `color`'s index in `Label::ALL`, `None` past its end.
pub(crate) fn label_of(color: craft::timeline::MarkerColor) -> Option<Label> {
    Label::ALL.get(usize::from(color.0)).copied()
}

/// Whether markers show in their deep set, which stands out on a light ruler: the app shows its light theme. The
/// system mode counts as dark here, where no window says which the system shows.
pub(crate) fn light_marks(app: &crate::FilmcraftApp) -> bool {
    matches!(app.theme.shown().mode, Some(craft::theme::ModeChoice::Light))
}

/// The colour a marker labelled `label` shows in, one of the eight marker colours, or `custom` when it overrides it.
pub(crate) fn marker_rgba(label: Label, custom: Option<HexColor>, light: bool) -> Srgba {
    let [r, g, b] = custom.map_or_else(|| if light { label.marker_rgb_light() } else { label.marker_rgb() }, |c| c.0);
    Srgba::rgb(f32::from(r) / 255.0, f32::from(g) / 255.0, f32::from(b) / 255.0)
}

/// The plain name of the marker colour `label` shows as (Red, Orange…), translated.
pub(crate) fn marker_name(label: Label) -> String {
    crate::i18n::I18N.t(crate::i18n::lang(), label.marker_name()).to_owned()
}

/// The marker colours the Timeline, the monitors and the Marker dialog show: each label's marker colour and name, the
/// eight offered.
pub(crate) fn marker_palette(light: bool) -> craft::timeline::ui::MarkerPalette {
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    let colors = std::array::from_fn(|i| {
        let c = marker_rgba(Label::ALL[i], None, light);
        egui::Color32::from_rgb(byte(c.r), byte(c.g), byte(c.b))
    });
    let names = Label::ALL.iter().map(|l| marker_name(*l)).collect();
    let offered = Label::MARKERS.iter().map(|l| marker_color(*l).0).collect();
    craft::timeline::ui::MarkerPalette::new(colors, names, offered)
}

/// The name of `label`, translated, or the hex code of `custom` when a custom colour overrides it,
/// as production's Label column shows it (a code is not a word, so it is not translated).
pub(crate) fn name(labels: &LabelPrefs, label: Label, custom: Option<HexColor>) -> craft::ui::runtime::env::Label {
    match custom {
        Some(color) => color.hex().into(),
        None => crate::i18n::I18N.t(crate::i18n::lang(), &labels.name(label)).to_owned().into(),
    }
}

/// The name of `label` in a right-click Label menu (Project panel items, Timeline clips; #786): a name the user typed
/// is shown as typed, even when it is a word the catalog translates; a name FilmCraft ships (the built-in one, or one
/// from a built-in preset) is translated (#5569); a preset's name counts only while that preset is selected.
pub(crate) fn menu_name(labels: &LabelPrefs, label: Label) -> String {
    let name = labels.name(label);
    if labels.is_shipped_name(label) { crate::i18n::I18N.t(crate::i18n::lang(), &name).to_owned() } else { name }
}
