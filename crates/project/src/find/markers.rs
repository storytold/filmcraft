//! Project-wide marker search: the markers of every sequence, every media item and every clip on
//! a timeline that match a text, a colour and a kind.
//!
//! Each hit names its owner ([`MarkerOwner`]), so a caller can open that sequence or source and
//! put the playhead on the marker. The engine's `markers.find`, `markers.goTo` and the Markers
//! scope of Edit ▸ Find are built on [`MarkerQuery::find`].

use crate::{ClipId, HexColor, ItemId, ItemKind, Label, Marker, MarkerKind, Project};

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
            MarkerColor::Preset(label) => m.custom_color.is_none() && m.color == label,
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
        let mut out = Vec::new();
        for id in super::panel_order(p) {
            let Some(item) = p.item(id) else { continue };
            match &item.kind {
                ItemKind::Sequence(q) => {
                    self.push(&mut out, MarkerOwner::Sequence(id), &q.markers);
                    for track in q.all_tracks() {
                        for clip in &track.items {
                            self.push(&mut out, MarkerOwner::Clip { sequence: id, clip: clip.id }, &clip.markers);
                        }
                    }
                }
                ItemKind::Media(m) => self.push(&mut out, MarkerOwner::Media(id), &m.markers),
                _ => {}
            }
        }
        out
    }

    fn push<'a>(&self, out: &mut Vec<MarkerHit<'a>>, owner: MarkerOwner, markers: &'a [Marker]) {
        out.extend(markers.iter().filter(|m| self.matches(m)).map(|marker| MarkerHit { owner, marker }));
    }
}
