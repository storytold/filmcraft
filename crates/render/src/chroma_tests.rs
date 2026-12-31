//! Subsampled chroma in the layers the CPU draws into a GPU plan.

use super::*;
use filmcraft_frame::{AudioBuffer, Chroma, VideoFrame};
use filmcraft_media::{FrameRequest, MediaInfo, MediaSource};
use filmcraft_project::{Label, MediaClip, MediaRef, SequenceSettings, TrackKind, find_effect};
use filmcraft_time::{FrameRate, TICKS_PER_SECOND, TimeRange};

const W: usize = 32;
const H: usize = 16;

/// A grey 4:2:0 picture whose Cr steps up in the middle.
struct Step(MediaInfo);

impl MediaSource for Step {
    fn info(&self) -> &MediaInfo {
        &self.0
    }
    fn video_frame(&self, _req: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
        let cr: Vec<u8> = (0..W * H / 4).map(|i| if i % (W / 2) < W / 4 { 128 } else { 200 }).collect();
        let planes = [Arc::new(vec![128; W * H]), Arc::new(vec![128; W * H / 4]), Arc::new(cr)];
        Ok(Arc::new(VideoFrame {
            width: W as u32,
            height: H as u32,
            data: PixelData::Yuv8 { planes, chroma: Chroma::C420, alpha: None },
            color: Default::default(),
            par: (1, 1),
            pts: Tick::ZERO,
        }))
    }
    fn audio(&self, _start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
        Ok(AudioBuffer::silence(sample_rate, 2, frames))
    }
}

/// An opacity mask over the whole picture makes the CPU draw the clip. Its colour edge must then be read as the
/// compositor's shader reads it, in between the two chroma samples, not as a step to the nearest one.
#[test]
fn a_clip_the_cpu_draws_into_a_plan_filters_its_chroma() {
    let rate = FrameRate::FPS_24;
    let black =
        filmcraft_media::generators::GeneratorSource::new(filmcraft_media::Generator::BlackVideo, W as u32, H as u32, rate, Tick(10 * TICKS_PER_SECOND));
    let info = black.info().clone();
    let mut p = Project::new("c");
    let clip = MediaClip {
        media: MediaRef::Generator(black.generator.clone()),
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
    };
    let item = p.add_item("step", Label::Iris, ItemKind::Media(Box::new(clip)), None);
    let mut map = SourceMap::default();
    map.0.insert(item, Arc::new(Step(info)) as SharedSource);
    let seq = p.new_sequence("s", SequenceSettings { width: W as u32, height: H as u32, frame_rate: rate, ..Default::default() }, 1, 0, None);
    let mut ti = p.make_track_item(item, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, rate.tick_of(48)), rate).unwrap();
    let mut opacity = find_effect("opacity").unwrap().instance();
    let shape = filmcraft_project::mask::MaskPath::rect(-4.0, -4.0, W as f64 + 4.0, H as f64 + 4.0);
    opacity.masks.push(filmcraft_project::mask::Mask::new("all", shape));
    ti.effects.retain(|e| e.effect != "opacity");
    ti.effects.push(opacity);
    p.sequence_mut(seq).unwrap().video_tracks[0].items.push(ti);
    let img = plan::execute_cpu(&plan::plan_frame(&p, seq, Tick::ZERO, RenderOptions::default(), plan::DeviceCaps::ALL, &map));
    let red = |x: usize| img.get(x, H / 2)[0];
    let (low, high) = (red(W / 2 - 4), red(W / 2 + 4));
    let edge = red(W / 2 - 1);
    assert!(high > low + 0.05, "the two halves differ: {low} {high}");
    assert!(edge > low + 0.01 && edge < high - 0.01, "the column beside the step is in between: {low} {edge} {high}");
}
