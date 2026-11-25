//! Volume and automation lines of the Timeline (tl.A6).

use craft::timeline::ValueLineInfo;
use egui::{Rect, Ui};
use filmcraft_project::{ItemId, TrackId};

use crate::FilmcraftApp;

/// The owned data of one line; the model lends it as a [`ValueLineInfo`].
#[allow(dead_code)] // P3(timeline-w13): tl.A6
pub(crate) struct LineData {
    /// The line's points.
    pub points: Vec<(f64, f64)>,
    /// The line's keys.
    pub keys: Vec<f64>,
    /// The line's name.
    pub name: String,
    /// The line's key.
    pub key: String,
}

impl LineData {
    /// The borrowed info of this line.
    #[allow(dead_code)] // P3(timeline-w13): tl.A6
    pub(crate) fn info(&self) -> ValueLineInfo<'_> {
        todo!("tl.A6")
    }
}

/// The volume line of a clip.
#[allow(dead_code)] // P3(timeline-w13): tl.A6
pub(crate) fn clip_line(app: &FilmcraftApp, item: ItemId) -> Option<LineData> {
    let _ = (app, item);
    todo!("tl.A6")
}

/// The automation line of a track.
#[allow(dead_code)] // P3(timeline-w13): tl.A6
pub(crate) fn track_line(app: &FilmcraftApp, track: TrackId) -> Option<LineData> {
    let _ = (app, track);
    todo!("tl.A6")
}

/// The menu of the `keyframes` track action.
#[allow(dead_code)] // P3(timeline-w13): tl.A6
pub(crate) fn header_menu(app: &mut FilmcraftApp, ui: &mut Ui, track: TrackId, anchor: Rect) {
    let _ = (app, ui, track, anchor);
    todo!("tl.A6")
}
