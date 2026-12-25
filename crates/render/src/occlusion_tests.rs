//! Count actual frame requests. Removing a hidden layer after decoding it saves no decoder work.
use crate::plan::{DeviceCaps, FramePlan, execute_cpu, plan_frame};
use crate::{Blend, RenderOptions, SourceMap, render_sequence};
use filmcraft_frame::{AudioBuffer, Chroma, Nv12Surface, PixelData, VideoFrame};
use filmcraft_media::generators::GeneratorSource;
use filmcraft_media::{FrameRequest, Generator, MediaError, MediaInfo, MediaSource};
use filmcraft_project::{ItemKind, Label, MediaClip, MediaRef, ParamValue, Project, SequenceSettings, TrackKind, Transition, TransitionId, find_effect};
use filmcraft_time::{FrameRate, Tick, TimeRange};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

const FPS: FrameRate = FrameRate::FPS_24;
const SIDE: u32 = 32;

#[derive(Clone, Copy, Debug)]
enum Top {
    Opaque,
    Half,
    Alpha,
    Scaled,
    Shifted,
    Smaller,
    Rotated,
    Multiply,
    Missing,
    Dissolve,
    Resident { sampleable: bool },
}

impl Top {
    fn side(self) -> u32 {
        if matches!(self, Self::Smaller) { SIDE / 2 } else { SIDE }
    }
}

#[derive(Debug)]
struct Surface(bool);

impl Nv12Surface for Surface {
    fn has_gpu_views(&self) -> bool {
        self.0
    }

    fn textures(&self) -> &dyn std::any::Any {
        &()
    }

    fn download(&self) -> Result<[Arc<Vec<u8>>; 3], String> {
        panic!("planning must not download the resident picture")
    }
}

struct Camera {
    info: MediaInfo,
    kind: Top,
    luma: u8,
    requests: AtomicUsize,
}

impl Camera {
    fn picture(&self, pts: Tick) -> filmcraft_media::Result<VideoFrame> {
        let side = self.kind.side();
        let n = (side * side) as usize;
        let data = match self.kind {
            Top::Missing => return Err(MediaError::Decode("unavailable frame".into())),
            Top::Resident { sampleable } if filmcraft_frame::wants_resident_nv12() => PixelData::Nv12(Arc::new(Surface(sampleable))),
            _ => PixelData::Yuv8 {
                planes: [Arc::new(vec![self.luma; n]), Arc::new(vec![128; n / 4]), Arc::new(vec![128; n / 4])],
                chroma: Chroma::C420,
                alpha: matches!(self.kind, Top::Alpha).then(|| Arc::new(vec![128; n])),
            },
        };
        Ok(VideoFrame { width: side, height: side, data, color: filmcraft_color::ColorInfo::REC709, par: (1, 1), pts })
    }
}

impl MediaSource for Camera {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn video_frame(&self, req: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
        self.requests.fetch_add(1, Ordering::Relaxed);
        self.picture(req.time).map(Arc::new)
    }

    fn audio(&self, _: i64, frames: usize, rate: u32) -> filmcraft_media::Result<AudioBuffer> {
        Ok(AudioBuffer::silence(rate, 2, frames))
    }
}

/// Tracks and request counts are ordered bottom to top. All but the top are opaque.
fn check(top: Top, requests: &[usize]) {
    let mut project = Project::new("coverage");
    let settings = SequenceSettings { width: SIDE, height: SIDE, frame_rate: FPS, ..Default::default() };
    let seq = project.new_sequence("sequence", settings, requests.len(), 1, None);
    let mut sources = SourceMap::default();
    let mut cameras = Vec::new();
    for i in 0..requests.len() {
        let kind = if i + 1 == requests.len() { top } else { Top::Opaque };
        let generator = GeneratorSource::new(Generator::ColorMatte { color: [0.0, 0.0, 0.0, 1.0] }, kind.side(), kind.side(), FPS, FPS.tick_of(48));
        let camera = Arc::new(Camera { info: generator.info().clone(), kind, luma: 48 + 80 * i as u8, requests: AtomicUsize::new(0) });
        let media = MediaClip {
            media: MediaRef::Generator(generator.generator),
            info: camera.info.clone(),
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
        let id = project.add_item("camera", Label::Iris, ItemKind::Media(Box::new(media)), None);
        sources.0.insert(id, camera.clone());
        cameras.push(camera);
        let mut clip = project.make_track_item(id, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, FPS.tick_of(48)), FPS).unwrap();
        let track = &mut project.sequence_mut(seq).unwrap().video_tracks[i];
        match kind {
            Top::Half => clip.effect_mut("opacity").unwrap().params.get_mut("opacity").unwrap().value = ParamValue::Float(50.0),
            Top::Scaled => clip.effect_mut("motion").unwrap().params.get_mut("scale").unwrap().value = ParamValue::Float(50.0),
            Top::Shifted => {
                clip.effect_mut("motion").unwrap().params.get_mut("position").unwrap().value = ParamValue::Vec2(filmcraft_geom::Vec2::new(24.0, 16.0))
            }
            Top::Rotated => clip.effect_mut("motion").unwrap().params.get_mut("rotation").unwrap().value = ParamValue::Float(45.0),
            Top::Smaller => clip.scale_to_frame = false,
            Top::Multiply => clip.effect_mut("opacity").unwrap().params.get_mut("blend").unwrap().value = ParamValue::Choice(Blend::Multiply.index()),
            Top::Dissolve => track.transitions.push(Transition {
                id: TransitionId(1),
                effect: find_effect("cross_dissolve").unwrap().instance(),
                start: Tick::ZERO,
                duration: FPS.tick_of(12),
                from: None,
                to: Some(clip.id),
                align: Default::default(),
                reverse: false,
            }),
            _ => {}
        }
        track.items.push(clip);
    }

    let counts = || cameras.iter().map(|camera| camera.requests.swap(0, Ordering::Relaxed)).collect::<Vec<_>>();
    let t = FPS.tick_of(6);
    let opts = RenderOptions::default();
    let plan = plan_frame(&project, seq, t, opts, DeviceCaps { resident_nv12: true, ..DeviceCaps::ALL }, &sources);
    assert_eq!(counts(), requests, "{top:?} GPU planner");
    let FramePlan::Layers { layers, .. } = &plan else { panic!("{top:?} expected GPU layers") };
    assert_eq!(layers.len(), requests.iter().sum::<usize>() - usize::from(matches!(top, Top::Missing)), "{top:?}");
    if matches!(top, Top::Resident { .. }) {
        assert!(matches!(layers.last().unwrap().frame.data, PixelData::Nv12(_)));
        return;
    }
    let image = render_sequence(&project, seq, t, opts, &sources);
    assert_eq!(counts(), requests, "{top:?} CPU compositor");
    let planned = execute_cpu(&plan);
    assert!(image.px.iter().zip(&planned.px).all(|(a, b)| (a - b).abs() < 1e-5), "{top:?} plan differs from CPU");
    assert!(image.px.as_chunks::<4>().0.iter().all(|p| p[3] == 1.0), "{top:?} lost background");
    if cameras.len() == 3 && matches!(top, Top::Opaque | Top::Scaled | Top::Shifted | Top::Smaller | Top::Rotated) {
        // All three cameras have different, uniform luma. Compare against the source pixels
        // directly, so the same culling error in both renderers cannot pass by agreement.
        let pixel = |track: usize| crate::frame_image(&cameras[track].picture(t).unwrap(), 1).get(0, 0);
        let foreground = pixel(2);
        let corner = if matches!(top, Top::Opaque) { foreground } else { pixel(1) };
        for (path, output) in [("CPU", image), ("plan", planned)] {
            for (xy, expected) in [(1, corner), (SIDE as usize / 2, foreground)] {
                let actual = output.get(xy, xy);
                assert!(actual.iter().zip(expected).all(|(a, b)| (a - b).abs() < 1e-5), "{top:?} {path} at ({xy}, {xy}): {actual:?} vs {expected:?}");
            }
        }
    }
}

#[test]
fn opaque_camera_hides_all_lower_tracks_in_plan_and_render_sequence() {
    check(Top::Opaque, &[0, 0, 1]);
}

#[test]
fn translucent_foreground_keeps_the_first_opaque_track_beneath_it() {
    check(Top::Half, &[0, 1, 1]);
}

#[test]
fn incomplete_coverage_or_destination_blending_keeps_the_background() {
    for top in [Top::Alpha, Top::Scaled, Top::Multiply, Top::Missing, Top::Dissolve] {
        check(top, &[1, 1]);
    }
}

#[test]
fn partial_placement_shows_the_middle_camera_and_skips_the_bottom_one() {
    for top in [Top::Shifted, Top::Scaled, Top::Smaller, Top::Rotated] {
        check(top, &[0, 1, 1]);
    }
}

#[test]
fn only_sampleable_resident_planes_can_hide_the_background() {
    check(Top::Resident { sampleable: true }, &[0, 1]);
    check(Top::Resident { sampleable: false }, &[1, 1]);
}
