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

fn split_before_dissolve(hold: Option<Tick>) -> (Fx, TrackId, ClipId, ClipId, Transition) {
    let mut fx = Fx::new();
    let track = fx.v(0);
    let a = fx.put(track, 0, 60, 0);
    let b = fx.put(track, 60, 60, 0);
    fx.seq.find_item_mut(a).unwrap().1.frame_hold = hold;
    let mut next = fx.next + 1;
    let split = razor_items(&mut fx.seq, &[a], f(54), &mut Fx::ctx(&mut next));
    let transition = Transition {
        id: TransitionId(1),
        effect: filmcraft_project::find_effect("cross_dissolve").unwrap().instance(),
        start: f(56),
        duration: f(8),
        from: Some(split[0]),
        to: Some(b),
        align: Default::default(),
        reverse: false,
    };
    fx.next = next;
    (fx, track, a, split[0], transition)
}

#[test]
fn dissolve_stops_where_a_graphic_uses_clip_relative_time() {
    let (mut fx, track, _, _, transition) = split_before_dissolve(None);
    let t = fx.seq.track_mut(track).unwrap();
    let span = |track: &Track| transitions::bounds(track, &transition).unwrap().0;
    let mut meta = filmcraft_project::GraphicMeta::default();
    t.items[0].graphic = Some(Box::new(meta.clone()));
    assert_eq!(span(t), f(0));
    meta.roll.mode = filmcraft_project::RollMode::Roll;
    t.items[0].graphic = Some(Box::new(meta.clone()));
    assert_eq!(span(t), f(54), "the endpoint cannot replace a rolling graphic");
    t.items[1].graphic = Some(Box::new(meta));
    assert_eq!(span(t), f(54), "even identical rolls restart at the split");
    t.items[0].graphic = None;
    t.items[1].graphic = Some(Box::new(filmcraft_project::GraphicMeta { intro: f(3), design_duration: f(60), ..Default::default() }));
    assert_eq!(span(t), f(54), "a protected intro uses the endpoint's own start");
}

#[test]
fn dissolve_bounds_respect_effect_time_on_a_slipped_hold() {
    let (mut fx, track, a, right, transition) = split_before_dissolve(Some(f(20)));
    let mut next = fx.next;
    let span = |seq: &Sequence| transitions::bounds(seq.track(track).unwrap(), &transition).unwrap().0;
    assert_eq!(span(&fx.seq), f(0));
    assert_eq!(slip(&mut fx.seq, a, f(12), &mut Fx::ctx(&mut next)).unwrap(), f(12));
    assert_eq!(span(&fx.seq), f(54), "the picture matches but filters animate at different times");
    for id in [a, right] {
        fx.seq.find_item_mut(id).unwrap().1.hold_filters = true;
    }
    assert_eq!(span(&fx.seq), f(0), "holding the filters makes the effect times agree again");
}

#[test]
fn razor_preserves_the_crossfade_on_either_side_of_the_cut() {
    for cut in [9, 11] {
        let mut fx = Fx::new();
        let track = fx.a(0);
        let a = fx.put(track, 0, 10, 5);
        let b = fx.put(track, 10, 10, 5);
        let c = fx.put(track, 20, 10, 5);
        let mut expected = Transition {
            id: TransitionId(1),
            effect: filmcraft_project::find_effect("constant_power").unwrap().instance(),
            start: f(8),
            duration: f(4),
            from: Some(a),
            to: Some(b),
            align: Default::default(),
            reverse: false,
        };
        fx.seq.track_mut(track).unwrap().transitions.push(expected.clone());
        // Fx stores the last used id, while EditCtx takes the first free one.
        let mut next = fx.next + 1;
        let ids = razor_items(&mut fx.seq, &[a, b], f(cut), &mut Fx::ctx(&mut next));
        assert_eq!(ids.len(), 1);
        if cut < 10 {
            expected.from = Some(ids[0]);
        }
        let t = fx.seq.track_mut(track).unwrap();
        remove_orphan_transitions(t);
        assert_eq!(t.transitions.as_slice(), std::slice::from_ref(&expected));
        // A ripple trim at a later edit point must not push this crossfade off-centre.
        trim(&mut fx.seq, c, Edge::Out, TrimMode::Ripple, -f(2), &mut Fx::ctx(&mut next)).unwrap();
        let t = fx.seq.track_mut(track).unwrap();
        assert_eq!(t.transitions, [expected]);
        assert_eq!(transitions::bounds(t, &t.transitions[0]), Some((f(0), f(10), f(20))));
        let partner = if cut < 10 { 0 } else { 2 };
        let mut sound = filmcraft_project::EssentialSound::new(filmcraft_project::AudioType::Ambience);
        sound.mute = true;
        t.items[partner].essential = Some(sound.clone());
        let (lo, _, hi) = transitions::bounds(t, &t.transitions[0]).unwrap();
        assert_eq!(if cut < 10 { lo } else { hi }, f(cut), "cannot play an unmuted handle over a muted piece");
        sound.mute = false;
        t.items[partner].essential = Some(sound);
        assert_eq!(transitions::bounds(t, &t.transitions[0]), Some((f(0), f(10), f(20))));
        // A different shot beside the split cannot supply the old handles.
        t.items[partner].item = ItemId(99);
        let (lo, _, hi) = transitions::bounds(t, &t.transitions[0]).unwrap();
        assert_eq!(if cut < 10 { lo } else { hi }, f(cut));
    }
}

/// `a` 0..60 and `b` 60..120 with a dissolve over 48..72, cut at frame 54. Returns the track, `a`
/// (now the left piece), the right piece and `b`.
fn dissolve_razored_at_54(mut fx: Fx, prepare: impl FnOnce(&mut TrackItem)) -> (Fx, TrackId, ClipId, ClipId, ClipId) {
    let track = fx.v(0);
    let a = fx.put(track, 0, 60, 0);
    let b = fx.put(track, 60, 60, 0);
    prepare(fx.seq.find_item_mut(a).unwrap().1);
    let dissolve = Transition {
        id: TransitionId(1),
        effect: filmcraft_project::find_effect("cross_dissolve").unwrap().instance(),
        start: f(48),
        duration: f(24),
        from: Some(a),
        to: Some(b),
        align: Default::default(),
        reverse: false,
    };
    fx.seq.track_mut(track).unwrap().transitions.push(dissolve);
    let mut next = fx.next + 1;
    let split = razor_items(&mut fx.seq, &[a], f(54), &mut Fx::ctx(&mut next));
    fx.next = next;
    (fx, track, a, split[0], b)
}

/// The dissolve is on the cut of `right` and `b`, inside the two pieces.
fn assert_dissolve_on_cut(fx: &Fx, track: TrackId, right: ClipId, b: ClipId) {
    let t = fx.seq.track(track).unwrap();
    let [tr] = t.transitions.as_slice() else { panic!("the dissolve went: {:?}", t.transitions) };
    assert_eq!((tr.from, tr.to), (Some(right), Some(b)));
    let (r, b) = (t.item(right).unwrap(), t.item(b).unwrap());
    assert_eq!(r.end(), b.start);
    assert!(r.start <= tr.start && tr.end() <= b.end(), "the dissolve leaves its clips: {:?}..{:?}", tr.start, tr.end());
    assert!(tr.start <= b.start && b.start <= tr.end(), "the dissolve left its cut");
}

#[test]
fn a_razored_dissolve_follows_its_cut_when_the_left_piece_is_ripple_deleted() {
    let (mut fx, track, left, right, b) = dissolve_razored_at_54(Fx::new(), |_| {});
    ripple_delete_items(&mut fx.seq, &[left]).unwrap();
    remove_orphan_transitions(fx.seq.track_mut(track).unwrap());
    assert_eq!(fx.spans(track), vec![(0, 6), (6, 60)]);
    assert_dissolve_on_cut(&fx, track, right, b);
}

#[test]
fn a_razored_dissolve_stays_in_its_clips_when_the_left_piece_is_deleted() {
    let (mut fx, track, left, right, b) = dissolve_razored_at_54(Fx::new(), |_| {});
    delete_items(&mut fx.seq, &[left]);
    remove_orphan_transitions(fx.seq.track_mut(track).unwrap());
    assert_dissolve_on_cut(&fx, track, right, b);
}

#[test]
fn a_razored_dissolve_stays_in_its_clips_when_the_left_piece_is_trimmed() {
    let (mut fx, track, left, right, b) = dissolve_razored_at_54(Fx::new(), |_| {});
    let mut next = fx.next;
    trim(&mut fx.seq, left, Edge::Out, TrimMode::Regular, -f(4), &mut Fx::ctx(&mut next)).unwrap();
    assert_dissolve_on_cut(&fx, track, right, b);
}

#[test]
fn a_razor_hands_a_dissolve_to_the_right_piece_only_where_it_can_stand_in() {
    let (fx, track, left, _, _) = dissolve_razored_at_54(Fx::new(), |_| {});
    assert_ne!(fx.seq.track(track).unwrap().transitions[0].from, Some(left), "a plain razor hands it over");
    let mut effect = filmcraft_project::find_effect("opacity").unwrap().instance();
    effect.effect = "remix".into();
    let (mut fx, track, left, _, _) = dissolve_razored_at_54(Fx::new(), |a| a.effects.push(effect));
    let t = fx.seq.track_mut(track).unwrap();
    assert_eq!(t.transitions[0].from, Some(left), "a remixed clip's right piece cannot play what the left one did");
    remove_orphan_transitions(t);
    assert!(t.transitions.is_empty());
    let strobe = filmcraft_project::find_effect("strobe").unwrap().instance();
    let (fx, track, left, _, _) = dissolve_razored_at_54(Fx::new(), |a| a.effects.push(strobe));
    assert_eq!(fx.seq.track(track).unwrap().transitions[0].from, Some(left), "the right piece starts the strobe over");
}

#[test]
fn a_razor_through_the_incoming_clip_does_not_move_its_dissolve() {
    let mut fx = Fx::new();
    let track = fx.v(0);
    let a = fx.put(track, 0, 60, 0);
    let b = fx.put(track, 60, 60, 0);
    fx.seq.find_item_mut(b).unwrap().1.effects.push(filmcraft_project::find_effect("strobe").unwrap().instance());
    let dissolve = Transition {
        id: TransitionId(1),
        effect: filmcraft_project::find_effect("cross_dissolve").unwrap().instance(),
        start: f(48),
        duration: f(24),
        from: Some(a),
        to: Some(b),
        align: Default::default(),
        reverse: false,
    };
    fx.seq.track_mut(track).unwrap().transitions.push(dissolve.clone());
    let mut next = fx.next + 1;
    razor_items(&mut fx.seq, &[b], f(66), &mut Fx::ctx(&mut next));
    let t = fx.seq.track_mut(track).unwrap();
    remove_orphan_transitions(t);
    assert_eq!(t.transitions.as_slice(), std::slice::from_ref(&dissolve), "the left piece still plays past its end");
    let (_, _, hi) = transitions::bounds(t, &dissolve).unwrap();
    assert_eq!(hi, f(66), "resizing cannot reach over a piece that starts the strobe over");
}

#[test]
fn split_items_drops_a_dissolve_that_starts_before_the_cut() {
    let mut fx = Fx::new();
    let track = fx.v(0);
    let a = fx.put(track, 0, 60, 0);
    let b = fx.put(track, 60, 60, 0);
    let dissolve = Transition {
        id: TransitionId(1),
        effect: filmcraft_project::find_effect("cross_dissolve").unwrap().instance(),
        start: f(48),
        duration: f(24),
        from: Some(a),
        to: Some(b),
        align: Default::default(),
        reverse: false,
    };
    fx.seq.track_mut(track).unwrap().transitions.push(dissolve);
    let mut next = fx.next + 1;
    split_items(&mut fx.seq, &[a], f(54), &mut Fx::ctx(&mut next));
    let t = fx.seq.track_mut(track).unwrap();
    assert_eq!(t.transitions[0].from, Some(a), "the left piece keeps the outgoing side");
    remove_orphan_transitions(t);
    assert!(t.transitions.is_empty(), "a change to the right piece must not reach back into the dissolve");
}

#[test]
fn a_change_of_look_does_not_move_a_razored_dissolve() {
    // a 0..60 and b 60..120 with a dissolve over 48..72: razor a clip, then change one of its pieces
    for (cut, changed) in [(54, 0), (54, 1), (66, 1), (66, 2)] {
        let mut fx = Fx::new();
        let track = fx.v(0);
        let a = fx.put(track, 0, 60, 0);
        let b = fx.put(track, 60, 60, 0);
        let c = fx.put(track, 120, 60, 0);
        let dissolve = Transition {
            id: TransitionId(1),
            effect: filmcraft_project::find_effect("cross_dissolve").unwrap().instance(),
            start: f(48),
            duration: f(24),
            from: Some(a),
            to: Some(b),
            align: Default::default(),
            reverse: false,
        };
        fx.seq.track_mut(track).unwrap().transitions.push(dissolve);
        let mut next = fx.next + 1;
        razor_items(&mut fx.seq, &[if cut < 60 { a } else { b }], f(cut), &mut Fx::ctx(&mut next));
        let t = fx.seq.track_mut(track).unwrap();
        let piece = &mut t.items[changed];
        piece.effects.push(filmcraft_project::find_effect("opacity").unwrap().instance());
        piece.gain_db = -6.0;
        piece.enabled = false;
        piece.frame_hold = Some(piece.source_in);
        remove_orphan_transitions(t);
        let span = |t: &Track| t.transitions.iter().map(|x| (x.start, x.duration)).collect::<Vec<_>>();
        assert_eq!(span(t), [(f(48), f(24))], "razor at {cut}, piece {changed}");
        // trims elsewhere on the track fit every transition again
        trim(&mut fx.seq, c, Edge::Out, TrimMode::Ripple, -f(2), &mut Fx::ctx(&mut next)).unwrap();
        trim(&mut fx.seq, c, Edge::Out, TrimMode::Regular, -f(2), &mut Fx::ctx(&mut next)).unwrap();
        assert_eq!(span(fx.seq.track(track).unwrap()), [(f(48), f(24))], "after trims: razor at {cut}, piece {changed}");
    }
}

#[test]
fn retiming_or_replacing_what_follows_a_razored_incoming_clip_does_not_move_its_dissolve() {
    // a 0..60 and b 60..120 with a dissolve over 48..72; b razored at 66, then its right piece edited
    for edit in ["speed", "overwrite", "flatten", "insert", "ripple delete"] {
        let mut fx = Fx::new();
        let track = fx.v(0);
        let a = fx.put(track, 0, 60, 0);
        let b = fx.put(track, 60, 60, 0);
        let c = fx.put(track, 120, 60, 0);
        let dissolve = Transition {
            id: TransitionId(1),
            effect: filmcraft_project::find_effect("cross_dissolve").unwrap().instance(),
            start: f(48),
            duration: f(24),
            from: Some(a),
            to: Some(b),
            align: Default::default(),
            reverse: false,
        };
        fx.seq.track_mut(track).unwrap().transitions.push(dissolve);
        let mut next = fx.next + 1;
        let right = razor_items(&mut fx.seq, &[b], f(66), &mut Fx::ctx(&mut next))[0];
        fx.next = next;
        let mut shot = fx.item(66, if edit == "flatten" { 54 } else { 24 }, 0);
        shot.item = ItemId(99);
        let mut next = fx.next + 1;
        let mut ctx = Fx::ctx(&mut next);
        match edit {
            "speed" => set_speed(&mut fx.seq, right, 2.0, false, false, &mut ctx).unwrap(),
            "overwrite" => drop(overwrite(&mut fx.seq, vec![(track, shot)], &mut ctx).unwrap()),
            "flatten" => drop(multicam::replace_with(&mut fx.seq, right, vec![(track, shot)], &mut ctx).unwrap()),
            "insert" => drop(insert(&mut fx.seq, vec![(track, shot)], &mut ctx).unwrap()),
            _ => drop(ripple_delete_items(&mut fx.seq, &[right]).unwrap()),
        }
        let span = |t: &Track| t.transitions.iter().map(|x| (x.start, x.duration)).collect::<Vec<_>>();
        let t = fx.seq.track_mut(track).unwrap();
        remove_orphan_transitions(t);
        assert_eq!(span(t), [(f(48), f(24))], "{edit}");
        // a trim elsewhere on the track fits every transition again
        trim(&mut fx.seq, c, Edge::Out, TrimMode::Regular, -f(2), &mut ctx).unwrap();
        assert_eq!(span(fx.seq.track(track).unwrap()), [(f(48), f(24))], "{edit}, then a trim");
        trim(&mut fx.seq, c, Edge::Out, TrimMode::Ripple, -f(2), &mut ctx).unwrap();
        assert_eq!(span(fx.seq.track(track).unwrap()), [(f(48), f(24))], "{edit}, then a ripple trim");
    }
}

#[test]
fn a_ripple_trim_of_the_incoming_clip_fits_its_dissolve_before_another_shot() {
    let mut fx = Fx::new();
    let track = fx.v(0);
    let a = fx.put(track, 0, 60, 0);
    let b = fx.put(track, 60, 60, 0);
    let other = fx.put(track, 120, 60, 0);
    fx.seq.find_item_mut(other).unwrap().1.item = ItemId(99);
    let dissolve = Transition {
        id: TransitionId(1),
        effect: filmcraft_project::find_effect("cross_dissolve").unwrap().instance(),
        start: f(48),
        duration: f(24),
        from: Some(a),
        to: Some(b),
        align: Default::default(),
        reverse: false,
    };
    fx.seq.track_mut(track).unwrap().transitions.push(dissolve);
    let mut next = fx.next + 1;
    trim(&mut fx.seq, b, Edge::Out, TrimMode::Ripple, -f(54), &mut Fx::ctx(&mut next)).unwrap();
    let t = fx.seq.track(track).unwrap();
    assert!(t.transitions[0].end() <= t.item(b).unwrap().end(), "the dissolve reaches into the next shot");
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
fn a_trim_to_the_media_end_of_a_speed_changed_clip_stops_on_a_frame() {
    let mut fx = Fx::new();
    let v1 = fx.v(0);
    // 25 source frames over 43 timeline frames; 35 media frames remain past the Out point, which
    // is 60.2 timeline frames at this speed
    let a = fx.put(v1, 0, 43, 940);
    let b = fx.put(v1, 50, 10, 0);
    fx.seq.find_item_mut(a).unwrap().1.speed = 25.0 / 43.0;
    let mut n = fx.next;
    let d = trim(&mut fx.seq, a, Edge::Out, TrimMode::Ripple, f(100), &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!(d, f(60));
    let it = fx.seq.find_item(a).unwrap().1;
    assert_eq!((it.start, it.duration), (f(0), f(103)));
    assert!(it.source_out() <= f(1000));
    assert_eq!(fx.seq.find_item(b).unwrap().1.start, f(110));

    // the In point: 35 media frames before source In
    let c = fx.put(v1, 200, 43, 35);
    fx.seq.find_item_mut(c).unwrap().1.speed = 25.0 / 43.0;
    let d = trim(&mut fx.seq, c, Edge::In, TrimMode::Ripple, -f(100), &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!(d, -f(60));
    let it = fx.seq.find_item(c).unwrap().1;
    assert_eq!((it.start, it.duration), (f(200), f(103)));
    assert!(it.source_in >= Tick::ZERO);
    fx.seq.check().unwrap();
}

#[test]
fn a_trim_to_the_media_end_keeps_a_frame_the_media_exactly_reaches() {
    // 7 source frames at speed 0.07 are exactly 100 timeline frames, but 74_088_000_000 / 0.07
    // lands a tick short of the 100th frame, so the boundary has to be checked against the media
    // instead of being rounded away
    let mut fx = Fx::new();
    let v1 = fx.v(0);
    let a = fx.put(v1, 0, 43, 0);
    {
        let it = fx.seq.find_item_mut(a).unwrap().1;
        it.speed = 0.07;
        // leave exactly 7 frames of media past the Out point
        it.source_in = f(993) - src_of(it.duration, 0.07);
    }
    let mut n = fx.next;
    let d = trim(&mut fx.seq, a, Edge::Out, TrimMode::Ripple, f(200), &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!(d, f(100));
    let it = fx.seq.find_item(a).unwrap().1;
    assert_eq!(it.duration, f(143));
    assert_eq!(it.source_out(), f(1000), "the Out point reaches the last frame of the media");
    fx.seq.check().unwrap();

    // the In edge: 7 frames of head handle are exactly 100 timeline frames
    let mut fx = Fx::new();
    let v1 = fx.v(0);
    let c = fx.put(v1, 200, 43, 7);
    fx.seq.find_item_mut(c).unwrap().1.speed = 0.07;
    let mut n = fx.next;
    let d = trim(&mut fx.seq, c, Edge::In, TrimMode::Ripple, -f(200), &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!(d, -f(100));
    let it = fx.seq.find_item(c).unwrap().1;
    assert_eq!((it.start, it.duration), (f(200), f(143)));
    assert_eq!(it.source_in, Tick::ZERO, "the In point reaches the first frame of the media");
    fx.seq.check().unwrap();
}

/// The source In that leaves a clip of `duration` at `speed` less than one timeline frame of media
/// (the media is `f(1000)` long) past its source Out.
fn media_tail_start(duration: Tick, speed: f64) -> Tick {
    let tail = Tick((f(1).0 as f64 * speed).floor() as i64);
    f(1000) - tail - src_of(duration, speed)
}

#[test]
fn a_trim_to_the_media_end_does_not_round_the_source_out_past_it() {
    // at speed 25/43 one timeline frame costs 6_153_488_372.09 source ticks, so the 6_153_488_372
    // ticks the media still reaches are not a whole frame. Rounded on its own the extension passes,
    // but the source Out is rounded from the whole duration and lands a tick past the media (#4812).
    let mut fx = Fx::new();
    let v1 = fx.v(0);
    let speed = 25.0 / 43.0;
    let a = fx.put(v1, 0, 5, 0);
    {
        let it = fx.seq.find_item_mut(a).unwrap().1;
        it.speed = speed;
        it.source_in = media_tail_start(it.duration, speed);
    }
    let out_before = fx.seq.find_item(a).unwrap().1.source_out();
    assert!(((f(1000) - out_before).0 as f64) < f(1).0 as f64 * speed, "less than one timeline frame of media is left");
    let mut n = fx.next;
    let d = trim(&mut fx.seq, a, Edge::Out, TrimMode::Ripple, f(100), &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!(d, Tick::ZERO, "the media does not reach another whole frame");
    let it = fx.seq.find_item(a).unwrap().1;
    assert_eq!(it.source_out(), out_before, "the Out point is unchanged");
    assert!(it.source_out() <= f(1000), "the source Out stays inside the media");
    fx.seq.check().unwrap();

    // a reversed clip's In edge consumes the same media, after its source Out
    let c = fx.put(v1, 200, 5, 0);
    {
        let it = fx.seq.find_item_mut(c).unwrap().1;
        it.speed = speed;
        it.reverse = true;
        it.source_in = media_tail_start(it.duration, speed);
    }
    let d = trim(&mut fx.seq, c, Edge::In, TrimMode::Ripple, -f(100), &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!(d, Tick::ZERO, "the media does not reach another whole frame");
    let it = fx.seq.find_item(c).unwrap().1;
    assert!(it.source_out() <= f(1000), "the source Out stays inside the media");
    fx.seq.check().unwrap();
}

#[test]
fn a_standalone_audio_trim_keeps_sample_accurate_handles() {
    let mut fx = Fx::new();
    let a1 = fx.a(0);
    let sample = Tick(filmcraft_time::TICKS_PER_SECOND / 48_000);
    let media_10_plus_100 = f(10) + Tick(100 * sample.0);
    let media_11_plus_100 = f(11) + Tick(100 * sample.0);

    let dur = |id: ItemId| match id.0 {
        1 => Some(f(1000)),
        2 => Some(media_10_plus_100),
        3 => Some(media_11_plus_100),
        _ => None,
    };
    let mut n = fx.next;
    fn ctx_with<'a>(next: &'a mut u64, dur: &'a dyn Fn(ItemId) -> Option<Tick>) -> EditCtx<'a> {
        EditCtx { next_id: next, media_duration: dur, media_start: &|_| Tick::ZERO, min_duration: f(1) }
    }

    // Out edge on a frame boundary with 100 samples (sub-frame) of unused source remaining
    let out_clip = fx.put(a1, 0, 10, 0);
    fx.seq.find_item_mut(out_clip).unwrap().1.item = ItemId(2);
    let d = trim(&mut fx.seq, out_clip, Edge::Out, TrimMode::Regular, sample, &mut ctx_with(&mut n, &dur)).unwrap();
    assert_eq!(d, sample, "standalone audio extends by 1 sample inside sub-frame handle");
    let it = fx.seq.find_item(out_clip).unwrap().1;
    assert_eq!(it.duration, f(10) + sample);
    assert_eq!(it.source_out(), f(10) + sample);

    let d = trim(&mut fx.seq, out_clip, Edge::Out, TrimMode::Regular, f(10), &mut ctx_with(&mut n, &dur)).unwrap();
    assert_eq!(d, Tick(99 * sample.0), "clamps to remaining 99 samples rather than rounding to frames");
    assert_eq!(fx.seq.find_item(out_clip).unwrap().1.source_out(), media_10_plus_100);

    // In edge on a frame boundary with 100 samples of head handle
    let in_clip = fx.put(a1, 30, 10, 0);
    {
        let it = fx.seq.find_item_mut(in_clip).unwrap().1;
        it.item = ItemId(2);
        it.source_in = Tick(100 * sample.0);
    }
    let d = trim(&mut fx.seq, in_clip, Edge::In, TrimMode::Regular, -sample, &mut ctx_with(&mut n, &dur)).unwrap();
    assert_eq!(d, -sample);
    assert_eq!(fx.seq.find_item(in_clip).unwrap().1.source_in, Tick(99 * sample.0));

    let d = trim(&mut fx.seq, in_clip, Edge::In, TrimMode::Regular, -f(10), &mut ctx_with(&mut n, &dur)).unwrap();
    assert_eq!(d, -Tick(99 * sample.0));
    assert_eq!(fx.seq.find_item(in_clip).unwrap().1.source_in, Tick::ZERO);

    // Reversed standalone audio clip: In consumes media after source_out, Out consumes head before source_in
    let rev_in = fx.put(a1, 60, 10, 0);
    {
        let it = fx.seq.find_item_mut(rev_in).unwrap().1;
        it.item = ItemId(2);
        it.reverse = true;
    }
    let d = trim(&mut fx.seq, rev_in, Edge::In, TrimMode::Regular, -sample, &mut ctx_with(&mut n, &dur)).unwrap();
    assert_eq!(d, -sample);
    assert!(fx.seq.find_item(rev_in).unwrap().1.source_out() <= media_10_plus_100);

    let rev_out = fx.put(a1, 90, 10, 0);
    {
        let it = fx.seq.find_item_mut(rev_out).unwrap().1;
        it.item = ItemId(2);
        it.reverse = true;
        it.source_in = Tick(100 * sample.0);
    }
    let d = trim(&mut fx.seq, rev_out, Edge::Out, TrimMode::Regular, sample, &mut ctx_with(&mut n, &dur)).unwrap();
    assert_eq!(d, sample);
    assert_eq!(fx.seq.find_item(rev_out).unwrap().1.source_in, Tick(99 * sample.0));

    // Speed-changed standalone audio keeps exact-tick limits without rounding source_out past media
    let spd_out = fx.put(a1, 120, 5, 0);
    {
        let it = fx.seq.find_item_mut(spd_out).unwrap().1;
        it.speed = 25.0 / 43.0;
        it.source_in = media_tail_start(it.duration, 25.0 / 43.0);
    }
    let d = trim(&mut fx.seq, spd_out, Edge::Out, TrimMode::Regular, f(100), &mut ctx_with(&mut n, &dur)).unwrap();
    let out = fx.seq.find_item(spd_out).unwrap().1.source_out();
    assert!(d > Tick::ZERO && d < f(1), "standalone audio takes the sub-frame tail");
    assert!(out <= f(1000), "the source Out stays inside the media");
    assert!(f(1000) - out <= Tick(1), "the Out point reaches the media end to the tick");

    let spd_rev_in = fx.put(a1, 140, 5, 0);
    {
        let it = fx.seq.find_item_mut(spd_rev_in).unwrap().1;
        it.speed = 25.0 / 43.0;
        it.reverse = true;
        it.source_in = media_tail_start(it.duration, 25.0 / 43.0);
    }
    let d = trim(&mut fx.seq, spd_rev_in, Edge::In, TrimMode::Regular, -f(100), &mut ctx_with(&mut n, &dur)).unwrap();
    let out = fx.seq.find_item(spd_rev_in).unwrap().1.source_out();
    assert!(d < Tick::ZERO && d > -f(1), "standalone audio takes the sub-frame tail");
    assert!(out <= f(1000), "the source Out stays inside the media");
    assert!(f(1000) - out <= Tick(1), "the clip reaches the media end to the tick");

    // Linked picture+audio keeps picture on the video frame grid when audio limits mid-frame
    let v1 = fx.v(0);
    let v_clip = fx.put(v1, 200, 10, 0);
    let a_clip = fx.put(a1, 200, 10, 0);
    fx.seq.find_item_mut(a_clip).unwrap().1.item = ItemId(2);
    let d = ripple_trim_group(&mut fx.seq, &[v_clip, a_clip], Edge::Out, f(10), &mut ctx_with(&mut n, &dur)).unwrap();
    assert_eq!(d, Tick::ZERO, "linked picture stays on frame grid when audio has < 1 frame left");

    fx.seq.find_item_mut(a_clip).unwrap().1.item = ItemId(3);
    let d = ripple_trim_group(&mut fx.seq, &[v_clip, a_clip], Edge::Out, f(10), &mut ctx_with(&mut n, &dur)).unwrap();
    assert_eq!(d, f(1), "linked picture+audio stops at whole video frame inside audio handle");

    let v_in = fx.put(v1, 0, 10, 5);
    let a_in = fx.put(a1, 220, 10, 0);
    {
        let it = fx.seq.find_item_mut(a_in).unwrap().1;
        it.item = ItemId(3);
        it.source_in = f(1) + Tick(100 * sample.0);
    }
    let d = ripple_trim_group(&mut fx.seq, &[v_in, a_in], Edge::In, -f(10), &mut ctx_with(&mut n, &dur)).unwrap();
    assert_eq!(d, -f(1), "linked In ripple keeps picture on frame grid even when video starts at 0");
    assert_eq!(fx.seq.find_item(v_in).unwrap().1.start, Tick::ZERO);
    assert_eq!(fx.seq.find_item(v_in).unwrap().1.duration, f(11));

    fx.seq.check().unwrap();
}

#[test]
fn linked_group_trim_aligns_exact_audio_media_boundary_to_video_frame() {
    let mut fx = Fx::new();
    let v1 = fx.v(0);
    let a1 = fx.a(0);
    let sample = Tick(filmcraft_time::TICKS_PER_SECOND / 48_000);
    let media_10_plus_100 = f(10) + Tick(100 * sample.0);
    let media_11_plus_100 = f(11) + Tick(100 * sample.0);

    let dur = |id: ItemId| match id.0 {
        1 => Some(f(1000)),
        2 => Some(media_10_plus_100),
        3 => Some(media_11_plus_100),
        _ => None,
    };
    let mut n = fx.next;
    fn ctx_with<'a>(next: &'a mut u64, dur: &'a dyn Fn(ItemId) -> Option<Tick>) -> EditCtx<'a> {
        EditCtx { next_id: next, media_duration: dur, media_start: &|_| Tick::ZERO, min_duration: f(1) }
    }

    // Linked A/V pair where audio has 100 samples left past Out while video has plenty
    let v_clip = fx.put(v1, 200, 10, 0);
    let a_clip = fx.put(a1, 200, 10, 0);
    fx.seq.find_item_mut(a_clip).unwrap().1.item = ItemId(2);
    let exact = Tick(100 * sample.0);

    assert_eq!(
        clamp_trim_group(&fx.seq, &[v_clip, a_clip], Edge::Out, TrimMode::Regular, exact, &ctx_with(&mut n, &dur)).unwrap(),
        Tick::ZERO,
        "exact sub-frame audio media boundary aligns to video frame grid"
    );
    assert_eq!(clamp_trim_group(&fx.seq, &[v_clip, a_clip], Edge::Out, TrimMode::Regular, exact + Tick(1), &ctx_with(&mut n, &dur)).unwrap(), Tick::ZERO);
    assert_eq!(clamp_trim_group(&fx.seq, &[v_clip, a_clip], Edge::Out, TrimMode::Regular, Tick(50 * sample.0), &ctx_with(&mut n, &dur)).unwrap(), Tick::ZERO);
    assert_eq!(ripple_trim_group(&mut fx.seq, &[v_clip, a_clip], Edge::Out, exact, &mut ctx_with(&mut n, &dur)).unwrap(), Tick::ZERO);
    assert_eq!(
        clamp_trim_group(&fx.seq, &[a_clip], Edge::Out, TrimMode::Regular, exact, &ctx_with(&mut n, &dur)).unwrap(),
        exact,
        "standalone audio still trims to exact media boundary"
    );

    // 1 frame + 100 samples remaining past Out: exact request stops at 1 whole frame, matching +1 tick
    fx.seq.find_item_mut(a_clip).unwrap().1.item = ItemId(3);
    let one_frame_plus_100 = f(1) + exact;
    assert_eq!(clamp_trim_group(&fx.seq, &[v_clip, a_clip], Edge::Out, TrimMode::Regular, f(1), &ctx_with(&mut n, &dur)).unwrap(), f(1));
    assert_eq!(clamp_trim_group(&fx.seq, &[v_clip, a_clip], Edge::Out, TrimMode::Regular, one_frame_plus_100, &ctx_with(&mut n, &dur)).unwrap(), f(1));
    assert_eq!(
        clamp_trim_group(&fx.seq, &[v_clip, a_clip], Edge::Out, TrimMode::Regular, one_frame_plus_100 + Tick(1), &ctx_with(&mut n, &dur)).unwrap(),
        f(1)
    );
    assert_eq!(ripple_trim_group(&mut fx.seq, &[v_clip, a_clip], Edge::Out, one_frame_plus_100, &mut ctx_with(&mut n, &dur)).unwrap(), f(1));
    assert_eq!(fx.seq.find_item(v_clip).unwrap().1.end(), f(211));

    // Linked In edge (Regular and Ripple)
    let v_in = fx.put(v1, 30, 10, 5);
    let a_in = fx.put(a1, 30, 10, 0);
    {
        let it = fx.seq.find_item_mut(a_in).unwrap().1;
        it.item = ItemId(2);
        it.source_in = exact;
    }
    assert_eq!(clamp_trim_group(&fx.seq, &[v_in, a_in], Edge::In, TrimMode::Regular, -exact, &ctx_with(&mut n, &dur)).unwrap(), Tick::ZERO);
    assert_eq!(clamp_trim_group(&fx.seq, &[v_in, a_in], Edge::In, TrimMode::Regular, -(exact + Tick(1)), &ctx_with(&mut n, &dur)).unwrap(), Tick::ZERO);

    let v_rip = fx.put(v1, 0, 10, 5);
    let a_rip = fx.put(a1, 220, 10, 0);
    {
        let it = fx.seq.find_item_mut(a_rip).unwrap().1;
        it.item = ItemId(3);
        it.source_in = one_frame_plus_100;
    }
    assert_eq!(ripple_trim_group(&mut fx.seq, &[v_rip, a_rip], Edge::In, -one_frame_plus_100, &mut ctx_with(&mut n, &dur)).unwrap(), -f(1));
    assert_eq!(fx.seq.find_item(v_rip).unwrap().1.duration, f(11));

    fx.seq.check().unwrap();
}

#[test]
fn ripple_in_media_limit_bounds_from_moving_end_on_fractional_duration() {
    let mut fx = Fx::new();
    let v1 = fx.v(0);
    let c = fx.put(v1, 200, 43, 5);
    let mut n = fx.next;
    set_speed(&mut fx.seq, c, 2.0 / 3.0, false, false, &mut Fx::ctx(&mut n)).unwrap();
    let half_frame = Tick(f(1).0 / 2);
    assert_eq!(fx.seq.find_item(c).unwrap().1.duration, f(64) + half_frame);

    assert_eq!(clamp_trim(&fx.seq, c, Edge::In, TrimMode::Regular, -f(100), &Fx::ctx(&mut n)).unwrap(), -f(7));

    let d = trim(&mut fx.seq, c, Edge::In, TrimMode::Ripple, -f(100), &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!(d, -(f(7) + half_frame));
    let it = fx.seq.find_item(c).unwrap().1;
    assert_eq!((it.start, it.duration, it.end(), it.source_in), (f(200), f(72), f(272), Tick::ZERO));
    assert_eq!(trim(&mut fx.seq, c, Edge::In, TrimMode::Ripple, -f(100), &mut Fx::ctx(&mut n)).unwrap(), Tick::ZERO);
    fx.seq.check().unwrap();

    let mut fx = Fx::new();
    let (v1, a1) = (fx.v(0), fx.a(0));
    let v = fx.put(v1, 200, 43, 5);
    let a = fx.put(a1, 200, 43, 5);
    for id in [v, a] {
        fx.seq.find_item_mut(id).unwrap().1.link = Some(1);
    }
    let mut n = fx.next;
    set_speed_group(&mut fx.seq, &[v, a], 2.0 / 3.0, false, false, &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!(clamp_trim_group(&fx.seq, &[v, a], Edge::In, TrimMode::Ripple, -f(100), &Fx::ctx(&mut n)).unwrap(), -(f(7) + half_frame));
    assert_eq!(ripple_trim_group(&mut fx.seq, &[v, a], Edge::In, -f(100), &mut Fx::ctx(&mut n)).unwrap(), -(f(7) + half_frame));
    let vit = fx.seq.find_item(v).unwrap().1;
    assert_eq!((vit.end(), vit.source_in), (f(272), Tick::ZERO));
    fx.seq.check().unwrap();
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

#[test]
fn shortening_edits_fit_fades_on_each_affected_track() {
    #[derive(Clone, Copy, Debug)]
    enum Edit {
        Ripple,
        Roll,
        Slide,
        Stretch(Edge),
        RippleSpeed,
    }

    for (edit, expected) in [
        (Edit::Ripple, [(0, 10), (10, 3), (13, 8)]),
        (Edit::Roll, [(0, 15), (15, 3), (18, 8)]),
        (Edit::Slide, [(0, 15), (15, 8), (23, 3)]),
        (Edit::Stretch(Edge::In), [(0, 10), (15, 3), (18, 8)]),
        (Edit::Stretch(Edge::Out), [(0, 10), (10, 3), (18, 8)]),
        (Edit::RippleSpeed, [(0, 10), (10, 3), (13, 8)]),
    ] {
        for linked in [false, true] {
            let mut fx = Fx::new();
            let tracks = [fx.v(0), fx.a(0)];
            let tracks = if linked { &tracks[..] } else { &tracks[..1] };
            let mut items = Vec::new();
            for &track in tracks {
                let clips = [fx.put(track, 0, 10, 10), fx.put(track, 10, 8, 10), fx.put(track, 18, 8, 10)];
                let effect = filmcraft_project::find_effect(if track == fx.a(0) { "constant_power" } else { "cross_dissolve" }).unwrap();
                for (clip, start) in [(clips[1], 10), (clips[2], 18)] {
                    for (start, from, to) in [(start, None, Some(clip)), (start + 2, Some(clip), None)] {
                        fx.next += 1;
                        fx.seq.track_mut(track).unwrap().transitions.push(Transition {
                            id: TransitionId(fx.next),
                            effect: effect.instance(),
                            start: f(start),
                            duration: f(6),
                            from,
                            to,
                            align: Default::default(),
                            reverse: false,
                        });
                    }
                }
                items.push(clips);
            }
            if linked {
                for (video, audio) in items[0].into_iter().zip(items[1]) {
                    for clip in [video, audio] {
                        fx.seq.find_item_mut(clip).unwrap().1.link = Some(video.0);
                    }
                }
            }
            let middle: Vec<_> = items.iter().map(|clips| clips[1]).collect();
            let ctx = &mut Fx::ctx(&mut fx.next);
            match edit {
                Edit::Ripple if linked => assert_eq!(ripple_trim_group(&mut fx.seq, &middle, Edge::Out, -f(5), ctx).unwrap(), -f(5)),
                Edit::Ripple => assert_eq!(trim(&mut fx.seq, middle[0], Edge::Out, TrimMode::Ripple, -f(5), ctx).unwrap(), -f(5)),
                Edit::Roll => {
                    for &[left, right, _] in &items {
                        assert_eq!(roll(&mut fx.seq, left, right, f(5), ctx).unwrap(), f(5));
                    }
                }
                Edit::Slide => assert_eq!(slide_items(&mut fx.seq, &middle, f(5), ctx).unwrap(), f(5)),
                Edit::Stretch(edge) => {
                    let delta = if edge == Edge::In { f(5) } else { -f(5) };
                    rate_stretch_items(&mut fx.seq, &middle, edge, delta, ctx).unwrap();
                }
                Edit::RippleSpeed => set_speed_group(&mut fx.seq, &middle, 8.0 / 3.0, false, true, ctx).unwrap(),
            }

            for (&track, &[_, middle, next]) in tracks.iter().zip(&items) {
                assert_eq!(fx.spans(track), expected, "{edit:?}, linked={linked}");
                let track = fx.seq.track(track).unwrap();
                assert_eq!(track.transitions.len(), 4, "{edit:?}, linked={linked}");
                for clip in [middle, next] {
                    let item = track.item(clip).unwrap();
                    let fade_in = track.transitions.iter().find(|t| t.to == Some(clip)).unwrap();
                    let fade_out = track.transitions.iter().find(|t| t.from == Some(clip)).unwrap();
                    let duration = item.duration.min(f(6));
                    assert_eq!((fade_in.start, fade_in.duration), (item.start, duration), "fade in after {edit:?}, linked={linked}");
                    assert_eq!((fade_out.end(), fade_out.duration), (item.end(), duration), "fade out after {edit:?}, linked={linked}");
                }
            }
            fx.seq.check().unwrap();
        }
    }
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
fn linked_rate_stretch_keeps_one_speed_on_a_split_edit() {
    // a split edit: the picture is 90 frames, its sound 120. Stretching the pair 15 frames
    // shorter gives both members the picture's 120%, so the sound lasts 120 / 1.2 = 100 frames,
    // not 105 at a speed of its own (#4705).
    let mut fx = Fx::new();
    let (v1, a1) = (fx.v(0), fx.a(0));
    let pic = fx.put(v1, 0, 90, 0);
    let snd = fx.put(a1, 0, 120, 0);
    for c in [pic, snd] {
        fx.seq.find_item_mut(c).unwrap().1.link = Some(1);
    }
    let mut n = fx.next;
    let speed = rate_stretch_items(&mut fx.seq, &[pic, snd], Edge::Out, f(-15), &mut Fx::ctx(&mut n)).unwrap();
    assert!((speed - 1.2).abs() < 1e-9);
    let (p, s) = (fx.seq.find_item(pic).unwrap().1, fx.seq.find_item(snd).unwrap().1);
    assert_eq!((R.frame_at(p.duration), R.frame_at(s.duration)), (75, 100));
    assert!((p.speed - s.speed).abs() < 1e-12);
    fx.seq.check().unwrap();
}

#[test]
fn linked_rate_stretch_from_the_in_edge_keeps_one_speed() {
    // the same split edit stretched from the In edge: each member's end stays and its start
    // moves by its own change (the picture 15 frames, the sound 20).
    let mut fx = Fx::new();
    let (v1, a1) = (fx.v(0), fx.a(0));
    let pic = fx.put(v1, 20, 90, 0);
    let snd = fx.put(a1, 20, 120, 0);
    for c in [pic, snd] {
        fx.seq.find_item_mut(c).unwrap().1.link = Some(1);
    }
    let mut n = fx.next;
    let speed = rate_stretch_items(&mut fx.seq, &[pic, snd], Edge::In, f(15), &mut Fx::ctx(&mut n)).unwrap();
    assert!((speed - 1.2).abs() < 1e-9);
    assert_eq!((fx.spans(v1), fx.spans(a1)), (vec![(35, 75)], vec![(40, 100)]));
    fx.seq.check().unwrap();
}

#[test]
fn linked_rate_stretch_clamps_a_split_edit_by_the_sound_s_room() {
    // the sound is twice the picture and a later clip on A1 leaves it 10 frames of room, so the
    // pair cannot stretch as far as the picture asked: at the group speed the sound may reach
    // 130 frames, which puts the picture at 65 of the 120 asked for.
    let mut fx = Fx::new();
    let (v1, a1) = (fx.v(0), fx.a(0));
    let pic = fx.put(v1, 0, 60, 0);
    let snd = fx.put(a1, 0, 120, 0);
    fx.put(a1, 130, 10, 0);
    for c in [pic, snd] {
        fx.seq.find_item_mut(c).unwrap().1.link = Some(1);
    }
    let mut n = fx.next;
    let speed = rate_stretch_items(&mut fx.seq, &[pic, snd], Edge::Out, f(60), &mut Fx::ctx(&mut n)).unwrap();
    assert!((speed - 60.0 / 65.0).abs() < 1e-9);
    let (p, s) = (fx.seq.find_item(pic).unwrap().1, fx.seq.find_item(snd).unwrap().1);
    assert_eq!((R.frame_at(p.duration), R.frame_at(s.duration)), (65, 130));
    assert!((p.speed - s.speed).abs() < 1e-12);
    assert_eq!(fx.spans(a1), vec![(0, 130), (130, 10)]);
    fx.seq.check().unwrap();
}

#[test]
fn rate_stretch_past_the_clip_s_length_stops_at_one_frame() {
    // a delta longer than the clip (from a script: `timeline.rateStretch` takes any delta) asks
    // for a length below zero. The clip stops at the one-frame minimum, alone or linked, from
    // either edge, and never grows into the empty track after it.
    for (edge, delta) in [(Edge::Out, f(-200)), (Edge::In, f(200))] {
        for linked in [false, true] {
            let mut fx = Fx::new();
            let (v1, a1) = (fx.v(0), fx.a(0));
            let pic = fx.put(v1, 0, 60, 0);
            let snd = fx.put(a1, 0, 60, 0);
            let group: &[ClipId] = if linked { &[pic, snd] } else { &[pic] };
            let mut n = fx.next;
            rate_stretch_items(&mut fx.seq, group, edge, delta, &mut Fx::ctx(&mut n)).unwrap();
            for &c in group {
                let it = fx.seq.find_item(c).unwrap().1;
                assert_eq!(it.duration, f(1), "{edge:?}, linked {linked}");
                assert_eq!(it.source_out() - it.source_in, f(60), "the clip keeps its media");
            }
            fx.seq.check().unwrap();
        }
    }
}

#[test]
fn rate_stretch_ends_at_a_neighbour_far_down_the_sequence() {
    // past 2^53 ticks an f64 no longer holds every tick: worked out in f64, this neighbour's start rounded up and the
    // clip ran a tick into it
    let mut fx = Fx::new();
    let v1 = fx.v(0);
    let clip = fx.put(v1, 0, 60, 0);
    let next = fx.put(v1, 100, 60, 0);
    let far = Tick((1 << 53) + 3);
    fx.seq.find_item_mut(next).unwrap().1.start = far;
    let mut n = fx.next;
    rate_stretch_items(&mut fx.seq, &[clip], Edge::Out, Tick(1 << 60), &mut Fx::ctx(&mut n)).unwrap();
    assert_eq!(fx.seq.find_item(clip).unwrap().1.end(), far);
    fx.seq.check().unwrap();
}

#[test]
fn rate_stretch_from_the_in_edge_starts_at_a_neighbour_far_down_the_sequence() {
    // the same past 2^53 ticks from the In edge: worked out in f64, the neighbour's end rounds up and the clip stops a
    // tick short of it
    let mut fx = Fx::new();
    let v1 = fx.v(0);
    let prev = fx.put(v1, 0, 60, 0);
    let clip = fx.put(v1, 100, 60, 0);
    let far = Tick((1 << 53) + 3);
    let it = fx.seq.find_item_mut(prev).unwrap().1;
    it.start = far - it.duration;
    fx.seq.find_item_mut(clip).unwrap().1.start = Tick((1 << 53) + 4) + f(40);
    let end = fx.seq.find_item(clip).unwrap().1.end();
    let mut n = fx.next;
    rate_stretch_items(&mut fx.seq, &[clip], Edge::In, -Tick(1 << 60), &mut Fx::ctx(&mut n)).unwrap();
    let it = fx.seq.find_item(clip).unwrap().1;
    assert_eq!((it.start, it.end()), (far, end));
    fx.seq.check().unwrap();
}

#[test]
fn linked_rate_stretch_keeps_the_media_of_a_member_with_no_source_span() {
    // the picture's sound has no source span (speed 0, a frozen member): it gives the group no
    // speed. The picture still stretches as asked and keeps its media; the sound stays as it was.
    for (edge, delta) in [(Edge::Out, f(20)), (Edge::Out, f(-20)), (Edge::In, f(-10)), (Edge::In, f(20))] {
        let mut fx = Fx::new();
        let (v1, a1) = (fx.v(0), fx.a(0));
        let pic = fx.put(v1, 10, 60, 0);
        let snd = fx.put(a1, 10, 60, 0);
        for c in [pic, snd] {
            fx.seq.find_item_mut(c).unwrap().1.link = Some(1);
        }
        fx.seq.find_item_mut(snd).unwrap().1.speed = 0.0;
        let sound_before = fx.seq.find_item(snd).unwrap().1.clone();
        let mut n = fx.next;
        rate_stretch_items(&mut fx.seq, &[pic, snd], edge, delta, &mut Fx::ctx(&mut n)).unwrap();
        let p = fx.seq.find_item(pic).unwrap().1;
        let asked = match edge {
            Edge::Out => f(60) + delta,
            Edge::In => f(60) - delta,
        };
        assert_eq!(p.duration, asked, "{edge:?} {delta:?}");
        assert_eq!(p.source_out() - p.source_in, f(60), "the picture keeps its media");
        assert_eq!(fx.seq.find_item(snd).unwrap().1, &sound_before);
        fx.seq.check().unwrap();
    }
}

#[test]
fn rate_stretch_of_clips_with_no_source_span_still_changes_their_length() {
    // with no member that has a source span there is no speed to share: the stretch changes the
    // length by the delta, as before, and the clips keep showing no media.
    let mut fx = Fx::new();
    let (v1, a1) = (fx.v(0), fx.a(0));
    let pic = fx.put(v1, 0, 60, 0);
    let snd = fx.put(a1, 0, 60, 0);
    for c in [pic, snd] {
        let it = fx.seq.find_item_mut(c).unwrap().1;
        it.link = Some(1);
        it.speed = 0.0;
    }
    let mut n = fx.next;
    rate_stretch_items(&mut fx.seq, &[pic, snd], Edge::Out, f(20), &mut Fx::ctx(&mut n)).unwrap();
    for c in [pic, snd] {
        let it = fx.seq.find_item(c).unwrap().1;
        assert!(it.duration > f(60));
        assert_eq!(it.source_out(), it.source_in);
    }
    fx.seq.check().unwrap();
}

#[test]
fn linked_rate_stretch_goes_no_further_than_asked() {
    // members already at different speeds. The picture runs at 1x; its sound, at 2x, has a
    // clip right after it (so it cannot get slower) in the first case, and only half a frame of
    // media (so it cannot get faster) in the second. One shared speed would turn a one-frame drag
    // into one of 30 or 60 frames: the stretch changes nothing instead.
    for (sound_len, neighbour, delta) in [(60, true, f(-1)), (1, false, f(1))] {
        let mut fx = Fx::new();
        let (v1, a1) = (fx.v(0), fx.a(0));
        let pic = fx.put(v1, 0, 60, 0);
        let snd = fx.put(a1, 0, sound_len, 0);
        if neighbour {
            fx.put(a1, sound_len, 10, 0);
        }
        for c in [pic, snd] {
            fx.seq.find_item_mut(c).unwrap().1.link = Some(1);
        }
        fx.seq.find_item_mut(snd).unwrap().1.speed = if neighbour { 2.0 } else { 0.5 };
        let before = fx.seq.clone();
        let mut n = fx.next;
        rate_stretch_items(&mut fx.seq, &[pic, snd], Edge::Out, delta, &mut Fx::ctx(&mut n)).unwrap();
        let p = fx.seq.find_item(pic).unwrap().1;
        assert!((p.duration - f(60)).abs() <= delta.abs(), "the picture moved {:?} for a drag of {delta:?}", p.duration - f(60));
        assert_eq!(fx.seq, before);
    }
}

#[test]
fn clamped_rate_stretch_keeps_multicam_fade_continuity() {
    let mut fx = Fx::new();
    let (video, audio) = (fx.v(0), fx.a(0));
    let picture = fx.put(video, 0, 8, 0);
    let first = fx.put(audio, 0, 8, 0);
    let second = fx.put(audio, 8, 6, 0);
    let picture_item = fx.seq.find_item_mut(picture).unwrap().1;
    picture_item.link = Some(first.0);
    picture_item.speed = -1.25;
    picture_item.reverse = true;

    let track = fx.seq.track_mut(audio).unwrap();
    let first_item = track.item_mut(first).unwrap();
    first_item.link = Some(first.0);
    first_item.multicam = Some(filmcraft_project::MulticamSel { enabled: true, angle: 0 });
    first_item.duration += Tick(1);
    first_item.speed = 0.7;
    let (cut, source_cut) = (first_item.end(), first_item.source_out());
    assert_ne!(source_cut.0 as f64 / first_item.duration.0 as f64, first_item.speed, "the rounded source span must distinguish a rewrite");
    let second_item = track.item_mut(second).unwrap();
    second_item.multicam = Some(filmcraft_project::MulticamSel { enabled: true, angle: 1 });
    second_item.start = cut;
    second_item.source_in = source_cut;
    second_item.speed = 0.7;
    let span = TimeRange::from_bounds(Tick::ZERO, second_item.end());
    track.transitions.push(Transition {
        id: TransitionId(1),
        effect: filmcraft_project::find_effect("constant_power").unwrap().instance(),
        start: Tick::ZERO,
        duration: f(18),
        from: None,
        to: Some(first),
        align: Default::default(),
        reverse: false,
    });
    assert_eq!(track.multicam_fade_span(&track.transitions[0]), Some(span));
    fx.seq.check().unwrap();
    let before = fx.seq.clone();

    for (edge, delta) in [(Edge::In, -f(3)), (Edge::Out, f(3))] {
        for (clips, expected_speed) in [(&[first][..], 0.7), (&[first, picture][..], 1.25)] {
            let mut next = fx.next;
            let actual_speed = rate_stretch_items(&mut fx.seq, clips, edge, delta, &mut Fx::ctx(&mut next)).unwrap();
            let track = fx.seq.track(audio).unwrap();
            assert_eq!(track.multicam_fade_span(&track.transitions[0]), Some(span), "the gain ramp must cross the cut");
            assert_eq!(actual_speed, expected_speed, "report the last writable clip's rate magnitude");
            assert_eq!(fx.seq, before, "no timing, direction, or stored fade change");
            assert_eq!(next, fx.next);
        }
    }
}

#[test]
fn zero_delta_rate_stretch_still_checks_missing_and_locked_clips() {
    let mut fx = Fx::new();
    let track = fx.v(0);
    let clip = fx.put(track, 0, 8, 0);
    fx.seq.track_mut(track).unwrap().locked = true;
    let missing = ClipId(999);
    let before = fx.seq.clone();
    let mut next = fx.next;
    let ctx = &mut Fx::ctx(&mut next);
    assert!(matches!(rate_stretch_items(&mut fx.seq, &[clip, missing], Edge::Out, Tick::ZERO, ctx), Err(EditError::NoItem(id)) if id == missing));
    assert_eq!(rate_stretch_items(&mut fx.seq, &[clip], Edge::Out, Tick::ZERO, ctx), Err(EditError::Locked));
    assert_eq!(fx.seq, before);
    assert_eq!(next, fx.next);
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

#[test]
fn rate_stretch_keeps_a_transition_with_a_neighbour_within_the_two_clips() {
    // with a source span (a new speed) and without one (only a new length)
    for speed in [1.0, 0.0] {
        let mut fx = Fx::new();
        let v1 = fx.v(0);
        let first = fx.put(v1, 0, 20, 10);
        let second = fx.put(v1, 20, 20, 10);
        fx.seq.find_item_mut(second).unwrap().1.speed = speed;
        fx.seq.track_mut(v1).unwrap().transitions.push(Transition {
            id: TransitionId(1),
            effect: filmcraft_project::find_effect("cross_dissolve").unwrap().instance(),
            start: f(14),
            duration: f(12),
            from: Some(first),
            to: Some(second),
            align: Default::default(),
            reverse: false,
        });

        let mut n = fx.next;
        rate_stretch(&mut fx.seq, second, Edge::Out, -f(16), &mut Fx::ctx(&mut n)).unwrap();

        let end = fx.seq.find_item(second).unwrap().1.end();
        assert_eq!(end, f(24), "premise: the clip ends inside the transition's old span");
        let tr = &fx.seq.track(v1).unwrap().transitions[0];
        assert!(tr.end() <= end, "speed {speed}: the transition ends at {:?}, past its clip", tr.end());
        assert!(tr.start <= f(20) && f(20) <= tr.end(), "speed {speed}: still over the cut");
    }
}
