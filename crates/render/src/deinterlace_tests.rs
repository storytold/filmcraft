//! The deinterlacing source stage inside the renderer, driven by Field Options ▸ Always
//! Deinterlace, and the Deinterlace effect: before decimation, wherever the effect sits in the stack,
//! and with the field order of the media.

use super::*;
use filmcraft_frame::Chroma;
use filmcraft_media::generators::GeneratorSource;
use filmcraft_media::{FieldOrder, Generator, MediaSource};
use filmcraft_project::{FieldOptions, FieldProcessing, Label, MediaClip, MediaRef, SequenceSettings, TrackKind};
use filmcraft_time::{FrameRate, TICKS_PER_SECOND, TimeRange};

const W: usize = 320;
const H: usize = 180;
const BAR: usize = 8;
const FIRST: usize = 100;
const SECOND: usize = 140;

/// An interlaced 4:2:0 source: a bright bar at `FIRST` in the even rows and at `SECOND` in the odd ones.
struct Interlaced {
    info: filmcraft_media::MediaInfo,
}

impl MediaSource for Interlaced {
    fn info(&self) -> &filmcraft_media::MediaInfo {
        &self.info
    }
    fn video_frame(&self, _req: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
        let y = (0..W * H)
            .map(|i| {
                let (x, row) = (i % W, i / W);
                let at = if row.is_multiple_of(2) { FIRST } else { SECOND };
                if (at..at + BAR).contains(&x) { 220 } else { 40 }
            })
            .collect();
        Ok(Arc::new(VideoFrame {
            width: W as u32,
            height: H as u32,
            data: PixelData::Yuv8 { planes: [Arc::new(y), Arc::new(vec![128; W * H / 4]), Arc::new(vec![128; W * H / 4])], chroma: Chroma::C420, alpha: None },
            color: filmcraft_color::ColorInfo::REC709,
            par: (1, 1),
            pts: Tick::ZERO,
        }))
    }
    fn audio(&self, _start: i64, _frames: usize, _rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
        Err(filmcraft_media::MediaError::NoStream("audio"))
    }
}

fn setup(order: Option<FieldOrder>) -> (Project, ItemId, filmcraft_project::ClipId, SourceMap) {
    setup_at(order, FrameRate::FPS_24, FrameRate::FPS_24)
}

/// [`setup`] with the media and the sequence at their own rates; the clip lasts 48 sequence frames.
fn setup_at(order: Option<FieldOrder>, media_rate: FrameRate, seq_rate: FrameRate) -> (Project, ItemId, filmcraft_project::ClipId, SourceMap) {
    setup_full(order, media_rate, seq_rate, W, H)
}

/// [`setup`] for media (and a sequence) of `w`×`h`.
fn setup_sized(order: Option<FieldOrder>, w: usize, h: usize) -> (Project, ItemId, filmcraft_project::ClipId, SourceMap) {
    setup_full(order, FrameRate::FPS_24, FrameRate::FPS_24, w, h)
}

fn setup_full(
    order: Option<FieldOrder>,
    media_rate: FrameRate,
    seq_rate: FrameRate,
    w: usize,
    h: usize,
) -> (Project, ItemId, filmcraft_project::ClipId, SourceMap) {
    let mut p = Project::new("d");
    let mut map = SourceMap::default();
    let g = GeneratorSource::new(Generator::ColorMatte { color: [0.0, 0.0, 0.0, 1.0] }, w as u32, h as u32, media_rate, Tick(10 * TICKS_PER_SECOND));
    let mut info = g.info().clone();
    if let Some(v) = info.video.as_mut() {
        v.field_order = order;
    }
    let generator = g.generator.clone();
    let media = p.add_item(
        "interlaced",
        Label::Iris,
        ItemKind::Media(Box::new(MediaClip {
            media: MediaRef::Generator(generator),
            info: info.clone(),
            interpret: Default::default(),
            mark_in: None,
            mark_out: None,
            markers: vec![],
            offline: false,
            proxy: None,
            proxy_made_from: None,
            identity: None,
            last_read: None,
        })),
        None,
    );
    map.0.insert(media, Arc::new(Interlaced { info }) as SharedSource);
    let seq = p.new_sequence("s", SequenceSettings { width: w as u32, height: h as u32, frame_rate: seq_rate, ..Default::default() }, 1, 0, None);
    let r = seq_rate;
    let mut ti = p.make_track_item(media, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, r.tick_of(48)), r).unwrap();
    ti.scale_to_frame = true;
    let clip = ti.id;
    p.sequence_mut(seq).unwrap().video_tracks[0].items.push(ti);
    (p, seq, clip, map)
}

fn effect(p: &mut Project, seq: ItemId, clip: filmcraft_project::ClipId, id: &str, set: &[(&str, u32)]) {
    let mut e = filmcraft_project::find_effect(id).unwrap().instance();
    for (k, v) in set {
        e.params.get_mut(*k).unwrap().value = filmcraft_project::ParamValue::Choice(*v);
    }
    p.sequence_mut(seq).unwrap().find_item_mut(clip).unwrap().1.effects.push(e);
}

fn set_enabled(p: &mut Project, seq: ItemId, clip: filmcraft_project::ClipId, id: &str, on: bool) {
    item(p, seq, clip).effect_mut(id).unwrap().enabled = on;
}

fn item(p: &mut Project, seq: ItemId, clip: filmcraft_project::ClipId) -> &mut TrackItem {
    p.sequence_mut(seq).unwrap().find_item_mut(clip).unwrap().1
}

fn render(p: &Project, seq: ItemId, scale: f32, map: &SourceMap) -> Image {
    render_sequence(p, seq, Tick(1000), RenderOptions { scale, ..Default::default() }, map)
}

/// Mean distance of the rows in the middle of the picture from the mean of their neighbours.
fn comb(img: &Image) -> f32 {
    let mut sum = 0.0;
    let rows = img.h / 4..img.h * 3 / 4;
    for y in rows.clone() {
        for x in 0..img.w {
            let v = |yy: usize| img.get(x, yy)[0];
            sum += (v(y) - (v(y - 1) + v(y + 1)) / 2.0).abs();
        }
    }
    sum / (rows.len() * img.w) as f32
}

/// How bright the picture is where the odd field's bar is, at `scale`.
fn second_bar(img: &Image, scale: f32) -> f32 {
    img.get(((SECOND + BAR / 2) as f32 * scale) as usize, img.h / 2 + 1)[0]
}

fn always_deinterlace(p: &mut Project, seq: ItemId, clip: filmcraft_project::ClipId, reverse: bool) {
    item(p, seq, clip).field_options = Some(FieldOptions { reverse_field_dominance: reverse, processing: FieldProcessing::AlwaysDeinterlace });
}

#[test]
fn deinterlace_runs_before_decimation() {
    let (mut p, seq, clip, map) = setup(Some(FieldOrder::UpperFirst));
    let plain = [render(&p, seq, 1.0, &map), render(&p, seq, 0.5, &map)];
    assert!(comb(&plain[0]) > 0.01, "the source combs at full size");
    always_deinterlace(&mut p, seq, clip, false);
    // the upper field is dominant: the odd field's bar must be rebuilt from it, not averaged in
    for (img, (scale, before)) in [render(&p, seq, 1.0, &map), render(&p, seq, 0.5, &map)].iter().zip([(1.0f32, &plain[0]), (0.5, &plain[1])]) {
        assert!(second_bar(img, scale) < second_bar(before, scale) * 0.5, "scale {scale}: the other field's bar is gone, not averaged in");
    }
    assert!(comb(&render(&p, seq, 1.0, &map)) < comb(&plain[0]) * 0.5);
}

#[test]
fn always_deinterlace_field_option_deinterlaces() {
    let (mut p, seq, clip, map) = setup(Some(FieldOrder::UpperFirst));
    let plain = render(&p, seq, 1.0, &map);
    for processing in [FieldProcessing::None, FieldProcessing::FlickerRemoval] {
        item(&mut p, seq, clip).field_options = Some(FieldOptions { reverse_field_dominance: false, processing });
        assert_eq!(render(&p, seq, 1.0, &map).px, plain.px, "{processing:?} leaves the picture as decoded");
    }
    always_deinterlace(&mut p, seq, clip, false);
    assert!(comb(&render(&p, seq, 1.0, &map)) < comb(&plain) * 0.5);
}

#[test]
fn reverse_field_dominance_flips_auto() {
    let (mut p, seq, clip, map) = setup(Some(FieldOrder::UpperFirst));
    always_deinterlace(&mut p, seq, clip, false);
    let upper = render(&p, seq, 1.0, &map);
    always_deinterlace(&mut p, seq, clip, true);
    let reversed = render(&p, seq, 1.0, &map);
    assert_ne!(upper.px, reversed.px, "Auto follows the media, reversed");
    // the same as media that starts with the lower field, not reversed
    let (mut q, qseq, qclip, qmap) = setup(Some(FieldOrder::LowerFirst));
    always_deinterlace(&mut q, qseq, qclip, false);
    assert_eq!(render(&q, qseq, 1.0, &qmap).px, reversed.px);
}

/// An [`Interlaced`] source whose frames other than the first are still loading (a web reader that has not
/// fetched them yet): they defer and fail. With `current_too` the first one defers as well.
struct Loading {
    inner: Interlaced,
    current_too: bool,
}

impl MediaSource for Loading {
    fn info(&self) -> &filmcraft_media::MediaInfo {
        self.inner.info()
    }
    fn video_frame(&self, req: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
        let first = self.inner.info.frame_rate().frame_at(req.time) == 0;
        if first && !self.current_too {
            return self.inner.video_frame(req);
        }
        let _ = filmcraft_media::pending::would_block();
        Err(filmcraft_media::MediaError::Io("loading".into()))
    }
    fn audio(&self, start: i64, frames: usize, rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
        self.inner.audio(start, frames, rate)
    }
}

#[test]
fn a_neighbour_still_loading_leaves_the_frame_ready() {
    let (mut p, seq, clip, mut map) = setup(Some(FieldOrder::UpperFirst));
    let (item, info) = map.0.iter().next().map(|(item, src)| (*item, src.info().clone())).unwrap();
    let plain = render(&p, seq, 1.0, &map);
    always_deinterlace(&mut p, seq, clip, false);
    let _ = filmcraft_media::pending::take();

    map.0.insert(item, Arc::new(Loading { inner: Interlaced { info: info.clone() }, current_too: false }) as SharedSource);
    let img = render(&p, seq, 1.0, &map);
    assert!(comb(&img) < comb(&plain) * 0.5, "the current frame is shown deinterlaced without its neighbours");
    assert!(!filmcraft_media::pending::take(), "a neighbour still loading does not make the frame loading");

    // the current frame loading is the frame's own: that deferral stays
    map.0.insert(item, Arc::new(Loading { inner: Interlaced { info }, current_too: true }) as SharedSource);
    let _ = render(&p, seq, 1.0, &map);
    assert!(filmcraft_media::pending::take(), "the current frame's deferral is kept");
}

/// A source with its pictures stored `turns` quarter turns away from upright, like a phone clip's display matrix:
/// `picture` gives the stored luma of a frame (`W`×`H`). `video_frame_unturned` leaves the turn to the caller
/// inside [`filmcraft_media::coded::read`] and hands over the turned picture, no turns left, outside it: what a
/// cropping GopCache and WebCodecs did. `coded_reads` records, for each such read, whether it was coded.
struct Turned {
    info: filmcraft_media::MediaInfo,
    turns: u8,
    picture: fn(usize) -> Vec<u8>,
    coded_reads: Arc<std::sync::Mutex<Vec<bool>>>,
}

impl Turned {
    fn stored(&self, frame: usize) -> VideoFrame {
        let y = (self.picture)(frame);
        VideoFrame {
            width: W as u32,
            height: H as u32,
            data: PixelData::Yuv8 { planes: [Arc::new(y), Arc::new(vec![128; W * H / 4]), Arc::new(vec![128; W * H / 4])], chroma: Chroma::C420, alpha: None },
            color: filmcraft_color::ColorInfo::REC709,
            par: (1, 1),
            pts: Tick::ZERO,
        }
    }
    fn frame_of(&self, time: Tick) -> usize {
        self.info.frame_rate().frame_at(time).max(0) as usize
    }
}

impl MediaSource for Turned {
    fn info(&self) -> &filmcraft_media::MediaInfo {
        &self.info
    }
    fn video_frame(&self, req: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
        Ok(Arc::new(self.stored(self.frame_of(req.time)).rotated(self.turns)))
    }
    fn video_frame_unturned(&self, req: FrameRequest) -> filmcraft_media::Result<(Arc<VideoFrame>, u8)> {
        let coded = filmcraft_media::coded::is_active();
        self.coded_reads.lock().unwrap().push(coded);
        let stored = self.stored(self.frame_of(req.time));
        Ok(if coded { (Arc::new(stored), self.turns) } else { (Arc::new(stored.rotated(self.turns)), 0) })
    }
    fn audio(&self, _start: i64, _frames: usize, _rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
        Err(filmcraft_media::MediaError::NoStream("audio"))
    }
}

/// The picture of [`Interlaced`] with its bars `shift` columns to the right.
fn bars(shift: usize) -> Vec<u8> {
    (0..W * H)
        .map(|i| {
            let at = if (i / W).is_multiple_of(2) { FIRST } else { SECOND } + shift;
            if (at..at + BAR).contains(&(i % W)) { 220 } else { 40 }
        })
        .collect()
}

fn interlaced_rows(_frame: usize) -> Vec<u8> {
    bars(0)
}

/// A still, progressive picture of alternating bright and dark rows.
fn alternating_rows(_frame: usize) -> Vec<u8> {
    (0..W * H).map(|i| if (i / W).is_multiple_of(2) { 220 } else { 40 }).collect()
}

/// [`interlaced_rows`] with the bars moving 4 columns a frame.
fn moving_interlaced_rows(frame: usize) -> Vec<u8> {
    bars(frame * 4)
}

/// `setup_sized` for a [`Turned`] source: the sequence and the media info are the displayed (turned) size.
fn setup_turned(
    turns: u8,
    picture: fn(usize) -> Vec<u8>,
    order: Option<FieldOrder>,
) -> (Project, ItemId, filmcraft_project::ClipId, SourceMap, Arc<std::sync::Mutex<Vec<bool>>>) {
    let (w, h) = if turns % 2 == 1 { (H, W) } else { (W, H) };
    let (mut p, seq, clip, mut map) = setup_sized(order, w, h);
    let (item, info) = map.0.iter().next().map(|(item, src)| (*item, src.info().clone())).unwrap();
    let coded_reads = Arc::new(std::sync::Mutex::new(Vec::new()));
    map.0.insert(item, Arc::new(Turned { info, turns, picture, coded_reads: coded_reads.clone() }) as SharedSource);
    always_deinterlace(&mut p, seq, clip, false);
    (p, seq, clip, map, coded_reads)
}

/// The luma of the output at `(x, y)`.
fn luma(img: &Image, x: usize, y: usize) -> f32 {
    img.get(x, y)[0]
}

#[test]
fn the_stage_splits_the_coded_rows_and_turns_afterwards() {
    // (a) turned 180 degrees: the stored even rows are the upper field, the displayed odd ones. Upper First keeps
    // the stored upper field, so the bar ends up where that field has it, mirrored, and not where the other has it
    let (p, seq, _, map, _) = setup_turned(2, interlaced_rows, Some(FieldOrder::UpperFirst));
    let img = render(&p, seq, 1.0, &map);
    let (kept, dropped) = (W - FIRST - BAR / 2, W - SECOND - BAR / 2);
    for y in [img.h / 2, img.h / 2 + 1] {
        assert!(luma(&img, kept, y) > luma(&img, dropped, y) + 0.3, "row {y}: the stored upper field's bar is kept, mirrored");
    }

    // (b) turned 90 degrees, progressive rows of alternating brightness: rebuilt along the stored rows, the picture
    // is uniform; along the displayed rows nothing would be rebuilt and the stripes would stay
    let (mut q, qseq, qclip, qmap, _) = setup_turned(1, alternating_rows, Some(FieldOrder::UpperFirst));
    let stripes = |img: &Image| {
        let row: Vec<f32> = (10..img.w - 10).map(|x| luma(img, x, img.h / 2)).collect();
        row.iter().cloned().fold(f32::MIN, f32::max) - row.iter().cloned().fold(f32::MAX, f32::min)
    };
    item(&mut q, qseq, qclip).field_options = None;
    let plain = render(&q, qseq, 1.0, &qmap);
    assert!(stripes(&plain) > 0.3, "setup: the turned picture shows stripes across the columns");
    always_deinterlace(&mut q, qseq, qclip, false);
    assert!(stripes(&render(&q, qseq, 1.0, &qmap)) < 0.05, "the stripes are removed");

    // (c) every read of the stage, the neighbours too, is a coded one
    let (r, rseq, _, rmap, reads) = setup_turned(1, moving_interlaced_rows, Some(FieldOrder::UpperFirst));
    let _ = render_sequence(&r, rseq, FrameRate::FPS_24.tick_of(5), RenderOptions::default(), &rmap);
    let reads = reads.lock().unwrap();
    assert!(reads.len() >= 3 && reads.iter().all(|&coded| coded), "the frame and its neighbours were read as coded: {reads:?}");
}

/// A proxy: half the size, flat grey, with none of the original's fields.
struct Proxy {
    info: filmcraft_media::MediaInfo,
}

impl MediaSource for Proxy {
    fn info(&self) -> &filmcraft_media::MediaInfo {
        &self.info
    }
    fn video_frame(&self, _req: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
        let (w, h) = (W / 2, H / 2);
        Ok(Arc::new(VideoFrame {
            width: w as u32,
            height: h as u32,
            data: PixelData::Yuv8 {
                planes: [Arc::new(vec![128; w * h]), Arc::new(vec![128; w * h / 4]), Arc::new(vec![128; w * h / 4])],
                chroma: Chroma::C420,
                alpha: None,
            },
            color: filmcraft_color::ColorInfo::REC709,
            par: (1, 1),
            pts: Tick::ZERO,
        }))
    }
    fn audio(&self, _start: i64, _frames: usize, _rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
        Err(filmcraft_media::MediaError::NoStream("audio"))
    }
}

/// Proxies on: `source` is the proxy, `full_res_source` the original.
struct WithProxies {
    full: SourceMap,
    proxy: SharedSource,
}

impl SourceProvider for WithProxies {
    fn source(&self, _item: ItemId) -> Option<SharedSource> {
        Some(self.proxy.clone())
    }
    fn full_res_source(&self, item: ItemId) -> Option<SharedSource> {
        self.full.source(item)
    }
}

#[test]
fn deinterlaced_clips_read_the_original_not_the_proxy() {
    let (mut p, seq, clip, map) = setup(Some(FieldOrder::UpperFirst));
    let info = map.0.values().next().unwrap().info().clone();
    let provider = WithProxies { full: map, proxy: Arc::new(Proxy { info }) };
    let at = |p: &Project, provider: &dyn SourceProvider| render_sequence(p, seq, Tick(1000), RenderOptions::default(), provider);
    // without a stage the clip reads what `source` gives: the proxy
    assert_ne!(at(&p, &provider).px, at(&p, &provider.full).px);
    always_deinterlace(&mut p, seq, clip, false);
    // with one, the picture is the original's, deinterlaced
    assert_eq!(at(&p, &provider).px, at(&p, &provider.full).px);
}

/// The original is missing: the provider hands the clip's proxy over to be shown as it is.
struct MissingOriginal {
    proxy: SharedSource,
}

impl SourceProvider for MissingOriginal {
    fn source(&self, _item: ItemId) -> Option<SharedSource> {
        Some(self.proxy.clone())
    }
    fn full_res_source(&self, _item: ItemId) -> Option<SharedSource> {
        None
    }
    fn stage_source(&self, _item: ItemId) -> Option<StageSource> {
        Some(StageSource::Bypassed(self.proxy.clone()))
    }
}

#[test]
fn a_bypassed_stage_shows_the_proxy_as_it_is() {
    let (mut p, seq, clip, map) = setup(Some(FieldOrder::UpperFirst));
    let (item, info) = map.0.iter().next().map(|(item, src)| (*item, src.info().clone())).unwrap();
    // a proxy that combs, so that running the stage on it would show
    let proxy: SharedSource = Arc::new(Interlaced { info });
    let as_is = SourceMap(std::iter::once((item, proxy.clone())).collect());
    let provider = MissingOriginal { proxy };
    let render_at = |p: &Project, provider: &dyn SourceProvider| render_sequence(p, seq, Tick(1000), RenderOptions::default(), provider);
    let plan_at = |p: &Project, provider: &dyn SourceProvider| {
        plan::execute_cpu(&plan::plan_frame(p, seq, Tick(1000), RenderOptions::default(), plan::DeviceCaps::ALL, provider))
    };
    let (plain, plain_plan) = (render_at(&p, &as_is), plan_at(&p, &as_is));
    always_deinterlace(&mut p, seq, clip, false);
    assert_ne!(render_at(&p, &as_is).px, plain.px, "setup: the stage changes the combed proxy where the original is there");
    assert_ne!(plan_at(&p, &as_is).px, plain_plan.px, "setup: and in the frame plan");
    // the original missing, its proxy shown: no stage, in the render and in the plan
    assert_eq!(render_at(&p, &provider).px, plain.px, "the proxy as it is");
    assert_eq!(plan_at(&p, &provider).px, plain_plan.px, "the proxy as it is, in the frame plan");
}

#[test]
fn a_clip_whose_media_has_no_video_gets_no_stage() {
    let (mut p, seq, clip, _map) = setup(Some(FieldOrder::UpperFirst));
    always_deinterlace(&mut p, seq, clip, false);
    let clip_item = |p: &Project| p.sequence(seq).unwrap().find_item(clip).unwrap().1.clone();
    assert!(deinterlace::stage_for(&p, &clip_item(&p), Tick::ZERO, FrameRate::FPS_24, FrameRate::FPS_24).is_some());
    assert!(!deinterlace::status(&p, p.sequence(seq).unwrap(), &clip_item(&p), None).notes.contains(&deinterlace::Note::VideoClipsOnly));
    // the video clip relinked to audio-only media
    let media = clip_item(&p).item;
    let Some(ItemKind::Media(m)) = p.item_mut(media).map(|i| &mut i.kind) else { panic!("a media clip") };
    m.info.video = None;
    let it = clip_item(&p);
    assert!(deinterlace::stage_for(&p, &it, Tick::ZERO, FrameRate::FPS_24, FrameRate::FPS_24).is_none());
    let st = deinterlace::status(&p, p.sequence(seq).unwrap(), &it, None);
    assert!(!st.active);
    assert_eq!(st.notes, [deinterlace::Note::VideoClipsOnly]);
}

#[test]
fn a_project_without_a_recorded_order_follows_the_file() {
    use filmcraft_media::FieldOrder::{LowerFirst, UpperFirst};
    let clip_item = |p: &Project, seq, clip| p.sequence(seq).unwrap().find_item(clip).unwrap().1.clone();
    // the project records no order; the file reports Lower First
    let (mut p, seq, clip, _) = setup(None);
    let (mut lower, lseq, lclip, lower_map) = setup(Some(LowerFirst));
    always_deinterlace(&mut p, seq, clip, false);
    always_deinterlace(&mut lower, lseq, lclip, false);
    let it = clip_item(&p, seq, clip);
    assert!(deinterlace::needs_opened_info(&p, &it));
    // the stage settles its order when it reads the file
    assert_eq!(render(&p, seq, 1.0, &lower_map).px, render(&lower, lseq, 1.0, &lower_map).px, "the picture is deinterlaced as Lower First");
    let opened = lower_map.0.values().next().unwrap().info().clone();
    let st = deinterlace::status(&p, p.sequence(seq).unwrap(), &it, Some(&opened));
    assert_eq!((st.field_order, st.assumed), (deinterlace::Field::Lower, false));
    assert_eq!(st.notes, [deinterlace::Note::OrderFromMedia(deinterlace::Field::Lower)]);
    // not opened: the status says it is a guess
    assert!(deinterlace::status(&p, p.sequence(seq).unwrap(), &it, None).assumed);
    // a recorded order wins over what the file reports, and nothing needs to be opened
    let (mut upper, useq, uclip, upper_map) = setup(Some(UpperFirst));
    always_deinterlace(&mut upper, useq, uclip, false);
    let it = clip_item(&upper, useq, uclip);
    assert!(!deinterlace::needs_opened_info(&upper, &it));
    assert_eq!(render(&upper, useq, 1.0, &lower_map).px, render(&upper, useq, 1.0, &upper_map).px);
    let st = deinterlace::status(&upper, upper.sequence(useq).unwrap(), &it, Some(&opened));
    assert_eq!(st.field_order, deinterlace::Field::Upper);
}

#[test]
fn effect_position_in_the_chain_does_not_matter() {
    let (mut p, seq, clip, map) = setup(Some(FieldOrder::UpperFirst));
    effect(&mut p, seq, clip, "deinterlace", &[]);
    effect(&mut p, seq, clip, "invert", &[]);
    let first = render(&p, seq, 1.0, &map);
    item(&mut p, seq, clip).effects.reverse();
    let second = render(&p, seq, 1.0, &map);
    assert_eq!(first.px, second.px);
}

/// An explicit field order is not turned around by Reverse Field Dominance, which only flips Auto.
#[test]
fn explicit_field_order_ignores_reverse_dominance() {
    let (mut p, seq, clip, map) = setup(Some(FieldOrder::UpperFirst));
    effect(&mut p, seq, clip, "deinterlace", &[("mode", 0)]);
    let upper = render(&p, seq, 1.0, &map);
    item(&mut p, seq, clip).field_options = Some(FieldOptions { reverse_field_dominance: true, processing: FieldProcessing::None });
    let reversed = render(&p, seq, 1.0, &map);
    assert_ne!(upper.px, reversed.px, "Auto follows the media, reversed");
    // the same as asking for Lower First outright
    let (mut q, qseq, qclip, qmap) = setup(Some(FieldOrder::UpperFirst));
    effect(&mut q, qseq, qclip, "deinterlace", &[("mode", 0), ("field_order", 2)]);
    assert_eq!(render(&q, qseq, 1.0, &qmap).px, reversed.px);
    // an explicit order is not turned around
    item(&mut q, qseq, qclip).field_options = Some(FieldOptions { reverse_field_dominance: true, processing: FieldProcessing::None });
    assert_eq!(render(&q, qseq, 1.0, &qmap).px, reversed.px);
}

#[test]
fn disabled_deinterlace_does_nothing() {
    let (mut p, seq, clip, map) = setup(Some(FieldOrder::UpperFirst));
    // a disabled effect of another kind: the same path through the renderer, nothing applied
    effect(&mut p, seq, clip, "invert", &[]);
    set_enabled(&mut p, seq, clip, "invert", false);
    let plain = render(&p, seq, 1.0, &map);
    effect(&mut p, seq, clip, "deinterlace", &[]);
    set_enabled(&mut p, seq, clip, "deinterlace", false);
    assert_eq!(render(&p, seq, 1.0, &map).px, plain.px);
    set_enabled(&mut p, seq, clip, "deinterlace", true);
    assert_ne!(render(&p, seq, 1.0, &map).px, plain.px, "enabled, it does something");
}

#[test]
fn field_rate_note_follows_the_sequence_rate() {
    use deinterlace::Note;
    let (mut p, seq, clip, _map) = setup(Some(FieldOrder::UpperFirst));
    effect(&mut p, seq, clip, "deinterlace", &[("output", 1)]);
    let notes = |p: &Project| {
        let s = p.sequence(seq).unwrap();
        deinterlace::status(p, s, &s.find_item(clip).unwrap().1.clone(), None).notes
    };
    assert!(notes(&p).contains(&Note::FieldRateSequenceRate), "24 fps over 24 fps media");
    // a sequence running twice as fast shows both fields
    p.sequence_mut(seq).unwrap().settings.frame_rate = FrameRate::new(48, 1);
    assert!(!notes(&p).contains(&Note::FieldRateSequenceRate));
    // slow motion does too, at the media's own rate
    p.sequence_mut(seq).unwrap().settings.frame_rate = FrameRate::FPS_24;
    item(&mut p, seq, clip).speed = 0.5;
    assert!(!notes(&p).contains(&Note::FieldRateSequenceRate));
}

/// The frame at sequence frame `n`.
fn render_at(p: &Project, seq: ItemId, n: i64, map: &SourceMap) -> Image {
    let rate = p.sequence(seq).unwrap().settings.frame_rate;
    render_sequence(p, seq, rate.tick_of(n), RenderOptions::default(), map)
}

/// Field Rate and Frame Rate on the same clip, rendered at sequence frame `n`.
fn field_and_frame_rate(media: FrameRate, seq_rate: FrameRate, interpolation: filmcraft_project::TimeInterpolation, n: i64) -> (Image, Image) {
    let render_with = |output: u32| {
        let (mut p, seq, clip, map) = setup_at(Some(FieldOrder::UpperFirst), media, seq_rate);
        effect(&mut p, seq, clip, "deinterlace", &[("mode", 2), ("output", output)]);
        item(&mut p, seq, clip).time_interpolation = interpolation;
        render_at(&p, seq, n, &map)
    };
    (render_with(1), render_with(0))
}

/// A sequence that does not run faster than the clip puts each of its frames at the start of a media
/// frame or in the same half of it: Field Rate shows what Frame Rate does, wherever the exact time falls.
#[test]
fn field_rate_follows_frame_rate_where_the_sequence_is_not_faster() {
    let media = FrameRate::new(30, 1);
    let (p, seq, clip, _map) = setup_at(Some(FieldOrder::UpperFirst), media, FrameRate::FPS_24);
    let n = 2;
    let t = FrameRate::FPS_24.tick_of(n);
    assert!(deinterlace::media_phase(p.sequence(seq).unwrap().find_item(clip).unwrap().1, t, media) >= 0.5, "the second half of a media frame");
    let (field, frame) = field_and_frame_rate(media, FrameRate::FPS_24, filmcraft_project::TimeInterpolation::FrameSampling, n);
    assert_eq!(field.px, frame.px);
    // where the sequence does run faster, the second half shows the other field
    let (field, frame) = field_and_frame_rate(FrameRate::FPS_24, FrameRate::new(48, 1), filmcraft_project::TimeInterpolation::FrameSampling, 1);
    assert_ne!(field.px, frame.px);
}

/// Frame Blending mixes whole frames wherever the rates differ, also at the last frame of the trim,
/// where there is no next frame to mix: Field Rate stays Frame Rate throughout.
#[test]
fn field_rate_follows_frame_rate_under_frame_blending_at_the_trims_last_frame() {
    let (field, frame) = field_and_frame_rate(FrameRate::FPS_24, FrameRate::new(48, 1), filmcraft_project::TimeInterpolation::FrameBlending, 47);
    assert_eq!(field.px, frame.px);
}

#[test]
fn only_the_first_enabled_deinterlace_effect_is_used() {
    use deinterlace::Note;
    let (mut p, seq, clip, _map) = setup(Some(FieldOrder::UpperFirst));
    effect(&mut p, seq, clip, "deinterlace", &[]);
    effect(&mut p, seq, clip, "deinterlace", &[("mode", 0)]);
    effect(&mut p, seq, clip, "invert", &[]);
    let at: Vec<usize> = item(&mut p, seq, clip).effects.iter().enumerate().filter(|(_, e)| e.effect == "deinterlace").map(|(i, _)| i).collect();
    let notes = |p: &Project, i: usize| {
        let s = p.sequence(seq).unwrap();
        deinterlace::instance_notes(p, s, s.find_item(clip).unwrap().1, i, None, false)
    };
    assert!(notes(&p, at[0]).iter().any(|n| matches!(n, Note::OrderFromMedia(_))), "the first reports what the clip does");
    assert_eq!(notes(&p, at[1]), vec![Note::NotUsed]);
    assert!(notes(&p, at[1] + 1).is_empty(), "another effect has none");
    // with the first disabled, the second is the one used
    item(&mut p, seq, clip).effects[at[0]].enabled = false;
    assert!(notes(&p, at[0]).is_empty(), "a disabled instance has none");
    assert!(notes(&p, at[1]).iter().any(|n| matches!(n, Note::OrderFromMedia(_))));
    // out of range
    assert!(notes(&p, 99).is_empty());
}
