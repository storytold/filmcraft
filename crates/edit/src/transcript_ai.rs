//! Pure, deterministic AI Text-Based Editing compilers (`filmcraft-edit`).
//!
//! Every AI suggestion (retake cleanup, prompted rough-cut assembly, chapter markers) is strictly
//! validated against the active sequence transcript's word bounds and compiled into standard,
//! previewable, single-step undoable `filmcraft-edit` operations. AI never silently mutates a
//! sequence, and Rough-Cut Assembly always creates a **new** [`Sequence`].

use std::collections::{HashMap, HashSet};

use filmcraft_project::{ClipId, Label, Marker, MarkerId, MarkerKind, Sequence, Track, TrackId, TrackKind};
use filmcraft_time::{FrameRate, Tick, TimeRange};

use crate::EditCtx;
use crate::transcript::{SeqWord, merge_ranges, word_range};

/// Hostile-input bounds on AI-proposed editing structures.
pub const MAX_RETAKE_GROUPS: usize = 256;
pub const MAX_ROUGH_CUT_SPANS: usize = 128;
pub const MAX_CHAPTER_MARKERS: usize = 128;
pub const MAX_TITLE_CHARS: usize = 120;
pub const MAX_NOTE_CHARS: usize = 500;

/// One candidate take inside a [`RetakeGroup`].
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RetakeTake {
    /// Inclusive starting word index in the sequence transcript.
    pub start_word: usize,
    /// Inclusive ending word index in the sequence transcript.
    pub end_word: usize,
    /// Whether the user/recommender wants to keep this take (`false` = remove on apply).
    pub keep: bool,
    /// Relative quality score (`0.0..=1.0`, higher is cleaner/more complete).
    pub score: f32,
    /// Short human-readable rationale (e.g. `"Cleanest complete take"` or `"False start"`).
    pub note: String,
}

/// A cluster of repeated or false-start takes covering the same intended line.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RetakeGroup {
    pub id: usize,
    pub label: String,
    pub takes: Vec<RetakeTake>,
}

/// One proposed highlight/story span for Prompted Rough-Cut Assembly.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoughCutSpan {
    /// Track item (`ClipId`) owning `start_word` (validated against `words`).
    pub clip: ClipId,
    /// Inclusive starting word index in the sequence transcript.
    pub start_word: usize,
    /// Inclusive ending word index in the sequence transcript.
    pub end_word: usize,
    /// Short human-readable rationale for why this span matches the user's prompt.
    pub rationale: String,
}

/// One proposed chapter marker anchored to a sequence transcript word.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChapterProposal {
    pub start_word: usize,
    pub title: String,
    pub summary: String,
}

fn clamp_chars(s: &str, max_chars: usize) -> String {
    s.trim().chars().take(max_chars).collect()
}

/// Strictly validate and sanitize untrusted AI retake groups against `words`.
/// Drops out-of-range, inverted, or single-take groups and caps total count at [`MAX_RETAKE_GROUPS`].
pub fn validate_retake_groups(words: &[SeqWord], groups: Vec<RetakeGroup>) -> Vec<RetakeGroup> {
    if words.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for g in groups.into_iter().take(MAX_RETAKE_GROUPS) {
        let mut takes: Vec<RetakeTake> = g
            .takes
            .into_iter()
            .filter(|t| t.start_word <= t.end_word && t.end_word < words.len())
            .map(|mut t| {
                t.score = if t.score.is_finite() { t.score.clamp(0.0, 1.0) } else { 0.5 };
                t.note = clamp_chars(&t.note, MAX_NOTE_CHARS);
                t
            })
            .collect();
        takes.sort_by_key(|t| (t.start_word, t.end_word));
        // Drop overlapping takes within the same group so removal ranges stay unambiguous.
        let mut clean: Vec<RetakeTake> = Vec::new();
        for t in takes {
            if clean.last().is_none_or(|prev| t.start_word > prev.end_word) {
                clean.push(t);
            }
        }
        if clean.len() < 2 {
            continue;
        }
        // Guarantee at least one take is marked kept by default if none was kept.
        if !clean.iter().any(|t| t.keep)
            && let Some(best) = clean.iter_mut().max_by(|a, b| a.score.total_cmp(&b.score))
        {
            best.keep = true;
        }
        let id = out.len() + 1;
        let label = {
            let trimmed = clamp_chars(&g.label, MAX_TITLE_CHARS);
            if trimmed.is_empty() { format!("Retake Group {id}") } else { trimmed }
        };
        out.push(RetakeGroup { id, label, takes: clean });
    }
    out
}

/// Compile every rejected take (`!take.keep`) in `groups` into merged, frame-snapped timeline
/// [`TimeRange`]s suitable for [`crate::transcript::ripple_delete_ranges_with_options`].
pub fn compile_retake_removals(words: &[SeqWord], groups: &[RetakeGroup], rate: FrameRate) -> Vec<TimeRange> {
    let mut raw = Vec::new();
    for g in groups {
        for take in &g.takes {
            if take.keep || take.start_word > take.end_word || take.end_word >= words.len() {
                continue;
            }
            if let Some(mut r) = word_range(words, take.start_word, take.end_word, rate) {
                // Never clip into an adjacent kept word's frame.
                if take.start_word > 0 {
                    let prev_end = words[take.start_word - 1].end;
                    if r.start < prev_end {
                        let s2 = rate.snap(prev_end) + rate.frame_duration();
                        if s2 < r.end() {
                            r = TimeRange::from_bounds(s2, r.end());
                        }
                    }
                }
                if let Some(next_w) = words.get(take.end_word + 1)
                    && r.end() > next_w.start
                {
                    let e2 = rate.snap(next_w.start);
                    if e2 > r.start {
                        r = TimeRange::from_bounds(r.start, e2);
                    }
                }
                if r.duration > Tick::ZERO {
                    raw.push(r);
                }
            }
        }
    }
    merge_ranges(raw)
}

/// Deterministic, zero-LLM retake & false-start detector.
///
/// Splits the sequence transcript into utterance segments (on sentence punctuation or pauses of
/// at least `0.45 s`), groups consecutive nearby segments sharing repeated openings (at least 2
/// matching leading normalized words, or Jaccard word overlap `>= 0.50` within 18 seconds), and
/// recommends keeping the cleanest / most complete final take.
pub fn detect_retakes_heuristic(words: &[SeqWord]) -> Vec<RetakeGroup> {
    if words.len() < 4 {
        return Vec::new();
    }
    let pause_split = Tick::from_seconds_f64(0.45);
    let max_gap = Tick::from_seconds_f64(18.0);
    let mut segs: Vec<std::ops::Range<usize>> = Vec::new();
    let mut start = 0usize;
    for i in 1..=words.len() {
        let split = i == words.len()
            || words[i].speaker != words[i - 1].speaker
            || words[i].start - words[i - 1].end >= pause_split
            || words[i - 1].text.ends_with(['.', '?', '!']);
        if split {
            if i > start {
                segs.push(start..i);
            }
            start = i;
        }
    }
    let norm_seg = |r: &std::ops::Range<usize>| -> Vec<String> {
        words[r.clone()].iter().map(SeqWord::normalized).filter(|w| !w.is_empty()).collect()
    };
    let seg_tokens: Vec<Vec<String>> = segs.iter().map(norm_seg).collect();
    let is_retake_pair = |a_idx: usize, b_idx: usize| -> bool {
        let (a, b) = (&seg_tokens[a_idx], &seg_tokens[b_idx]);
        if a.len() < 2 || b.len() < 2 {
            return false;
        }
        let gap = words[segs[b_idx].start].start - words[segs[a_idx].end - 1].end;
        if gap < Tick::ZERO || gap > max_gap {
            return false;
        }
        // Check matching 2+ word opening prefix (classic false start / restart).
        let common_prefix = a.iter().zip(b.iter()).take_while(|(x, y)| x == y).count();
        if common_prefix >= 2 {
            return true;
        }
        // Check Jaccard similarity on unique content words.
        let sa: HashSet<&str> = a.iter().map(String::as_str).collect();
        let sb: HashSet<&str> = b.iter().map(String::as_str).collect();
        let inter = sa.intersection(&sb).count();
        let union = sa.union(&sb).count().max(1);
        inter >= 3 && (inter as f32 / union as f32) >= 0.50
    };

    let mut groups: Vec<RetakeGroup> = Vec::new();
    let mut i = 0usize;
    while i < segs.len() {
        let mut cluster = vec![i];
        let mut j = i + 1;
        while j < segs.len() && j <= i + 6 {
            if cluster.iter().any(|&c| is_retake_pair(c, j)) {
                cluster.push(j);
                j += 1;
            } else {
                break;
            }
        }
        if cluster.len() >= 2 {
            // Prefer the last complete take (longest sentence-terminated take, breaking ties by recency).
            let best_idx = cluster
                .iter()
                .enumerate()
                .max_by(|&(ia, &sa), &(ib, &sb)| {
                    let end_a = words[segs[sa].end - 1].text.ends_with(['.', '?', '!']);
                    let end_b = words[segs[sb].end - 1].text.ends_with(['.', '?', '!']);
                    let len_a = seg_tokens[sa].len();
                    let len_b = seg_tokens[sb].len();
                    (end_a, len_a, ia).cmp(&(end_b, len_b, ib))
                })
                .map_or(cluster.len() - 1, |(idx, _)| idx);

            let label_words: Vec<&str> = words[segs[cluster[best_idx]].clone()].iter().take(6).map(|w| w.text.as_str()).collect();
            let takes: Vec<RetakeTake> = cluster
                .iter()
                .enumerate()
                .map(|(k, &seg_i)| {
                    let r = &segs[seg_i];
                    let keep = k == best_idx;
                    let complete = words[r.end - 1].text.ends_with(['.', '?', '!']);
                    let score = if keep { 0.95 } else if complete { 0.65 } else { 0.30 };
                    let note = if keep {
                        "Recommended best take".to_string()
                    } else if !complete {
                        "False start / incomplete take".to_string()
                    } else {
                        "Earlier repeated take".to_string()
                    };
                    RetakeTake { start_word: r.start, end_word: r.end - 1, keep, score, note }
                })
                .collect();
            groups.push(RetakeGroup { id: groups.len() + 1, label: format!("Take: \"{}…\"", label_words.join(" ")), takes });
            i = cluster[cluster.len() - 1] + 1;
        } else {
            i += 1;
        }
    }
    validate_retake_groups(words, groups)
}

/// Strictly validate untrusted AI rough-cut spans against `words`.
pub fn validate_rough_cut_spans(words: &[SeqWord], spans: Vec<RoughCutSpan>) -> Vec<RoughCutSpan> {
    if words.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<RoughCutSpan> = Vec::new();
    for mut sp in spans.into_iter().take(MAX_ROUGH_CUT_SPANS) {
        if sp.start_word > sp.end_word || sp.end_word >= words.len() {
            continue;
        }
        // Always bind `clip` to the verified clip id of `start_word` (never trust forged IDs).
        sp.clip = words[sp.start_word].clip;
        sp.rationale = clamp_chars(&sp.rationale, MAX_NOTE_CHARS);
        // Drop exact duplicates.
        if out.iter().any(|prev| prev.start_word == sp.start_word && prev.end_word == sp.end_word) {
            continue;
        }
        out.push(sp);
    }
    out
}

/// Assemble a **new** [`Sequence`] containing only the validated `spans` packed back-to-back
/// (with linked video and audio clips sliced faithfully from `source`).
///
/// The original `source` sequence is never mutated.
pub fn assemble_rough_cut_sequence(
    source: &Sequence,
    words: &[SeqWord],
    spans: &[RoughCutSpan],
    rate: FrameRate,
    ctx: &mut EditCtx,
) -> Result<Sequence, String> {
    let valid = validate_rough_cut_spans(words, spans.to_vec());
    if valid.is_empty() {
        return Err("no valid word spans to assemble".into());
    }
    let mut dest = Sequence {
        settings: source.settings.clone(),
        video_tracks: source
            .video_tracks
            .iter()
            .map(|t| Track::new(TrackId(ctx.alloc()), TrackKind::Video, t.name.clone()))
            .collect(),
        audio_tracks: source
            .audio_tracks
            .iter()
            .map(|t| Track::new(TrackId(ctx.alloc()), TrackKind::Audio, t.name.clone()))
            .collect(),
        markers: Vec::new(),
        mark_in: None,
        mark_out: None,
        work_area: None,
        start_timecode: source.start_timecode,
        master_volume_db: source.master_volume_db,
        master_effects: Vec::new(),
        master_mixer: filmcraft_project::MixerStrip::default(),
        submix_tracks: Vec::new(),
        caption_tracks: Vec::new(),
        multicam: None,
        merged: None,
        split: Default::default(),
    };
    if dest.video_tracks.is_empty() {
        dest.video_tracks.push(Track::new(TrackId(ctx.alloc()), TrackKind::Video, "V1".into()));
    }
    if dest.audio_tracks.is_empty() {
        dest.audio_tracks.push(Track::new(TrackId(ctx.alloc()), TrackKind::Audio, "A1".into()));
    }

    let mut cursor = Tick::ZERO;
    for sp in &valid {
        let Some(range) = word_range(words, sp.start_word, sp.end_word, rate) else { continue };
        if range.duration <= Tick::ZERO {
            continue;
        }
        let mut link_map: HashMap<u64, u64> = HashMap::new();
        let copy_slice = |src_tracks: &[Track], dst_tracks: &mut [Track], ctx: &mut EditCtx, link_map: &mut HashMap<u64, u64>| {
            for (src_tr, dst_tr) in src_tracks.iter().zip(dst_tracks.iter_mut()) {
                for it in &src_tr.items {
                    if !it.enabled {
                        continue;
                    }
                    let lo = it.start.max(range.start);
                    let hi = it.end().min(range.end());
                    if hi <= lo {
                        continue;
                    }
                    let mut piece = it.clone();
                    let trim_left = lo - it.start;
                    piece.id = ClipId(ctx.alloc());
                    piece.start = cursor + (lo - range.start);
                    piece.duration = hi - lo;
                    piece.source_in += Tick((trim_left.0 as f64 * it.speed.max(0.01)).round() as i64);
                    piece.link = it.link.map(|g| *link_map.entry(g).or_insert_with(|| ctx.alloc()));
                    dst_tr.items.push(piece);
                }
            }
        };
        copy_slice(&source.video_tracks, &mut dest.video_tracks, ctx, &mut link_map);
        copy_slice(&source.audio_tracks, &mut dest.audio_tracks, ctx, &mut link_map);
        if !sp.rationale.is_empty() {
            dest.markers.push(Marker {
                url: String::new(),
                author: String::new(),
                custom_color: None,
                id: MarkerId(ctx.alloc()),
                start: cursor,
                duration: Tick::ZERO,
                name: clamp_chars(&sp.rationale, MAX_TITLE_CHARS),
                comment: String::new(),
                kind: MarkerKind::Comment,
                color: Label::Cerulean,
            });
        }
        cursor += range.duration;
    }

    for t in dest.video_tracks.iter_mut().chain(&mut dest.audio_tracks) {
        t.sort();
    }
    dest.check()?;
    Ok(dest)
}

/// Compile untrusted AI chapter proposals into validated, frame-snapped [`MarkerKind::Chapter`]
/// sequence markers (deduplicated per frame and bounded by [`MAX_CHAPTER_MARKERS`]).
pub fn compile_chapter_markers(
    words: &[SeqWord],
    proposals: &[ChapterProposal],
    rate: FrameRate,
    ctx: &mut EditCtx,
) -> Vec<Marker> {
    if words.is_empty() {
        return Vec::new();
    }
    let mut seen_starts: HashSet<Tick> = HashSet::new();
    let mut out = Vec::new();
    for p in proposals.iter().take(MAX_CHAPTER_MARKERS) {
        let Some(w) = words.get(p.start_word) else { continue };
        let start = rate.snap(w.start);
        if !seen_starts.insert(start) {
            continue;
        }
        let title = clamp_chars(&p.title, MAX_TITLE_CHARS);
        if title.is_empty() {
            continue;
        }
        out.push(Marker {
            url: String::new(),
            author: String::new(),
            custom_color: None,
            id: MarkerId(ctx.alloc()),
            start,
            duration: Tick::ZERO,
            name: title,
            comment: clamp_chars(&p.summary, MAX_NOTE_CHARS),
            kind: MarkerKind::Chapter,
            color: Label::Green,
        });
    }
    out.sort_by_key(|m| m.start);
    out
}

/// Insert compiled chapter markers into `seq.markers`, preserving sort order.
pub fn apply_chapter_markers(seq: &mut Sequence, markers: Vec<Marker>) {
    seq.markers.extend(markers);
    seq.markers.sort_by_key(|m| m.start);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript::{RippleOptions, ripple_delete_ranges_with_options, sequence_words};
    use filmcraft_project::transcript::{Speaker, Transcript, Word};
    use filmcraft_project::{ItemId, SequenceSettings, TrackItem};
    use std::collections::BTreeMap;
    use std::sync::Arc;

    const R: FrameRate = FrameRate::FPS_25;

    fn s(sec: f64) -> Tick {
        Tick::from_seconds_f64(sec)
    }

    fn make_clip(id: u64, link: Option<u64>) -> TrackItem {
        TrackItem {
            custom_label_color: None,
            id: ClipId(id),
            item: ItemId(1),
            name: "clip".into(),
            label: Label::Iris,
            start: Tick::ZERO,
            duration: s(12.0),
            source_in: Tick::ZERO,
            speed: 1.0,
            reverse: false,
            enabled: true,
            link,
            group: None,
            effects: Vec::new(),
            markers: Vec::new(),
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

    fn fixture() -> (Sequence, BTreeMap<ItemId, Arc<Transcript>>) {
        let mut seq = Sequence {
            settings: SequenceSettings { frame_rate: R, ..Default::default() },
            video_tracks: vec![Track::new(TrackId(1), TrackKind::Video, "V1".into())],
            audio_tracks: vec![Track::new(TrackId(2), TrackKind::Audio, "A1".into())],
            markers: Vec::new(),
            mark_in: None,
            mark_out: None,
            work_area: None,
            start_timecode: 0,
            master_volume_db: 0.0,
            master_effects: Vec::new(),
            master_mixer: filmcraft_project::MixerStrip::default(),
            submix_tracks: Vec::new(),
            caption_tracks: Vec::new(),
            multicam: None,
            merged: None,
            split: Default::default(),
        };
        seq.video_tracks[0].items.push(make_clip(10, Some(99)));
        seq.audio_tracks[0].items.push(make_clip(11, Some(99)));

        let w = |text: &str, a: f64, b: f64| Word { text: text.into(), start: s(a), end: s(b), speaker: Some(0), confidence: 1.0 };
        let tr = Transcript {
            language: "en".into(),
            source: "test".into(),
            speakers: vec![Speaker::new("Host")],
            words: vec![
                // Take 1 (false start): 0..3
                w("Today", 0.2, 0.5),
                w("we", 0.5, 0.7),
                w("are", 0.7, 0.9),
                // Pause 0.9..1.6 (0.7 s)
                // Take 2 (complete): 3..9
                w("Today", 1.6, 1.9),
                w("we", 1.9, 2.1),
                w("are", 2.1, 2.3),
                w("launching", 2.3, 2.8),
                w("FilmCraft", 2.8, 3.3),
                w("local.", 3.3, 3.8),
                // Pause 3.8..5.0
                // Topic 2: 9..13
                w("Now", 5.0, 5.3),
                w("let's", 5.3, 5.6),
                w("check", 5.6, 5.9),
                w("pricing.", 5.9, 6.4),
            ],
        };
        let mut map = BTreeMap::new();
        map.insert(ItemId(1), Arc::new(tr));
        (seq, map)
    }

    #[test]
    fn heuristic_retake_detection_and_ripple_cleanup_keep_best_take() {
        let (mut seq, transcripts) = fixture();
        let words = sequence_words(&seq, &transcripts, Some);
        let groups = detect_retakes_heuristic(&words);
        assert_eq!(groups.len(), 1, "expected 1 retake group: {groups:?}");
        assert_eq!(groups[0].takes.len(), 2);
        assert!(!groups[0].takes[0].keep, "false start should be rejected");
        assert!(groups[0].takes[1].keep, "complete second take should be kept");

        let ranges = compile_retake_removals(&words, &groups, R);
        assert_eq!(ranges.len(), 1);
        let mut next = 500;
        let mut ctx = EditCtx { next_id: &mut next, media_duration: &|_| Some(s(12.0)), media_start: &|_| Tick::ZERO, min_duration: R.frame_duration() };
        let removed = ripple_delete_ranges_with_options(&mut seq, ranges, RippleOptions { audio_crossfade: Some(s(0.02)) }, &mut ctx);
        assert!(removed > Tick::ZERO);
        seq.check().unwrap();
        let after = sequence_words(&seq, &transcripts, Some);
        assert_eq!(after[0].text, "Today");
        assert_eq!(after[3].text, "launching");
    }

    #[test]
    fn rough_cut_assembly_creates_new_valid_sequence_without_mutating_source() {
        let (seq, transcripts) = fixture();
        let orig = seq.clone();
        let words = sequence_words(&seq, &transcripts, Some);
        let spans = vec![
            // Valid highlight 1: "Today we are launching FilmCraft local." (3..=8)
            RoughCutSpan { clip: ClipId(999_999), start_word: 3, end_word: 8, rationale: "Product launch".into() },
            // Hostile out-of-bounds span -> silently dropped
            RoughCutSpan { clip: ClipId(11), start_word: 100, end_word: 200, rationale: "Invalid".into() },
            // Hostile inverted span -> silently dropped
            RoughCutSpan { clip: ClipId(11), start_word: 12, end_word: 9, rationale: "Inverted".into() },
            // Valid highlight 2: "Now let's check pricing." (9..=12)
            RoughCutSpan { clip: ClipId(11), start_word: 9, end_word: 12, rationale: "Pricing".into() },
        ];
        let mut next = 1000;
        let mut ctx = EditCtx { next_id: &mut next, media_duration: &|_| Some(s(12.0)), media_start: &|_| Tick::ZERO, min_duration: R.frame_duration() };
        let cut = assemble_rough_cut_sequence(&seq, &words, &spans, R, &mut ctx).unwrap();
        assert_eq!(seq, orig, "source sequence must never be mutated");
        assert_eq!(cut.video_tracks[0].items.len(), 2);
        assert_eq!(cut.audio_tracks[0].items.len(), 2);
        assert_eq!(cut.markers.len(), 2);
        // Linked V1 and A1 slices stay linked with fresh link groups.
        assert_eq!(cut.video_tracks[0].items[0].link, cut.audio_tracks[0].items[0].link);
        assert!(cut.video_tracks[0].items[0].link.is_some());
        assert_ne!(cut.video_tracks[0].items[0].link, cut.video_tracks[0].items[1].link);
        let cut_words = sequence_words(&cut, &transcripts, Some);
        let joined: Vec<&str> = cut_words.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(joined, vec!["Today", "we", "are", "launching", "FilmCraft", "local.", "Now", "let's", "check", "pricing."]);
    }

    #[test]
    fn chapter_markers_validate_deduplicate_and_apply() {
        let (mut seq, transcripts) = fixture();
        let words = sequence_words(&seq, &transcripts, Some);
        let proposals = vec![
            ChapterProposal { start_word: 3, title: "Launch".into(), summary: "Intro to FilmCraft".into() },
            ChapterProposal { start_word: 3, title: "Duplicate".into(), summary: "".into() },
            ChapterProposal { start_word: 999, title: "Out of bounds".into(), summary: "".into() },
            ChapterProposal { start_word: 9, title: "Pricing".into(), summary: "Cost breakdown".into() },
        ];
        let mut next = 2000;
        let mut ctx = EditCtx { next_id: &mut next, media_duration: &|_| Some(s(12.0)), media_start: &|_| Tick::ZERO, min_duration: R.frame_duration() };
        let markers = compile_chapter_markers(&words, &proposals, R, &mut ctx);
        assert_eq!(markers.len(), 2);
        assert_eq!(markers[0].kind, MarkerKind::Chapter);
        assert_eq!(markers[0].name, "Launch");
        assert_eq!(markers[1].name, "Pricing");
        apply_chapter_markers(&mut seq, markers);
        assert_eq!(seq.markers.len(), 2);
    }
}
