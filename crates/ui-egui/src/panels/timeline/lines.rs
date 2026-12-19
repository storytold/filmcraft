//! Volume and automation lines of the Timeline.

use craft::timeline::{ValueKey, ValueLineInfo};
use filmcraft_project::{ClipId, TrackId};
use filmcraft_time::Tick;

use crate::FilmcraftApp;
use crate::i18n::{I18N, lang};
use crate::panels::{timeline_automation, timeline_volume};

/// The most points one line is sampled at: a damaged file with thousands of keyframes must not size the line.
const MAX_POINTS: usize = 4096;
/// The most pieces one stretch between two key times is cut into, so the straight segments follow the interpolation.
const MAX_SPLIT: usize = 32;

/// The owned data of one line; the model lends it as a [`ValueLineInfo`].
pub(crate) struct LineData {
    /// The line's points: time and position (0 bottom to 1 top).
    pub points: Vec<(Tick, f32)>,
    /// The line's keys.
    pub keys: Vec<ValueKey>,
    /// The line's accessible name, when it has one.
    pub name: Option<String>,
    /// The line's level in words ("-6.0 dB"), which a screen reader reads in place of its 0 to 1 position, while it
    /// stands at one level.
    pub text: Option<String>,
    /// The line's automation key.
    pub key: String,
}

impl LineData {
    /// Carries the line of a clip that starts at `from.0` for `from.1` to where a gesture shows it: at `to.0` for `to.1`.
    fn carry(&mut self, from: (Tick, Tick), to: (Tick, Tick)) {
        if from == to {
            return;
        }
        // i128 so a damaged file's extreme times cannot overflow
        let (length, shown) = (i128::from(from.1.0).max(1), i128::from(to.1.0));
        let carried = |t: Tick| {
            let at = i128::from(to.0.0) + (i128::from(t.0) - i128::from(from.0.0)) * shown / length;
            Tick(at.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64)
        };
        for (t, _) in &mut self.points {
            *t = carried(*t);
        }
        for key in &mut self.keys {
            key.at = carried(key.at);
        }
    }

    /// The borrowed info of this line.
    pub(crate) fn info(&self) -> ValueLineInfo<'_> {
        let info = ValueLineInfo::new(&self.points, &self.keys, &self.key);
        let info = match &self.name {
            Some(name) => info.name(name),
            None => info,
        };
        match &self.text {
            Some(text) => info.text(text),
            None => info,
        }
    }
}

/// Points over `anchors` (any order, repeats allowed): each anchor time, and between two anchors up to
/// [`MAX_SPLIT`] more, with `at` the position at each, so the framework's straight segments follow a curve that
/// bends between keys. The points are in time order and their count is bounded.
pub(in crate::panels) fn sampled(mut anchors: Vec<Tick>, mut at: impl FnMut(Tick) -> f32) -> Vec<(Tick, f32)> {
    anchors.sort_unstable();
    anchors.dedup();
    let per = (MAX_POINTS / anchors.len().max(1)).clamp(1, MAX_SPLIT);
    let mut points = Vec::with_capacity(anchors.len().saturating_mul(per).min(MAX_POINTS.max(anchors.len())) + 1);
    for pair in anchors.windows(2) {
        let (from, to) = (i128::from(pair[0].0), i128::from(pair[1].0));
        for i in 0..per {
            // i128 so a span of damaged extreme times cannot overflow
            let t = Tick((from + (to - from) * i as i128 / per as i128) as i64);
            points.push((t, at(t)));
        }
    }
    if let Some(&last) = anchors.last() {
        points.push((last, at(last)));
    }
    points
}

/// The volume line of clip `clip`: the previewed clip where a running gesture shows it, else the clip of the active
/// sequence. A clip without a Volume effect has no line.
pub(crate) fn clip_line(app: &FilmcraftApp, clip: ClipId) -> Option<LineData> {
    let it = match app.tl.preview.item(clip) {
        Some(it) => it,
        None => app.session.active_sequence()?.find_item(clip)?.1,
    };
    volume_line(app, clip, it)
}

/// The timeline already has the source item. Searching the sequence again for
/// every audio item makes a pass quadratic. A live trim still takes priority.
pub(super) fn item_line(app: &FilmcraftApp, item: &filmcraft_project::TrackItem) -> Option<LineData> {
    volume_line(app, item.id, app.tl.preview.item(item.id).unwrap_or(item))
}

fn volume_line(app: &FilmcraftApp, clip: ClipId, it: &filmcraft_project::TrackItem) -> Option<LineData> {
    let mut line = timeline_volume::clip_line(it)?;
    let preview = &app.tl.preview;
    if !preview.copying()
        && let Some((start, duration, _)) = preview.span(clip)
    {
        line.carry((it.start, it.duration), (start, duration));
    }
    line.name = Some(I18N.t(lang(), "Volume").to_owned());
    Some(line)
}

/// The automation line of audio track `track`: the lane its header's keyframes menu chose, `None` while the track
/// shows clip keyframes.
pub(crate) fn track_line(app: &FilmcraftApp, track: TrackId) -> Option<LineData> {
    let seq = app.session.active_sequence()?;
    let lane = app.ui.timeline.track_lanes.get(&track.0)?;
    let tr = seq.audio_tracks.iter().find(|t| t.id == track)?;
    let label = super::model::track_label(seq, track)?;
    timeline_automation::track_line(tr, lane, &label, seq.duration())
}
