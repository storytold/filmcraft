use super::{Deserialize, Serialize};

/// Premiere-style label colours (names from the Label menu; values are our own).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Label {
    Violet,
    Iris,
    Caribbean,
    Lavender,
    Cerulean,
    Forest,
    Rose,
    Mango,
    Purple,
    Blue,
    Teal,
    Magenta,
    Tan,
    Green,
    Brown,
    Yellow,
}

impl Label {
    pub const ALL: [Label; 16] = [
        Label::Violet,
        Label::Iris,
        Label::Caribbean,
        Label::Lavender,
        Label::Cerulean,
        Label::Forest,
        Label::Rose,
        Label::Mango,
        Label::Purple,
        Label::Blue,
        Label::Teal,
        Label::Magenta,
        Label::Tan,
        Label::Green,
        Label::Brown,
        Label::Yellow,
    ];
    pub fn name(self) -> &'static str {
        match self {
            Label::Violet => "Violet",
            Label::Iris => "Iris",
            Label::Caribbean => "Caribbean",
            Label::Lavender => "Lavender",
            Label::Cerulean => "Cerulean",
            Label::Forest => "Forest",
            Label::Rose => "Rose",
            Label::Mango => "Mango",
            Label::Purple => "Purple",
            Label::Blue => "Blue",
            Label::Teal => "Teal",
            Label::Magenta => "Magenta",
            Label::Tan => "Tan",
            Label::Green => "Green",
            Label::Brown => "Brown",
            Label::Yellow => "Yellow",
        }
    }
    /// Label colours (Premiere 26 Spectrum defaults, measured; see plan/premiere/02-ui-ux.md §1.5).
    pub fn rgb(self) -> [u8; 3] {
        match self {
            Label::Violet => [0x38, 0x0e, 0xa7],
            Label::Iris => [0x1d, 0x4a, 0x64],
            Label::Caribbean => [0x35, 0x54, 0x18],
            Label::Lavender => [0x6b, 0x1c, 0x82],
            Label::Cerulean => [0x23, 0x53, 0x5a],
            Label::Forest => [0x40, 0x4a, 0x11],
            Label::Rose => [0x80, 0x18, 0x36],
            Label::Mango => [0x80, 0x3f, 0x17],
            Label::Purple => [0x59, 0x0d, 0xb0],
            Label::Blue => [0x19, 0x2d, 0x94],
            Label::Teal => [0x1f, 0x4d, 0x45],
            Label::Magenta => [0x79, 0x1c, 0x56],
            Label::Tan => [0x6c, 0x5b, 0x47],
            Label::Green => [0x29, 0x5c, 0x2d],
            Label::Brown => [0x58, 0x3d, 0x14],
            Label::Yellow => [0x6e, 0x66, 0x28],
        }
    }
    /// The eight marker colours, in menu order: Red, Orange, Yellow, Green, Cyan, Blue, Purple, Pink. A marker stores
    /// a label (the project file is unchanged); these eight are the ones a marker is given, and every other label shows
    /// as one of them ([`Label::as_marker`]). Marker colours are their own, not the clip labels' of Settings › Labels.
    pub const MARKERS: [Label; 8] = [Label::Rose, Label::Mango, Label::Yellow, Label::Green, Label::Teal, Label::Blue, Label::Violet, Label::Magenta];

    /// The marker colour a marker stored with this label shows as: itself for the eight of [`Label::MARKERS`], the
    /// nearest of them for the others (an older project's markers).
    pub fn as_marker(self) -> Label {
        match self {
            Label::Rose | Label::Brown => Label::Rose,
            Label::Mango | Label::Tan => Label::Mango,
            Label::Yellow => Label::Yellow,
            Label::Green | Label::Caribbean | Label::Forest => Label::Green,
            Label::Teal | Label::Cerulean | Label::Iris => Label::Teal,
            Label::Blue => Label::Blue,
            Label::Violet | Label::Purple | Label::Lavender => Label::Violet,
            Label::Magenta => Label::Magenta,
        }
    }

    /// The plain name of the marker colour this label shows as (`Green`, `Cyan`, …), an English key for translation.
    pub fn marker_name(self) -> &'static str {
        match self.as_marker() {
            Label::Rose => "Red",
            Label::Mango => "Orange",
            Label::Yellow => "Yellow",
            Label::Teal => "Cyan",
            Label::Blue => "Blue",
            Label::Violet => "Purple",
            Label::Magenta => "Pink",
            _ => "Green",
        }
    }

    /// The colour of the marker colour this label shows as, bright enough to stand out on a dark ruler.
    pub fn marker_rgb(self) -> [u8; 3] {
        match self.as_marker() {
            Label::Rose => [0xfe, 0x6c, 0x66],
            Label::Mango => [0xfb, 0x83, 0x04],
            Label::Yellow => [0xf0, 0xd5, 0x07],
            Label::Teal => [0x00, 0xd4, 0xe6],
            Label::Blue => [0x58, 0x9b, 0xfd],
            Label::Violet => [0xb3, 0x85, 0xfb],
            Label::Magenta => [0xfe, 0x5e, 0xc3],
            _ => [0x3d, 0xdc, 0x5a],
        }
    }

    /// [`Label::marker_rgb`] for a light theme: the same hues, deep enough to stand out on a light ruler.
    pub fn marker_rgb_light(self) -> [u8; 3] {
        match self.as_marker() {
            Label::Rose => [0xb6, 0x31, 0x32],
            Label::Mango => [0x9c, 0x53, 0x00],
            Label::Yellow => [0x77, 0x6a, 0x0a],
            Label::Teal => [0x00, 0x77, 0x85],
            Label::Blue => [0x1c, 0x65, 0xc8],
            Label::Violet => [0x80, 0x48, 0xb6],
            Label::Magenta => [0xab, 0x32, 0x76],
            _ => [0x09, 0x7f, 0x23],
        }
    }
    /// Alternate user-facing color names resolve to presets, not additional swatches.
    pub const COLOR_ALIASES: [(&'static str, Label); 4] = [("Red", Label::Rose), ("Orange", Label::Mango), ("Cyan", Label::Teal), ("Pink", Label::Magenta)];
    pub fn from_color_name(name: &str) -> Option<Label> {
        Self::from_name(name).or_else(|| Self::COLOR_ALIASES.iter().find(|(alias, _)| alias.eq_ignore_ascii_case(name)).map(|(_, label)| *label))
    }
    pub fn from_name(s: &str) -> Option<Label> {
        Self::ALL.iter().copied().find(|l| l.name().eq_ignore_ascii_case(s))
    }
}

#[cfg(test)]
mod tests {
    use super::Label;

    #[test]
    fn every_label_shows_as_one_of_eight_named_marker_colours() {
        assert_eq!(Label::MARKERS.len(), 8);
        for label in Label::ALL {
            assert!(Label::MARKERS.contains(&label.as_marker()), "{label:?} shows as a marker colour");
        }
        for marker in Label::MARKERS {
            assert_eq!(marker.as_marker(), marker, "a marker colour shows as itself");
        }
        let names: Vec<&str> = Label::MARKERS.iter().map(|m| m.marker_name()).collect();
        assert_eq!(names, ["Red", "Orange", "Yellow", "Green", "Cyan", "Blue", "Purple", "Pink"]);
        assert_eq!(Label::Green.marker_name(), "Green", "a new marker (Green) is called Green");
        // the plain names are the colour aliases the parsers already take
        for marker in Label::MARKERS {
            assert_eq!(Label::from_color_name(marker.marker_name()).map(Label::as_marker), Some(marker));
        }
    }

    #[test]
    fn marker_colours_stand_out_on_a_dark_ruler_and_on_a_light_one() {
        // relative luminance: brighter than the dark ruler by far, darker than the light one by far
        let lum = |[r, g, b]: [u8; 3]| {
            let lin = |v: u8| {
                let v = f64::from(v) / 255.0;
                if v <= 0.040_45 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
            };
            0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
        };
        let contrast = |a: f64, b: f64| (a.max(b) + 0.05) / (a.min(b) + 0.05);
        let (dark, light) = (lum([0x1d; 3]), lum([0xe8; 3]));
        for marker in Label::MARKERS {
            assert!(contrast(lum(marker.marker_rgb()), dark) >= 4.5, "{marker:?} on a dark ruler");
            assert!(contrast(lum(marker.marker_rgb_light()), light) >= 3.0, "{marker:?} on a light ruler");
            assert!(lum(marker.marker_rgb()) > lum(marker.rgb()), "{marker:?} is brighter than its clip label");
        }
    }
}
