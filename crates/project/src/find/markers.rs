//! Project-wide marker search: the markers of every sequence, every media item and every clip on
//! a timeline that match a text, a colour and a kind.
//!
//! Each hit names its owner ([`MarkerOwner`]), so a caller can open that sequence or source and
//! put the playhead on the marker. The engine's `markers.find`, `markers.goTo` and the Markers
//! scope of Edit ▸ Find are built on [`MarkerQuery::find`].

use crate::{ClipId, HexColor, ItemId, ItemKind, Label, Marker, MarkerKind, Project, TrackItem};

/// Which marker text a [`MarkerQuery`] searches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MarkerField {
    /// The name or the comment.
    #[default]
    All,
    Name,
    Comment,
}

impl MarkerField {
    pub const ALL: [MarkerField; 3] = [MarkerField::All, MarkerField::Name, MarkerField::Comment];

    /// The id used by commands: `all`, `name` or `comment`.
    pub fn name(self) -> &'static str {
        match self {
            MarkerField::All => "all",
            MarkerField::Name => "name",
            MarkerField::Comment => "comment",
        }
    }

    pub fn from_name(s: &str) -> Option<MarkerField> {
        MarkerField::ALL.into_iter().find(|f| f.name().eq_ignore_ascii_case(s))
    }
}

/// A marker colour to match: a preset matches markers of that preset without a custom colour, and
/// a custom colour matches markers with exactly that colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkerColor {
    Preset(Label),
    Custom(HexColor),
}

impl MarkerColor {
    pub fn matches(self, m: &Marker) -> bool {
        match self {
            MarkerColor::Preset(label) => m.custom_color.is_none() && m.color.as_marker() == label.as_marker(),
            MarkerColor::Custom(hex) => m.custom_color == Some(hex),
        }
    }
}

/// What owns a marker.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MarkerOwner {
    /// A sequence marker (on the Timeline ruler); its time is sequence time.
    Sequence(ItemId),
    /// A clip marker of a media item (shown in the Source monitor); its time is media time.
    Media(ItemId),
    /// A marker of one clip on a timeline; its time is the clip's media time.
    Clip { sequence: ItemId, clip: ClipId },
}

/// One marker found by [`MarkerQuery::find`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MarkerHit<'a> {
    pub owner: MarkerOwner,
    pub marker: &'a Marker,
    /// The timeline clip that holds the marker, for a [`MarkerOwner::Clip`] hit; the search has it
    /// in hand, so a caller need not look the clip up again.
    pub clip: Option<&'a TrackItem>,
}

/// A marker search. Every filter that is set must match; an empty text matches every marker, so
/// a query with no filters lists all the markers of the project.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MarkerQuery {
    /// Text the searched field contains.
    pub text: String,
    pub field: MarkerField,
    pub case_sensitive: bool,
    pub color: Option<MarkerColor>,
    pub kind: Option<MarkerKind>,
}

impl MarkerQuery {
    /// Does the marker match every filter?
    pub fn matches(&self, m: &Marker) -> bool {
        if self.color.is_some_and(|c| !c.matches(m)) || self.kind.is_some_and(|k| m.kind != k) {
            return false;
        }
        if self.text.is_empty() {
            return true;
        }
        let contains = |hay: &str| if self.case_sensitive { hay.contains(&self.text) } else { hay.to_lowercase().contains(&self.text.to_lowercase()) };
        match self.field {
            MarkerField::All => contains(&m.name) || contains(&m.comment),
            MarkerField::Name => contains(&m.name),
            MarkerField::Comment => contains(&m.comment),
        }
    }

    /// The matching markers of the project, in Project panel order (bins depth-first, then items
    /// in no bin). A sequence lists its own markers first, then those of its clips, track by
    /// track (video tracks, then audio tracks). Subclips show the markers of their media, which
    /// are listed once, under the media item.
    pub fn find<'a>(&self, p: &'a Project) -> Vec<MarkerHit<'a>> {
        marker_lists(p)
            .flat_map(|(owner, clip, markers)| markers.iter().filter(|m| self.matches(m)).map(move |marker| MarkerHit { owner, marker, clip }))
            .collect()
    }
}

/// Every list of markers in the project with its owner (and the timeline clip, for a clip's), in
/// the order of [`MarkerQuery::find`].
fn marker_lists(p: &Project) -> impl Iterator<Item = (MarkerOwner, Option<&TrackItem>, &[Marker])> {
    super::panel_order(p).into_iter().filter_map(|id| p.item(id).map(|item| (id, item))).flat_map(|(id, item)| {
        let lists: Vec<(MarkerOwner, Option<&TrackItem>, &[Marker])> = match &item.kind {
            ItemKind::Sequence(q) => std::iter::once((MarkerOwner::Sequence(id), None, q.markers.as_slice()))
                .chain(q.all_tracks().flat_map(|t| &t.items).map(|c| (MarkerOwner::Clip { sequence: id, clip: c.id }, Some(c), c.markers.as_slice())))
                .collect(),
            ItemKind::Media(m) => vec![(MarkerOwner::Media(id), None, m.markers.as_slice())],
            _ => Vec::new(),
        };
        lists
    })
}

/// The distinct custom colours markers use, in the order of [`MarkerQuery::find`], leaving out
/// those in `skip` (a palette already offered) and stopping at `limit`.
pub fn custom_colors(p: &Project, skip: &[HexColor], limit: usize) -> Vec<HexColor> {
    let mut out = Vec::new();
    for c in marker_lists(p).flat_map(|(_, _, markers)| markers.iter().filter_map(|m| m.custom_color)) {
        if out.len() >= limit {
            break;
        }
        if !skip.contains(&c) && !out.contains(&c) {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MarkerId, SequenceSettings};
    use filmcraft_time::Tick;

    fn marker(id: u64, color: [u8; 3]) -> Marker {
        Marker {
            url: String::new(),
            author: String::new(),
            custom_color: Some(HexColor(color)),
            id: MarkerId(id),
            start: Tick::ZERO,
            duration: Tick::ZERO,
            name: String::new(),
            comment: String::new(),
            kind: MarkerKind::Comment,
            color: Label::Green,
        }
    }

    #[test]
    fn custom_colors_come_from_every_sequence_skip_the_palette_and_stop_at_the_limit() {
        let mut p = Project::new("Colours");
        let a = p.new_sequence("A", SequenceSettings::default(), 1, 1, None);
        let b = p.new_sequence("B", SequenceSettings::default(), 1, 1, None);
        p.sequence_mut(a).unwrap().markers = (0..3).map(|i| marker(i, [i as u8, 0, 0])).collect();
        p.sequence_mut(b).unwrap().markers = vec![marker(10, [0, 0, 0]), marker(11, [9, 9, 9])];
        let all = custom_colors(&p, &[], usize::MAX);
        assert!(all.contains(&HexColor([9, 9, 9])), "a colour used only in another sequence is offered");
        assert_eq!(all.len(), 4, "each colour once");
        let palette = [HexColor([1, 0, 0])];
        assert!(!custom_colors(&p, &palette, usize::MAX).contains(&palette[0]), "the palette is not repeated");
        assert_eq!(custom_colors(&p, &palette, 2).len(), 2, "the list has its own limit");
    }

    #[test]
    fn a_marker_colour_finds_the_markers_that_show_in_it() {
        let stored = |label: Label| Marker { custom_color: None, color: label, ..marker(1, [0; 3]) };
        assert!(MarkerColor::Preset(Label::Green).matches(&stored(Label::Forest)), "an older Forest marker shows, and is found, as Green");
        assert!(MarkerColor::Preset(Label::Forest).matches(&stored(Label::Green)), "either name of the colour finds it");
        assert!(!MarkerColor::Preset(Label::Rose).matches(&stored(Label::Green)));
        assert!(!MarkerColor::Preset(Label::Green).matches(&marker(1, [1, 2, 3])), "a custom colour is not a marker colour");
    }
}
