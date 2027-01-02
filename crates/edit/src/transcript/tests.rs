//! Deterministic tests of the transcript → sequence mapping and the text-based edits, on the
//! hand-made interview transcript (`tests/fixtures/interview.transcript.json`, 10 s, two speakers,
//! a 2 s pause after "show.", fillers "Um," and "uh", phrase "you know.").

use super::*;
use filmcraft_project::{Label, Project, SequenceSettings, TrackItem};
use filmcraft_time::FrameRate;

const R: FrameRate = FrameRate { num: 25, den: 1 };
const MEDIA: ItemId = ItemId(1);

fn s(x: f64) -> Tick {
    Tick((x * TICKS_PER_SECOND as f64).round() as i64)
}

fn fixture() -> Transcript {
    let mut t: Transcript = serde_json::from_str(include_str!("../../tests/fixtures/interview.transcript.json")).unwrap();
    t.normalize();
    t.check().unwrap();
    t
}

fn transcripts() -> Transcripts {
    let mut m = Transcripts::new();
    m.insert(MEDIA, Arc::new(fixture()));
    m
}

fn seq() -> Sequence {
    let mut p = Project::new("t");
    let id = p.new_sequence("s", SequenceSettings { frame_rate: R, ..Default::default() }, 1, 2, None);
    p.sequence(id).unwrap().clone()
}

fn clip(id: u64, start: f64, dur: f64, src_in: f64) -> TrackItem {
    TrackItem {
        custom_label_color: None,
        id: ClipId(id),
        item: MEDIA,
        name: "interview".into(),
        label: Label::Iris,
        start: s(start),
        duration: s(dur),
        source_in: s(src_in),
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

fn texts(w: &[SeqWord]) -> Vec<&str> {
    w.iter().map(|w| w.text.as_str()).collect()
}

fn media_dur(_: ItemId) -> Option<Tick> {
    Some(s(10.0))
}

fn whole() -> Sequence {
    let mut q = seq();
    q.audio_tracks[0].items.push(clip(100, 0.0, 10.0, 0.0));
    q
}

#[test]
fn words_map_through_the_clip() {
    let mut q = seq();
    // media 3.5 s – 6.5 s at timeline 2 s
    q.audio_tracks[0].items.push(clip(100, 2.0, 3.0, 3.5));
    let w = sequence_words(&q, &transcripts(), Some);
    assert_eq!(texts(&w), ["Um,", "today", "we", "talk", "about", "rivers."]);
    assert_eq!(w[0].start, s(2.2));
    assert_eq!(w[0].end, s(2.5));
    assert_eq!(w[5].end, s(4.4));
    assert!(w.iter().all(|x| x.clip == ClipId(100) && x.item == MEDIA && x.track == 0));
    assert_eq!(w[0].index, 4);
    assert_eq!(w[0].speaker.as_deref(), Some("Speaker 1"));
}

#[test]
fn a_cut_word_is_kept_by_its_midpoint_and_clamped() {
    let mut q = seq();
    // cut inside "show." (1.20–1.70, midpoint 1.45): the clip starts at media 1.4
    q.audio_tracks[0].items.push(clip(100, 0.0, 1.0, 1.4));
    let w = sequence_words(&q, &transcripts(), Some);
    assert_eq!(texts(&w), ["show."]);
    assert_eq!(w[0].start, Tick::ZERO);
    assert_eq!(w[0].end, s(0.3));
}

#[test]
fn speed_scales_word_times() {
    let mut q = seq();
    let mut c = clip(100, 0.0, 5.0, 0.0);
    c.speed = 2.0;
    q.audio_tracks[0].items.push(c);
    let w = sequence_words(&q, &transcripts(), Some);
    assert_eq!(w.len(), 20);
    assert_eq!((w[3].start, w[3].end), (s(0.6), s(0.85)));
}

#[test]
fn duplicate_tracks_read_once_and_disabled_or_reversed_clips_are_silent() {
    let mut q = whole();
    q.audio_tracks[1].items.push(clip(101, 0.0, 10.0, 0.0));
    let w = sequence_words(&q, &transcripts(), Some);
    assert_eq!(w.len(), 20);
    assert!(w.iter().all(|x| x.track == 0));
    q.audio_tracks[0].items[0].enabled = false;
    let w = sequence_words(&q, &transcripts(), Some);
    assert_eq!(w.len(), 20);
    assert!(w.iter().all(|x| x.track == 1));
    q.audio_tracks[1].items[0].reverse = true;
    assert!(sequence_words(&q, &transcripts(), Some).is_empty());
}

#[test]
fn two_clips_of_the_same_media_repeat_words_in_edit_order() {
    let mut q = seq();
    // "rivers." twice: media 5.3–5.9 at 0 s and again at 1 s
    q.audio_tracks[0].items.push(clip(100, 0.0, 1.0, 5.2));
    q.audio_tracks[0].items.push(clip(101, 1.0, 1.0, 5.2));
    let w = sequence_words(&q, &transcripts(), Some);
    assert_eq!(texts(&w), ["rivers.", "rivers."]);
    assert_eq!(w[1].start, s(1.1));
    assert_eq!(w[1].clip, ClipId(101));
}

#[test]
fn search_word_at_and_paragraphs() {
    let w = sequence_words(&whole(), &transcripts(), Some);
    assert_eq!(search(&w, "rivers"), vec![9..10, 17..18]);
    assert_eq!(search(&w, "YOU kn"), vec![18..20]);
    assert_eq!(search(&w, "talk about"), vec![7..9]);
    assert!(search(&w, "  ").is_empty());
    assert_eq!(word_at(&w, s(4.2)), Some(5));
    assert_eq!(word_at(&w, s(2.5)), None); // in the pause
    assert_eq!(word_at(&w, s(0.1)), None);
    // pause ≥ 1.5 s after "show.", speaker change before "Thanks"
    assert_eq!(paragraphs(&w, s(1.5)), vec![0..4, 4..10, 10..20]);
}

#[test]
fn word_ranges_snap_outward() {
    let w = sequence_words(&whole(), &transcripts(), Some);
    // "Welcome to the show." 0.50–1.70 → frames 12..43 (0.48–1.72)
    let r = word_range(&w, 3, 0, R).unwrap();
    assert_eq!((r.start, r.end()), (s(0.48), s(1.72)));
    let m = media_word_range(&fixture(), 4, 9, R).unwrap();
    assert_eq!((m.start, m.end()), (s(3.68), s(5.92)));
    assert!(word_range(&w, 0, 99, R).is_none());
}

#[test]
fn extract_text_closes_the_gap() {
    let mut q = whole();
    let w = sequence_words(&q, &transcripts(), Some);
    let r = word_range(&w, 0, 3, R).unwrap();
    let mut next = 1000;
    let mut ctx = EditCtx { next_id: &mut next, media_duration: &media_dur, media_start: &|_| Tick::ZERO, min_duration: R.frame_duration() };
    let tracks: Vec<TrackId> = q.all_tracks().map(|t| t.id).collect();
    crate::extract(&mut q, &tracks, r, &mut ctx);
    q.check().unwrap();
    let w2 = sequence_words(&q, &transcripts(), Some);
    assert_eq!(w2.len(), 16);
    assert_eq!(w2[0].text, "Um,");
    assert_eq!(w2[0].start, s(3.70) - r.duration);
}

#[test]
fn pauses_are_found_and_removed_in_one_pass() {
    let mut q = whole();
    let w = sequence_words(&q, &transcripts(), Some);
    // only the 2 s pause after "show." is ≥ 1 s; 0.1 s is kept on each side
    let p = find_pauses(&w, s(1.0), s(0.1), R);
    assert_eq!(p.len(), 1);
    assert_eq!((p[0].start, p[0].end()), (s(1.80), s(3.60)));
    // 0.4 s threshold also finds 5.90→6.40 and 7.60→8.00
    let p2 = find_pauses(&w, s(0.4), s(0.1), R);
    assert_eq!(p2.len(), 3);
    let mut next = 1000;
    let mut ctx = EditCtx { next_id: &mut next, media_duration: &media_dur, media_start: &|_| Tick::ZERO, min_duration: R.frame_duration() };
    let removed = ripple_delete_ranges(&mut q, p2.clone(), &mut ctx);
    q.check().unwrap();
    assert_eq!(removed, p2.iter().map(|r| r.duration).fold(Tick::ZERO, |a, b| a + b));
    let w2 = sequence_words(&q, &transcripts(), Some);
    assert_eq!(texts(&w2), texts(&w));
    // the long pause is now 0.2 s
    assert_eq!(w2[4].start - w2[3].end, s(0.2));
    assert_eq!(w2.last().unwrap().end, s(10.0) - removed);
    assert!(find_pauses(&w2, s(0.4), s(0.1), R).is_empty());
}

#[test]
fn fillers_are_found_with_phrases_and_removed() {
    let mut q = whole();
    let w = sequence_words(&q, &transcripts(), Some);
    let defaults: Vec<String> = DEFAULT_FILLERS.iter().map(|x| x.to_string()).collect();
    let hits = find_fillers(&w, &defaults);
    assert_eq!(hits, vec![4..5, 15..16]);
    let mut more = defaults.clone();
    more.push("You know".into());
    more.push("you".into());
    assert_eq!(find_fillers(&w, &more), vec![4..5, 15..16, 18..20]);
    let ranges = filler_ranges(&w, &hits, R);
    // "Um," 3.70–4.00 → nearest frames 3.68–4.00; "uh" 8.20–8.50 → 8.20–8.48
    assert_eq!(ranges.iter().map(|r| (r.start, r.end())).collect::<Vec<_>>(), vec![(s(3.68), s(4.00)), (s(8.20), s(8.48))]);
    let mut next = 1000;
    let mut ctx = EditCtx { next_id: &mut next, media_duration: &media_dur, media_start: &|_| Tick::ZERO, min_duration: R.frame_duration() };
    ripple_delete_ranges(&mut q, ranges, &mut ctx);
    q.check().unwrap();
    let w2 = sequence_words(&q, &transcripts(), Some);
    assert_eq!(w2.len(), 18);
    assert!(find_fillers(&w2, &defaults).is_empty());
    assert_eq!(q.audio_tracks[0].items.len(), 3);
}

/// Moves the word `w`, wholly inside its clip.
fn say(w: &mut SeqWord, start: Tick, end: Tick) {
    (w.start, w.end, w.mid) = (start, end, Tick(start.0 + (end.0 - start.0) / 2));
}

/// Gives the word `w` no length, as Whisper often does.
fn silent(w: &mut SeqWord) {
    say(w, w.start, w.start);
}

/// A filler word that spans no frame once snapped, such as a zero-length word from Whisper
/// (#4622), takes the time from the frame it starts in up to the next word's start in its clip,
/// as a filler with real length takes its own span; with no later word in its clip, one frame.
/// One that the word before it ends inside the frame of, or whose next word starts in that frame,
/// has no time of its own to remove.
#[test]
fn a_filler_too_short_for_a_frame_takes_the_time_to_the_next_word() {
    let w = sequence_words(&whole(), &transcripts(), Some);
    let um = find_fillers(&w, &["um".to_string()]);
    assert_eq!(um, vec![4..5]);
    let next = R.snap(w[5].start);
    let frame = R.frame_duration().0;
    let base = R.snap(w[4].start);
    // zero length at its own time, zero length late in a frame (nearest would be the next
    // frame), and a quarter of a frame whose ends round to the same frame
    for (start, end) in
        [(w[4].start, w[4].start), (base + Tick(frame * 7 / 8), base + Tick(frame * 7 / 8)), (base + Tick(frame / 8), base + Tick(frame * 3 / 8))]
    {
        let mut v = w.clone();
        say(&mut v[4], start, end);
        let ranges = filler_ranges(&v, &um, R);
        assert_eq!(ranges.iter().map(|r| (r.start, r.end())).collect::<Vec<_>>(), vec![(base, next)], "Um at {start:?}..{end:?}");
    }
    // the last word, with nothing after it: one frame
    let mut v = w.clone();
    let last = v.len() - 1;
    let end = v[last - 1].end + Tick(frame);
    say(&mut v[last], end, end);
    let hit = last..last + 1;
    let ranges = filler_ranges(&v, std::slice::from_ref(&hit), R);
    assert_eq!(ranges.iter().map(|r| (r.start, r.duration)).collect::<Vec<_>>(), vec![(R.snap(v[last].start), R.frame_duration())]);
    // the word before ends inside the filler's frame: the cut would start past the filler
    let mut v = w.clone();
    let mid = base + Tick(frame / 2);
    v[3].end = mid;
    say(&mut v[4], mid, mid);
    assert!(filler_ranges(&v, &um, R).is_empty());
    // the next word starts in the filler's frame: nothing of its own to remove
    let mut v = w.clone();
    silent(&mut v[4]);
    v[5].start = v[4].start + Tick(frame / 4);
    assert!(filler_ranges(&v, &um, R).is_empty());
}

/// A gap of more than two seconds after a filler too short for a frame is a pause, not the filler:
/// one frame goes, whatever is in the gap stays (#4633 review).
#[test]
fn a_filler_too_short_for_a_frame_leaves_a_long_pause() {
    let w = sequence_words(&whole(), &transcripts(), Some);
    let um = find_fillers(&w, &["um".to_string()]);
    let mut v = w.clone();
    silent(&mut v[4]);
    let (at, frame) = (v[4].start, R.frame_duration());
    for (gap, want) in [(s(1.04), R.snap(at + s(1.04)) - R.snap(at)), (s(2.0), R.snap(at + s(2.0)) - R.snap(at)), (s(2.0) + frame, frame), (s(30.0), frame)] {
        v[5].start = at + gap;
        v[5].end = v[5].start + s(0.3);
        // the clip goes on past the word, however late it is
        for w in &mut v {
            w.clip_range = TimeRange::from_bounds(w.clip_range.start, at + s(60.0));
        }
        let ranges = filler_ranges(&v, &um, R);
        assert_eq!(ranges.iter().map(|r| (r.start, r.duration)).collect::<Vec<_>>(), vec![(R.snap(at), want)], "a gap of {gap:?}");
    }
}

/// The time a filler too short for a frame takes never cuts into a word still being said: one
/// begun earlier on another track that runs past the filler leaves the filler where it is.
#[test]
fn a_filler_too_short_for_a_frame_leaves_speech_still_going_on() {
    let w = sequence_words(&whole(), &transcripts(), Some);
    let um = find_fillers(&w, &["um".to_string()]);
    assert_eq!(um, vec![4..5]);
    let mut v = w.clone();
    silent(&mut v[4]);
    assert!(!filler_ranges(&v, &um, R).is_empty(), "alone, it takes the time to the next word");
    // a word on a second track, begun before the word before the filler, still going past it
    v[2].track = 1;
    v[2].end = v[4].start + s(0.5);
    assert!(filler_ranges(&v, &um, R).is_empty(), "the cut would remove part of a word still being said");
}

/// A phrase whose last word is too short for a frame is cut whole or left: not when an earlier word of
/// it is heard through a clip on another track, or is too long for the cut.
#[test]
fn a_phrase_ending_too_short_for_a_frame_is_cut_whole_or_left() {
    let w = sequence_words(&whole(), &transcripts(), Some);
    let hit = 3..5;
    let cut = |v: &[SeqWord]| filler_ranges(v, std::slice::from_ref(&hit), R);
    let frame = R.frame_duration().0;
    let base = R.snap(w[4].start);
    let mut v = w.clone();
    say(&mut v[3], base + Tick(frame / 8), base + Tick(frame / 8));
    say(&mut v[4], base + Tick(frame / 4), base + Tick(frame / 4));
    let ranges = cut(&v);
    assert!(v[3..5].iter().all(|w| ranges.iter().any(|r| r.contains(w.mid))), "both words go: {ranges:?}");
    let short = v.clone();
    // the first word goes on past the cut
    let (start, end) = (v[3].start, v[5].start + s(2.0));
    say(&mut v[3], start, end);
    assert!(cut(&v).is_empty(), "the cut would leave part of the first word");
    // the same moment, heard through a clip on another track
    let mut v = short;
    v[3].clip = ClipId(v[4].clip.0 + 1000);
    v[3].track = 1;
    assert!(cut(&v).is_empty(), "the phrase is in two clips");
}

/// A phrase with length whose last word has none goes with that word, or stays when the next word is too close.
#[test]
fn a_phrase_with_length_takes_its_zero_length_last_word_along() {
    let w = sequence_words(&whole(), &transcripts(), Some);
    let hit = 3..5;
    let cut = |v: &[SeqWord]| filler_ranges(v, std::slice::from_ref(&hit), R);
    let frame = R.frame_duration();
    let mut v = w.clone();
    let at = R.snap(v[3].start) + Tick(frame.0 * 10);
    // rounds down to the frame boundary before it, where the first word ends
    let last = at + Tick(frame.0 / 4);
    let start = v[3].start;
    say(&mut v[3], start, at);
    say(&mut v[4], last, last);
    v[5].start = v[5].start.max(at + Tick(frame.0 * 5));
    let ranges = cut(&v);
    assert_eq!(ranges.len(), 1);
    assert!(last < ranges[0].end() && ranges[0].end() <= v[5].start, "{ranges:?}");
    // the next word starts in the same frame
    v[5].start = at + Tick(frame.0 / 2);
    assert!(cut(&v).is_empty(), "the cut would leave the last word");
}

/// A phrase whose last word is too short for a frame stays too while a word on another track is still being said.
#[test]
fn a_phrase_ending_too_short_for_a_frame_leaves_speech_still_going_on() {
    let w = sequence_words(&whole(), &transcripts(), Some);
    let hit = 3..5;
    let cut = |v: &[SeqWord]| filler_ranges(v, std::slice::from_ref(&hit), R);
    let mut v = w.clone();
    silent(&mut v[4]);
    assert_eq!(cut(&v).len(), 1, "alone, it goes");
    v[1].track = 1;
    v[1].end = v[3].end;
    assert!(cut(&v).is_empty(), "the cut would remove part of a word still being said");
}

/// A clip that ends inside a word still holds it by the middle of the whole word. A cut that misses that point would
/// leave a piece of the filler, so the filler stays.
#[test]
fn a_filler_cut_by_its_clips_end_goes_whole_or_stays() {
    let mut t = fixture();
    t.words.truncate(1);
    t.words[0].text = "um".into();
    (t.words[0].start, t.words[0].end) = (s(4.065), s(4.1));
    let t = Transcripts::from([(MEDIA, Arc::new(t))]);
    let mut q = seq();
    q.audio_tracks[0].items.push(clip(100, 0.0, 4.09, 0.0));
    let w = sequence_words(&q, &t, Some);
    let um = find_fillers(&w, &["um".to_string()]);
    assert_eq!(um, vec![0..1]);
    assert_eq!(w[0].mid, s(4.0825), "past the last whole frame, which ends at 4.08 s");
    assert!(filler_ranges(&w, &um, R).is_empty());
}

/// A filler too short for a frame whose ends round to the same frame boundary, with nothing after
/// it in its clip, takes the frames on both sides of that boundary: the cut holds its midpoint, so
/// the filler it reports as removed leaves the sequence.
#[test]
fn a_filler_too_short_for_a_frame_is_cut_through_its_midpoint() {
    let w = sequence_words(&whole(), &transcripts(), Some);
    let frame = R.frame_duration();
    let mut v = w.clone();
    let last = v.len() - 1;
    let boundary = R.snap(v[last - 1].end) + Tick(frame.0 * 3);
    say(&mut v[last], boundary - Tick(frame.0 / 8), boundary + Tick(frame.0 / 8));
    let hit = last..last + 1;
    let ranges = filler_ranges(&v, std::slice::from_ref(&hit), R);
    assert_eq!(ranges.iter().map(|r| (r.start, r.end())).collect::<Vec<_>>(), vec![(boundary - frame, boundary + frame)]);
    assert!(ranges.iter().all(|r| r.contains(v[last].mid)), "the cut holds the midpoint");
}

/// A zero-length filler at the end of its clip takes one frame, not the time up to the next word
/// in another clip (the material between them isn't the filler's).
#[test]
fn a_filler_too_short_for_a_frame_stays_in_its_clip() {
    let mut q = seq();
    // media 0 – 4 s at 0 s, then media 4 – 8 s at 6 s, with something else between
    q.audio_tracks[0].items.push(clip(100, 0.0, 4.0, 0.0));
    q.audio_tracks[0].items.push(clip(101, 6.0, 4.0, 4.0));
    let w = sequence_words(&q, &transcripts(), Some);
    let um = find_fillers(&w, &["um".to_string()]);
    assert_eq!(um, vec![4..5]);
    assert_ne!(w[4].clip, w[5].clip, "the next word is in the other clip");
    let mut v = w.clone();
    silent(&mut v[4]);
    let ranges = filler_ranges(&v, &um, R);
    assert_eq!(ranges.iter().map(|r| (r.start, r.duration)).collect::<Vec<_>>(), vec![(R.snap(v[4].start), R.frame_duration())]);
}

/// A clip edge can fall inside a frame (a recorded take ends on a sample). A zero-length filler
/// takes only whole frames of its own clip, so the ripple keeps later clips on the frame grid: next
/// to such an edge, it has a whole frame or is left.
#[test]
fn a_filler_too_short_for_a_frame_keeps_to_whole_frames_of_its_clip() {
    let words_of = |q: &Sequence| {
        let w = sequence_words(q, &transcripts(), Some);
        assert_eq!(find_fillers(&w, &["um".to_string()]), vec![4..5]);
        w
    };
    let hit = 4..5;
    let cut = |v: &[SeqWord]| filler_ranges(v, std::slice::from_ref(&hit), R).iter().map(|r| (r.start, r.end())).collect::<Vec<_>>();
    let on_frames = |r: &[(Tick, Tick)]| r.iter().all(|&(a, b)| R.snap(a) == a && R.snap(b) == b);
    // its clip ends at 4.02 s, inside the frame from 4.00 s; the next word is in the clip after it
    let mut q = seq();
    q.audio_tracks[0].items.push(clip(100, 0.0, 4.02, 0.0));
    q.audio_tracks[0].items.push(clip(101, 4.02, 5.98, 4.02));
    let mut v = words_of(&q);
    assert_ne!(v[4].clip, v[5].clip);
    say(&mut v[4], s(4.01), s(4.01));
    assert!(cut(&v).is_empty(), "the frame from 4.00 s is partly the next clip's");
    say(&mut v[4], s(3.97), s(3.97));
    assert_eq!(cut(&v), vec![(s(3.96), s(4.00))], "a whole frame inside its clip");
    // its clip starts at 3.62 s, inside the frame from 3.60 s
    let mut q = seq();
    q.audio_tracks[0].items.push(clip(100, 0.0, 3.62, 0.0));
    q.audio_tracks[0].items.push(clip(101, 3.62, 6.38, 3.62));
    let mut v = words_of(&q);
    assert_eq!(v[4].clip, v[5].clip);
    say(&mut v[4], s(3.63), s(3.63));
    assert!(cut(&v).is_empty(), "the frame from 3.60 s is partly the clip before");
    say(&mut v[4], s(3.65), s(3.65));
    let r = cut(&v);
    assert_eq!(r, vec![(s(3.64), R.snap(v[5].start))], "from its clip's first whole frame");
    assert!(on_frames(&r));
}

#[test]
fn merge_ranges_joins_overlaps() {
    let r = |a: f64, b: f64| TimeRange::from_bounds(s(a), s(b));
    let m = merge_ranges(vec![r(5.0, 6.0), r(1.0, 2.0), r(1.5, 3.0), r(3.0, 4.0)]);
    assert_eq!(m, vec![r(1.0, 4.0), r(5.0, 6.0)]);
}

fn check_blocks(b: &[CaptionBlock], rules: &CaptionRules) {
    for (i, x) in b.iter().enumerate() {
        assert!(x.end > x.start, "{x:?}");
        assert_eq!(R.snap(x.start), x.start);
        assert_eq!(R.snap(x.end), x.end);
        let lines: Vec<&str> = x.text.lines().collect();
        assert!(lines.len() <= rules.lines, "{x:?}");
        assert!(lines.iter().all(|l| l.chars().count() <= rules.max_chars), "{x:?}");
        if i > 0 {
            assert!(x.start >= b[i - 1].end + Tick(R.frame_duration().0 * rules.gap_frames), "{:?} overlaps {:?}", b[i - 1], x);
        }
    }
}

#[test]
fn captions_follow_line_length_speaker_and_pause_rules() {
    let w = sequence_words(&whole(), &transcripts(), Some);
    let rules = CaptionRules::default();
    let b = caption_blocks(&w, &rules, R);
    check_blocks(&b, &rules);
    assert_eq!(
        b.iter().map(|x| x.text.as_str()).collect::<Vec<_>>(),
        ["Welcome to the show.", "Um, today we talk about rivers.", "Thanks for having me. I uh love rivers,\nyou know."]
    );
    assert_eq!((b[0].start, b[0].end), (s(0.48), s(1.72)));
    assert_eq!(b[2].speaker.as_deref(), Some("Speaker 2"));
    assert_eq!(b[2].words, 10..20);

    // single 20-character lines, two-frame gaps, 3 s minimum
    let tight = CaptionRules { max_chars: 20, lines: 1, gap_frames: 2, min_duration: s(3.0), ..Default::default() };
    let b = caption_blocks(&w, &tight, R);
    check_blocks(&b, &tight);
    assert!(b.len() >= 5);
    // the first block is extended to 3 s (room before "Um,")
    assert_eq!(b[0].end - b[0].start, s(3.0));
    // every word is shown exactly once, in order
    let all: Vec<usize> = b.iter().flat_map(|x| x.words.clone()).collect();
    assert_eq!(all, (0..20).collect::<Vec<_>>());
}

#[test]
fn captions_never_overlap_with_dense_words() {
    // 30 one-frame words back to back
    let words: Vec<SeqWord> = (0..30)
        .map(|i| SeqWord {
            text: format!("w{i}."),
            start: R.tick_of(i),
            end: R.tick_of(i + 1),
            mid: R.tick_of(i),
            clip: ClipId(1),
            clip_range: TimeRange::from_bounds(Tick::ZERO, R.tick_of(30)),
            item: MEDIA,
            index: i as usize,
            track: 0,
            speaker: if i % 3 == 0 { Some("A".into()) } else { Some("B".into()) },
            confidence: 1.0,
        })
        .collect();
    let rules = CaptionRules { gap_frames: 1, ..Default::default() };
    let b = caption_blocks(&words, &rules, R);
    check_blocks(&b, &rules);
}

/// Higher-track coverage merges into sorted disjoint ranges and answers like the ranges it was
/// built from (a binary search, not a scan of every clip per word).
#[test]
fn coverage_merges_ranges_and_matches_a_linear_scan() {
    let r = |a: i64, b: i64| TimeRange::from_bounds(Tick(a), Tick(b));
    let ranges = [r(10, 20), r(15, 30), r(30, 35), r(50, 60), r(70, 70), r(90, 80), r(-5, 0)];
    let mut c = Coverage::default();
    c.add(ranges[..3].to_vec());
    c.add(ranges[3..].to_vec());
    assert_eq!(c.0, vec![(Tick(-5), Tick(0)), (Tick(10), Tick(35)), (Tick(50), Tick(60))]);
    for t in -10..100 {
        assert_eq!(c.contains(Tick(t)), ranges.iter().any(|x| x.contains(Tick(t))), "t = {t}");
    }
}

fn sw(text: &str, i: usize) -> SeqWord {
    SeqWord {
        text: text.into(),
        start: Tick(i as i64),
        end: Tick(i as i64 + 1),
        mid: Tick(i as i64),
        clip: ClipId(1),
        clip_range: TimeRange::from_bounds(Tick::ZERO, Tick(1000)),
        item: MEDIA,
        index: i,
        track: 0,
        speaker: None,
        confidence: 1.0,
    }
}

/// The straightforward search: restart the query at every position.
fn naive_search(words: &[SeqWord], query: &str) -> Vec<std::ops::Range<usize>> {
    let q: Vec<String> = query.split_whitespace().map(filmcraft_project::transcript::normalize_word).filter(|s| !s.is_empty()).collect();
    let norm: Vec<String> = words.iter().map(SeqWord::normalized).collect();
    let mut out = Vec::new();
    for i in 0..norm.len().saturating_sub(q.len().saturating_sub(1)) {
        if !q.is_empty() && q.iter().enumerate().all(|(k, qw)| if k + 1 == q.len() { norm[i + k].starts_with(qw.as_str()) } else { norm[i + k] == *qw }) {
            out.push(i..i + q.len());
        }
    }
    out
}

#[test]
fn phrase_search_matches_the_plain_search_on_repeated_words() {
    let mut x = 12345u32;
    let mut next = || {
        x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
        (x >> 16) as usize
    };
    for _ in 0..300 {
        let words: Vec<SeqWord> = (0..(next() % 30)).map(|i| sw(["a", "ab", "b"][next() % 3], i)).collect();
        let query: Vec<&str> = (0..(1 + next() % 5)).map(|_| ["a", "ab", "b"][next() % 3]).collect();
        let query = query.join(" ");
        assert_eq!(search(&words, &query), naive_search(&words, &query), "{query:?}");
    }
}

#[test]
fn a_long_repeated_prefix_does_not_make_search_quadratic() {
    let words: Vec<SeqWord> = (0..20_000).map(|i| sw("a", i)).collect();
    let query = format!("{}b", "a ".repeat(5_000));
    // (a quadratic search would need ~10^8 comparisons here; the result is the check, not a clock)
    assert!(search(&words, &query).is_empty());
}

#[test]
fn word_at_returns_the_earlier_word_after_an_overlap_ends() {
    let mut t = fixture();
    t.words.truncate(3);
    for (word, (start, end)) in t.words.iter_mut().zip([(0.2, 0.4), (1.0, 1.6), (2.04, 2.12)]) {
        word.start = s(start);
        word.end = s(end);
    }
    let mut q = seq();
    q.audio_tracks[0].items.push(clip(100, 1.4, 0.4, 2.0));
    q.audio_tracks[1].items.push(clip(101, 0.0, 1.8, 0.0));
    // The long word's midpoint is before the A1 clip, so it survives track deduplication.
    let w = sequence_words(&q, &Transcripts::from([(MEDIA, Arc::new(t))]), Some);
    assert_eq!(w.iter().map(|word| word.track).collect::<Vec<_>>(), [1, 1, 0]);
    assert_eq!(word_at(&w, s(1.48)), Some(2));
    assert_eq!(word_at(&w, s(1.56)), Some(1));
    assert_eq!(word_at(&w, s(1.6)), None);
}

#[test]
fn indexed_word_lookup_matches_overlap_and_gap_boundaries() {
    let mut t = fixture();
    t.words.truncate(3);
    for (word, (start, end)) in t.words.iter_mut().zip([(0.2, 0.4), (1.0, 1.6), (2.04, 2.12)]) {
        word.start = s(start);
        word.end = s(end);
    }
    let mut q = seq();
    q.audio_tracks[0].items.push(clip(100, 1.4, 0.4, 2.0));
    q.audio_tracks[1].items.push(clip(101, 0.0, 1.8, 0.0));
    let words = sequence_words(&q, &Transcripts::from([(MEDIA, Arc::new(t))]), Some);
    let lookup = WordLookup::new(words);

    for i in 0..=175 {
        let time = s(f64::from(i) / 100.0);
        assert_eq!(lookup.word_at(time), word_at(lookup.words(), time), "t={time:?}");
    }
    assert_eq!(lookup.word_at(s(1.48)), Some(2));
    assert_eq!(lookup.word_at(s(1.56)), Some(1));
    assert_eq!(lookup.word_at(s(1.6)), None);
    assert_eq!(WordLookup::default().word_at(s(0.0)), None);
}

#[test]
fn indexed_word_lookup_bounds_work_after_a_long_transcript() {
    const WORDS: usize = 20_000;
    let mut words: Vec<_> = (0..=WORDS)
        .map(|index| {
            // Synthetic ticks: short words, then a longer gap before the last word.
            let start = if index == WORDS { 4 * index + 100 } else { 4 * index } as i64;
            SeqWord {
                text: "word".into(),
                start: Tick(start),
                end: Tick(start + 2),
                mid: Tick(start + 1),
                clip: ClipId(1),
                clip_range: TimeRange::from_bounds(Tick::ZERO, Tick(4 * WORDS as i64 + 200)),
                item: MEDIA,
                index,
                track: 0,
                speaker: None,
                confidence: 1.0,
            }
        })
        .collect();
    let gap = 4 * WORDS as i64;

    let check = |lookup: WordLookup, expected| {
        let height = WORDS.next_power_of_two().ilog2() as usize;
        for t in gap..gap + 64 {
            let mut probes = 0;
            assert_eq!(lookup.word_at_with_probe(Tick(t), || probes += 1), expected);
            assert!((1..=3 * height + 4).contains(&probes), "{probes} inspected boundaries at tick {t}");
        }
    };
    check(WordLookup::new(words.clone()), None);

    // Expired words cannot hide the only still active word, even if it started long ago.
    words[0].end = Tick(gap + 64);
    check(WordLookup::new(words), Some(0));
}
