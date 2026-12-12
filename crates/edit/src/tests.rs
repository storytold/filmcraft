use super::*;
use filmcraft_project::{Caption, CaptionFormat, CaptionTrack, Label, Project, SequenceSettings, TrackKind};
use filmcraft_time::FrameRate;
use proptest::prelude::*;

const R: FrameRate = FrameRate::FPS_24;

fn f(n: i64) -> Tick {
    R.tick_of(n)
}

struct Fx {
    seq: Sequence,
    next: u64,
}

fn media(_: ItemId) -> Option<Tick> {
    Some(f(1000))
}

impl Fx {
    fn new() -> Self {
        let mut p = Project::new("t");
        let s = p.new_sequence("s", SequenceSettings { frame_rate: R, ..Default::default() }, 3, 2, None);
        let seq = p.sequence(s).unwrap().clone();
        Self { seq, next: 10_000 }
    }
    fn ctx<'a>(next: &'a mut u64) -> EditCtx<'a> {
        EditCtx { next_id: next, media_duration: &media, media_start: &|_| Tick::ZERO, min_duration: f(1) }
    }
    fn v(&self, i: usize) -> TrackId {
        self.seq.video_tracks[i].id
    }
    fn a(&self, i: usize) -> TrackId {
        self.seq.audio_tracks[i].id
    }
    fn item(&mut self, start: i64, dur: i64, src_in: i64) -> TrackItem {
        self.next += 1;
        TrackItem {
            custom_label_color: None,
            id: ClipId(self.next),
            item: ItemId(1),
            name: format!("c{}", self.next),
            label: Label::Iris,
            start: f(start),
            duration: f(dur),
            source_in: f(src_in),
            speed: 1.0,
            reverse: false,
            enabled: true,
            link: None,
            group: None,
            effects: vec![],
            markers: vec![],
            gain_db: 0.0,
            frame_hold: None,
            scale_to_frame: false,
            essential: None,
            multicam: None,
            time_interpolation: Default::default(),
            maintain_pitch: false,
            hold_filters: false,
            field_options: None,
            source_channels: Vec::new(),
            audio_stream: 0,
            graphic: None,
        }
    }
    fn put(&mut self, track: TrackId, start: i64, dur: i64, src_in: i64) -> ClipId {
        let it = self.item(start, dur, src_in);
        let id = it.id;
        let mut n = self.next;
        overwrite(&mut self.seq, vec![(track, it)], &mut Self::ctx(&mut n)).unwrap();
        self.next = n;
        id
    }
    fn spans(&self, track: TrackId) -> Vec<(i64, i64)> {
        self.seq.track(track).unwrap().items.iter().map(|i| (R.frame_at(i.start), R.frame_at(i.duration))).collect()
    }
    fn add_caption_track(&mut self, name: &str, format: CaptionFormat) -> TrackId {
        let tid = TrackId(self.next);
        self.next += 1;
        let ct = CaptionTrack::new(tid, name.into(), format);
        self.seq.caption_tracks.push(ct);
        tid
    }
    fn add_caption(&mut self, track: TrackId, start: i64, dur: i64, text: &str) -> ClipId {
        let mut n = self.next;
        let id = captions::add_caption(&mut self.seq, track, f(start), f(dur), text, &mut Self::ctx(&mut n)).unwrap();
        self.next = n;
        id
    }
    fn caption_spans(&self, track: TrackId) -> Vec<(i64, i64, String)> {
        self.seq.caption_track(track).unwrap().captions.iter().map(|c| (R.frame_at(c.start), R.frame_at(c.duration), c.text.clone())).collect()
    }
}

#[test]
fn move_rejects_repeated_clip_ids_without_mutation() {
    for insert_mode in [false, true] {
        let mut fx = Fx::new();
        let (v1, v2) = (fx.v(0), fx.v(1));
        let c = fx.put(v1, 0, 10, 0);
        let before = fx.seq.clone();
        let mut n = fx.next;
        let result = move_items(&mut fx.seq, &[(c, v1, f(20)), (c, v2, f(20))], insert_mode, &mut Fx::ctx(&mut n));
        assert!(result.is_err(), "moving one identity to two tracks must be rejected: {result:?}");
        assert_eq!(fx.seq, before);
        assert_eq!(n, fx.next, "a rejected move consumes no ids");
    }
}

#[test]
fn overwrite_splits_underlying() {
    let mut fx = Fx::new();
    let v1 = fx.v(0);
    fx.put(v1, 0, 100, 0);
    fx.put(v1, 40, 20, 500);
    assert_eq!(fx.spans(v1), vec![(0, 40), (40, 20), (60, 40)]);
    let right = &fx.seq.track(v1).unwrap().items[2];
    assert_eq!(right.source_in, f(60), "right remainder keeps media continuity");
    fx.seq.check().unwrap();
}

#[test]
fn insert_ripples_sync_locked_tracks() {
    let mut fx = Fx::new();
    let (v1, v2, a1) = (fx.v(0), fx.v(1), fx.a(0));
    fx.put(v1, 0, 50, 0);
    fx.put(v2, 60, 10, 0);
    fx.put(a1, 0, 100, 0);
    fx.seq.track_mut(v2).unwrap().sync_lock = false;
    let it = fx.item(20, 10, 0);
    let mut n = fx.next;
    insert(&mut fx.seq, vec![(v1, it)], &mut Fx::ctx(&mut n)).unwrap();
    fx.next = n;
    assert_eq!(fx.spans(v1), vec![(0, 20), (20, 10), (30, 30)]);
    assert_eq!(fx.spans(a1), vec![(0, 20), (30, 80)], "sync-locked audio split and shifted");
    assert_eq!(fx.spans(v2), vec![(60, 10)], "not sync-locked: untouched");
}

#[test]
fn razor_keeps_content_continuous() {
    let mut fx = Fx::new();
    let v1 = fx.v(0);
    let c = fx.put(v1, 10, 100, 200);
    let before = fx.seq.find_item(c).unwrap().1.source_time_at(f(70));
    let mut n = fx.next;
    let new = razor(&mut fx.seq, &[], f(50), &mut Fx::ctx(&mut n));
    assert_eq!(new.len(), 1);
    let right = fx.seq.find_item(new[0]).unwrap().1;
    assert_eq!(right.source_time_at(f(70)), before);
    assert_eq!(fx.spans(v1), vec![(10, 40), (50, 60)]);
}

#[test]
fn extract_and_lift() {
    let mut fx = Fx::new();
    let (v1, a1) = (fx.v(0), fx.a(0));
    fx.put(v1, 0, 100, 0);
    fx.put(a1, 0, 100, 0);
    let mut n = fx.next;
    lift(&mut fx.seq, &[v1], TimeRange::new(f(10), f(10)), &mut Fx::ctx(&mut n));
    assert_eq!(fx.spans(v1), vec![(0, 10), (20, 80)]);
    extract(&mut fx.seq, &[v1], TimeRange::new(f(30), f(10)), &mut Fx::ctx(&mut n));
    assert_eq!(fx.spans(v1), vec![(0, 10), (20, 10), (30, 60)]);
    assert_eq!(fx.spans(a1), vec![(0, 30), (30, 60)]);
}

#[test]
fn ripple_delete_and_conflict() {
    let mut fx = Fx::new();
    let (v1, a1) = (fx.v(0), fx.a(0));
    let a = fx.put(v1, 0, 10, 0);
    fx.put(v1, 10, 10, 0);
    ripple_delete_items(&mut fx.seq, &[a]).unwrap();
    assert_eq!(fx.spans(v1), vec![(0, 10)]);
    // audio under the gap blocks the ripple
    let b = fx.put(v1, 20, 10, 0);
    fx.put(a1, 22, 3, 0);
    assert_eq!(ripple_delete_items(&mut fx.seq, &[b]), Err(EditError::SyncLockConflict("A1".into())), "names the track in the way");
    assert_eq!(fx.spans(v1), vec![(0, 10), (20, 10)], "unchanged on failure");
}

#[test]
fn ripple_delete_closes_the_time_free_on_every_track() {
    // four clips on V1 with their sounds on A1; the second sound starts 2 early and ends 2 late
    let build = || {
        let mut fx = Fx::new();
        let (v1, a1) = (fx.v(0), fx.a(0));
        let v: Vec<ClipId> = [(0, 10), (10, 10), (20, 10), (30, 10)].iter().map(|(s, d)| fx.put(v1, *s, *d, 0)).collect();
        let a: Vec<ClipId> = [(0, 8), (8, 14), (22, 8), (30, 10)].iter().map(|(s, d)| fx.put(a1, *s, *d, 0)).collect();
        (fx, v, a)
    };
    let span = |start, len| TimeRange::new(f(start), f(len));
    // one clip with a split edit on both sides: the picture's stretch closes, everything later stays in sync
    let (mut fx, v, a) = build();
    assert_eq!(ripple_delete_items(&mut fx.seq, &[v[1], a[1]]), Ok(vec![span(10, 10)]));
    assert_eq!(fx.spans(fx.v(0)), vec![(0, 10), (10, 10), (20, 10)]);
    assert_eq!(fx.spans(fx.a(0)), vec![(0, 8), (12, 8), (20, 10)]);
    fx.seq.check().unwrap();
    // two neighbours with a split edit between them close as one stretch
    let (mut fx, v, a) = build();
    assert_eq!(ripple_delete_items(&mut fx.seq, &[v[1], a[1], v[2], a[2]]), Ok(vec![span(10, 20)]));
    assert_eq!(fx.spans(fx.v(0)), vec![(0, 10), (10, 10)]);
    assert_eq!(fx.spans(fx.a(0)), vec![(0, 8), (10, 10)]);
    // clips apart in time each close their own gap
    let (mut fx, v, a) = build();
    assert_eq!(ripple_delete_items(&mut fx.seq, &[v[0], a[0], v[3], a[3]]), Ok(vec![span(0, 8), span(30, 10)]));
    fx.seq.check().unwrap();

    // straight cuts with the sounds on alternating tracks: V1 [0,10) [10,20) [20,30), A1 [0,10) [20,30), A2 [10,20)
    let mut fx = Fx::new();
    let (v1, a1, a2) = (fx.v(0), fx.a(0), fx.a(1));
    let v: Vec<ClipId> = [0, 10, 20].iter().map(|s| fx.put(v1, *s, 10, 0)).collect();
    let (s0, s1) = (fx.put(a1, 0, 10, 0), fx.put(a2, 10, 10, 0));
    fx.put(a1, 20, 10, 0);
    assert_eq!(ripple_delete_items(&mut fx.seq, &[v[0], s0, v[1], s1]), Ok(vec![span(0, 20)]));
    assert_eq!((fx.spans(v1), fx.spans(a1), fx.spans(a2)), (vec![(0, 10)], vec![(0, 10)], vec![]));

    // a sound shorter than its picture with nothing round it: the whole picture closes
    let mut fx = Fx::new();
    let (v1, a1) = (fx.v(0), fx.a(0));
    let (p, s) = (fx.put(v1, 10, 10, 0), fx.put(a1, 12, 6, 0));
    fx.put(v1, 20, 10, 0);
    fx.put(a1, 20, 10, 0);
    assert_eq!(ripple_delete_items(&mut fx.seq, &[p, s]), Ok(vec![span(10, 10)]));
    // with the neighbours' sound right up against it, only the sound's stretch can close
    let mut fx = Fx::new();
    let (v1, a1) = (fx.v(0), fx.a(0));
    fx.put(a1, 0, 12, 0);
    let (p, s) = (fx.put(v1, 10, 10, 0), fx.put(a1, 12, 6, 0));
    fx.put(v1, 20, 10, 0);
    fx.put(a1, 18, 12, 0);
    assert_eq!(ripple_delete_items(&mut fx.seq, &[p, s]), Ok(vec![span(12, 6)]));
    assert_eq!((fx.spans(v1), fx.spans(a1)), (vec![(14, 10)], vec![(0, 12), (12, 12)]));

    // a linked sound on a locked track stays, and does not shrink the gap that closes
    let mut fx = Fx::new();
    let (v1, a1) = (fx.v(0), fx.a(0));
    let (p, s) = (fx.put(v1, 10, 10, 0), fx.put(a1, 12, 6, 0));
    fx.put(v1, 20, 10, 0);
    fx.seq.track_mut(a1).unwrap().locked = true;
    fx.seq.track_mut(a1).unwrap().sync_lock = false;
    assert_eq!(ripple_delete_items(&mut fx.seq, &[p, s]), Ok(vec![span(10, 10)]));
    assert_eq!((fx.spans(v1), fx.spans(a1)), (vec![(10, 10)], vec![(12, 6)]));

    // nothing can close: what stays on each track covers the other track's deleted time. Refused, unchanged.
    let mut fx = Fx::new();
    let (v1, a1) = (fx.v(0), fx.a(0));
    let x = fx.put(v1, 10, 10, 0);
    fx.put(v1, 30, 10, 0);
    fx.put(a1, 10, 10, 0);
    let y = fx.put(a1, 30, 10, 0);
    let before = fx.seq.clone();
    assert!(matches!(ripple_delete_items(&mut fx.seq, &[x, y]), Err(EditError::Other(_))));
    assert_eq!(fx.seq, before);
}

#[test]
fn ripple_delete_sync_locked_caption_tracks() {
    // 1. Basic ripple delete with before, inside, overlapping, and after captions.
    let mut fx = Fx::new();
    let v1 = fx.v(0);
    let a1 = fx.a(0);
    let c1 = fx.add_caption_track("C1", CaptionFormat::Subtitle);

    let _v0 = fx.put(v1, 0, 10, 0);
    let v1_clip = fx.put(v1, 10, 10, 0);
    let _v2 = fx.put(v1, 20, 10, 0);
    let _a0 = fx.put(a1, 0, 10, 0);
    let a1_clip = fx.put(a1, 10, 10, 0);
    let _a2 = fx.put(a1, 20, 10, 0);

    fx.add_caption(c1, 2, 6, "before");
    fx.add_caption(c1, 12, 4, "inside");
    fx.add_caption(c1, 18, 6, "overlap");
    fx.add_caption(c1, 26, 4, "after");

    ripple_delete_items(&mut fx.seq, &[v1_clip, a1_clip]).unwrap();

    assert_eq!(
        fx.caption_spans(c1),
        vec![(2, 6, "before".into()), (10, 4, "overlap".into()), (16, 4, "after".into()),],
        "captions follow ripple delete on sync-locked track"
    );

    // 2. Locked caption track and sync_lock=false caption track remain untouched.
    let mut fx = Fx::new();
    let v1 = fx.v(0);
    let c_locked = fx.add_caption_track("C_Locked", CaptionFormat::Subtitle);
    let c_unsynced = fx.add_caption_track("C_Unsynced", CaptionFormat::Subtitle);
    fx.seq.caption_track_mut(c_locked).unwrap().locked = true;
    fx.seq.caption_track_mut(c_unsynced).unwrap().sync_lock = false;

    fx.seq.caption_track_mut(c_locked).unwrap().captions.push(Caption {
        id: ClipId(50001),
        start: f(15),
        duration: f(10),
        text: "locked".into(),
        speaker: None,
        cue_id: None,
        settings: String::new(),
    });
    fx.seq.caption_track_mut(c_unsynced).unwrap().captions.push(Caption {
        id: ClipId(50002),
        start: f(15),
        duration: f(10),
        text: "unsynced".into(),
        speaker: None,
        cue_id: None,
        settings: String::new(),
    });

    let _v0 = fx.put(v1, 0, 10, 0);
    let v1_clip = fx.put(v1, 10, 10, 0);
    let _v2 = fx.put(v1, 20, 10, 0);
    ripple_delete_items(&mut fx.seq, &[v1_clip]).unwrap();

    assert_eq!(fx.caption_spans(c_locked), vec![(15, 10, "locked".into())]);
    assert_eq!(fx.caption_spans(c_unsynced), vec![(15, 10, "unsynced".into())]);

    // 3. Multiple separated spans: right-to-left ripple updates captions correctly for each span.
    let mut fx = Fx::new();
    let v1 = fx.v(0);
    let c1 = fx.add_caption_track("C1", CaptionFormat::Subtitle);
    let _v0 = fx.put(v1, 0, 10, 0);
    let v1_clip = fx.put(v1, 10, 10, 0);
    let _v2 = fx.put(v1, 20, 10, 0);
    let v3_clip = fx.put(v1, 30, 10, 0);
    let _v4 = fx.put(v1, 40, 10, 0);

    fx.add_caption(c1, 5, 3, "c0");
    fx.add_caption(c1, 12, 4, "c1_inside");
    fx.add_caption(c1, 22, 6, "c2_between");
    fx.add_caption(c1, 32, 4, "c3_inside");
    fx.add_caption(c1, 42, 6, "c4_after");

    ripple_delete_items(&mut fx.seq, &[v1_clip, v3_clip]).unwrap();
    assert_eq!(fx.caption_spans(c1), vec![(5, 3, "c0".into()), (12, 6, "c2_between".into()), (22, 6, "c4_after".into()),]);

    // 4. A later span can already ripple captions before an earlier media conflict aborts.
    let mut fx = Fx::new();
    let (v1, a1) = (fx.v(0), fx.a(0));
    let c1 = fx.add_caption_track("C1", CaptionFormat::Subtitle);
    let _v0 = fx.put(v1, 0, 10, 0);
    let v1_clip = fx.put(v1, 10, 10, 0);
    let _v2 = fx.put(v1, 20, 10, 0);
    let v3_clip = fx.put(v1, 30, 10, 0);
    let _v4 = fx.put(v1, 40, 10, 0);
    fx.put(a1, 12, 5, 0);
    fx.add_caption(c1, 2, 4, "cap_before");
    fx.add_caption(c1, 12, 4, "cap_inside");
    fx.add_caption(c1, 42, 4, "cap_after");

    let before = fx.seq.clone();
    assert_eq!(ripple_delete_items(&mut fx.seq, &[v1_clip, v3_clip]), Err(EditError::SyncLockConflict("A1".into())));
    assert_eq!(fx.seq, before, "conflict restores the complete sequence after a later span was processed");
}

#[test]
fn close_gap_works() {
    let mut fx = Fx::new();
    let v1 = fx.v(0);
    fx.put(v1, 0, 10, 0);
    fx.put(v1, 25, 10, 0);
    close_gap(&mut fx.seq, v1, f(15)).unwrap();
    assert_eq!(fx.spans(v1), vec![(0, 10), (10, 10)]);
}

#[test]
fn reversed_trim_uses_the_handle_its_playback_direction_consumes() {
    let mut fx = Fx::new();
    let v1 = fx.v(0);
    // source frames [5, 15) played backwards; the media is 1000 frames long
    let a = fx.put(v1, 30, 10, 5);
    fx.seq.find_item_mut(a).unwrap().1.reverse = true;
    let mut n = fx.next;
    // out extends into the 5 frames before source_in, not into the 985 after source_out
    let d = trim(&mut fx.seq, a, Edge::Out, TrimMode::Regular, f(20), &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!(d, f(5));
    let it = fx.seq.find_item(a).unwrap().1;
    assert_eq!((it.source_in, it.source_out()), (f(0), f(15)));
    // in extends into the media after source_out
    let d = trim(&mut fx.seq, a, Edge::In, TrimMode::Regular, -f(10), &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!(d, -f(10));
    let it = fx.seq.find_item(a).unwrap().1;
    assert_eq!((it.source_in, it.source_out()), (f(0), f(25)));
    fx.seq.check().unwrap();
}

#[test]
fn regular_trim_respects_neighbours_and_handles() {
    let mut fx = Fx::new();
    let v1 = fx.v(0);
    let a = fx.put(v1, 0, 10, 5);
    fx.put(v1, 12, 10, 0);
    let mut n = fx.next;
    // out: only 2 frames of space before the neighbour
    let d = trim(&mut fx.seq, a, Edge::Out, TrimMode::Regular, f(5), &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!(d, f(2));
    // in: 5 frames of head handle, but item starts at 0 so no space to the left
    let d = trim(&mut fx.seq, a, Edge::In, TrimMode::Regular, -f(3), &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!(d, Tick::ZERO);
    let d = trim(&mut fx.seq, a, Edge::In, TrimMode::Regular, f(3), &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!(d, f(3));
    assert_eq!(fx.seq.find_item(a).unwrap().1.source_in, f(8));
    fx.seq.check().unwrap();
}

#[test]
fn a_graphic_extends_from_its_left_edge() {
    let mut fx = Fx::new();
    let v1 = fx.v(0);
    let g = fx.put(v1, 20, 10, 0);
    fx.put(v1, 0, 8, 0);
    fn ctx(n: &mut u64) -> EditCtx<'_> {
        EditCtx { next_id: n, media_duration: &|_| None, media_start: &|_| Tick::ZERO, min_duration: f(1) }
    }
    let mut n = fx.next;
    // dragging the left edge 30 frames earlier stops at the previous clip, 12 frames away
    let d = trim(&mut fx.seq, g, Edge::In, TrimMode::Regular, -f(30), &mut ctx(&mut n)).unwrap();
    assert_eq!(d, -f(12));
    let it = fx.seq.find_item(g).unwrap().1;
    assert_eq!((it.start, it.duration, it.source_in), (f(8), f(22), -f(12)));
    // a keyframe at media time 4 is still at timeline frame 24
    assert_eq!(it.effect_time_at(f(24)), f(4));
    // shrinking it back returns exactly to where it started
    trim(&mut fx.seq, g, Edge::In, TrimMode::Regular, f(12), &mut ctx(&mut n)).unwrap();
    let it = fx.seq.find_item(g).unwrap().1;
    assert_eq!((it.start, it.duration, it.source_in), (f(20), f(10), Tick::ZERO));
    // a clip with real media and no footage before it is still blocked
    let a = fx.put(fx.v(1), 20, 10, 0);
    let d = trim(&mut fx.seq, a, Edge::In, TrimMode::Regular, -f(3), &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!(d, Tick::ZERO);
    fx.seq.check().unwrap();
}

#[test]
fn a_graphic_ripple_extends_from_its_left_edge() {
    let mut fx = Fx::new();
    let v1 = fx.v(0);
    let g = fx.put(v1, 20, 10, 0);
    let mut n = fx.next;
    let mut ctx = EditCtx { next_id: &mut n, media_duration: &|_| None, media_start: &|_| Tick::ZERO, min_duration: f(1) };
    let d = ripple_trim_group(&mut fx.seq, &[g], Edge::In, -f(5), &mut ctx).unwrap();
    assert_eq!(d, -f(5));
    let it = fx.seq.find_item(g).unwrap().1;
    assert_eq!((it.duration, it.source_in), (f(15), -f(5)));
    // the ripple keeps the start, so what showed at media time 4 now shows 5 frames later
    assert_eq!(it.effect_time_at(it.start + f(9)), f(4));
    fx.seq.check().unwrap();
}

/// Item 2 is a graphic (no media length); everything else is long media.
fn graphic_media(i: ItemId) -> Option<Tick> {
    if i == ItemId(2) { None } else { Some(f(1000)) }
}

fn graphic_ctx(n: &mut u64) -> EditCtx<'_> {
    EditCtx { next_id: n, media_duration: &graphic_media, media_start: &|_| Tick::ZERO, min_duration: f(1) }
}

#[test]
fn a_roll_extends_a_graphic_from_its_left_edge() {
    let mut fx = Fx::new();
    let v1 = fx.v(0);
    let a = fx.put(v1, 0, 10, 10);
    let g = fx.put(v1, 10, 10, 0);
    fx.seq.find_item_mut(g).unwrap().1.item = ItemId(2);
    let mut n = fx.next;
    let d = roll(&mut fx.seq, a, g, -f(5), &mut graphic_ctx(&mut n)).unwrap();
    assert_eq!(d, -f(5));
    assert_eq!(fx.spans(v1), vec![(0, 5), (5, 15)]);
    let it = fx.seq.find_item(g).unwrap().1;
    assert_eq!(it.source_in, -f(5));
    // what showed at frame 12 still does
    assert_eq!(it.effect_time_at(f(12)), f(2));
    fx.seq.check().unwrap();
}

#[test]
fn a_slide_extends_a_graphic_from_its_left_edge() {
    let mut fx = Fx::new();
    let v1 = fx.v(0);
    fx.put(v1, 0, 10, 10);
    let b = fx.put(v1, 10, 10, 10);
    let g = fx.put(v1, 20, 10, 0);
    fx.seq.find_item_mut(g).unwrap().1.item = ItemId(2);
    let mut n = fx.next;
    let d = slide(&mut fx.seq, b, -f(5), &mut graphic_ctx(&mut n)).unwrap();
    assert_eq!(d, -f(5));
    assert_eq!(fx.spans(v1), vec![(0, 5), (5, 10), (15, 15)]);
    let it = fx.seq.find_item(g).unwrap().1;
    assert_eq!(it.source_in, -f(5));
    assert_eq!(it.effect_time_at(f(22)), f(2));
    fx.seq.check().unwrap();
}

#[test]
fn a_slip_moves_a_stretched_graphic_by_what_was_asked() {
    let mut fx = Fx::new();
    let v1 = fx.v(0);
    let g = fx.put(v1, 20, 10, 0);
    fx.seq.find_item_mut(g).unwrap().1.item = ItemId(2);
    let mut n = fx.next;
    trim(&mut fx.seq, g, Edge::In, TrimMode::Regular, -f(12), &mut graphic_ctx(&mut n)).unwrap();
    assert_eq!(fx.seq.find_item(g).unwrap().1.source_in, -f(12));
    let d = slip(&mut fx.seq, g, f(1), &mut graphic_ctx(&mut n)).unwrap();
    assert_eq!(d, f(1));
    assert_eq!(fx.seq.find_item(g).unwrap().1.source_in, -f(11));
}

#[test]
fn a_slip_moves_a_frame_held_stretched_graphic_by_what_was_asked() {
    let mut fx = Fx::new();
    let v1 = fx.v(0);
    let g = fx.put(v1, 20, 10, 0);
    {
        let it = fx.seq.find_item_mut(g).unwrap().1;
        it.item = ItemId(2);
        it.source_in = -f(12);
        it.frame_hold = Some(Tick::ZERO);
    }
    let mut n = fx.next;
    let d = slip(&mut fx.seq, g, f(1), &mut graphic_ctx(&mut n)).unwrap();
    assert_eq!(d, f(1));
    assert_eq!(fx.seq.find_item(g).unwrap().1.source_in, -f(11));
}

#[test]
fn a_roll_extends_a_frame_held_graphic() {
    let mut fx = Fx::new();
    let v1 = fx.v(0);
    let a = fx.put(v1, 0, 10, 10);
    let g = fx.put(v1, 10, 10, 0);
    {
        let it = fx.seq.find_item_mut(g).unwrap().1;
        it.item = ItemId(2);
        it.source_in = -f(5);
        it.frame_hold = Some(Tick::ZERO);
    }
    let mut n = fx.next;
    let d = roll(&mut fx.seq, a, g, -f(3), &mut graphic_ctx(&mut n)).unwrap();
    assert_eq!(d, -f(3));
}

#[test]
fn trim_on_a_locked_track_is_refused() {
    let mut fx = Fx::new();
    let v1 = fx.v(0);
    let a = fx.put(v1, 0, 100, 0);
    fx.seq.track_mut(v1).unwrap().locked = true;
    let mut n = fx.next;
    assert_eq!(trim(&mut fx.seq, a, Edge::Out, TrimMode::Regular, -f(20), &mut Fx::ctx(&mut n)), Err(EditError::Locked));
    assert_eq!(fx.spans(v1), vec![(0, 100)]);
}

#[test]
fn held_regular_in_trim_stops_at_previous_clip() {
    let mut fx = Fx::new();
    let v1 = fx.v(0);
    fx.put(v1, 0, 10, 0);
    let b = fx.put(v1, 15, 10, 5);
    fx.seq.find_item_mut(b).unwrap().1.frame_hold = Some(f(5));
    let mut n = fx.next;
    // 5 frames of gap: a 20 frame extension is clamped to 5 instead of overlapping the previous clip
    let d = trim(&mut fx.seq, b, Edge::In, TrimMode::Regular, -f(20), &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!(d, -f(5));
    assert_eq!(fx.spans(v1), vec![(0, 10), (10, 15)]);
    // no space left: nothing to do, and no error
    let d = trim(&mut fx.seq, b, Edge::In, TrimMode::Regular, -f(3), &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!(d, Tick::ZERO);
    fx.seq.check().unwrap();
}

#[test]
fn ripple_trim_shifts_following() {
    let mut fx = Fx::new();
    let (v1, a1) = (fx.v(0), fx.a(0));
    let a = fx.put(v1, 0, 10, 0);
    fx.put(v1, 10, 10, 0);
    fx.put(a1, 30, 5, 0);
    let mut n = fx.next;
    trim(&mut fx.seq, a, Edge::Out, TrimMode::Ripple, f(4), &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!(fx.spans(v1), vec![(0, 14), (14, 10)]);
    assert_eq!(fx.spans(a1), vec![(34, 5)]);
    trim(&mut fx.seq, a, Edge::In, TrimMode::Ripple, f(2), &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!(fx.spans(v1), vec![(0, 12), (12, 10)]);
}

#[test]
fn ripple_trim_moves_sync_locked_caption_tracks() {
    // V1: a [0,10), b [10,20). C1 has a caption over b and one before the cut; C_Locked and C_Unsynced stay put.
    let setup = || {
        let mut fx = Fx::new();
        let v1 = fx.v(0);
        let a = fx.put(v1, 0, 10, 0);
        let b = fx.put(v1, 10, 10, 0);
        let c1 = fx.add_caption_track("C1", CaptionFormat::Subtitle);
        fx.add_caption(c1, 2, 4, "before");
        fx.add_caption(c1, 12, 4, "over b");
        let locked = fx.add_caption_track("C_Locked", CaptionFormat::Subtitle);
        fx.add_caption(locked, 12, 4, "locked");
        fx.seq.caption_track_mut(locked).unwrap().locked = true;
        let unsynced = fx.add_caption_track("C_Unsynced", CaptionFormat::Subtitle);
        fx.add_caption(unsynced, 12, 4, "unsynced");
        fx.seq.caption_track_mut(unsynced).unwrap().sync_lock = false;
        (fx, a, b, c1, locked, unsynced)
    };
    let untouched = |fx: &Fx, locked, unsynced| {
        assert_eq!(fx.caption_spans(locked), vec![(12, 4, "locked".into())]);
        assert_eq!(fx.caption_spans(unsynced), vec![(12, 4, "unsynced".into())]);
    };

    // trim(): a longer tail opens a gap, a shorter tail closes it, and the head edge does the same
    let (mut fx, a, b, c1, locked, unsynced) = setup();
    let mut n = fx.next;
    trim(&mut fx.seq, a, Edge::Out, TrimMode::Ripple, f(4), &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!(fx.caption_spans(c1), vec![(2, 4, "before".into()), (16, 4, "over b".into())], "longer tail");
    trim(&mut fx.seq, a, Edge::Out, TrimMode::Ripple, -f(6), &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!(fx.caption_spans(c1), vec![(2, 4, "before".into()), (10, 4, "over b".into())], "shorter tail");
    trim(&mut fx.seq, b, Edge::In, TrimMode::Ripple, f(2), &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!(fx.caption_spans(c1), vec![(2, 4, "before".into()), (8, 4, "over b".into())], "shorter head");
    trim(&mut fx.seq, b, Edge::In, TrimMode::Ripple, -f(1), &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!(fx.caption_spans(c1), vec![(2, 4, "before".into()), (9, 4, "over b".into())], "longer head");
    untouched(&fx, locked, unsynced);

    // ripple_trim_group(): the same, for one clip and for a group
    let (mut fx, a, _b, c1, locked, unsynced) = setup();
    let mut n = fx.next;
    ripple_trim_group(&mut fx.seq, &[a], Edge::Out, f(3), &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!(fx.caption_spans(c1), vec![(2, 4, "before".into()), (15, 4, "over b".into())], "longer tail");
    ripple_trim_group(&mut fx.seq, &[a], Edge::Out, -f(5), &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!(fx.caption_spans(c1), vec![(2, 4, "before".into()), (10, 4, "over b".into())], "shorter tail");
    untouched(&fx, locked, unsynced);
    fx.seq.check().unwrap();
}

#[test]
fn ripple_trim_group_takes_a_split_edit_along() {
    // V1: a [0,10) then b [10,20). b's linked sound leads it by 4 on sync-locked A1: [6,20).
    let mut fx = Fx::new();
    let (v1, a1) = (fx.v(0), fx.a(0));
    let a = fx.put(v1, 0, 10, 0);
    let b = fx.put(v1, 10, 10, 0);
    let sound = fx.put(a1, 6, 14, 0);
    for c in [b, sound] {
        fx.seq.find_item_mut(c).unwrap().1.link = Some(7);
    }
    let mut n = fx.next;
    ripple_trim_group(&mut fx.seq, &[a], Edge::Out, f(3), &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!((fx.spans(v1), fx.spans(a1)), (vec![(0, 13), (13, 10)], vec![(9, 14)]), "longer: the early sound follows its picture");
    ripple_trim_group(&mut fx.seq, &[a], Edge::Out, -f(5), &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!((fx.spans(v1), fx.spans(a1)), (vec![(0, 8), (8, 10)], vec![(4, 14)]), "shorter: it follows too");
    // the sound would start before the sequence does: refused, nothing changes
    assert!(matches!(ripple_trim_group(&mut fx.seq, &[a], Edge::Out, -f(5), &mut Fx::ctx(&mut n)), Err(EditError::SyncLockConflict(_))));
    // another clip right before the sound leaves it no room either
    fx.put(a1, 0, 4, 0);
    assert!(matches!(ripple_trim_group(&mut fx.seq, &[a], Edge::Out, -f(2), &mut Fx::ctx(&mut n)), Err(EditError::SyncLockConflict(_))));
    assert_eq!((fx.spans(v1), fx.spans(a1)), (vec![(0, 8), (8, 10)], vec![(0, 4), (4, 14)]), "unchanged on failure");
    // a linked clip that ends before the cut is not a split edit and stays where it is
    let early = fx.put(fx.a(1), 0, 3, 0);
    fx.seq.find_item_mut(early).unwrap().1.link = Some(7);
    ripple_trim_group(&mut fx.seq, &[a], Edge::Out, f(2), &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!(fx.spans(fx.a(1)), vec![(0, 3)]);
    fx.seq.check().unwrap();

    // In edge: V1 b [10,20), c [20,30); c's sound starts 12 early on A1: [8,30). b loses 3 at its head.
    let mut fx = Fx::new();
    let (v1, v2, a1, a2) = (fx.v(0), fx.v(1), fx.a(0), fx.a(1));
    fx.put(v1, 0, 10, 0);
    let b = fx.put(v1, 10, 10, 0);
    let c = fx.put(v1, 20, 10, 0);
    let c_sound = fx.put(a1, 8, 22, 0);
    // two more clips linked to b that the caller did not put in the group
    let b_sound = fx.put(a2, 10, 10, 0);
    let b_top = fx.put(v2, 12, 8, 0);
    for (x, link) in [(c, 7), (c_sound, 7), (b, 8), (b_sound, 8), (b_top, 8)] {
        fx.seq.find_item_mut(x).unwrap().1.link = Some(link);
    }
    let mut n = fx.next;
    ripple_trim_group(&mut fx.seq, &[b], Edge::In, f(3), &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!((fx.spans(v1), fx.spans(a1)), (vec![(0, 10), (10, 7), (17, 10)], vec![(5, 22)]), "c and its early sound move up together");
    assert_eq!((fx.spans(v2), fx.spans(a2)), (vec![(9, 8)], vec![(10, 10)]), "the trimmed clip's own partners never follow");

    // a crossfade into the early sound from a clip that stays behind no longer sits on a cut: it goes
    let mut fx = Fx::new();
    let (v1, a1) = (fx.v(0), fx.a(0));
    let a = fx.put(v1, 0, 10, 0);
    let b = fx.put(v1, 10, 10, 0);
    let stays = fx.put(a1, 0, 6, 0);
    let sound = fx.put(a1, 6, 14, 0);
    for x in [b, sound] {
        fx.seq.find_item_mut(x).unwrap().1.link = Some(7);
    }
    fx.seq.track_mut(a1).unwrap().transitions = vec![Transition {
        id: TransitionId(1),
        effect: filmcraft_project::find_effect("cross_dissolve").unwrap().instance(),
        start: f(4),
        duration: f(4),
        from: Some(stays),
        to: Some(sound),
        align: Default::default(),
        reverse: false,
    }];
    let mut n = fx.next;
    ripple_trim_group(&mut fx.seq, &[a], Edge::Out, f(3), &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!(fx.spans(a1), vec![(0, 6), (9, 14)]);
    assert!(fx.seq.track(a1).unwrap().transitions.is_empty());
}

#[test]
fn roll_slip_slide() {
    let mut fx = Fx::new();
    let v1 = fx.v(0);
    let a = fx.put(v1, 0, 10, 10);
    let b = fx.put(v1, 10, 10, 10);
    let c = fx.put(v1, 20, 10, 10);
    let mut n = fx.next;
    roll(&mut fx.seq, a, b, f(3), &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!(fx.spans(v1), vec![(0, 13), (13, 7), (20, 10)]);
    assert_eq!(fx.seq.find_item(b).unwrap().1.source_in, f(13));
    let d = slip(&mut fx.seq, c, -f(50), &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!(d, -f(10), "slip clamps at media start");
    slide(&mut fx.seq, b, f(2), &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!(fx.spans(v1), vec![(0, 15), (15, 7), (22, 8)]);
    fx.seq.check().unwrap();
}

#[test]
fn slide_keeps_reversed_neighbours_content() {
    let mut fx = Fx::new();
    let v1 = fx.v(0);
    let a = fx.put(v1, 0, 30, 20);
    let b = fx.put(v1, 30, 30, 50);
    let c = fx.put(v1, 60, 30, 70);
    for id in [a, c] {
        fx.seq.find_item_mut(id).unwrap().1.reverse = true;
    }
    let mut n = fx.next;
    slide(&mut fx.seq, b, f(10), &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!(fx.spans(v1), vec![(0, 40), (40, 30), (70, 20)]);
    assert_eq!(fx.seq.find_item(a).unwrap().1.source_in, f(10));
    assert_eq!(fx.seq.find_item(b).unwrap().1.source_in, f(50));
    assert_eq!(fx.seq.find_item(c).unwrap().1.source_in, f(70));
    fx.seq.check().unwrap();
}

#[test]
fn transitions_stay_on_their_cuts() {
    let mut fx = Fx::new();
    let v1 = fx.v(0);
    let a = fx.put(v1, 0, 10, 10);
    let b = fx.put(v1, 10, 10, 10);
    let c = fx.put(v1, 20, 10, 10);
    let cross = |id, start, from, to| Transition {
        id: TransitionId(id),
        effect: filmcraft_project::find_effect("cross_dissolve").unwrap().instance(),
        start: f(start),
        duration: f(4),
        from,
        to,
        align: Default::default(),
        reverse: false,
    };
    let t = fx.seq.track_mut(v1).unwrap();
    t.transitions = vec![cross(1, 8, Some(a), Some(b)), cross(2, 18, Some(b), Some(c)), cross(3, 26, Some(c), None)];
    // every transition is centred on its cut (or ends with the clip it fades out)
    let check = |fx: &Fx, what: &str| {
        let t = fx.seq.track(v1).unwrap();
        for tr in &t.transitions {
            let cut = match tr.to {
                Some(to) => t.item(to).unwrap().start,
                None => t.item(tr.from.unwrap()).unwrap().end() - f(2),
            };
            assert_eq!(tr.start + f(2), cut, "{what}: transition {:?} left its cut", tr.id);
        }
        assert_eq!(t.transitions.len(), 3, "{what}");
    };
    let mut n = fx.next;
    trim(&mut fx.seq, a, Edge::Out, TrimMode::Ripple, f(4), &mut Fx::ctx(&mut n)).unwrap();
    check(&fx, "ripple trim out");
    trim(&mut fx.seq, b, Edge::In, TrimMode::Ripple, f(3), &mut Fx::ctx(&mut n)).unwrap();
    check(&fx, "ripple trim in");
    ripple_trim_group(&mut fx.seq, &[b], Edge::Out, -f(2), &mut Fx::ctx(&mut n)).unwrap();
    check(&fx, "ripple trim group");
    roll(&mut fx.seq, b, c, f(2), &mut Fx::ctx(&mut n)).unwrap();
    check(&fx, "roll");
    slide(&mut fx.seq, b, -f(3), &mut Fx::ctx(&mut n)).unwrap();
    check(&fx, "slide");
    set_speed(&mut fx.seq, b, 0.5, false, true, &mut Fx::ctx(&mut n)).unwrap();
    check(&fx, "ripple speed change");
    fx.seq.check().unwrap();
}

#[test]
fn fades_follow_a_regular_trim() {
    let mut fx = Fx::new();
    let v1 = fx.v(0);
    let a = fx.put(v1, 10, 20, 10);
    let fade = |id, start, from, to| Transition {
        id: TransitionId(id),
        effect: filmcraft_project::find_effect("cross_dissolve").unwrap().instance(),
        start: f(start),
        duration: f(6),
        from,
        to,
        align: Default::default(),
        reverse: false,
    };
    fx.seq.track_mut(v1).unwrap().transitions = vec![fade(1, 10, None, Some(a)), fade(2, 24, Some(a), None)];
    let spans = |fx: &Fx| fx.seq.track(v1).unwrap().transitions.iter().map(|t| (t.start, t.duration)).collect::<Vec<_>>();
    let mut n = fx.next;
    trim(&mut fx.seq, a, Edge::In, TrimMode::Regular, f(2), &mut Fx::ctx(&mut n)).unwrap();
    trim(&mut fx.seq, a, Edge::Out, TrimMode::Regular, f(4), &mut Fx::ctx(&mut n)).unwrap();
    // the fade in starts with the clip (12), the fade out ends with it (34)
    assert_eq!(spans(&fx), vec![(f(12), f(6)), (f(28), f(6))]);
    // a clip trimmed shorter than its fades keeps them inside it
    trim(&mut fx.seq, a, Edge::Out, TrimMode::Regular, -f(18), &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!(spans(&fx), vec![(f(12), f(4)), (f(12), f(4))]);
    fx.seq.check().unwrap();
}

#[test]
fn fades_follow_a_non_ripple_speed_change() {
    // #918: faster without ripple shortens the clip; the fade-out stays on the new out point.
    let mut fx = Fx::new();
    let v1 = fx.v(0);
    let a = fx.put(v1, 0, 100, 0);
    fx.seq.track_mut(v1).unwrap().transitions = vec![Transition {
        id: TransitionId(1),
        effect: filmcraft_project::find_effect("cross_dissolve").unwrap().instance(),
        start: f(90),
        duration: f(10),
        from: Some(a),
        to: None,
        align: Default::default(),
        reverse: false,
    }];
    let mut n = fx.next;
    set_speed(&mut fx.seq, a, 2.0, false, false, &mut Fx::ctx(&mut n)).unwrap();
    let tr = &fx.seq.track(v1).unwrap().transitions[0];
    assert_eq!(fx.spans(v1), vec![(0, 50)]);
    assert_eq!((tr.start, tr.duration), (f(40), f(10)));
    fx.seq.check().unwrap();
}

/// A regular trim or a non-ripple speed change that shortens one of the two clips of a transition
/// keeps the transition within them, and its stored alignment follows where it now sits on the cut.
#[test]
fn a_transition_stays_within_its_clips_after_a_regular_trim_or_speed_change() {
    for (case, expected) in [("Out trim of the second clip", 7), ("In trim of the first clip", 9), ("speed change of the second clip", 7)] {
        let mut fx = Fx::new();
        let v1 = fx.v(0);
        let a = fx.put(v1, 0, 10, 10);
        let b = fx.put(v1, 10, 10, 10);
        fx.seq.track_mut(v1).unwrap().transitions = vec![Transition {
            id: TransitionId(1),
            effect: filmcraft_project::find_effect("cross_dissolve").unwrap().instance(),
            start: f(8),
            duration: f(4),
            from: Some(a),
            to: Some(b),
            align: filmcraft_project::TransitionAlign::EndAtCut,
            reverse: false,
        }];
        let mut n = fx.next;
        match case {
            "Out trim of the second clip" => {
                trim(&mut fx.seq, b, Edge::Out, TrimMode::Regular, -f(9), &mut Fx::ctx(&mut n)).unwrap();
            }
            "In trim of the first clip" => {
                trim(&mut fx.seq, a, Edge::In, TrimMode::Regular, f(9), &mut Fx::ctx(&mut n)).unwrap();
            }
            _ => set_speed(&mut fx.seq, b, 10.0, false, false, &mut Fx::ctx(&mut n)).unwrap(),
        }
        let tr = &fx.seq.track(v1).unwrap().transitions[0];
        assert_eq!((tr.start, tr.duration), (f(expected), f(4)), "{case}");
        assert_eq!(tr.align, filmcraft_project::TransitionAlign::CenterAtCut, "{case}");
        fx.seq.check().unwrap();
    }
}

/// A regular trim that leaves the two clips of a transition shorter than it, together, shortens
/// the transition to the clips.
#[test]
fn a_regular_trim_shortens_a_transition_longer_than_its_clips() {
    let mut fx = Fx::new();
    let v1 = fx.v(0);
    let a = fx.put(v1, 0, 2, 10);
    let b = fx.put(v1, 2, 10, 10);
    fx.seq.track_mut(v1).unwrap().transitions = vec![Transition {
        id: TransitionId(1),
        effect: filmcraft_project::find_effect("cross_dissolve").unwrap().instance(),
        start: f(0),
        duration: f(4),
        from: Some(a),
        to: Some(b),
        align: filmcraft_project::TransitionAlign::StartAtCut,
        reverse: false,
    }];
    let mut n = fx.next;
    trim(&mut fx.seq, b, Edge::Out, TrimMode::Regular, -f(9), &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!(fx.spans(v1), vec![(0, 2), (2, 1)]);
    let tr = &fx.seq.track(v1).unwrap().transitions[0];
    assert_eq!((tr.start, tr.duration), (f(0), f(3)), "the transition covers both clips and no more");
    assert_eq!(tr.align, filmcraft_project::TransitionAlign::CenterAtCut);
    fx.seq.check().unwrap();
}

/// A crossfade needs both clips and their cut; a fade needs only its clip.
#[test]
fn orphan_transitions_are_ones_whose_clips_are_gone_or_apart() {
    let mut fx = Fx::new();
    let v1 = fx.v(0);
    let a = fx.put(v1, 0, 10, 0);
    let b = fx.put(v1, 10, 10, 0);
    let c = fx.put(v1, 25, 10, 0);
    let tr = |id, from, to| Transition {
        id: TransitionId(id),
        effect: filmcraft_project::find_effect("cross_dissolve").unwrap().instance(),
        start: f(8),
        duration: f(4),
        from,
        to,
        align: Default::default(),
        reverse: false,
    };
    let t = fx.seq.track_mut(v1).unwrap();
    t.transitions = vec![
        tr(1, Some(a), Some(b)),        // on the a|b cut: stays
        tr(2, Some(b), Some(c)),        // b and c are 5 frames apart: goes
        tr(3, Some(c), None),           // fade out of c: stays
        tr(4, Some(ClipId(999)), None), // its clip is gone: goes
        tr(5, None, None),              // joins nothing: goes
    ];
    remove_orphan_transitions(t);
    assert_eq!(t.transitions.iter().map(|x| x.id.0).collect::<Vec<_>>(), vec![1, 3]);
}

#[test]
fn transitions_travel_with_moved_clips() {
    // V1: a [0,10) fading in, b [10,20), c [20,30); b→c crossfade, c fading out
    let mut fx = Fx::new();
    let (v1, v2) = (fx.v(0), fx.v(1));
    let a = fx.put(v1, 0, 10, 10);
    let b = fx.put(v1, 10, 10, 10);
    let c = fx.put(v1, 20, 10, 10);
    let tr = |id, start, from, to| Transition {
        id: TransitionId(id),
        effect: filmcraft_project::find_effect("cross_dissolve").unwrap().instance(),
        start: f(start),
        duration: f(4),
        from,
        to,
        align: Default::default(),
        reverse: false,
    };
    fx.seq.track_mut(v1).unwrap().transitions = vec![tr(1, 0, None, Some(a)), tr(2, 18, Some(b), Some(c)), tr(3, 26, Some(c), None)];
    let at = |fx: &Fx, track: TrackId| -> Vec<(u64, i64)> { fx.seq.track(track).unwrap().transitions.iter().map(|t| (t.id.0, R.frame_at(t.start))).collect() };
    let mut n = fx.next;
    // a fade at a clip's edge goes with it, to another track too
    move_items(&mut fx.seq, &[(a, v2, f(40))], false, &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!((at(&fx, v1), at(&fx, v2)), (vec![(2, 18), (3, 26)], vec![(1, 40)]));
    // a cut whose two clips move together keeps its transition, in an insert move as well
    move_items(&mut fx.seq, &[(b, v1, f(60)), (c, v1, f(70))], true, &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!(at(&fx, v1), vec![(2, 68), (3, 76)]);
    // a crossfade whose partner stays behind is dropped; the moving clip's own fade stays with it
    move_items(&mut fx.seq, &[(c, v1, f(90))], false, &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!(at(&fx, v1), vec![(3, 96)]);
    fx.seq.check().unwrap();
}

#[test]
fn rate_stretch_and_speed() {
    let mut fx = Fx::new();
    let v1 = fx.v(0);
    let a = fx.put(v1, 0, 10, 0);
    let mut n = fx.next;
    let s = rate_stretch(&mut fx.seq, a, Edge::Out, f(10), &mut Fx::ctx(&mut n)).unwrap();
    assert!((s - 0.5).abs() < 1e-9);
    set_speed(&mut fx.seq, a, 2.0, false, true, &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!(fx.spans(v1), vec![(0, 5)]);
}

#[test]
fn speed_change_with_ripple_moves_sync_locked_captions() {
    use filmcraft_project::{Caption, CaptionFormat, CaptionTrack};
    for speed in [2.0, 0.5] {
        let mut fx = Fx::new();
        let v1 = fx.v(0);
        let a = fx.put(v1, 0, 10, 0);
        let later = fx.put(v1, 10, 10, 0);
        let mut tr = CaptionTrack::new(TrackId(900), "c".into(), CaptionFormat::Subtitle);
        tr.captions.push(Caption { id: ClipId(1), start: f(12), duration: f(2), text: "x".into(), speaker: None, cue_id: None, settings: String::new() });
        fx.seq.caption_tracks.push(tr);
        let mut n = fx.next;
        set_speed(&mut fx.seq, a, speed, false, true, &mut Fx::ctx(&mut n)).unwrap();
        let clip_moved = fx.seq.find_item(later).unwrap().1.start - f(10);
        assert_ne!(clip_moved, Tick::ZERO);
        let caption_moved = fx.seq.find_caption(ClipId(1)).unwrap().1.start - f(12);
        assert_eq!(caption_moved, clip_moved, "speed {speed}: the caption did not move with the later clip");
    }
}

#[test]
fn speed_change_with_ripple_retimes_the_captions_over_the_clip() {
    // a 10-frame clip with two-frame captions at 0, 3, 6 and 8, and one at 12 after the clip:
    // the speed change plays the same material faster or slower, so the captions over the clip
    // are retimed with it (none is deleted) and the later one moves with the later clips
    use filmcraft_project::{Caption, CaptionFormat, CaptionTrack};
    let half = |n: i64| Tick(f(n).0 / 2);
    for (speed, expected) in [
        (2.0, vec![(f(0), half(2)), (half(3), half(2)), (f(3), half(2)), (f(4), half(2)), (f(7), f(2))]),
        (0.5, vec![(f(0), f(4)), (f(6), f(4)), (f(12), f(4)), (f(16), f(4)), (f(22), f(2))]),
    ] {
        let mut fx = Fx::new();
        let v1 = fx.v(0);
        let a = fx.put(v1, 0, 10, 0);
        fx.put(v1, 10, 10, 0);
        let mut tr = CaptionTrack::new(TrackId(900), "c".into(), CaptionFormat::Subtitle);
        for (i, start) in [0, 3, 6, 8, 12].into_iter().enumerate() {
            tr.captions.push(Caption {
                id: ClipId(1 + i as u64),
                start: f(start),
                duration: f(2),
                text: "x".into(),
                speaker: None,
                cue_id: None,
                settings: String::new(),
            });
        }
        fx.seq.caption_tracks.push(tr);
        let mut n = fx.next;
        set_speed(&mut fx.seq, a, speed, false, true, &mut Fx::ctx(&mut n)).unwrap();
        let got: Vec<(Tick, Tick)> = fx.seq.caption_tracks[0].captions.iter().map(|c| (c.start, c.duration)).collect();
        assert_eq!(got, expected, "speed {speed}");
    }
}

#[test]
fn linked_speed_change_retimes_each_caption_with_its_own_clip() {
    // a split edit: picture [0,10), its sound [0,14), later clips after both, and a caption at
    // [12,14) over the sound only. At 2x the sound plays in [0,7) and at 0.5x in [0,28), so the
    // caption is retimed to [6,7) or [24,28) with it, whichever member of the group comes first.
    use filmcraft_project::{Caption, CaptionFormat, CaptionTrack};
    for (speed, order, expected) in [(2.0, false, (f(6), f(1))), (2.0, true, (f(6), f(1))), (0.5, false, (f(24), f(4))), (0.5, true, (f(24), f(4)))] {
        let mut fx = Fx::new();
        let (v1, a1) = (fx.v(0), fx.a(0));
        let a = fx.put(v1, 0, 10, 0);
        fx.put(v1, 10, 10, 0);
        let sound = fx.put(a1, 0, 14, 0);
        fx.put(a1, 14, 10, 0);
        let mut tr = CaptionTrack::new(TrackId(900), "c".into(), CaptionFormat::Subtitle);
        tr.captions.push(Caption { id: ClipId(1), start: f(12), duration: f(2), text: "x".into(), speaker: None, cue_id: None, settings: String::new() });
        fx.seq.caption_tracks.push(tr);
        let group = if order { [sound, a] } else { [a, sound] };
        let mut n = fx.next;
        set_speed_group(&mut fx.seq, &group, speed, false, true, &mut Fx::ctx(&mut n)).unwrap();
        let c = fx.seq.find_caption(ClipId(1)).unwrap().1;
        assert_eq!((c.start, c.duration), expected, "speed {speed}, sound first: {order}");
    }
    // the sound starts 10 frames before the picture: sound [0,50), picture [10,60), captions at
    // [0,8), [8,12) and [12,20). At 0.5x the sound plays in [0,100), and the captions stay in
    // order with it, none lost
    for order in [false, true] {
        let mut fx = Fx::new();
        let (v1, a1) = (fx.v(0), fx.a(0));
        let a = fx.put(v1, 10, 50, 0);
        fx.put(v1, 60, 10, 0);
        let sound = fx.put(a1, 0, 50, 0);
        fx.put(a1, 50, 10, 0);
        let mut tr = CaptionTrack::new(TrackId(900), "c".into(), CaptionFormat::Subtitle);
        for (i, (start, len)) in [(0, 8), (8, 4), (12, 8)].into_iter().enumerate() {
            tr.captions.push(Caption {
                id: ClipId(1 + i as u64),
                start: f(start),
                duration: f(len),
                text: "x".into(),
                speaker: None,
                cue_id: None,
                settings: String::new(),
            });
        }
        fx.seq.caption_tracks.push(tr);
        let group = if order { [sound, a] } else { [a, sound] };
        let mut n = fx.next;
        set_speed_group(&mut fx.seq, &group, 0.5, false, true, &mut Fx::ctx(&mut n)).unwrap();
        let got: Vec<(Tick, Tick)> = fx.seq.caption_tracks[0].captions.iter().map(|c| (c.start, c.duration)).collect();
        assert_eq!(got, vec![(f(0), f(16)), (f(16), f(8)), (f(24), f(16))], "sound first: {order}");
    }
}

#[test]
fn linked_rate_stretch_uses_the_tighter_neighbour() {
    // picture and sound are 60 frames; a later clip on A1 starts at 70, so the sound has only 10
    // frames of room. Stretching the pair +20 must not leave the picture at 80f / 0.75x and the
    // sound at 70f / 6/7x while still linked.
    let mut fx = Fx::new();
    let (v1, a1) = (fx.v(0), fx.a(0));
    let pic = fx.put(v1, 0, 60, 0);
    let snd = fx.put(a1, 0, 60, 0);
    fx.put(a1, 70, 10, 0);
    for c in [pic, snd] {
        fx.seq.find_item_mut(c).unwrap().1.link = Some(1);
    }
    let mut n = fx.next;
    let speed = rate_stretch_items(&mut fx.seq, &[pic, snd], Edge::Out, f(20), &mut Fx::ctx(&mut n)).unwrap();
    assert!((speed - 60.0 / 70.0).abs() < 1e-9);
    let (p, s) = (fx.seq.find_item(pic).unwrap().1, fx.seq.find_item(snd).unwrap().1);
    assert_eq!((R.frame_at(p.duration), R.frame_at(s.duration)), (70, 70));
    assert!((p.speed - s.speed).abs() < 1e-12);
    assert_eq!(fx.spans(a1), vec![(0, 70), (70, 10)]);
    fx.seq.check().unwrap();
}

#[test]
fn speed_on_a_linked_group_ripples_once() {
    // V1: a [0,10), b [10,20). A1: a's sound [0,10), b's sound [10,20).
    let build = |sound_len: i64| {
        let mut fx = Fx::new();
        let (v1, a1) = (fx.v(0), fx.a(0));
        let a = fx.put(v1, 0, 10, 0);
        fx.put(v1, 10, 10, 0);
        let sound = fx.put(a1, 0, sound_len, 0);
        fx.put(a1, sound_len, 10, 0);
        (fx, a, sound)
    };
    for (speed, picture, later) in [(0.5, (0, 20), (20, 10)), (2.0, (0, 5), (5, 10))] {
        let (mut fx, a, sound) = build(10);
        let mut n = fx.next;
        set_speed_group(&mut fx.seq, &[a, sound], speed, false, true, &mut Fx::ctx(&mut n)).unwrap();
        assert_eq!((fx.spans(fx.v(0)), fx.spans(fx.a(0))), (vec![picture, later], vec![picture, later]), "{speed}");
    }
    // a split edit: the sound is 4 longer. Later clips move by the larger change, on both tracks.
    let (mut fx, a, sound) = build(14);
    let mut n = fx.next;
    set_speed_group(&mut fx.seq, &[a, sound], 0.5, false, true, &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!((fx.spans(fx.v(0)), fx.spans(fx.a(0))), (vec![(0, 20), (24, 10)], vec![(0, 28), (28, 10)]));
    let (mut fx, a, sound) = build(14);
    let mut n = fx.next;
    set_speed_group(&mut fx.seq, &[a, sound], 2.0, false, true, &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!((fx.spans(fx.v(0)), fx.spans(fx.a(0))), (vec![(0, 5), (5, 10)], vec![(0, 7), (9, 10)]));
    fx.seq.check().unwrap();
    // two clips of one track are not one group; a missing clip changes nothing
    let (mut fx, a, _) = build(10);
    let b = fx.seq.video_tracks[0].items[1].id;
    let before = fx.seq.clone();
    let mut n = fx.next;
    assert!(set_speed_group(&mut fx.seq, &[a, b], 2.0, false, true, &mut Fx::ctx(&mut n)).is_err());
    assert!(set_speed_group(&mut fx.seq, &[a, ClipId(1)], 2.0, false, true, &mut Fx::ctx(&mut n)).is_err());
    assert_eq!(fx.seq, before);
}

#[test]
fn move_with_insert_and_overwrite() {
    let mut fx = Fx::new();
    let (v1, v2) = (fx.v(0), fx.v(1));
    let a = fx.put(v1, 0, 10, 0);
    fx.put(v2, 0, 30, 0);
    let mut n = fx.next;
    move_items(&mut fx.seq, &[(a, v2, f(5))], false, &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!(fx.spans(v1), vec![]);
    assert_eq!(fx.spans(v2), vec![(0, 5), (5, 10), (15, 15)]);
}

#[derive(Debug, Clone)]
enum Op {
    Over(usize, i64, i64),
    Ins(usize, i64, i64),
    Razor(i64),
    Extract(i64, i64),
    TrimOut(usize, i64),
    Ripple(usize),
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        (0usize..3, 0i64..200, 1i64..50).prop_map(|(t, s, d)| Op::Over(t, s, d)),
        (0usize..3, 0i64..200, 1i64..50).prop_map(|(t, s, d)| Op::Ins(t, s, d)),
        (0i64..250).prop_map(Op::Razor),
        (0i64..200, 1i64..30).prop_map(|(s, d)| Op::Extract(s, d)),
        (0usize..20, -20i64..20).prop_map(|(i, d)| Op::TrimOut(i, d)),
        (0usize..20).prop_map(Op::Ripple),
    ]
}

proptest! {
    #[test]
    fn never_overlaps(ops in proptest::collection::vec(op(), 1..40)) {
        let mut fx = Fx::new();
        let tracks = [fx.v(0), fx.v(1), fx.a(0)];
        for o in ops {
            let mut n = fx.next;
            match o {
                Op::Over(t, s, d) => { let it = fx.item(s, d, 0); n = fx.next; let _ = overwrite(&mut fx.seq, vec![(tracks[t], it)], &mut Fx::ctx(&mut n)); }
                Op::Ins(t, s, d) => { let it = fx.item(s, d, 0); n = fx.next; let _ = insert(&mut fx.seq, vec![(tracks[t], it)], &mut Fx::ctx(&mut n)); }
                Op::Razor(t) => { razor(&mut fx.seq, &[], f(t), &mut Fx::ctx(&mut n)); }
                Op::Extract(s, d) => { extract(&mut fx.seq, &[tracks[0]], TimeRange::new(f(s), f(d)), &mut Fx::ctx(&mut n)); }
                Op::TrimOut(i, d) => {
                    let ids: Vec<ClipId> = fx.seq.all_tracks().flat_map(|t| t.items.iter().map(|x| x.id)).collect();
                    if let Some(c) = ids.get(i) { let _ = trim(&mut fx.seq, *c, Edge::Out, TrimMode::Regular, f(d), &mut Fx::ctx(&mut n)); }
                }
                Op::Ripple(i) => {
                    let ids: Vec<ClipId> = fx.seq.all_tracks().flat_map(|t| t.items.iter().map(|x| x.id)).collect();
                    if let Some(c) = ids.get(i) { let _ = ripple_delete_items(&mut fx.seq, &[*c]); }
                }
            }
            fx.next = fx.next.max(n);
            prop_assert!(fx.seq.check().is_ok(), "{:?}", fx.seq.check());
            for t in fx.seq.all_tracks() { for i in &t.items { prop_assert!(i.start >= Tick::ZERO); } }
        }
    }

    #[test]
    fn insert_then_extract_is_identity(s in 0i64..100, d in 1i64..40) {
        let mut fx = Fx::new();
        let (v1, a1) = (fx.v(0), fx.a(0));
        fx.put(v1, 0, 60, 0);
        fx.put(v1, 70, 30, 100);
        fx.put(a1, 10, 80, 0);
        let before: Vec<Vec<(i64, i64)>> = [v1, a1].iter().map(|t| fx.spans(*t)).collect();
        let it = fx.item(s, d, 0);
        let mut n = fx.next;
        insert(&mut fx.seq, vec![(v1, it)], &mut Fx::ctx(&mut n)).unwrap();
        extract(&mut fx.seq, &[v1], TimeRange::new(f(s), f(d)), &mut Fx::ctx(&mut n));
        // content ranges are identical after merging split pieces
        for (k, t) in [v1, a1].iter().enumerate() {
            let merged = merge(fx.spans(*t));
            prop_assert_eq!(merged, merge(before[k].clone()));
        }
    }
}

fn merge(v: Vec<(i64, i64)>) -> Vec<(i64, i64)> {
    let mut out: Vec<(i64, i64)> = Vec::new();
    for (s, d) in v {
        if let Some(last) = out.last_mut()
            && last.0 + last.1 == s
        {
            last.1 += d;
            continue;
        }
        out.push((s, d));
    }
    out
}

#[test]
fn speed_change_keeps_clip_edges_on_frames() {
    // V1: a [0,30), b [30,60). At 70% a's 30 source frames last 42.86 frames: a takes 42 whole
    // frames, as the Speed/Duration dialog reads it, and the ripple moves b by whole frames.
    let mut fx = Fx::new();
    let v1 = fx.v(0);
    let a = fx.put(v1, 0, 30, 0);
    fx.put(v1, 30, 30, 0);
    let mut n = fx.next;
    set_speed(&mut fx.seq, a, 0.7, false, true, &mut Fx::ctx(&mut n)).unwrap();
    let items = &fx.seq.video_tracks[0].items;
    assert_eq!((items[0].start, items[0].duration, items[1].start), (f(0), f(42), f(42)));
    assert_eq!(items[0].speed, 0.7);
    // other lengths and speeds, with and without a ripple: every edge stays on a frame, and the
    // clip reads no further into its source than before (at 1.00001, 30 frames would read past it)
    for (len, speed) in [(1, 0.7), (7, 0.45), (10, 0.333), (13, 1.5), (30, 2.5), (24, 3.0), (30, 1.00001)] {
        for ripple in [false, true] {
            let mut fx = Fx::new();
            let v1 = fx.v(0);
            let a = fx.put(v1, 0, len, 0);
            fx.put(v1, 100, 10, 0);
            let mut n = fx.next;
            set_speed(&mut fx.seq, a, speed, false, ripple, &mut Fx::ctx(&mut n)).unwrap();
            for it in &fx.seq.video_tracks[0].items {
                assert_eq!((R.snap(it.start), R.snap(it.end())), (it.start, it.end()), "{len} frames at {speed}, ripple {ripple}");
                assert!(it.duration >= f(1), "{len} frames at {speed}, ripple {ripple}");
            }
            let (_, it) = fx.seq.find_item(a).unwrap();
            assert!(it.source_out() <= f(len), "{len} frames at {speed}, ripple {ripple}");
        }
    }
}

#[test]
fn speed_change_at_37_fps_keeps_clip_edges_on_frames() {
    // At 37 fps a frame is 6_865_297_297.3 ticks, so n frames counted from frame 1 can be a tick
    // shorter than the first n frames. V1: a plays frames 1 to 3, b starts at frame 3. At 45% a's
    // 2 frames last 4.44 frames: a takes 4, and both a's end and b's new start are frame 5.
    let r = FrameRate { num: 37, den: 1 };
    let mut fx = Fx::new();
    fx.seq.settings.frame_rate = r;
    let v1 = fx.v(0);
    let mut a = fx.item(0, 0, 0);
    (a.start, a.duration) = (r.tick_of(1), r.tick_of(3) - r.tick_of(1));
    let mut b = fx.item(0, 0, 0);
    (b.start, b.duration) = (r.tick_of(3), r.tick_of(5) - r.tick_of(3));
    let (a_id, b_id) = (a.id, b.id);
    let mut n = fx.next;
    overwrite(&mut fx.seq, vec![(v1, a), (v1, b)], &mut Fx::ctx(&mut n)).unwrap();
    set_speed(&mut fx.seq, a_id, 0.45, false, true, &mut Fx::ctx(&mut n)).unwrap();
    let (_, a) = fx.seq.find_item(a_id).unwrap();
    assert_eq!((a.start, a.end()), (r.tick_of(1), r.tick_of(5)));
    let (_, b) = fx.seq.find_item(b_id).unwrap();
    assert_eq!(b.start, r.tick_of(5));
}

#[test]
fn a_duration_typed_in_the_speed_dialog_applies_exactly() {
    // The Speed/Duration dialog sends a typed Duration as the speed that gives it, length × speed
    // × 100 / typed length, and the command divides by 100. For each (clip length, earlier speed,
    // typed length) the clip must take exactly the typed length. In the 2.4-hour and 8.9-hour
    // cases float rounding puts the exact length one and two ticks short of the typed frame.
    for (len, first, typed) in [
        (30, 1.0, 43),
        (24, 1.0, 7),
        (100, 1.0, 333),
        (1, 1.0, 97),
        (43, 25.0 / 43.0, 100),
        (30, 0.7, 40),
        (30, 2.5, 13),
        (211_253, 1.0, 587_933),
        (768_759, 1.0, 1_184_085),
    ] {
        let mut fx = Fx::new();
        let v1 = fx.v(0);
        let a = fx.put(v1, 0, len, 0);
        let mut n = fx.next;
        set_speed(&mut fx.seq, a, first, false, true, &mut Fx::ctx(&mut n)).unwrap();
        let (dur, was) = fx.seq.find_item(a).map(|(_, it)| (it.duration, it.speed)).unwrap();
        let speed = dur.0 as f64 * was * 100.0 / f(typed).0 as f64 / 100.0;
        set_speed(&mut fx.seq, a, speed, false, true, &mut Fx::ctx(&mut n)).unwrap();
        let (_, it) = fx.seq.find_item(a).unwrap();
        assert_eq!(it.duration, f(typed), "{len} frames at {first}, typed as {typed}");
    }
}

#[test]
fn unused_kind_import() {
    let _ = TrackKind::Video;
}

#[test]
fn hostile_speeds_are_refused_or_clamped_never_overflow() {
    // a tiny speed used to saturate the new duration to i64::MAX, then the ripple shift overflowed
    for speed in [1e-7, 1e-300, f64::MIN_POSITIVE, f64::NAN, f64::INFINITY, -1.0, 0.0] {
        let mut fx = Fx::new();
        let v1 = fx.v(0);
        let a = fx.put(v1, 0, 10, 10);
        let _b = fx.put(v1, 10, 10, 10);
        let before = fx.seq.clone();
        let mut n = fx.next;
        let r = set_speed_group(&mut fx.seq, &[a], speed, false, true, &mut Fx::ctx(&mut n));
        match r {
            Ok(()) => fx.seq.check().unwrap(),
            Err(_) => assert_eq!(format!("{:?}", fx.seq), format!("{before:?}"), "{speed}: a refused edit changes nothing"),
        }
    }
}

#[test]
fn shorter_head_into_an_l_cut_keeps_the_earlier_sound_where_it_is() {
    // V1: a [0,10), b [10,20), c [20,30). a's sound on sync-locked A1 runs 3 into b: [0,13) (an L
    // cut). b loses 3 at its head: a never moves, so its sound stays and the L cut still ends at 13.
    let mut fx = Fx::new();
    let (v1, a1) = (fx.v(0), fx.a(0));
    let a = fx.put(v1, 0, 10, 0);
    let b = fx.put(v1, 10, 10, 0);
    fx.put(v1, 20, 10, 0);
    let a_sound = fx.put(a1, 0, 13, 0);
    for x in [a, a_sound] {
        fx.seq.find_item_mut(x).unwrap().1.link = Some(7);
    }
    let mut n = fx.next;
    ripple_trim_group(&mut fx.seq, &[b], Edge::In, f(3), &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!((fx.spans(v1), fx.spans(a1)), (vec![(0, 10), (10, 7), (17, 10)], vec![(0, 13)]));
    fx.seq.check().unwrap();

    // later material on A1 moves up with the pictures; landing on the L cut's sound refuses
    let later = fx.put(a1, 15, 5, 0);
    assert!(matches!(ripple_trim_group(&mut fx.seq, &[b], Edge::In, f(3), &mut Fx::ctx(&mut n)), Err(EditError::SyncLockConflict(_))));
    assert_eq!(fx.spans(a1), vec![(0, 13), (15, 5)], "unchanged on failure");
    fx.seq.find_item_mut(later).unwrap().1.start = f(20);
    ripple_trim_group(&mut fx.seq, &[b], Edge::In, f(2), &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!((fx.spans(v1), fx.spans(a1)), (vec![(0, 10), (10, 5), (15, 10)], vec![(0, 13), (18, 5)]));

    // unlinked material across the cut (a music bed) still refuses
    let mut fx = Fx::new();
    let (v1, a1) = (fx.v(0), fx.a(0));
    fx.put(v1, 0, 10, 0);
    let b = fx.put(v1, 10, 10, 0);
    fx.put(a1, 0, 13, 0);
    let mut n = fx.next;
    assert!(matches!(ripple_trim_group(&mut fx.seq, &[b], Edge::In, f(3), &mut Fx::ctx(&mut n)), Err(EditError::SyncLockConflict(_))));
    // so does a link with no partner left
    fx.seq.track_mut(a1).unwrap().items[0].link = Some(9);
    assert!(matches!(ripple_trim_group(&mut fx.seq, &[b], Edge::In, f(3), &mut Fx::ctx(&mut n)), Err(EditError::SyncLockConflict(_))));

    // a linked cutaway across the cut whose own partner reaches past it too is no L cut: it refuses
    let mut fx = Fx::new();
    let (v1, v2, a1) = (fx.v(0), fx.v(1), fx.a(0));
    fx.put(v1, 0, 10, 0);
    let b = fx.put(v1, 10, 10, 0);
    fx.put(v1, 20, 10, 0);
    let x = fx.put(v2, 5, 20, 0);
    let xs = fx.put(a1, 5, 20, 0);
    for c in [x, xs] {
        fx.seq.find_item_mut(c).unwrap().1.link = Some(7);
    }
    let mut n = fx.next;
    assert!(matches!(ripple_trim_group(&mut fx.seq, &[b], Edge::In, f(3), &mut Fx::ctx(&mut n)), Err(EditError::SyncLockConflict(_))));
}

#[test]
fn shorter_head_closes_the_stretch_after_the_cut_on_sync_locked_tracks() {
    // V1: a [0,10), b [10,20). a's sound on sync-locked A1 runs up to the cut: [0,10). b loses 3 at
    // its head; the stretch that closes is [10,13), where A1 is empty, so nothing refuses.
    for group in [false, true] {
        let mut fx = Fx::new();
        let (v1, a1) = (fx.v(0), fx.a(0));
        fx.put(v1, 0, 10, 0);
        let b = fx.put(v1, 10, 10, 0);
        fx.put(v1, 20, 10, 0);
        fx.put(a1, 0, 10, 0);
        let later = fx.put(a1, 20, 5, 0);
        let mut n = fx.next;
        if group {
            ripple_trim_group(&mut fx.seq, &[b], Edge::In, f(3), &mut Fx::ctx(&mut n)).unwrap();
        } else {
            trim(&mut fx.seq, b, Edge::In, TrimMode::Ripple, f(3), &mut Fx::ctx(&mut n)).unwrap();
        }
        assert_eq!((fx.spans(v1), fx.spans(a1)), (vec![(0, 10), (10, 7), (17, 10)], vec![(0, 10), (17, 5)]), "group {group}");
        // material inside the stretch that closes still refuses
        fx.seq.find_item_mut(later).unwrap().1.start = f(11);
        let r = if group {
            ripple_trim_group(&mut fx.seq, &[b], Edge::In, f(2), &mut Fx::ctx(&mut n))
        } else {
            trim(&mut fx.seq, b, Edge::In, TrimMode::Ripple, f(2), &mut Fx::ctx(&mut n))
        };
        assert!(matches!(r, Err(EditError::SyncLockConflict(_))), "group {group}");
    }
    // a clip on a sync-locked track that starts at the cut stays put while the pictures after it move
    // up: only the stretch after the cut sees it (the old stretch, before the cut, let it through)
    for group in [false, true] {
        let mut fx = Fx::new();
        let (v1, a1) = (fx.v(0), fx.a(0));
        fx.put(v1, 0, 10, 0);
        let b = fx.put(v1, 10, 10, 0);
        fx.put(v1, 20, 10, 0);
        fx.put(a1, 10, 5, 0);
        let mut n = fx.next;
        let r = if group {
            ripple_trim_group(&mut fx.seq, &[b], Edge::In, f(3), &mut Fx::ctx(&mut n))
        } else {
            trim(&mut fx.seq, b, Edge::In, TrimMode::Ripple, f(3), &mut Fx::ctx(&mut n))
        };
        assert!(matches!(r, Err(EditError::SyncLockConflict(_))), "group {group}");
        assert_eq!(fx.spans(v1), vec![(0, 10), (10, 10), (20, 10)], "unchanged on failure");
    }
}

#[test]
fn roll_reversed_clips_keeps_media_mapping() {
    let mut fx = Fx::new();
    let v = fx.v(0);
    let mut a = fx.item(0, 30, 20);
    a.reverse = true;
    let mut b = fx.item(30, 30, 50);
    b.reverse = true;
    let (ia, ib) = (a.id, b.id);
    fx.seq.track_mut(v).unwrap().items.extend([a, b]);
    let mut n = 0;
    roll(&mut fx.seq, ia, ib, f(10), &mut Fx::ctx(&mut n)).unwrap();
    let (_, l) = fx.seq.find_item(ia).unwrap();
    assert_eq!((l.start, l.duration, l.source_in), (f(0), f(40), f(10)));
    let (_, r) = fx.seq.find_item(ib).unwrap();
    assert_eq!((r.start, r.duration, r.source_in), (f(40), f(20), f(50)));
}

/// A rolling edit moves the transition on its cut with the cut, and stops where the transition
/// would leave one of its two clips.
#[test]
fn roll_keeps_the_transition_on_its_clips() {
    let mut fx = Fx::new();
    let v1 = fx.v(0);
    let a = fx.put(v1, 0, 10, 10);
    let b = fx.put(v1, 10, 10, 10);
    fx.seq.track_mut(v1).unwrap().transitions = vec![Transition {
        id: TransitionId(1),
        effect: filmcraft_project::find_effect("cross_dissolve").unwrap().instance(),
        start: f(8),
        duration: f(4),
        from: Some(a),
        to: Some(b),
        align: Default::default(),
        reverse: false,
    }];
    let mut n = fx.next;
    // left: the transition reaches the sequence start after 8 frames, not the 9 the clips allow
    assert_eq!(roll(&mut fx.seq, a, b, -f(9), &mut Fx::ctx(&mut n)).unwrap(), -f(8));
    assert_eq!(fx.spans(v1), vec![(0, 2), (2, 18)]);
    let tr = &fx.seq.track(v1).unwrap().transitions[0];
    assert_eq!((tr.start, tr.duration), (f(0), f(4)), "the transition moved with the cut");
    // right: it reaches the end of the second clip after 16 frames, not 17
    assert_eq!(roll(&mut fx.seq, a, b, f(17), &mut Fx::ctx(&mut n)).unwrap(), f(16));
    assert_eq!(fx.spans(v1), vec![(0, 18), (18, 2)]);
    let tr = &fx.seq.track(v1).unwrap().transitions[0];
    assert_eq!((tr.start, tr.duration), (f(16), f(4)));
    fx.seq.check().unwrap();
}

/// A ripple trim or a slide that moves a cut close to the start of its first clip keeps the
/// transition on that cut within its two clips, and its stored alignment follows: an End at Cut
/// transition that now crosses the cut is stored as centered (Custom Start has no variant).
#[test]
fn edits_that_move_a_cut_keep_its_transition_on_its_clips() {
    for slide_it in [false, true] {
        let mut fx = Fx::new();
        let v1 = fx.v(0);
        let a = fx.put(v1, 0, 10, 10);
        let b = fx.put(v1, 10, 10, 10);
        fx.put(v1, 20, 10, 10);
        fx.seq.track_mut(v1).unwrap().transitions = vec![Transition {
            id: TransitionId(1),
            effect: filmcraft_project::find_effect("cross_dissolve").unwrap().instance(),
            start: f(6),
            duration: f(4),
            from: Some(a),
            to: Some(b),
            align: TransitionAlign::EndAtCut,
            reverse: false,
        }];
        let mut n = fx.next;
        if slide_it {
            slide(&mut fx.seq, b, -f(9), &mut Fx::ctx(&mut n)).unwrap();
        } else {
            trim(&mut fx.seq, a, Edge::Out, TrimMode::Ripple, -f(9), &mut Fx::ctx(&mut n)).unwrap();
        }
        let t = fx.seq.track(v1).unwrap();
        let (cut, a_start) = (t.item(b).unwrap().start, t.item(a).unwrap().start);
        assert_eq!(cut, f(1), "slide {slide_it}");
        let tr = &t.transitions[0];
        assert_eq!((tr.start, tr.duration), (a_start, f(4)), "slide {slide_it}: the transition starts with its first clip");
        assert_eq!(tr.align, TransitionAlign::CenterAtCut, "slide {slide_it}");
        fx.seq.check().unwrap();
    }
}

/// A ripple trim that shortens the second clip from its end leaves the cut where it is, and the
/// transition on that cut still stays within its two clips.
#[test]
fn a_ripple_trim_of_the_second_clips_end_keeps_the_transition_within_it() {
    let mut fx = Fx::new();
    let v1 = fx.v(0);
    let a = fx.put(v1, 0, 10, 10);
    let b = fx.put(v1, 10, 10, 10);
    fx.seq.track_mut(v1).unwrap().transitions = vec![Transition {
        id: TransitionId(1),
        effect: filmcraft_project::find_effect("cross_dissolve").unwrap().instance(),
        start: f(8),
        duration: f(4),
        from: Some(a),
        to: Some(b),
        align: TransitionAlign::CenterAtCut,
        reverse: false,
    }];
    let mut n = fx.next;
    trim(&mut fx.seq, b, Edge::Out, TrimMode::Ripple, -f(9), &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!(fx.spans(v1), vec![(0, 10), (10, 1)]);
    let tr = &fx.seq.track(v1).unwrap().transitions[0];
    assert_eq!((tr.start, tr.duration), (f(7), f(4)), "the transition ends with the second clip");
    assert_eq!(tr.align, TransitionAlign::CenterAtCut);
    fx.seq.check().unwrap();
}

/// Razoring a clip leaves every frame showing the same media and effects animation as before,
/// including a frame hold whose effects keep animating (Hold Filters off).
#[test]
fn razor_keeps_the_media_and_effect_time_under_the_timeline() {
    for (speed, reverse, hold) in [(1.0, false, None), (2.0, false, None), (1.0, true, None), (1.0, false, Some(f(50))), (2.0, false, Some(f(50)))] {
        let mut fx = Fx::new();
        let v1 = fx.v(0);
        let c = fx.put(v1, 100, 40, 200);
        {
            let it = fx.seq.find_item_mut(c).unwrap().1;
            (it.speed, it.reverse, it.frame_hold) = (speed, reverse, hold);
        }
        let before = fx.seq.find_item(c).unwrap().1.clone();
        let mut n = fx.next;
        let new = razor(&mut fx.seq, &[v1], f(115), &mut Fx::ctx(&mut n));
        assert_eq!(new.len(), 1);
        let label = format!("speed {speed} reverse {reverse} hold {hold:?}");
        for t in (100..140).map(f) {
            let piece = fx.seq.track(v1).unwrap().items.iter().find(|i| i.start <= t && t < i.end()).unwrap();
            assert_eq!(piece.source_time_at(t), before.source_time_at(t), "{label}: media at {t:?}");
            assert_eq!(piece.effect_time_at(t), before.effect_time_at(t), "{label}: effects at {t:?}");
        }
    }
}

/// With Hold Filters on a frame hold is a still: its effects read the held frame, and a graphic reads
/// its layers at that time less `source_in` (Responsive Design – Time). Razoring it or trimming its
/// In edge must leave that clip-relative time alone, so the right piece keeps its `source_in`.
#[test]
fn a_held_clip_with_hold_filters_keeps_its_evaluation_origin() {
    for (speed, edit) in [(1.0, "razor"), (2.0, "razor"), (1.0, "trim in"), (1.0, "extend in")] {
        let mut fx = Fx::new();
        let v1 = fx.v(0);
        let c = fx.put(v1, 100, 40, 200);
        {
            let it = fx.seq.find_item_mut(c).unwrap().1;
            (it.speed, it.frame_hold, it.hold_filters) = (speed, Some(f(220)), true);
        }
        let before = fx.seq.find_item(c).unwrap().1.clone();
        let mut n = fx.next;
        match edit {
            "razor" => assert_eq!(razor(&mut fx.seq, &[v1], f(115), &mut Fx::ctx(&mut n)).len(), 1),
            "trim in" => assert_eq!(trim(&mut fx.seq, c, Edge::In, TrimMode::Regular, f(7), &mut Fx::ctx(&mut n)).unwrap(), f(7)),
            _ => assert_eq!(trim(&mut fx.seq, c, Edge::In, TrimMode::Regular, -f(4), &mut Fx::ctx(&mut n)).unwrap(), -f(4)),
        }
        for piece in &fx.seq.track(v1).unwrap().items {
            let t = piece.start;
            assert_eq!(piece.effect_time_at(t), before.effect_time_at(t), "speed {speed} {edit}: effects");
            assert_eq!(piece.effect_time_at(t) - piece.source_in, before.effect_time_at(t) - before.source_in, "speed {speed} {edit}: clip-relative time");
        }
    }
}

/// A frame hold extended to the left has a `source_in` below zero (it keeps its effects animation
/// in place). It needs no spare media, so Roll, Slide and Slip next to it move by what was asked.
#[test]
fn edits_next_to_a_held_clip_extended_to_the_left_move_by_what_was_asked() {
    let setup = || {
        let mut fx = Fx::new();
        let v1 = fx.v(0);
        let p = fx.put(v1, 10, 20, 100);
        let h = fx.put(v1, 70, 30, 0);
        fx.seq.find_item_mut(h).unwrap().1.frame_hold = Some(f(0));
        let mut n = fx.next;
        assert_eq!(trim(&mut fx.seq, h, Edge::In, TrimMode::Regular, -f(40), &mut Fx::ctx(&mut n)).unwrap(), -f(40));
        fx.next = n;
        assert!(fx.seq.find_item(h).unwrap().1.source_in < Tick::ZERO);
        (fx, p, h)
    };
    for d in [-f(5), f(5)] {
        let (mut fx, p, h) = setup();
        let mut n = fx.next;
        assert_eq!(roll(&mut fx.seq, p, h, d, &mut Fx::ctx(&mut n)).unwrap(), d, "roll {d:?}");
    }
    let (mut fx, p, _) = setup();
    let mut n = fx.next;
    assert_eq!(slide(&mut fx.seq, p, -f(5), &mut Fx::ctx(&mut n)).unwrap(), -f(5), "slide");
    for d in [f(1), -f(1)] {
        let (mut fx, _, h) = setup();
        let mut n = fx.next;
        assert_eq!(slip(&mut fx.seq, h, d, &mut Fx::ctx(&mut n)).unwrap(), d, "slip {d:?}");
    }
}

/// #374: moving an edge must not change which media sits under any timeline time the clip still
/// covers (the timeline's live trim preview draws its waveform from this item), and must leave the
/// item as the trim itself does.
#[test]
fn moving_an_edge_keeps_the_media_under_the_timeline() {
    let fx = Fx::new();
    let v1 = fx.v(0);
    for (speed, reverse, hold) in [(1.0, false, None), (2.0, false, None), (0.5, false, None), (1.0, true, None), (2.0, true, None), (1.0, false, Some(f(50)))]
    {
        for (edge, d) in [(Edge::In, f(7)), (Edge::In, -f(4)), (Edge::Out, -f(9)), (Edge::Out, f(3))] {
            let mut fresh = Fx::new();
            let c = fresh.put(v1, 100, 40, 200);
            {
                let it = fresh.seq.find_item_mut(c).unwrap().1;
                (it.speed, it.reverse, it.frame_hold) = (speed, reverse, hold);
            }
            let before = fresh.seq.find_item(c).unwrap().1.clone();
            let mut moved = before.clone();
            move_edge(&mut moved, edge, d, true);
            let label = format!("speed {speed} reverse {reverse} hold {hold:?} {edge:?} {d:?}");
            // every frame still covered shows the same media as before the move
            let mut t = moved.start.max(before.start);
            while t < moved.end().min(before.end()) {
                let (a, b) = (before.source_time_at(t), moved.source_time_at(t));
                assert!((a - b).0.abs() <= 1, "{label}: at {t:?} {a:?} became {b:?}");
                // effects animate through a hold (Hold Filters off), so they stay put too
                let (a, b) = (before.effect_time_at(t), moved.effect_time_at(t));
                assert!((a - b).0.abs() <= 1, "{label}: effects at {t:?} {a:?} became {b:?}");
                t += f(1);
            }
            // and the item is what the real (unclamped) trim makes of it
            let mut n = fresh.next;
            let got = trim(&mut fresh.seq, c, edge, TrimMode::Regular, d, &mut Fx::ctx(&mut n)).unwrap();
            assert_eq!(got, d, "{label}: not clamped");
            let trimmed = fresh.seq.find_item(c).unwrap().1;
            assert_eq!((trimmed.start, trimmed.duration, trimmed.source_in), (moved.start, moved.duration, moved.source_in), "{label}");
        }
    }
}

#[test]
fn trim_caption_shorter_than_min_duration_does_not_cross_bounds() {
    use filmcraft_project::{Caption, CaptionFormat, CaptionTrack};
    for edge in [Edge::In, Edge::Out] {
        let mut fx = Fx::new();
        let tid = TrackId(900);
        let mut tr = CaptionTrack::new(tid, "c".into(), CaptionFormat::Subtitle);
        for (id, start) in [(1, 0), (2, 1000)] {
            tr.captions.push(Caption {
                id: ClipId(id),
                start: Tick(start),
                duration: Tick(1000),
                text: "x".into(),
                speaker: None,
                cue_id: None,
                settings: String::new(),
            });
        }
        fx.seq.caption_tracks.push(tr);
        let ctx = Fx::ctx(&mut fx.next);
        let _ = crate::captions::trim_caption(&mut fx.seq, ClipId(2), edge, Tick(5), &ctx);
        let c = fx.seq.find_caption(ClipId(2)).unwrap().1;
        assert!(c.start >= Tick(1000), "{edge:?}: start moved back into previous caption: {:?}", c.start);
        assert!(c.duration >= Tick(1000), "{edge:?}: caption shrank: {:?}", c.duration);
    }
}

#[test]
fn ripple_delete_of_an_unknown_clip_changes_nothing() {
    let mut fx = Fx::new();
    let v = fx.v(0);
    let a = fx.put(v, 0, 10, 0);
    fx.put(v, 10, 10, 0);
    let before = fx.seq.clone();
    assert_eq!(ripple_delete_items(&mut fx.seq, &[a, ClipId(999_999)]), Err(EditError::NoItem(ClipId(999_999))));
    assert_eq!(fx.seq, before);
}
