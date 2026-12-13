//! The deinterlacing source stage inside the renderer, driven by Field Options ▸ Always
//! Deinterlace: before decimation, and with the field order of the media.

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
    let mut p = Project::new("d");
    let mut map = SourceMap::default();
    let g = GeneratorSource::new(Generator::ColorMatte { color: [0.0, 0.0, 0.0, 1.0] }, W as u32, H as u32, FrameRate::FPS_24, Tick(10 * TICKS_PER_SECOND));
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
    let seq = p.new_sequence("s", SequenceSettings { width: W as u32, height: H as u32, frame_rate: FrameRate::FPS_24, ..Default::default() }, 1, 0, None);
    let r = FrameRate::FPS_24;
    let mut ti = p.make_track_item(media, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, r.tick_of(48)), r).unwrap();
    ti.scale_to_frame = true;
    let clip = ti.id;
    p.sequence_mut(seq).unwrap().video_tracks[0].items.push(ti);
    (p, seq, clip, map)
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
    assert!(deinterlace::stage_for(&p, &clip_item(&p)).is_some());
    assert!(!deinterlace::status(&p, &clip_item(&p), None).notes.contains(&deinterlace::Note::VideoClipsOnly));
    // the video clip relinked to audio-only media
    let media = clip_item(&p).item;
    let Some(ItemKind::Media(m)) = p.item_mut(media).map(|i| &mut i.kind) else { panic!("a media clip") };
    m.info.video = None;
    let it = clip_item(&p);
    assert!(deinterlace::stage_for(&p, &it).is_none());
    let st = deinterlace::status(&p, &it, None);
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
    let st = deinterlace::status(&p, &it, Some(&opened));
    assert_eq!((st.field_order, st.assumed), (deinterlace::Field::Lower, false));
    assert_eq!(st.notes, [deinterlace::Note::OrderFromMedia(deinterlace::Field::Lower)]);
    // not opened: the status says it is a guess
    assert!(deinterlace::status(&p, &it, None).assumed);
    // a recorded order wins over what the file reports, and nothing needs to be opened
    let (mut upper, useq, uclip, upper_map) = setup(Some(UpperFirst));
    always_deinterlace(&mut upper, useq, uclip, false);
    let it = clip_item(&upper, useq, uclip);
    assert!(!deinterlace::needs_opened_info(&upper, &it));
    assert_eq!(render(&upper, useq, 1.0, &lower_map).px, render(&upper, useq, 1.0, &upper_map).px);
    let st = deinterlace::status(&upper, &it, Some(&opened));
    assert_eq!(st.field_order, deinterlace::Field::Upper);
}
