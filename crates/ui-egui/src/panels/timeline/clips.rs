//! The clip content painter of the Timeline: thumbnails, waveforms, the fx badge, media-end triangles, the
//! through-edit mark, the empty end of a nest and the duplicate frame stripes, over the fill and name the clip lane draws.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use craft::host::queue::Priority;
use craft::theme::TypeRole;
use craft::timeline::ClipInfo;
use craft::timeline::ui::{ClipFace, eased_thumbnail_tiles};
use craft::ui::primitives::{ContentPainterCx, HAlign, TextRun};
use egui::{Color32, Rect, Shape, Stroke, pos2, vec2};
use filmcraft_engine::sequence_tools::{DuplicateFrames, duplicate_frames};
use filmcraft_project::{ClipId, ItemId, TrackItem, TrackKind};
use filmcraft_time::{Tick, TimeRange};

use super::waveforms::{self, Lane, Repaint};
use crate::FilmcraftApp;

/// The colours of the duplicate frame stripes, one per master clip with duplicate frames, in the order the clips appear
/// in the sequence. They mark groups of data, as the label colours do, so they are an app palette and no theme role;
/// the values are production's `draw_clip` table.
const DUPLICATE_FRAME_COLORS: [Color32; filmcraft_engine::sequence_tools::DUPLICATE_FRAME_COLORS] = [
    Color32::from_rgb(0xe8, 0x4a, 0x4a),
    Color32::from_rgb(0x3d, 0x9b, 0xe9),
    Color32::from_rgb(0x4c, 0xc2, 0x5a),
    Color32::from_rgb(0xf2, 0xc2, 0x2e),
    Color32::from_rgb(0xb0, 0x5c, 0xe0),
    Color32::from_rgb(0xf0, 0x8a, 0x2c),
    Color32::from_rgb(0x2c, 0xd4, 0xc8),
    Color32::from_rgb(0xec, 0x5e, 0xb0),
    Color32::from_rgb(0x9a, 0xcd, 0x32),
    Color32::from_rgb(0xf5, 0xf5, 0xf5),
];

/// (session revision, sequence, project address): what a set of duplicate frame markers was worked out for.
pub(super) type DuplicatesKey = (u64, ItemId, usize);

/// The duplicate frame markers of every clip of one sequence.
pub(super) type DuplicateMarkers = Arc<HashMap<ClipId, DuplicateFrames>>;

/// How wide, in points, a frame picture is asked for: a timeline tile is a small picture.
const THUMBNAIL_WIDTH: u32 = 160;

/// A thumbnail tile's picture: (item, media time, width asked for).
type ThumbKey = (ItemId, Tick, u32);

/// The video frames the clip painter wants. The painter only has `&FilmcraftApp` and uploading a picture takes
/// the app mutably, so the painter lists the tiles it wants and [`pump`] uploads them with `&mut app` before the next
/// pass is shown; the painter draws what an earlier pump uploaded.
#[derive(Default)]
pub struct ThumbWants {
    viewport: Option<(Tick, f64, f32, f32)>,
    wanted: RefCell<Vec<ThumbKey>>,
    seen: RefCell<std::collections::HashSet<ThumbKey>>,
    /// What the last pump found for each tile wanted before it: the texture, or `None` while the frame is decoded
    /// (the frame server repaints when it arrives).
    shown: HashMap<ThumbKey, Option<egui::TextureId>>,
}

impl ThumbWants {
    /// Drops the wants and the textures found; ids repeat across projects.
    pub(crate) fn clear(&mut self) {
        *self = ThumbWants::default();
    }

    /// Move the existing head tile with the edge. Asking for each intermediate source frame
    /// would compete with interactive playback. After release the ordinary path requests the
    /// committed frame. Never hold a picture across a change of source or camera.
    fn trim_head(&self, ctx: &egui::Context, key: ThumbKey, original: ThumbKey) -> Option<egui::TextureId> {
        self.want(ctx, if key.0 == original.0 { original } else { key })
    }

    /// Notes that this pass shows tile `key`, and gives its texture once a pump has uploaded it. A tile no pump has
    /// seen yet asks for another pass, so the pump can fetch it.
    fn want(&self, ctx: &egui::Context, key: ThumbKey) -> Option<egui::TextureId> {
        if self.seen.borrow_mut().insert(key) {
            self.wanted.borrow_mut().push(key);
        }
        match self.shown.get(&key) {
            Some(texture) => *texture,
            None => {
                ctx.request_repaint();
                None
            }
        }
    }
}

/// The Duplicate Frame Markers worked out for the Timeline.
#[derive(Default)]
pub struct DuplicateCache {
    /// The newest markers that arrived, with what they were worked out for.
    shown: Option<(DuplicatesKey, DuplicateMarkers)>,
    /// A long sequence takes too long to compare in a frame: the comparison runs here.
    lane: Lane<DuplicatesKey, DuplicateMarkers>,
}

impl DuplicateCache {
    /// Drops the cached markers; a comparison still running finishes into the dropped queue.
    pub(crate) fn clear(&mut self) {
        *self = DuplicateCache::default();
    }

    /// What the markers on show would have to be worked out for now.
    fn wanted_key(app: &FilmcraftApp) -> Option<DuplicatesKey> {
        Some((app.session.revision, app.session.state.active_sequence?, Arc::as_ptr(&app.session.project) as usize))
    }

    /// The markers to paint: none while Show Duplicate Frame Markers is off. After the project changes the last
    /// markers of the same sequence stay on show until the new ones are ready; the comparison is submitted once.
    pub(super) fn markers(&self, app: &FilmcraftApp, ctx: &egui::Context) -> DuplicateMarkers {
        if !app.session.state.show_duplicate_frame_markers {
            return Arc::default();
        }
        let (Some(key), Some(seq)) = (Self::wanted_key(app), app.session.active_sequence()) else { return Arc::default() };
        if let Some((have, markers)) = &self.shown
            && *have == key
        {
            return markers.clone();
        }
        // the pump builds the queue from the host's jobs; until it has, nothing is submitted
        if let Some(queue) = self.lane.existing()
            && !queue.contains(&key)
        {
            let (project, seq) = (app.session.project.clone(), seq.clone());
            let wake = Repaint::of(ctx);
            queue.submit(key, Priority::VISIBLE, move |_| {
                let _wake = wake;
                // a panic in the comparison must not take the app down: it leaves no markers
                let found = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| duplicate_frames(&project, &seq))).unwrap_or_default();
                Arc::new(found.into_iter().map(|d| (d.clip, d)).collect())
            });
        }
        match &self.shown {
            Some(((_, shown_seq, _), markers)) if *shown_seq == key.1 => markers.clone(),
            _ => Arc::default(),
        }
    }

    /// The markers of `clip` on show.
    #[cfg(test)]
    fn of(&self, clip: ClipId) -> Option<&DuplicateFrames> {
        self.shown.as_ref()?.1.get(&clip)
    }
}

/// Takes the finished peak and duplicate jobs, and uploads the frames the painter wanted in the passes since the last
/// pump (each upload marks the texture used, so the least used thumbnails are freed past `MAX_THUMB_TEXTURES`); once
/// per pass before the Timeline is shown. A second pass of a frame takes the wants of the first.
pub(crate) fn pump(app: &mut FilmcraftApp, ctx: &egui::Context) {
    app.tl.waveforms.get_mut().retain(|_, entry| std::mem::take(&mut entry.used));
    waveforms::pump_peaks(app, ctx);
    let view = &app.ui.timeline;
    let viewport = (view.time.start, view.time.points_per_second, view.v_scroll, view.a_scroll);
    let moved = app.tl.thumbs.viewport.replace(viewport).is_some_and(|last| last != viewport);
    if view.show_thumbnails && (moved || app.tl.preview.tip().is_some()) {
        app.frames.defer_thumbnails();
    }
    app.tl.thumbs.seen.get_mut().clear();
    let mut wanted = app.tl.thumbs.wanted.take();
    let mut shown = std::mem::take(&mut app.tl.thumbs.shown);
    shown.clear();
    shown.reserve(wanted.len());
    for key in wanted.drain(..) {
        let texture = app.thumbnail(ctx, key.0, key.1, key.2).map(|(texture, _)| texture);
        shown.insert(key, texture);
    }
    *app.tl.thumbs.wanted.get_mut() = wanted;
    app.tl.thumbs.shown = shown;
    let cache = &mut app.tl.duplicates;
    if let Some(queue) = cache.lane.ready(ctx) {
        // without threads (wasm32) the queue runs nothing by itself: one job a pass
        #[cfg(target_arch = "wasm32")]
        queue.run_inline(1);
        while let Some(done) = queue.try_recv() {
            // a job that finishes after a newer one of the same project leaves the newer markers in place
            let older = cache.shown.as_ref().is_some_and(|(have, _)| have.2 == done.key.2 && have.0 > done.key.0);
            if !older {
                cache.shown = Some((done.key, done.result));
            }
        }
    }
}

/// The clip's own time-to-x map: the clip as shown starts at `left` and spans `width` points.
struct Axis {
    origin: Tick,
    left: f32,
    per_second: f64,
}

impl Axis {
    /// The map of a clip shown over `range` in `body`; `None` for a clip with no length or width.
    fn of(range: TimeRange, body: Rect) -> Option<Axis> {
        let seconds = range.duration.seconds();
        let per_second = f64::from(body.width()) / seconds;
        (seconds > 0.0 && per_second.is_finite() && per_second > 0.0).then_some(Axis { origin: range.start, left: body.min.x, per_second })
    }

    /// The x of timeline time `t`.
    fn x_of(&self, t: Tick) -> f32 {
        self.left + ((t - self.origin).seconds() * self.per_second) as f32
    }
}

/// The x spans of the duplicate frame stripes of one clip: its `ranges` (timeline ranges in order) shown `offset` later,
/// as the clip is while it is dragged, kept inside `body` and `visible` (an x range), and ranges a point or less apart
/// joined into one stripe. A stripe is at least a point wide.
fn stripe_spans(ranges: &[TimeRange], offset: Tick, axis: &Axis, body: Rect, visible: (f32, f32)) -> Vec<(f32, f32)> {
    let (lo, hi) = (body.min.x.max(visible.0), body.max.x.min(visible.1));
    let first = ranges.partition_point(|r| axis.x_of(r.end() + offset) < lo);
    let mut spans: Vec<(f32, f32)> = Vec::new();
    for range in &ranges[first..] {
        let (x0, x1) = (axis.x_of(range.start + offset), axis.x_of(range.end() + offset));
        if x0 > hi {
            break;
        }
        match spans.last_mut() {
            Some(last) if x0 <= last.1 + 1.0 => last.1 = last.1.max(x1),
            _ => spans.push((x0, x1)),
        }
    }
    spans.into_iter().map(|(x0, x1)| (x0.max(lo), x1.max(x0 + 1.0).min(hi))).filter(|(x0, x1)| x1 > x0).collect()
}

/// 45° hatching over `r` (the empty end of a nested sequence clip).
pub(super) fn paint_hatch(p: &egui::Painter, r: Rect) {
    let cp = p.with_clip_rect(r.intersect(p.clip_rect()));
    let step = 4.0;
    let mut x = r.min.x - r.height();
    while x < r.max.x {
        cp.line_segment([pos2(x, r.max.y), pos2(x + r.height(), r.min.y)], Stroke::new(1.0, Color32::from_rgba_unmultiplied(0xd9, 0xd9, 0xd9, 110)));
        x += step;
    }
}

/// The part of a nest clip that runs past the end of its sequence's contents, which is empty: one place for the
/// painter's hatch and the model's `.empty` node.
pub(super) fn empty_end(app: &FilmcraftApp, it: &TrackItem) -> Option<TimeRange> {
    app.session.project.nest_overhang(it)
}

/// The picture a tile of clip `it` shows: a multi-camera clip shows its angle's clip, as (item, media time).
fn tile_frame(app: &FilmcraftApp, it: &TrackItem, rate: filmcraft_time::FrameRate, offset: Tick) -> (ItemId, Tick) {
    let at = rate.snap(it.source_time_at(it.start + offset));
    app.session
        .project
        .sequence(it.item)
        .and_then(|q| {
            let ti = q.angle_video_track_index(it.multicam_angle(q)?)?;
            let inner = q.video_tracks.get(ti)?.item_at(at)?;
            Some((inner.item, inner.source_time_at(at)))
        })
        .unwrap_or((it.item, at))
}

// An In trim changes the duration and moves the media at the clip's start by the trimmed media,
// also where the start stays (a Ripple In; a reversed clip keeps source_in too). A move and a slip
// preserve duration, and an Out trim keeps the media at the start up to one tick of rounding (a
// reversed clip with a changed speed).
fn leading_trim_tile(it: &TrackItem, stored: &TrackItem, offset: Tick) -> bool {
    let media_moved = it.source_time_at(it.start) - stored.source_time_at(stored.start);
    offset == Tick::ZERO && it.duration != stored.duration && Tick(media_moved.0.saturating_abs()) > Tick(1)
}

/// How far to shift a clip's duplicate frame ranges, which are timeline ranges of the `stored` clip, to draw them on
/// the previewed item `it`, shown from `shown_start`. A move takes the media along with the start. A Ripple In keeps
/// the start and moves the media under it by the change of length.
fn stripe_offset(it: &TrackItem, stored: &TrackItem, shown_start: Tick) -> Tick {
    let under_the_start = if it.start == stored.start && leading_trim_tile(it, stored, Tick::ZERO) { it.duration - stored.duration } else { Tick::ZERO };
    shown_start - it.start + under_the_start
}

/// Video thumbnails under the name band: the head frame, head and tail, or frames side by side across the clip (Show
/// Video Thumbnails in the wrench menu).
fn thumbnails(
    app: &FilmcraftApp,
    cx: &ContentPainterCx<'_>,
    face: &ClipFace,
    it: &TrackItem,
    stored: &TrackItem,
    rate: filmcraft_time::FrameRate,
    visible: Rect,
) {
    let body = face.picture;
    let th = Rect::from_min_max(pos2(body.min.x + 1.0, body.min.y), pos2(body.max.x - 1.0, body.max.y - 1.0));
    if th.width() <= 0.0 || th.height() <= 0.0 {
        return;
    }
    let aspect = app.session.project.item(it.item).and_then(|pi| match &pi.kind {
        filmcraft_project::ItemKind::Media(m) => m.info.video.as_ref().map(|v| v.width as f32 / v.height as f32),
        filmcraft_project::ItemKind::Sequence(s) => Some(s.settings.width as f32 / s.settings.height as f32),
        _ => None,
    });
    let Some(aspect) = aspect.filter(|a| a.is_finite() && *a > 0.0) else { return };
    // While a zoom eases, the tiles laid out at the settled zoom stretch with the clip, so each keeps its frame.
    let view = &app.ui.timeline;
    let tiles = eased_thumbnail_tiles(
        view.thumbnail_mode,
        (th.min.x, th.max.x),
        th.height() * aspect,
        (visible.min.x, visible.max.x),
        it.duration,
        rate.frame_duration(),
        th.width() * (face.settled_width / body.width()),
    );
    cx.clipped(th.intersect(visible), |cx| {
        for (x, w, offset) in tiles {
            let (item, at) = tile_frame(app, it, rate, offset);
            let key = (item, at, THUMBNAIL_WIDTH);
            let texture = if leading_trim_tile(it, stored, offset) {
                let (source, time) = tile_frame(app, stored, rate, Tick::ZERO);
                app.tl.thumbs.trim_head(cx.painter.ctx(), key, (source, time, THUMBNAIL_WIDTH))
            } else {
                app.tl.thumbs.want(cx.painter.ctx(), key)
            };
            if let Some(texture) = texture {
                cx.picture(texture, Rect::from_min_size(pos2(x, th.min.y), vec2(w, th.height())), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), 0.0);
            }
        }
    });
}

/// The ink of a clip's fx badge on the clip's `fill`: the warning hue for standard effects, the name's ink as secondary
/// ink for changed intrinsics, each moved only as far as it needs to hold the text minimum of `contrast` there. A
/// clip's body keeps its label colour in every theme, so the badge starts from the inks drawn on strong fills
/// (`status.warn.solid`, as the lane's trim mark; `text.on_strong`, as the clip's name), not the panel inks a light
/// theme darkens (`status.warn.fg`, `text.muted`), which vanish on the clip (row 1847).
fn fx_badge_ink(tokens: &craft::theme::Tokens, standard: bool, fill: craft::theme::Rgba, contrast: craft::theme::Contrast) -> craft::theme::Rgba {
    use craft::theme::{Opacity, ensure_contrast, over, text_contrast_min};
    let ink = if standard { tokens.color.status.warn.solid } else { over(tokens.color.text.on_strong.faded(Opacity::SECONDARY), fill) };
    ensure_contrast(ink, fill, text_contrast_min(contrast))
}

/// Paints what a clip carries over the fill and name its lane draws: `face` is the lane's split of the body, `visible`
/// the part of the body inside the lane and `info` the clip as the model lists it. The clip is read from the previewed
/// item while a gesture changes it, so a waveform stays on its media.
pub(super) fn paint(app: &FilmcraftApp, cx: &ContentPainterCx<'_>, face: &ClipFace, visible: Rect, info: &ClipInfo<'_>) {
    let Some(seq) = app.session.active_sequence() else { return };
    let id = ClipId(info.id.0);
    // The lane already supplies the track and start. A live trim or move
    // can change either, so verify identity and fall back for such gestures.
    let located = seq.track(filmcraft_project::TrackId(info.track.0)).and_then(|tr| {
        let i = tr.items.partition_point(|it| it.start < info.range.start);
        tr.items.get(i).filter(|it| it.id == id).map(|it| (tr, it))
    });
    let Some((tr, stored)) = located.or_else(|| {
        let (track, it) = seq.find_item(id)?;
        Some((seq.track(track)?, it))
    }) else {
        return;
    };
    let previewed = app.tl.preview.item(id);
    let it = previewed.unwrap_or(stored);
    let body = face.name_band.union(face.picture);
    let w = body.width();
    let rate = seq.settings.frame_rate;
    cx.clipped(visible, |cx| {
        if tr.kind == TrackKind::Video && app.ui.timeline.show_thumbnails && w > 20.0 && it.enabled {
            thumbnails(app, cx, face, it, stored, rate, visible);
        }
        if tr.kind == TrackKind::Audio
            && app.ui.timeline.show_waveforms
            && w > 3.0
            && let Some(peaks) = app.tl.peaks.peaks_for(app, Some(cx.painter.ctx()), it.item, it.audio_stream)
        {
            waveforms::paint(app, cx, face, visible, it, peaks, previewed.is_some());
        }
        let sx = cx.style_cx();
        let tokens = &sx.tokens;
        // fx badge at the end of the name band: the warning tone for standard effects, quieter for changed intrinsics
        if (it.has_standard_effects() || it.has_modified_intrinsics()) && w > 40.0 {
            // The badge stands on the clip's label fill, as the lane paints it.
            let palette = super::label_palette(app).0;
            let fill = palette[usize::from(info.label.unwrap_or_default().0) % palette.len()];
            let tone = fx_badge_ink(tokens, it.has_standard_effects(), fill.into(), sx.contrast());
            let room = Rect::from_min_max(face.name_band.min, pos2(face.name_band.max.x - tokens.space.pad.control, face.name_band.max.y));
            cx.with_draw(|draw| {
                let _ = draw.text(room, &TextRun::new("fx").role(TypeRole::Caption).color(sx.color(tone)).align(HAlign::End));
            });
        }
        // corner triangles where the clip reaches the media's first/last frame (no handles)
        let media_dur = app.session.project.item(it.item).map(|i| i.duration());
        let no_head = it.source_in <= Tick::ZERO;
        let no_tail = media_dur.is_some_and(|d| d.0 > 0 && it.source_out() >= d - rate.frame_duration());
        let tri = tokens.stroke.heavy;
        let white = sx.color(tokens.color.text.on_strong).egui();
        if no_head && w > 12.0 {
            cx.data_shapes([Shape::convex_polygon(vec![body.min, body.min + vec2(tri, 0.0), body.min + vec2(0.0, tri)], white, Stroke::NONE)]);
        }
        if no_tail && w > 12.0 {
            let tr = pos2(body.max.x, body.min.y);
            cx.data_shapes([Shape::convex_polygon(vec![tr, tr + vec2(0.0, tri), tr - vec2(tri, 0.0)], white, Stroke::NONE)]);
        }
        let axis = Axis::of(info.range, body);
        // a nest that runs past the end of its sequence's contents: that part is empty
        if previewed.is_none()
            && let (Some(empty), Some(axis)) = (empty_end(app, it), &axis)
        {
            let er = Rect::from_min_max(pos2(axis.x_of(empty.start), body.min.y), pos2(axis.x_of(empty.end()), body.max.y)).intersect(body);
            if er.width() > 0.0 {
                cx.data_shapes([Shape::rect_filled(er.intersect(visible), 0.0, Color32::from_black_alpha(110))]);
                paint_hatch(&cx.painter, er);
            }
        }
        // Show Duplicate Frame Markers: a stripe along the bottom under each repeated frame, in the colour of the
        // clip's master clip, kept inside the clip while a trim drag shortens it
        if let Some(axis) = &axis
            && let Some(d) = app.tl.duplicates.markers(app, cx.painter.ctx()).get(&it.id)
        {
            let col = DUPLICATE_FRAME_COLORS.get(d.color).or(DUPLICATE_FRAME_COLORS.last()).copied().unwrap_or(Color32::WHITE);
            for (x0, x1) in stripe_spans(&d.ranges, stripe_offset(it, stored, info.range.start), axis, body, (visible.min.x, visible.max.x)) {
                cx.data_shapes([Shape::rect_filled(Rect::from_min_max(pos2(x0, body.max.y - tokens.stroke.heavy), pos2(x1, body.max.y)), 0.0, col)]);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn trim_head_reversed_in_only() {
        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        let seq = session.active_sequence().unwrap();
        let frame = seq.settings.frame_rate.frame_duration();
        let mut stored = seq.video_tracks[0].items[0].clone();
        stored.reverse = true;
        let mut preview = stored.clone();
        filmcraft_edit::move_edge(&mut preview, filmcraft_edit::Edge::In, frame, true);
        assert_eq!(preview.source_in, stored.source_in);
        assert_ne!(preview.source_time_at(preview.start), stored.source_time_at(stored.start));
        assert!(leading_trim_tile(&preview, &stored, Tick::ZERO));
        assert!(!leading_trim_tile(&preview, &stored, frame));
        assert!(!leading_trim_tile(&preview, &preview, Tick::ZERO));
        let mut moved = stored.clone();
        moved.start += frame;
        assert!(!leading_trim_tile(&moved, &stored, Tick::ZERO));
        let mut out = stored.clone();
        filmcraft_edit::move_edge(&mut out, filmcraft_edit::Edge::Out, -frame, true);
        assert!(!leading_trim_tile(&out, &stored, Tick::ZERO));
    }

    #[test]
    fn trim_head_for_a_ripple_in_that_keeps_the_start() {
        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        let seq = session.active_sequence().unwrap();
        let frame = seq.settings.frame_rate.frame_duration();
        let mut stored = seq.video_tracks[0].items[0].clone();
        for reverse in [false, true] {
            stored.reverse = reverse;
            for delta in [frame, -frame] {
                let mut preview = stored.clone();
                filmcraft_edit::move_edge(&mut preview, filmcraft_edit::Edge::In, delta, false);
                assert_eq!(preview.start, stored.start);
                assert!(leading_trim_tile(&preview, &stored, Tick::ZERO), "reverse {reverse}, {delta:?}");
                assert!(!leading_trim_tile(&preview, &stored, frame));
                // the media moves under the kept start, and its duplicate frame stripes go with it
                let marked = stored.start + Tick(frame.0 * 3);
                let drawn = marked + stripe_offset(&preview, &stored, preview.start);
                assert_eq!(preview.source_time_at(drawn), stored.source_time_at(marked), "reverse {reverse}, {delta:?}");
                // a regular trim takes the start along and leaves the media where it was
                let mut regular = stored.clone();
                filmcraft_edit::move_edge(&mut regular, filmcraft_edit::Edge::In, delta, true);
                assert_eq!(stripe_offset(&regular, &stored, regular.start), Tick::ZERO);
            }
            let mut out = stored.clone();
            filmcraft_edit::move_edge(&mut out, filmcraft_edit::Edge::Out, -frame, false);
            assert!(!leading_trim_tile(&out, &stored, Tick::ZERO), "reverse {reverse}");
            assert_eq!(stripe_offset(&out, &stored, out.start), Tick::ZERO, "reverse {reverse}");
            // a move shows the stored item at another start
            assert_eq!(stripe_offset(&stored, &stored, stored.start + frame), frame);
        }
    }

    #[test]
    fn trim_out_of_a_reversed_clip_with_a_changed_speed_keeps_the_head() {
        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        let seq = session.active_sequence().unwrap();
        let frame = seq.settings.frame_rate.frame_duration();
        let mut stored = seq.video_tracks[0].items[0].clone();
        stored.reverse = true;
        stored.speed = 150.0 / 113.0;
        filmcraft_edit::move_edge(&mut stored, filmcraft_edit::Edge::Out, Tick(-frame.0 * 10), false);
        let mut rounded = 0;
        for frames in 1..=30 {
            let mut out = stored.clone();
            filmcraft_edit::move_edge(&mut out, filmcraft_edit::Edge::Out, Tick(-frame.0 * frames), false);
            rounded += usize::from(out.source_time_at(out.start) != stored.source_time_at(stored.start));
            assert_eq!(stripe_offset(&out, &stored, out.start), Tick::ZERO, "{frames} frames");
            assert!(!leading_trim_tile(&out, &stored, Tick::ZERO), "{frames} frames");
        }
        assert!(rounded > 0, "no trim moved the media at the start by rounding");
        // a Ripple In of the same clip still holds the head tile and shifts the stripes
        let mut preview = stored.clone();
        filmcraft_edit::move_edge(&mut preview, filmcraft_edit::Edge::In, frame, false);
        assert!(leading_trim_tile(&preview, &stored, Tick::ZERO));
        assert_eq!(stripe_offset(&preview, &stored, preview.start), preview.duration - stored.duration);
    }

    #[test]
    fn trim_head_requests_only_the_original_until_release() {
        let ctx = egui::Context::default();
        let mut thumbs = ThumbWants::default();
        let old = (ItemId(1), Tick::ZERO, THUMBNAIL_WIDTH);
        let picture = egui::TextureId::Managed(1);
        thumbs.shown.insert(old, Some(picture));
        for frame in 1..=120 {
            let key = (ItemId(1), Tick(frame), THUMBNAIL_WIDTH);
            // Repeated requests in one pass share a tile. The next pass must request it again.
            for _ in 0..2 {
                assert_eq!(thumbs.trim_head(&ctx, key, old), Some(picture));
            }
            assert_eq!(thumbs.wanted.take(), vec![old]);
            thumbs.seen.get_mut().clear(); // Mirror pump at the pass boundary.
        }
        let committed = (ItemId(1), Tick(120), THUMBNAIL_WIDTH);
        assert_eq!(thumbs.want(&ctx, committed), None);
        assert_eq!(thumbs.wanted.take(), vec![committed]);
        let other = (ItemId(2), Tick(1), THUMBNAIL_WIDTH);
        assert_eq!(thumbs.trim_head(&ctx, other, old), None);
        assert_eq!(thumbs.wanted.take(), vec![other]);
        thumbs.clear();
        assert_eq!(thumbs.trim_head(&ctx, committed, old), None);
    }

    use super::*;
    use filmcraft_project::Sequence;
    use filmcraft_time::TICKS_PER_SECOND;
    use serde_json::json;

    fn second(n: i64) -> Tick {
        Tick(n * TICKS_PER_SECOND)
    }

    /// A clip of `len` seconds shown from x 100 at 10 points a second.
    fn shown(start: i64, len: i64) -> (Axis, Rect) {
        let body = Rect::from_min_max(pos2(100.0, 0.0), pos2(100.0 + 10.0 * len as f32, 30.0));
        (Axis::of(TimeRange::new(second(start), second(len)), body).expect("a clip with length"), body)
    }

    #[test]
    fn duplicate_stripes_follow_a_trimmed_clip_and_stay_inside_it() {
        // a clip placed at 10 s whose repeated frames run 10..14 s and 16..20 s; its Out edge is dragged in to 15 s
        let ranges = [TimeRange::new(second(10), second(4)), TimeRange::new(second(16), second(4))];
        let (axis, body) = shown(10, 5);
        let all = (f32::MIN, f32::MAX);
        let spans = stripe_spans(&ranges, Tick::ZERO, &axis, body, all);
        assert!(!spans.is_empty());
        assert!(spans.iter().all(|&(x0, x1)| x0 >= body.min.x && x1 <= body.max.x), "inside the trimmed clip: {spans:?}");
        assert_eq!(spans.len(), 1, "the range past the trimmed Out edge is not drawn");
        // a view that starts mid-clip lists only the stripes in view
        let (axis, body) = shown(10, 10);
        let in_view = stripe_spans(&ranges, Tick::ZERO, &axis, body, (body.min.x + 5.0 * 10.0, body.max.x));
        assert_eq!(in_view.len(), 1, "the stripe that ended before the view is dropped");
        assert!(in_view[0].0 >= body.min.x + 50.0, "and the other starts at the view: {in_view:?}");
        // zoomed out until single frames are under a point apart, they are one stripe
        let frames: Vec<TimeRange> = (0..100).map(|i| TimeRange::new(Tick(i * 2 * TICKS_PER_SECOND / 24), Tick(TICKS_PER_SECOND / 24))).collect();
        let body = Rect::from_min_max(pos2(0.0, 0.0), pos2(20.0, 30.0));
        let axis = Axis::of(TimeRange::new(Tick::ZERO, Tick(8 * TICKS_PER_SECOND)), body).expect("a clip with length");
        assert_eq!(stripe_spans(&frames, Tick::ZERO, &axis, body, all).len(), 1, "single frames merge at the least zoom");
    }

    #[test]
    fn duplicate_stripes_exist_for_repeated_clips_only_while_shown_and_follow_edits() {
        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        let ctx = egui::Context::default();
        // jobs run as they are submitted, so a pass's comparison has finished before the next pump
        craft::host::Host::builder(craft::host::AppInfo { id: "filmcraft", name: "FilmCraft", version: "0" })
            .jobs(Arc::new(craft::host::InlineJobs))
            .install(&ctx);
        let (first, item, start, source_in, duration) = {
            let (_, it) = session.active_sequence().and_then(|q| q.video_tracks.first()).and_then(|t| t.items.first().map(|i| (t.id, i))).expect("a V1 clip");
            (it.id, it.item.0, it.start.0, it.source_in.0, it.duration.0)
        };
        session
            .execute("timeline.place", json!({"item": item, "track": "V2", "time": start, "sourceIn": source_in, "duration": duration, "audio": false}))
            .unwrap();
        let mut app = FilmcraftApp::new(session, &egui::Context::default());
        let clips = |app: &FilmcraftApp| -> Vec<ClipId> {
            let q: &Sequence = app.session.active_sequence().unwrap();
            q.video_tracks.iter().flat_map(|t| &t.items).filter(|i| i.item.0 == item && i.start.0 == start).map(|i| i.id).collect()
        };
        // one pass as the host runs it: the pump, the painter asking, and the next pass's pump taking the result
        let settle = |app: &mut FilmcraftApp| {
            pump(app, &ctx);
            app.tl.duplicates.markers(app, &ctx);
            pump(app, &ctx);
            assert!(app.tl.duplicates.lane.idle(), "the comparison ran and its result was taken");
            assert_eq!(app.tl.duplicates.shown.as_ref().map(|s| s.0), DuplicateCache::wanted_key(app), "the markers on show are the project's now");
        };
        assert_eq!(clips(&app).len(), 2, "the clip is placed twice");
        app.session.state.show_duplicate_frame_markers = false;
        pump(&mut app, &ctx);
        app.tl.duplicates.markers(&app, &ctx);
        assert!(app.tl.duplicates.lane.idle(), "no job is submitted while the markers are off");
        app.session.state.show_duplicate_frame_markers = true;
        settle(&mut app);
        let both = clips(&app);
        assert!(both.iter().all(|c| app.tl.duplicates.of(*c).is_some()), "both copies of the repeated clip are marked");
        app.session.execute("edit.undo", json!({})).unwrap();
        settle(&mut app);
        assert_eq!(clips(&app), vec![first]);
        assert!(app.tl.duplicates.of(first).is_none(), "a clip that no longer repeats has no stripes");
        assert!(both.iter().filter(|c| **c != first).all(|c| app.tl.duplicates.of(*c).is_none()), "the removed copy has none");
        app.session.execute("edit.redo", json!({})).unwrap();
        settle(&mut app);
        assert!(clips(&app).iter().all(|c| app.tl.duplicates.of(*c).is_some()), "both are marked again after redo");
    }

    /// Both fx badges read on the clips they mark in every FilmCraft look, Light included: over each default media
    /// label's fill, the badge ink holds the theme's text contrast minimum, the effects badge keeps the warning's warm
    /// hue and the two badges stay apart (row 1847).
    #[test]
    fn fx_badges_hold_text_contrast_on_default_clip_fills_in_every_look() {
        use craft::theme::{AppId, Appearance, Contrast, Mode, Size, TextSize, ThemeId, builtins, contrast_ratio, over, resolve, text_contrast_min};
        use filmcraft_engine::settings::LabelPrefs;
        let app = AppId::parse(crate::appearance::APP_ID).expect("FilmCraft's app id has the id form");
        let themes = builtins();
        let prefs = LabelPrefs::default();
        let d = &prefs.defaults;
        let fills: Vec<_> = [d.movie, d.video, d.audio, d.still].iter().map(|l| crate::panels::labels::rgba(&prefs, *l, None).to_rgba()).collect();
        for (theme, mode) in [("craft.studio", Mode::Dark), ("craft.pro", Mode::Dark), ("craft.pro", Mode::Light)] {
            let id = ThemeId::parse(theme).expect("a theme id");
            let def = themes.iter().find(|def| def.id == id).unwrap_or_else(|| panic!("{theme} is a built-in theme"));
            let appearance = Appearance { mode, contrast: Contrast::Standard, size: Size::Compact, text_size: TextSize::default(), reduced_motion: false };
            let tokens = resolve(def, appearance, Some(&app)).tokens;
            for fill in &fills {
                let effects = fx_badge_ink(&tokens, true, *fill, Contrast::Standard);
                let intrinsics = fx_badge_ink(&tokens, false, *fill, Contrast::Standard);
                for (name, ink) in [("effects", effects), ("intrinsics", intrinsics)] {
                    let ratio = contrast_ratio(over(ink, *fill), *fill);
                    assert!(ratio >= text_contrast_min(Contrast::Standard), "{theme} {mode:?}: the {name} fx badge {ink:?} reads at {ratio:.2} on {fill:?}");
                }
                let [r, g, b, _] = effects.0;
                assert!(r > b && g > b, "{theme} {mode:?}: the effects badge {effects:?} keeps the warning's warm hue on {fill:?}");
                assert_ne!(effects, intrinsics, "{theme} {mode:?}: the two badges stay apart on {fill:?}");
            }
        }
    }
}
