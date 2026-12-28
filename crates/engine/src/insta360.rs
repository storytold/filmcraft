//! Insta360 recordings at import: the camera's low-resolution sidecar becomes the item's proxy,
//! and the camera's own report of the file ([`filmcraft_mediasdk`]) fills what the container
//! left unsaid. Both are courtesies: a recording whose sidecar is missing or does not match,
//! and a build without the SDK, import exactly as they did before.
//!
//! A dual-fisheye recording's second lens is fused into its first here too: [`wrap_pair`] opens
//! the sibling the camera wrote beside it and hands the two out as one picture — the fused
//! layout [`insta360::fused_uv`] samples — so a recording's view reprojects what the camera saw,
//! not what one lens saw. [`fused_size`] reports that fused layout in the item's info.
//!
//! And the commands that drive a 360 clip's own view ([`Insta360Interpret`]): `clip.360View`
//! and the [`PRESET_TABLE`] presets aim the camera (keyframable, at clip time), Reorient turns
//! the recording's axes under them, and the rest set the output size, the lens calibration, the
//! Horizon Lock and the stabilization flags. The keyframe-lane commands (add/remove/clear,
//! copy/paste, prev/next navigation, apply-to-whole-clip) manage those keys' times.

use std::path::Path;
use std::sync::Arc;

use filmcraft_frame::{AudioBuffer, PixelData, VideoFrame};
use filmcraft_media::{AudioStreamInfo, FrameRequest, MediaInfo, MediaSource, SharedSource, insta360};
use filmcraft_project::insta360::{FOV_MAX, FOV_MIN, PITCH_LIMIT};
use filmcraft_project::{ClipId, HorizonLock, Insta360Interpret, ItemId, Keyframe, MediaRef, Param, ParamValue, StabMode, StitchType, TrackItem};
use filmcraft_time::Tick;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::Services;
use super::media_pool::MediaPool;
use crate::commands::{CommandSpec, bad, bool_p, checked_u32_p, clip_p, f64_p, has_seq, merge_key_p, str_p, time_p};
use crate::{Result, Session};

/// The recording's sidecar as the item's proxy: its path when the camera wrote a `.lrv` beside
/// it and that file matches the item — length within one frame, the item's frame rate, a video
/// track — else `None`. The check is the proxies' own ([`proxies::check_proxy`](super::proxies)::check_proxy)
/// written against the info of the item being imported, so the import can attach the sidecar in
/// its own undo step.
pub(crate) fn sidecar_proxy(s: &super::Session, info: &MediaInfo, path: &str) -> Option<String> {
    let sidecar = insta360::lrv_sidecar(Path::new(path)).filter(|p| p.is_file())?;
    let sidecar = sidecar.to_string_lossy().into_owned();
    let src = s.media.open_file(&sidecar, &*s.services).ok()?;
    let pi = src.info();
    let frame = info.frame_rate().frame_duration();
    let matches = (pi.duration - info.duration).0.abs() <= frame.0
        && pi.video.is_some()
        && pi.video.as_ref().map(|v| v.frame_rate) == info.video.as_ref().map(|v| v.frame_rate);
    matches.then_some(sidecar)
}

/// Fill what the container left unsaid from the camera's own report of the file: the recording's
/// bitrate when the container names none. Only a 360 recording asks the SDK — it reads the
/// camera's own files, and initialising it for every import would load its models for a file it
/// never reads, and its log would land on the process' stdout, where the CLI reads its JSON.
/// Without the SDK, or for a file the SDK does not read, the info stands as it is.
pub(crate) fn fill_from_camera(info: &mut MediaInfo, path: &Path) {
    if !insta360::is_360(&path.to_string_lossy()) {
        return;
    }
    if filmcraft_mediasdk::init(None).is_err() {
        return;
    }
    let Ok(mi) = filmcraft_mediasdk::media_file_info(&[path]) else { return };
    if mi.bitrate > 0
        && let Some(v) = info.video.as_mut()
        && v.bitrate.is_none()
    {
        v.bitrate = u64::try_from(mi.bitrate).ok();
    }
}

/// The recording's gyro track: the IMU stream the MetaDataSDK parses, integrated into the media
/// crate's decimated [`GyroTrack`](filmcraft_media::gyro::GyroTrack), the video's first frame
/// offset into it. None for a file that is not a 360 recording, a build without the SDK, or a
/// recording whose stream is empty — stabilization then has no motion to read, and the clip
/// stands as the camera shot it.
pub(crate) fn fill_gyro(path: &Path) -> Option<filmcraft_media::gyro::GyroTrack> {
    if !insta360::is_360(&path.to_string_lossy()) {
        return None;
    }
    let meta = filmcraft_metadatasdk::parse(path).ok()?;
    let samples: Vec<filmcraft_media::gyro::GyroSampleIn> = meta.gyro.iter().map(|s| (s.timestamp_us, s.acceleration, s.rotation)).collect();
    let track = filmcraft_media::gyro::GyroTrack::integrate(&samples, meta.first_timestamp_us);
    (!track.is_empty()).then_some(track)
}

/// The media-level view a 360 recording's import seeds: the camera the metadata names
/// calibrating its lenses ([`insta360::model_max_angle`], the generic constant for a model the
/// per-model table does not carry) over the default Flat view — the recording's own lens
/// calibration as its picture's, so a clip without its own view reprojects through it (the
/// renderer's media fallback, `view_of`) and a clip that grows one inherits it ([`media_calib`]).
/// None for a file that is not a 360 recording or that the MetaDataSDK does
/// not read: such a file seeds no view, and stands as the raw fused picture it is.
pub(crate) fn recording_view(path: &Path) -> Option<insta360::Insta360View> {
    if !insta360::is_360(&path.to_string_lossy()) {
        return None;
    }
    let meta = filmcraft_metadatasdk::parse(path).ok()?;
    let angle = insta360::model_max_angle(&meta.camera_type);
    Some(insta360::Insta360View { pose: insta360::ViewPose { max_angle_deg: angle, ..Default::default() } })
}

/// A 360 clip whose recording has no gyro track — a project saved before the track existed —
/// gets one filled lazily, in its own undo step: the clip's file is resolved and its IMU stream
/// integrated into the item ([`fill_gyro`]). A clip whose source is not a file, or whose file
/// has no track, stands without one; the track rides the media, not the sequence, so the fill
/// is a separate edit from the command's own.
pub(crate) fn ensure_gyro(s: &mut Session, c: ClipId) -> Result<()> {
    let (media_id, path) = {
        let Some((_, it)) = s.active_sequence().and_then(|q| q.find_item(c)) else { return Ok(()) };
        let Some((media_id, media, _)) = s.project.resolve_media(it.item) else { return Ok(()) };
        match &media.media {
            MediaRef::File { path } if media.interpret.gyro.is_none() => (media_id, path.clone()),
            _ => return Ok(()),
        }
    };
    let Some(track) = fill_gyro(Path::new(&path)) else { return Ok(()) };
    s.edit("360 Gyro Track", |p, _| {
        if let Some(m) = p.item_mut(media_id).and_then(|i| i.as_media_mut()) {
            m.interpret.gyro = Some(track);
        }
        Ok(())
    })?;
    Ok(())
}

/// The bake request a clip's interpretation asks for: the inputs and the output are the job's
/// own, the interpretation carries the stabilization — FlowState and Direction Lock as they
/// stand, the SDK's DirectionLock implying FlowState on its own — and the clip's bake settings
/// ([`BakeSettings`](filmcraft_project::BakeSettings): the Color suite and its switches, the
/// accessory) carry over as they stand, a slider left at neutral (0) riding as the SDK's own
/// default. The settings no command writes yet follow the probe's conventions (CUDA on,
/// everything else at the SDK's defaults).
pub fn bake_request(
    inputs: Vec<std::path::PathBuf>,
    output: std::path::PathBuf,
    stitch_type: filmcraft_mediasdk::StitchType,
    v: &Insta360Interpret,
) -> filmcraft_mediasdk::StitchRequest {
    let b = &v.bake;
    // a slider at neutral is the SDK's own default, so it rides as None
    let slider = |x: i32| if x == 0 { None } else { Some(x) };
    filmcraft_mediasdk::StitchRequest {
        inputs,
        output,
        stitch_type,
        output_size: None,
        bitrate: None,
        flowstate: v.flowstate,
        directionlock: v.direction_lock,
        denoise: false,
        cuda: true,
        h265: false,
        ten_bit: false,
        stitch_fusion: false,
        color: filmcraft_mediasdk::ColorSuite {
            exposure: slider(b.exposure),
            highlights: slider(b.highlights),
            shadows: slider(b.shadows),
            contrast: slider(b.contrast),
            brightness: slider(b.brightness),
            blackpoint: slider(b.blackpoint),
            saturation: slider(b.saturation),
            vibrance: slider(b.vibrance),
            warmth: slider(b.warmth),
            tint: slider(b.tint),
            definition: slider(b.definition),
        },
        color_plus: b.color_plus.then_some((true, b.color_plus_strength)),
        deflicker: b.deflicker,
        defringe: b.defringe,
        accessory: filmcraft_mediasdk::CameraAccessoryType::from_raw(b.accessory),
    }
}

/// The project's stitch type as the SDK's: the two enums mirror each other, and `impl From`
/// between two foreign crates is the orphan rule's, so the mapping is a function.
pub(crate) fn sdk_stitch_type(t: StitchType) -> filmcraft_mediasdk::StitchType {
    match t {
        StitchType::Template => filmcraft_mediasdk::StitchType::Template,
        StitchType::OptFlow => filmcraft_mediasdk::StitchType::OptFlow,
        StitchType::DynamicStitch => filmcraft_mediasdk::StitchType::DynamicStitch,
        StitchType::AiStitch => filmcraft_mediasdk::StitchType::AiStitch,
    }
}

/// A dual-fisheye recording's fused picture is twice as wide as either lens: the item's video
/// reports the fused layout — what its source ([`wrap_pair`]) hands out — so sizes, placement and
/// the proxies' aspect all follow it. Without the sibling file on disk, or for a recording that
/// is not a dual-fisheye one, the info stands as the lens wrote it.
pub(crate) fn fused_size(info: &mut MediaInfo, path: &Path) {
    let paired = insta360::lens_pair(path).is_some_and(|p| p.is_file());
    if paired && let Some(v) = info.video.as_mut() {
        v.width *= 2;
    }
}

/// The 360 recording `src` (the file `path` names) wrapped with the camera's second lens of it,
/// when that sibling file is on disk and opens: one fused source, the front lens first — the
/// layout [`insta360::fused_uv`] samples — or `src` unchanged when there is no pair to fuse.
/// The item's info ([`fused_size`]) reports the same fused picture.
pub(crate) fn wrap_pair(pool: &MediaPool, src: SharedSource, path: &str, services: &dyn Services) -> SharedSource {
    let Some(sibling) = insta360::lens_pair(Path::new(path)).filter(|p| p.is_file()) else { return src };
    let sibling = sibling.to_string_lossy().into_owned();
    let Ok(other) = pool.open_file(&sibling, services) else { return src };
    let (front, rear) = if insta360::is_front(path) { (src, other) } else { (other, src) };
    let mut info = front.info().clone();
    if let Some(v) = info.video.as_mut() {
        v.width *= 2;
    }
    Arc::new(PairSource { front, rear, info })
}

/// A dual-fisheye recording and the camera's second lens of it, handed out as one fused picture:
/// the two lenses side by side, the front lens where [`insta360::fused_uv`]'s front circle is.
/// The info is the fused one — the front lens' own, twice the width — and everything that is not
/// the picture, the sound above all, is the front lens's.
pub(crate) struct PairSource {
    front: SharedSource,
    rear: SharedSource,
    info: MediaInfo,
}

impl MediaSource for PairSource {
    fn info(&self) -> &MediaInfo {
        &self.info
    }
    fn video_frame(&self, req: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
        let front = self.front.video_frame(req)?;
        let rear = self.rear.video_frame(req)?;
        Ok(match fuse(&front, &rear) {
            Some(fused) => Arc::new(fused),
            None => front,
        })
    }
    /// Both lenses unturned, so a container's display rotation folds into one frame: the front
    /// lens' own turns are the pair's.
    fn video_frame_unturned(&self, req: FrameRequest) -> filmcraft_media::Result<(Arc<VideoFrame>, u8)> {
        let (front, turns) = self.front.video_frame_unturned(req)?;
        let (rear, _) = self.rear.video_frame_unturned(req)?;
        Ok(match fuse(&front, &rear) {
            Some(fused) => (Arc::new(fused), turns),
            None => (front, turns),
        })
    }
    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
        self.front.audio(start, frames, sample_rate)
    }
    fn audio_info(&self) -> Option<&AudioStreamInfo> {
        self.front.audio_info()
    }
    fn audio_stream(&self, stream: usize, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
        self.front.audio_stream(stream, start, frames, sample_rate)
    }
    fn is_offline_slate(&self) -> bool {
        self.front.is_offline_slate()
    }
    fn still_orientation(&self) -> image::metadata::Orientation {
        self.front.still_orientation()
    }
    fn raw_info(&self) -> Option<filmcraft_media::raw::RawInfo> {
        self.front.raw_info()
    }
    fn with_raw_settings(&self, settings: &filmcraft_media::raw::RawSettings) -> Option<SharedSource> {
        // the front lens develops; the rear one stands as it is
        let front = self.front.with_raw_settings(settings)?;
        Some(Arc::new(Self { front, rear: self.rear.clone(), info: self.info.clone() }))
    }
    fn reel(&self) -> Option<String> {
        self.front.reel()
    }
}

/// The two lenses of one frame side by side, the camera's own fused layout: the front lens where
/// the warp's front circle is. `None` when the two do not agree — a different size, a different
/// pixel kind — and the front lens alone then stands in.
fn fuse(front: &VideoFrame, rear: &VideoFrame) -> Option<VideoFrame> {
    if (front.width, front.height) != (rear.width, rear.height) {
        return None;
    }
    let af = front.cpu_pixels().ok()?;
    let bf = rear.cpu_pixels().ok()?;
    let (w, h) = (front.width as usize, front.height as usize);
    let chroma_size = |chroma: &filmcraft_frame::Chroma| (w.div_ceil(1 << chroma.shifts().0), h.div_ceil(1 << chroma.shifts().1));
    let data = match (&af.data, &bf.data) {
        (PixelData::Rgba8(a), PixelData::Rgba8(b)) => PixelData::Rgba8(Arc::new(side_by_side(a, b, w * 4, h))),
        (PixelData::RgbaF32(a), PixelData::RgbaF32(b)) => PixelData::RgbaF32(Arc::new(side_by_side(a, b, w * 4, h))),
        (PixelData::Yuv8 { planes: pa, chroma: ca, alpha: aa }, PixelData::Yuv8 { planes: pb, chroma: cb, alpha: ab }) if ca == cb => {
            let (cw, ch) = chroma_size(ca);
            let alpha = |a: &Option<Arc<Vec<u8>>>, b: &Option<Arc<Vec<u8>>>| match (a.as_ref(), b.as_ref()) {
                (Some(x), Some(y)) => Some(Arc::new(side_by_side(x, y, w, h))),
                _ => None,
            };
            PixelData::Yuv8 {
                planes: [
                    Arc::new(side_by_side(&pa[0], &pb[0], w, h)),
                    Arc::new(side_by_side(&pa[1], &pb[1], cw, ch)),
                    Arc::new(side_by_side(&pa[2], &pb[2], cw, ch)),
                ],
                chroma: *ca,
                alpha: alpha(aa, ab),
            }
        }
        (PixelData::Yuv16 { planes: pa, chroma: ca, bits, alpha: aa }, PixelData::Yuv16 { planes: pb, chroma: cb, alpha: ab, .. }) if ca == cb => {
            let (cw, ch) = chroma_size(ca);
            let alpha = |a: &Option<Arc<Vec<u16>>>, b: &Option<Arc<Vec<u16>>>| match (a.as_ref(), b.as_ref()) {
                (Some(x), Some(y)) => Some(Arc::new(side_by_side(x, y, w, h))),
                _ => None,
            };
            PixelData::Yuv16 {
                planes: [
                    Arc::new(side_by_side(&pa[0], &pb[0], w, h)),
                    Arc::new(side_by_side(&pa[1], &pb[1], cw, ch)),
                    Arc::new(side_by_side(&pa[2], &pb[2], cw, ch)),
                ],
                chroma: *ca,
                bits: *bits,
                alpha: alpha(aa, ab),
            }
        }
        _ => return None,
    };
    Some(VideoFrame { width: front.width * 2, height: front.height, data, color: front.color, par: front.par, pts: front.pts })
}

/// `a` beside `b`: every row of a followed by the same row of b, each plane `w`×`h` samples.
fn side_by_side<T: Copy + Default>(a: &[T], b: &[T], w: usize, h: usize) -> Vec<T> {
    let mut out = vec![T::default(); 2 * w * h];
    for y in 0..h {
        out[y * 2 * w..y * 2 * w + w].copy_from_slice(&a[y * w..(y + 1) * w]);
        out[y * 2 * w + w..(y + 1) * 2 * w].copy_from_slice(&b[y * w..(y + 1) * w]);
    }
    out
}

// ---------- the 360 view commands ----------

type Run = fn(&mut Session, &Value) -> Result<Value>;
type Enabled = fn(&Session) -> std::result::Result<(), String>;

pub(crate) fn spec(id: &'static str, label: &'static str, menu: &'static [&'static str], params: &'static str, enabled: Enabled, run: Run) -> CommandSpec {
    CommandSpec { id, label, menu, shortcut: None, params, enabled, run, journal: true, named: crate::commands::NamedKeys::NONE }
}
fn query(id: &'static str, label: &'static str, params: &'static str, run: Run) -> CommandSpec {
    CommandSpec { id, label, menu: &[], shortcut: None, params, enabled: crate::commands::always, run, journal: false, named: crate::commands::NamedKeys::NONE }
}

/// One row of the preset chips: the angles a preset sets — the fields it leaves `None` it leaves
/// as they are — plus the view mode, the Horizon Lock and the lens calibration it may carry.
pub struct ViewPreset {
    pub name: &'static str,
    pub mode: Option<insta360::ViewMode>,
    pub yaw: Option<f32>,
    pub pitch: Option<f32>,
    pub fov: Option<f32>,
    pub horizon: Option<HorizonLock>,
    pub calib: Option<f32>,
}

/// The view presets of the Reframe panel and the monitor's 360 row, Insta360 Studio's own
/// numbers: the view presets aim the camera, the width presets change only the field of view,
/// the Horizon Lock presets only the lock, Natural View narrows the field with the lens' own
/// calibration, and the planet presets switch the view mode to the sphere wrapped onto a disc.
/// The single source for the UI, [`find_preset`] and the tests.
pub const PRESET_TABLE: &[ViewPreset] = &[
    ViewPreset { name: "Front", mode: None, yaw: Some(0.0), pitch: Some(0.0), fov: Some(90.0), horizon: None, calib: None },
    ViewPreset { name: "Back", mode: None, yaw: Some(180.0), pitch: Some(0.0), fov: Some(90.0), horizon: None, calib: None },
    ViewPreset { name: "Left", mode: None, yaw: Some(-90.0), pitch: Some(0.0), fov: Some(90.0), horizon: None, calib: None },
    ViewPreset { name: "Right", mode: None, yaw: Some(90.0), pitch: Some(0.0), fov: Some(90.0), horizon: None, calib: None },
    ViewPreset { name: "Top", mode: None, yaw: Some(0.0), pitch: Some(89.0), fov: Some(90.0), horizon: None, calib: None },
    ViewPreset { name: "FPV", mode: None, yaw: Some(0.0), pitch: Some(-10.0), fov: Some(100.0), horizon: None, calib: None },
    ViewPreset { name: "Wide", mode: None, yaw: None, pitch: None, fov: Some(75.0), horizon: None, calib: None },
    ViewPreset { name: "Narrow", mode: None, yaw: None, pitch: None, fov: Some(45.0), horizon: None, calib: None },
    ViewPreset { name: "UltraWide", mode: None, yaw: None, pitch: None, fov: Some(110.0), horizon: None, calib: None },
    ViewPreset { name: "UltraWide+", mode: None, yaw: None, pitch: None, fov: Some(130.0), horizon: None, calib: None },
    ViewPreset { name: "MaxView", mode: None, yaw: None, pitch: None, fov: Some(150.0), horizon: None, calib: None },
    ViewPreset { name: "Horizon Lock 360", mode: None, yaw: None, pitch: None, fov: None, horizon: Some(HorizonLock::Lock360), calib: None },
    ViewPreset { name: "Horizon Lock 45", mode: None, yaw: None, pitch: None, fov: None, horizon: Some(HorizonLock::Lock45), calib: None },
    ViewPreset { name: "Natural View", mode: None, yaw: Some(0.0), pitch: Some(0.0), fov: Some(75.0), horizon: None, calib: Some(103.0) },
    ViewPreset {
        name: "Tiny Planet",
        mode: Some(insta360::ViewMode::TinyPlanet),
        yaw: Some(0.0),
        pitch: Some(0.0),
        fov: Some(90.0),
        horizon: None,
        calib: None,
    },
    ViewPreset {
        name: "Crystal Ball",
        mode: Some(insta360::ViewMode::CrystalBall),
        yaw: Some(0.0),
        pitch: Some(0.0),
        fov: Some(90.0),
        horizon: None,
        calib: None,
    },
];

/// The preset named `name`, by any casing.
pub fn find_preset(name: &str) -> Option<&'static ViewPreset> {
    PRESET_TABLE.iter().find(|p| p.name.eq_ignore_ascii_case(name))
}

/// One row of the bake's Accessory picker: the UI label (a translation key, drawn under the
/// "360" context) and the raw `CameraAccessoryType` value the setting stores.
pub struct AccessoryEntry {
    pub name: &'static str,
    pub raw: i32,
}

/// The camera accessories the bake's Accessory picker offers — the SDK's own
/// `CameraAccessoryType` values, in the SDK's order, auto-detect and the bare camera first.
/// The recording's accessory bends the stitch through its glass (a dive case refracts, an ND
/// filter darkens), so the bake asks for it the way Studio's export does. The single source
/// for the UI and the tests; every raw value round-trips through the SDK's enum (the test
/// below pins it, so a renamed variant cannot silently drift from the SDK).
pub const ACCESSORY_TABLE: &[AccessoryEntry] = &[
    AccessoryEntry { name: "Auto Detect", raw: -1 },
    AccessoryEntry { name: "No Accessory", raw: 0 },
    AccessoryEntry { name: "Waterproof Case", raw: 1 },
    AccessoryEntry { name: "ONE R Lens Guard", raw: 2 },
    AccessoryEntry { name: "ONE R Lens Guard Pro", raw: 3 },
    AccessoryEntry { name: "ONE X2 Lens Guard", raw: 4 },
    AccessoryEntry { name: "ONE X2 Lens Guard Pro", raw: 5 },
    AccessoryEntry { name: "283° Panoramic Lens Guard Pro", raw: 6 },
    AccessoryEntry { name: "Dive Case (Air)", raw: 7 },
    AccessoryEntry { name: "Dive Case (Water)", raw: 8 },
    AccessoryEntry { name: "Invisible Dive Case (Air)", raw: 9 },
    AccessoryEntry { name: "Invisible Dive Case (Water)", raw: 10 },
    AccessoryEntry { name: "Lens Guard A", raw: 11 },
    AccessoryEntry { name: "Lens Guard S", raw: 12 },
    AccessoryEntry { name: "Lens Guard A/S", raw: 13 },
    AccessoryEntry { name: "ONE X5 ND16", raw: 14 },
    AccessoryEntry { name: "ONE X5 ND32", raw: 15 },
    AccessoryEntry { name: "ONE X5 ND64", raw: 16 },
    AccessoryEntry { name: "ONE R 283° Lens Guard Pro", raw: 17 },
    AccessoryEntry { name: "FPV Lens Guard", raw: 18 },
    AccessoryEntry { name: "X4 AIR Dive Case (Air)", raw: 19 },
    AccessoryEntry { name: "X4 AIR Dive Case (Water)", raw: 20 },
    AccessoryEntry { name: "X4 AIR ND Filter", raw: 21 },
    AccessoryEntry { name: "Undetermined", raw: 100 },
];

/// A clip's source is an Insta360 recording: its media reports a view, or the file is one of
/// the camera's `.insv` recordings.
fn is_360_item(s: &Session, item: ItemId) -> bool {
    s.project
        .resolve_media(item)
        .is_some_and(|(_, media, _)| media.interpret.insta360.is_some() || matches!(&media.media, MediaRef::File { path } if insta360::is_360(path)))
}

/// The clip a 360 command addresses: `clip` when named and on the active sequence, else the
/// first selected 360 clip, else the first selected clip (the commands then say what a clip
/// that is not a 360 one takes).
pub(crate) fn clip_target(s: &Session, p: &Value) -> Option<ClipId> {
    if let Some(c) = clip_p(p, "clip") {
        return s.active_sequence().and_then(|q| q.find_item(c).map(|_| c));
    }
    let q = s.active_sequence()?;
    let mut fallback = None;
    for c in &s.state.selection {
        if let Some((_, it)) = q.find_item(*c) {
            if is_360_item(s, it.item) {
                return Some(*c);
            }
            fallback.get_or_insert(*c);
        }
    }
    fallback
}

pub(crate) fn has_360(s: &Session) -> std::result::Result<(), String> {
    has_seq(s)?;
    let q = s.active_sequence().ok_or("no sequence is open")?;
    let any = s.state.selection.iter().any(|c| q.find_item(*c).is_some_and(|(_, it)| is_360_item(s, it.item)));
    if any { Ok(()) } else { Err("select a 360 clip in the timeline".into()) }
}

/// The clip-relative time a write or a read lands at: `time`/`frame`/`seconds`/`timecode`
/// when the caller names one, else the playhead pinned to the clip — as `effects.setParam`
/// pins its keyframes. Clip time is `0` at the clip's first frame, as [`Insta360Interpret`]'s.
fn clip_time(at: Option<Tick>, ph: Tick, it: &TrackItem) -> Tick {
    let at = at.unwrap_or_else(|| ph.clamp(it.start, (it.end() - Tick(1)).max(it.start)));
    (at - it.start).max(Tick::ZERO)
}

/// Write a view angle at clip time `t`: the static value while nothing is keyed, a keyframe
/// once the parameter is animated (`keyframe`), as `effects.setParam` writes its parameters.
fn set_keyed(p: &mut Param, t: Tick, keyframe: bool, value: f64) {
    let v = ParamValue::Float(value);
    if keyframe {
        p.put_keyframe(t, v);
    } else {
        p.set_at(t, v);
    }
}

/// A 360 view's keyframes copied from one clip time: the four view angles' keys there, each
/// `None` when that angle had no key at the copied time. The session holds it (it survives
/// undo, as the selection does) so Paste can put the keys down at the playhead.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct KeyframeClipboard {
    pub yaw: Option<Keyframe>,
    pub pitch: Option<Keyframe>,
    pub roll: Option<Keyframe>,
    pub fov: Option<Keyframe>,
}

impl KeyframeClipboard {
    /// Whether any angle's key was copied — what gates the Paste button.
    pub fn is_empty(&self) -> bool {
        self.yaw.is_none() && self.pitch.is_none() && self.roll.is_none() && self.fov.is_none()
    }
}

pub(crate) fn commands() -> Vec<CommandSpec> {
    vec![
        spec(
            "clip.360View",
            "360 View…",
            &["Clip", "360 Video"],
            r#"{"clip":id?,"mode":"flat"|"equirect"|"tinyPlanet"|"crystalBall"?,"yaw":num?,"pitch":num?,"roll":num?,"fov":num?,"time":ticks|frame|seconds|timecode? (clip time, default the playhead pinned to the clip),"keyframe":bool? (true: write a keyframe and animate),"merge":bool|key?,"begin":bool?}"#,
            has_360,
            clip_360_view,
        ),
        spec(
            "clip.360Preset",
            "360 View Preset",
            &["Clip", "360 Video"],
            r#"{"clip":id?,"preset":str (one of the PRESET_TABLE names, any casing)}"#,
            has_360,
            clip_360_preset,
        ),
        spec(
            "clip.360Reorient",
            "360 Reorient…",
            &["Clip", "360 Video"],
            r#"{"clip":id?,"yaw":num?,"pitch":num?,"roll":num?} (a base rotation added under the keyed angles; keyframes never overwrite it)"#,
            has_360,
            clip_360_reorient,
        ),
        spec(
            "clip.360Reset",
            "360 Reset",
            &["Clip", "360 Video"],
            r#"{"clip":id?,"what":"all"|"view"|"reorient"? (default all: the view and the reorient; the output size, the calibration and the stabilization flags stay)}"#,
            has_360,
            clip_360_reset,
        ),
        spec(
            "clip.360Output",
            "360 Output Size…",
            &["Clip", "360 Video"],
            r#"{"clip":id?,"width":int,"height":int (the Flat view's output in pixels; 0 in either half follows the fused frame's),"merge":bool|key?,"begin":bool?}"#,
            has_360,
            clip_360_output,
        ),
        spec("clip.360HorizonLock", "360 Horizon Lock", &["Clip", "360 Video"], r#"{"clip":id?,"mode":"off"|"lock360"|"lock45"}"#, has_360, clip_360_horizon),
        spec(
            "clip.360Stabilization",
            "360 Stabilization…",
            &["Clip", "360 Video"],
            r#"{"clip":id?,"flowstate":bool?,"mode":"standard"|"advanced"|"fpv"|"tiltRecovery"|"jitter"?,"directionLock":bool? (true implies FlowState)}"#,
            has_360,
            clip_360_stabilization,
        ),
        spec(
            "clip.360BakeSettings",
            "360 Bake Settings…",
            &["Clip", "360 Video"],
            r#"{"clip":id?,"stitchType":"template"|"optFlow"|"dynamicStitch"|"aiStitch"?,"exposure":int?,…,"definition":int? (the Color suite's sliders, [-100, 100], Definition [0, 100]),"colorPlus":bool?,"colorPlusStrength":num? (clamped to [0, 2]),"deflicker":bool?,"defringe":bool?,"accessory":int? (a CameraAccessoryType raw value; unknown ones become auto-detect),"merge":bool|key?,"begin":bool?} (each key writes its own bake setting)"#,
            has_360,
            clip_360_bake_settings,
        ),
        spec(
            "clip.360Distortion",
            "360 Distortion…",
            &["Clip", "360 Video"],
            r#"{"clip":id?,"maxAngleDeg":num,"merge":bool|key?,"begin":bool?} (the lens calibration's equidistant half-angle, clamped to 50–120°)"#,
            has_360,
            clip_360_distortion,
        ),
        spec(
            "clip.360KeyframeAdd",
            "360 Add Keyframe",
            &["Clip", "360 Video"],
            r#"{"clip":id?,"time":ticks|frame|seconds|timecode? (clip time, default the playhead pinned to the clip)}"#,
            has_360,
            clip_360_keyframe_add,
        ),
        spec(
            "clip.360KeyframeRemove",
            "360 Remove Keyframe",
            &["Clip", "360 Video"],
            r#"{"clip":id?,"time":ticks|frame|seconds|timecode?}"#,
            has_360,
            clip_360_keyframe_remove,
        ),
        spec("clip.360KeyframePrev", "360 Previous Keyframe", &["Clip", "360 Video"], r#"{"clip":id?}"#, has_360, clip_360_keyframe_prev),
        spec("clip.360KeyframeNext", "360 Next Keyframe", &["Clip", "360 Video"], r#"{"clip":id?}"#, has_360, clip_360_keyframe_next),
        spec(
            "clip.360KeyframeClear",
            "360 Clear Keyframes",
            &["Clip", "360 Video"],
            r#"{"clip":id?} (clears every view angle's keyframes; the static view stays what it was)"#,
            has_360,
            clip_360_keyframe_clear,
        ),
        spec(
            "clip.360ApplyWhole",
            "360 Apply View to Whole Clip",
            &["Clip", "360 Video"],
            r#"{"clip":id?,"time":ticks|frame|seconds|timecode? (clip time, default the playhead pinned to the clip)} (the view at that time becomes the clip's static one, keys cleared)"#,
            has_360,
            clip_360_apply_whole,
        ),
        spec(
            "clip.360KeyframeCopy",
            "360 Copy Keyframe",
            &["Clip", "360 Video"],
            r#"{"clip":id?,"time":ticks|frame|seconds|timecode? (a time with no key of the view is refused)}"#,
            has_360,
            clip_360_keyframe_copy,
        ),
        spec(
            "clip.360KeyframePaste",
            "360 Paste Keyframe",
            &["Clip", "360 Video"],
            r#"{"clip":id?,"time":ticks|frame|seconds|timecode? (puts the copied keys at that clip time)}"#,
            has_360,
            clip_360_keyframe_paste,
        ),
        spec(
            "clip.360KeyframeMove",
            "360 Move Keyframe",
            &["Clip", "360 Video"],
            r#"{"clip":id?,"time":ticks|frame|seconds|timecode? (the keyed clip time, default the playhead pinned to the clip),"delta":ticks (how far the keys at that time move; one landing before the clip's first frame sits on it)}"#,
            has_360,
            clip_360_keyframe_move,
        ),
        query(
            "clip.360Info",
            "360 Info",
            r#"{"clip":id?,"time":ticks|frame|seconds|timecode? (clip time, default the playhead pinned to the clip)}"#,
            clip_360_info,
        ),
    ]
}

fn clip_360_view(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "clip.360View";
    let c = clip_target(s, p).ok_or_else(|| bad(CMD, "need a 360 clip"))?;
    let mode = match str_p(p, "mode") {
        None | Some("") => None,
        Some("flat") | Some("360") => Some(insta360::ViewMode::Flat),
        Some("equirect") | Some("equirectangular") => Some(insta360::ViewMode::Equirect),
        Some("tinyPlanet") | Some("tinyplanet") | Some("asteroid") => Some(insta360::ViewMode::TinyPlanet),
        Some("crystalBall") | Some("crystalball") => Some(insta360::ViewMode::CrystalBall),
        Some(m) => return Err(bad(CMD, format!("mode must be \"flat\", \"equirect\", \"tinyPlanet\" or \"crystalBall\", got `{m}`"))),
    };
    if mode.is_none() && f64_p(p, "yaw").is_none() && f64_p(p, "pitch").is_none() && f64_p(p, "roll").is_none() && f64_p(p, "fov").is_none() {
        return Err(bad(CMD, "need `mode`, `yaw`, `pitch`, `roll` or `fov`"));
    }
    let keyframe = bool_p(p, "keyframe").unwrap_or(false);
    let merge = merge_key_p(p, || format!("360View:{}", c.0));
    if bool_p(p, "begin").unwrap_or(false) {
        s.history.merge_key = None;
    }
    let at = time_p(s, p, "");
    let ph = s.playhead();
    edit_view(s, CMD, merge.as_deref(), c, at, ph, |v, t| {
        if let Some(mode) = mode {
            v.mode = mode;
        }
        if let Some(y) = f64_p(p, "yaw") {
            set_keyed(&mut v.yaw, t, keyframe, y);
        }
        if let Some(x) = f64_p(p, "pitch") {
            set_keyed(&mut v.pitch, t, keyframe, x.clamp(-f64::from(PITCH_LIMIT), f64::from(PITCH_LIMIT)));
        }
        if let Some(r) = f64_p(p, "roll") {
            set_keyed(&mut v.roll, t, keyframe, r);
        }
        if let Some(f) = f64_p(p, "fov") {
            set_keyed(&mut v.fov, t, keyframe, f.clamp(f64::from(FOV_MIN), f64::from(FOV_MAX)));
        }
        Ok(())
    })?;
    Ok(read360(s, c, p))
}

fn clip_360_preset(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "clip.360Preset";
    let name = str_p(p, "preset").ok_or_else(|| bad(CMD, "need `preset`"))?;
    let preset = find_preset(name).ok_or_else(|| {
        let names: Vec<&str> = PRESET_TABLE.iter().map(|p| p.name).collect();
        bad(CMD, format!("unknown preset `{name}`; the presets are {names:?}"))
    })?;
    let c = clip_target(s, p).ok_or_else(|| bad(CMD, "need a 360 clip"))?;
    let merge = merge_key_p(p, || format!("360View:{}", c.0));
    if bool_p(p, "begin").unwrap_or(false) {
        s.history.merge_key = None;
    }
    let at = time_p(s, p, "");
    let ph = s.playhead();
    let keyframe = bool_p(p, "keyframe").unwrap_or(false);
    edit_view(s, CMD, merge.as_deref(), c, at, ph, |v, t| {
        if let Some(mode) = preset.mode {
            v.mode = mode;
        }
        if let Some(y) = preset.yaw {
            set_keyed(&mut v.yaw, t, keyframe, f64::from(y));
        }
        if let Some(x) = preset.pitch {
            set_keyed(&mut v.pitch, t, keyframe, f64::from(x).clamp(-f64::from(PITCH_LIMIT), f64::from(PITCH_LIMIT)));
        }
        if let Some(f) = preset.fov {
            set_keyed(&mut v.fov, t, keyframe, f64::from(f).clamp(f64::from(FOV_MIN), f64::from(FOV_MAX)));
        }
        if let Some(h) = preset.horizon {
            v.horizon_lock = h;
        }
        if let Some(cal) = preset.calib {
            v.calib_max_angle_deg = cal.clamp(insta360::MAX_ANGLE_DEG_MIN, insta360::MAX_ANGLE_DEG_MAX);
        }
        Ok(())
    })?;
    Ok(read360(s, c, p))
}

fn clip_360_reorient(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "clip.360Reorient";
    let c = clip_target(s, p).ok_or_else(|| bad(CMD, "need a 360 clip"))?;
    if f64_p(p, "yaw").is_none() && f64_p(p, "pitch").is_none() && f64_p(p, "roll").is_none() {
        return Err(bad(CMD, "need `yaw`, `pitch` or `roll`"));
    }
    let merge = merge_key_p(p, || format!("360Reorient:{}", c.0));
    if bool_p(p, "begin").unwrap_or(false) {
        s.history.merge_key = None;
    }
    let at = time_p(s, p, "");
    let ph = s.playhead();
    edit_view(s, CMD, merge.as_deref(), c, at, ph, |v, _| {
        if let Some(y) = f64_p(p, "yaw") {
            v.reorient_yaw = y as f32;
        }
        if let Some(x) = f64_p(p, "pitch") {
            v.reorient_pitch = x as f32;
        }
        if let Some(r) = f64_p(p, "roll") {
            v.reorient_roll = r as f32;
        }
        Ok(())
    })?;
    Ok(read360(s, c, p))
}

fn clip_360_reset(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "clip.360Reset";
    let c = clip_target(s, p).ok_or_else(|| bad(CMD, "need a 360 clip"))?;
    let (reset_view, reset_reorient) = match str_p(p, "what") {
        None | Some("") | Some("all") => (true, true),
        Some("view") => (true, false),
        Some("reorient") => (false, true),
        Some(w) => return Err(bad(CMD, format!("what must be \"all\", \"view\" or \"reorient\", got `{w}`"))),
    };
    let at = time_p(s, p, "");
    let ph = s.playhead();
    edit_view(s, CMD, None, c, at, ph, |v, _| {
        if reset_view {
            let d = Insta360Interpret::default();
            v.mode = d.mode;
            v.yaw = d.yaw;
            v.pitch = d.pitch;
            v.roll = d.roll;
            v.fov = d.fov;
            v.horizon_lock = d.horizon_lock;
        }
        if reset_reorient {
            v.reorient_yaw = 0.0;
            v.reorient_pitch = 0.0;
            v.reorient_roll = 0.0;
        }
        // the output size, the lens calibration and the stabilization flags ride on
        Ok(())
    })?;
    Ok(read360(s, c, p))
}

fn clip_360_output(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "clip.360Output";
    let c = clip_target(s, p).ok_or_else(|| bad(CMD, "need a 360 clip"))?;
    let w = checked_u32_p(p, "width", CMD)?.ok_or_else(|| bad(CMD, "need `width`"))?;
    let h = checked_u32_p(p, "height", CMD)?.ok_or_else(|| bad(CMD, "need `height`"))?;
    let merge = merge_key_p(p, || format!("360Output:{}", c.0));
    if bool_p(p, "begin").unwrap_or(false) {
        s.history.merge_key = None;
    }
    let at = time_p(s, p, "");
    let ph = s.playhead();
    edit_view(s, CMD, merge.as_deref(), c, at, ph, |v, _| {
        v.out_w = w;
        v.out_h = h;
        Ok(())
    })?;
    Ok(read360(s, c, p))
}

fn clip_360_horizon(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "clip.360HorizonLock";
    let c = clip_target(s, p).ok_or_else(|| bad(CMD, "need a 360 clip"))?;
    // the lock reads the recording's motion: a track-less item gets its gyro filled first
    ensure_gyro(s, c)?;
    let mode = match str_p(p, "mode") {
        Some("off") => HorizonLock::Off,
        Some("lock360") => HorizonLock::Lock360,
        Some("lock45") => HorizonLock::Lock45,
        Some(m) => return Err(bad(CMD, format!("mode must be \"off\", \"lock360\" or \"lock45\", got `{m}`"))),
        None => return Err(bad(CMD, "need `mode`")),
    };
    let at = time_p(s, p, "");
    let ph = s.playhead();
    edit_view(s, CMD, None, c, at, ph, |v, _| {
        v.horizon_lock = mode;
        Ok(())
    })?;
    Ok(read360(s, c, p))
}

fn parse_stab_mode(name: &str) -> Option<StabMode> {
    match name.trim().to_ascii_lowercase().as_str() {
        "standard" => Some(StabMode::Standard),
        "advanced" => Some(StabMode::Advanced),
        "fpv" => Some(StabMode::Fpv),
        "tiltrecovery" | "tilt_recovery" | "tilt-recovery" => Some(StabMode::TiltRecovery),
        "jitter" => Some(StabMode::Jitter),
        _ => None,
    }
}

fn clip_360_stabilization(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "clip.360Stabilization";
    let c = clip_target(s, p).ok_or_else(|| bad(CMD, "need a 360 clip"))?;
    let mode = match str_p(p, "mode") {
        None => None,
        Some(m) => Some(parse_stab_mode(m).ok_or_else(|| bad(CMD, format!("mode must be standard, advanced, fpv, tiltRecovery or jitter, got `{m}`")))?),
    };
    let flow = bool_p(p, "flowstate");
    let dir = bool_p(p, "directionLock");
    if mode.is_none() && flow.is_none() && dir.is_none() {
        return Err(bad(CMD, "need `flowstate`, `mode` or `directionLock`"));
    }
    // the stabilization reads the recording's motion: a track-less item gets its gyro filled
    ensure_gyro(s, c)?;
    let at = time_p(s, p, "");
    let ph = s.playhead();
    edit_view(s, CMD, None, c, at, ph, |v, _| {
        if let Some(m) = mode {
            v.stab_mode = m;
        }
        if let Some(f) = flow {
            v.flowstate = f;
            if !f {
                v.direction_lock = false;
            }
        }
        if dir == Some(true) {
            // Direction Lock holds a heading, so it rides FlowState
            v.flowstate = true;
            v.direction_lock = true;
        } else if dir == Some(false) {
            v.direction_lock = false;
        }
        Ok(())
    })?;
    Ok(read360(s, c, p))
}

/// One of the bake Color suite's sliders as the command takes it: the number clamped into the
/// suite's range, `None` when the parameter was not written — each key writes its own setting.
fn bake_slider(p: &Value, key: &str, lo: i32, hi: i32) -> Option<i32> {
    f64_p(p, key).map(|v| (v.round() as i32).clamp(lo, hi))
}

/// The clip's bake settings ([`BakeSettings`](filmcraft_project::BakeSettings)): what «Bake 360…»
/// writes through the SDK's stitcher — the stitch type, Studio's Color suite and its switches,
/// and the recording's accessory. Every key writes its own setting; a call without one refuses.
fn clip_360_bake_settings(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "clip.360BakeSettings";
    let c = clip_target(s, p).ok_or_else(|| bad(CMD, "need a 360 clip"))?;
    let stitch = match str_p(p, "stitchType") {
        None => None,
        Some(name) => {
            Some(StitchType::parse(name).ok_or_else(|| bad(CMD, format!("unknown stitch type `{name}` (template, optFlow, dynamicStitch, aiStitch)")))?)
        }
    };
    // the Color suite's eleven sliders: ten in [-100, 100], Definition in [0, 100]
    let (exposure, highlights, shadows, contrast, brightness, blackpoint, saturation, vibrance, warmth, tint, definition) = (
        bake_slider(p, "exposure", -100, 100),
        bake_slider(p, "highlights", -100, 100),
        bake_slider(p, "shadows", -100, 100),
        bake_slider(p, "contrast", -100, 100),
        bake_slider(p, "brightness", -100, 100),
        bake_slider(p, "blackpoint", -100, 100),
        bake_slider(p, "saturation", -100, 100),
        bake_slider(p, "vibrance", -100, 100),
        bake_slider(p, "warmth", -100, 100),
        bake_slider(p, "tint", -100, 100),
        bake_slider(p, "definition", 0, 100),
    );
    let color_plus = bool_p(p, "colorPlus");
    let strength = f64_p(p, "colorPlusStrength").map(|v| v.clamp(0.0, 2.0) as f32);
    let deflicker = bool_p(p, "deflicker");
    let defringe = bool_p(p, "defringe");
    // the accessory is a raw CameraAccessoryType value; an unknown one canonicalises to auto-detect
    let accessory = f64_p(p, "accessory").map(|v| filmcraft_mediasdk::CameraAccessoryType::from_raw(v.round() as i32).to_raw());
    let wrote = [
        stitch.is_some(),
        exposure.is_some(),
        highlights.is_some(),
        shadows.is_some(),
        contrast.is_some(),
        brightness.is_some(),
        blackpoint.is_some(),
        saturation.is_some(),
        vibrance.is_some(),
        warmth.is_some(),
        tint.is_some(),
        definition.is_some(),
        color_plus.is_some(),
        strength.is_some(),
        deflicker.is_some(),
        defringe.is_some(),
        accessory.is_some(),
    ];
    if wrote.iter().all(|w| !w) {
        return Err(bad(CMD, "need a bake setting to write (stitchType, a Color slider, colorPlus, deflicker, defringe or accessory)"));
    }
    let merge = merge_key_p(p, || format!("360Bake:{}", c.0));
    if bool_p(p, "begin").unwrap_or(false) {
        s.history.merge_key = None;
    }
    let at = time_p(s, p, "");
    let ph = s.playhead();
    edit_view(s, CMD, merge.as_deref(), c, at, ph, |v, _| {
        let b = &mut v.bake;
        if let Some(t) = stitch {
            b.stitch_type = t;
        }
        if let Some(x) = exposure {
            b.exposure = x;
        }
        if let Some(x) = highlights {
            b.highlights = x;
        }
        if let Some(x) = shadows {
            b.shadows = x;
        }
        if let Some(x) = contrast {
            b.contrast = x;
        }
        if let Some(x) = brightness {
            b.brightness = x;
        }
        if let Some(x) = blackpoint {
            b.blackpoint = x;
        }
        if let Some(x) = saturation {
            b.saturation = x;
        }
        if let Some(x) = vibrance {
            b.vibrance = x;
        }
        if let Some(x) = warmth {
            b.warmth = x;
        }
        if let Some(x) = tint {
            b.tint = x;
        }
        if let Some(x) = definition {
            b.definition = x;
        }
        if let Some(x) = color_plus {
            b.color_plus = x;
        }
        if let Some(x) = strength {
            b.color_plus_strength = x;
        }
        if let Some(x) = deflicker {
            b.deflicker = x;
        }
        if let Some(x) = defringe {
            b.defringe = x;
        }
        if let Some(x) = accessory {
            b.accessory = x;
        }
        Ok(())
    })?;
    Ok(read360(s, c, p))
}

fn clip_360_distortion(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "clip.360Distortion";
    let c = clip_target(s, p).ok_or_else(|| bad(CMD, "need a 360 clip"))?;
    let a = f64_p(p, "maxAngleDeg").ok_or_else(|| bad(CMD, "need `maxAngleDeg`"))?;
    let a = (a as f32).clamp(insta360::MAX_ANGLE_DEG_MIN, insta360::MAX_ANGLE_DEG_MAX);
    let merge = merge_key_p(p, || format!("360Distortion:{}", c.0));
    if bool_p(p, "begin").unwrap_or(false) {
        s.history.merge_key = None;
    }
    let at = time_p(s, p, "");
    let ph = s.playhead();
    edit_view(s, CMD, merge.as_deref(), c, at, ph, |v, _| {
        v.calib_max_angle_deg = a;
        Ok(())
    })?;
    Ok(read360(s, c, p))
}

/// The four view parameters a keyframe command works on together, as the stopwatch does.
fn view_params_mut(v: &mut Insta360Interpret) -> [&mut Param; 4] {
    [&mut v.yaw, &mut v.pitch, &mut v.roll, &mut v.fov]
}

fn clip_360_keyframe_add(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "clip.360KeyframeAdd";
    let c = clip_target(s, p).ok_or_else(|| bad(CMD, "need a 360 clip"))?;
    let at = time_p(s, p, "");
    let ph = s.playhead();
    let calib = s.active_sequence().and_then(|q| q.find_item(c)).and_then(|(_, it)| media_calib(s, it));
    s.edit_sequence_as(CMD, None, |q, _, _| {
        let (_, it) = q.find_item_mut(c).ok_or(filmcraft_edit::EditError::NoItem(c))?;
        let t = clip_time(at, ph, it);
        let v = it.insta360.get_or_insert_with(|| fresh_view(calib));
        for prm in view_params_mut(v) {
            prm.add_keyframe(t);
        }
        Ok(())
    })?;
    Ok(read360(s, c, p))
}

fn clip_360_keyframe_remove(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "clip.360KeyframeRemove";
    let c = clip_target(s, p).ok_or_else(|| bad(CMD, "need a 360 clip"))?;
    let at = time_p(s, p, "");
    let ph = s.playhead();
    s.edit_sequence_as(CMD, None, |q, _, _| {
        let (_, it) = q.find_item_mut(c).ok_or(filmcraft_edit::EditError::NoItem(c))?;
        let t = clip_time(at, ph, it);
        let Some(v) = it.insta360.as_mut() else { return Ok(()) };
        for prm in view_params_mut(v) {
            prm.remove_keyframe_at(t);
        }
        Ok(())
    })?;
    Ok(read360(s, c, p))
}

/// Walk the playhead to the previous / next keyframe of any view angle: the latest keyframe
/// before the playhead for `prev`, the earliest after it for `next`.
fn keyframe_navigate(s: &mut Session, p: &Value, prev: bool) -> Result<Value> {
    const CMD_PREV: &str = "clip.360KeyframePrev";
    const CMD_NEXT: &str = "clip.360KeyframeNext";
    let c = clip_target(s, p).ok_or_else(|| bad(if prev { CMD_PREV } else { CMD_NEXT }, "need a 360 clip"))?;
    let target = {
        let q = s.active_sequence().ok_or_else(|| bad(if prev { CMD_PREV } else { CMD_NEXT }, "no sequence is open"))?;
        let (_, it) = q.find_item(c).ok_or(filmcraft_edit::EditError::NoItem(c))?;
        let now = clip_time(None, s.playhead(), it);
        let mut best: Option<Tick> = None;
        if let Some(v) = &it.insta360 {
            for prm in [&v.yaw, &v.pitch, &v.roll, &v.fov] {
                let cand = if prev { prm.prev_keyframe(now) } else { prm.next_keyframe(now) };
                if let Some(k) = cand {
                    best = Some(match best {
                        Some(b) if prev => b.max(k),
                        Some(b) => b.min(k),
                        None => k,
                    });
                }
            }
        }
        best.map(|k| (it.start, k))
    };
    if let Some((start, k)) = target {
        s.set_playhead(start + k);
    }
    Ok(json!({ "clip": c.0, "playhead": s.playhead().0 }))
}

fn clip_360_keyframe_prev(s: &mut Session, p: &Value) -> Result<Value> {
    keyframe_navigate(s, p, true)
}

fn clip_360_keyframe_next(s: &mut Session, p: &Value) -> Result<Value> {
    keyframe_navigate(s, p, false)
}

/// Clear every view angle's keyframes (Studio's "Clear all keyframes"): the clip goes back to
/// its static view — the value it held before the keys, `Param::value` never having moved.
fn clip_360_keyframe_clear(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "clip.360KeyframeClear";
    let c = clip_target(s, p).ok_or_else(|| bad(CMD, "need a 360 clip"))?;
    let at = time_p(s, p, "");
    let ph = s.playhead();
    edit_view(s, CMD, None, c, at, ph, |v, _| {
        for prm in view_params_mut(v) {
            prm.keyframes.clear();
        }
        Ok(())
    })?;
    Ok(read360(s, c, p))
}

/// C5, the opposite of Clear: the view at `time` (the playhead by default) becomes the clip's
/// static view and every key goes — one still view for the whole clip.
fn clip_360_apply_whole(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "clip.360ApplyWhole";
    let c = clip_target(s, p).ok_or_else(|| bad(CMD, "need a 360 clip"))?;
    let at = time_p(s, p, "");
    let ph = s.playhead();
    edit_view(s, CMD, None, c, at, ph, |v, t| {
        for prm in view_params_mut(v) {
            prm.value = prm.value_at(t);
            prm.keyframes.clear();
        }
        Ok(())
    })?;
    Ok(read360(s, c, p))
}

/// C2, first half: the four view angles' keyframes at one clip time into the session's
/// clipboard (which survives undo, as the selection does). A time without a key of the view
/// is refused — there is nothing to paste.
fn clip_360_keyframe_copy(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "clip.360KeyframeCopy";
    let c = clip_target(s, p).ok_or_else(|| bad(CMD, "need a 360 clip"))?;
    let copied = {
        let q = s.active_sequence().ok_or_else(|| bad(CMD, "no sequence is open"))?;
        let (_, it) = q.find_item(c).ok_or(filmcraft_edit::EditError::NoItem(c))?;
        let t = clip_time(time_p(s, p, ""), s.playhead(), it);
        let grab = |prm: &Param| prm.keyframes.iter().find(|k| k.time == t).cloned();
        let v = it.insta360.as_ref();
        KeyframeClipboard {
            yaw: v.and_then(|v| grab(&v.yaw)),
            pitch: v.and_then(|v| grab(&v.pitch)),
            roll: v.and_then(|v| grab(&v.roll)),
            fov: v.and_then(|v| grab(&v.fov)),
        }
    };
    if copied.is_empty() {
        return Err(bad(CMD, "no view keyframe at this time"));
    }
    s.state.keyframe_clipboard = copied;
    Ok(read360(s, c, p))
}

/// C2, second half: the copied keys go down at `time` (the playhead by default) as one edit
/// step; each copied key carries its interpolation and influences, its time replaced. An angle
/// the copy left empty stays untouched.
fn clip_360_keyframe_paste(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "clip.360KeyframePaste";
    let c = clip_target(s, p).ok_or_else(|| bad(CMD, "need a 360 clip"))?;
    let cb = s.state.keyframe_clipboard.clone();
    if cb.is_empty() {
        return Err(bad(CMD, "copy a view keyframe first"));
    }
    let KeyframeClipboard { yaw, pitch, roll, fov } = cb;
    let at = time_p(s, p, "");
    let ph = s.playhead();
    edit_view(s, CMD, None, c, at, ph, |v, t| {
        for (prm, k) in view_params_mut(v).into_iter().zip([yaw, pitch, roll, fov]) {
            if let Some(mut k) = k {
                k.time = t;
                prm.put_key(k);
            }
        }
        Ok(())
    })?;
    Ok(read360(s, c, p))
}

/// C3's drag on the strip's diamonds: every view angle's key at clip time `time` (the playhead
/// by default) moves by `delta` ticks, one edit step. A key landing before the clip's first
/// frame sits on it; one landing on another key replaces it, as a paste does.
fn clip_360_keyframe_move(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "clip.360KeyframeMove";
    let c = clip_target(s, p).ok_or_else(|| bad(CMD, "need a 360 clip"))?;
    let delta = f64_p(p, "delta").ok_or_else(|| bad(CMD, "need `delta`"))?;
    let at = time_p(s, p, "");
    let ph = s.playhead();
    edit_view(s, CMD, None, c, at, ph, |v, t| {
        let to = Tick((t.0 + delta.round() as i64).max(0));
        for prm in view_params_mut(v) {
            if let Ok(i) = prm.keyframes.binary_search_by_key(&t, |k| k.time) {
                let mut k = prm.keyframes.remove(i);
                k.time = to;
                prm.put_key(k);
            }
        }
        Ok(())
    })?;
    Ok(read360(s, c, p))
}

fn clip_360_info(s: &mut Session, p: &Value) -> Result<Value> {
    let c = clip_target(s, p).ok_or_else(|| bad("clip.360Info", "need a 360 clip"))?;
    Ok(read360(s, c, p))
}

/// The lens calibration the clip's media carries: the per-model one the import seeded from the
/// camera ([`recording_view`]), `None` for media the import seeded no view for.
fn media_calib(s: &Session, it: &TrackItem) -> Option<f32> {
    s.project.resolve_media(it.item)?.1.interpret.insta360.as_ref().map(|v| v.pose.max_angle_deg)
}

/// A 360 clip's view as the commands create it: the default interpretation seeded with the
/// recording's own lens calibration when its media carries one — a clip that grows a view
/// starts from its camera's calibration, not the generic one. Resolved before the edit
/// ([`media_calib`]), whose closure has no Project to resolve the media inside.
fn fresh_view(calib: Option<f32>) -> Insta360Interpret {
    Insta360Interpret { calib_max_angle_deg: calib.unwrap_or(insta360::MAX_ANGLE_DEG), ..Default::default() }
}

/// One gesture's edit into a 360 clip's interpretation: `at`/`ph` resolve the clip time (as
/// `effects.setParam` pins its keyframes), the merge key shares the undo step with the gesture's
/// earlier writes. A view the edit creates inherits the recording's lens calibration
/// ([`fresh_view`]).
fn edit_view(
    s: &mut Session,
    label: &str,
    merge: Option<&str>,
    c: ClipId,
    at: Option<Tick>,
    ph: Tick,
    f: impl FnOnce(&mut Insta360Interpret, Tick) -> Result<()>,
) -> Result<()> {
    let calib = s.active_sequence().and_then(|q| q.find_item(c)).and_then(|(_, it)| media_calib(s, it));
    s.edit_sequence_as(label, merge, |q, _, _| {
        let (_, it) = q.find_item_mut(c).ok_or(filmcraft_edit::EditError::NoItem(c))?;
        let t = clip_time(at, ph, it);
        let v = it.insta360.get_or_insert_with(|| fresh_view(calib));
        f(v, t)
    })
}

fn mode_name(mode: insta360::ViewMode) -> &'static str {
    match mode {
        insta360::ViewMode::Flat => "flat",
        insta360::ViewMode::Equirect => "equirect",
        insta360::ViewMode::TinyPlanet => "tinyPlanet",
        insta360::ViewMode::CrystalBall => "crystalBall",
    }
}

fn stab_mode_name(mode: StabMode) -> &'static str {
    match mode {
        StabMode::Standard => "standard",
        StabMode::Advanced => "advanced",
        StabMode::Fpv => "fpv",
        StabMode::TiltRecovery => "tiltRecovery",
        StabMode::Jitter => "jitter",
    }
}

/// `clip.360Info`'s reading: the clip's interpretation at `time` when named, else the playhead
/// pinned to the clip. The angles are the parameters' own at that time — the reorient base
/// rides on top of them at render, never in the keys. The lens calibration is the clip's
/// effective one: its own view's, or the media's when the clip has none (the per-model
/// calibration the import seeded, [`recording_view`]) — what the warp calibrates through either
/// way.
fn read360(s: &Session, c: ClipId, p: &Value) -> Value {
    let Some((_, it)) = s.active_sequence().and_then(|q| q.find_item(c)) else {
        return json!({ "clip": c.0 });
    };
    let t = clip_time(time_p(s, p, ""), s.playhead(), it);
    let default = Insta360Interpret::default();
    let v = it.insta360.as_ref().unwrap_or(&default);
    let calib = it.insta360.as_ref().map(|v| v.calib_max_angle_deg).or_else(|| media_calib(s, it)).unwrap_or(insta360::MAX_ANGLE_DEG);
    json!({
        "clip": c.0,
        "time": t.0,
        "mode": mode_name(v.mode),
        "yaw": v.yaw.f64_at(t),
        "pitch": v.pitch.f64_at(t),
        "roll": v.roll.f64_at(t),
        "fov": v.fov.f64_at(t),
        "reorientYaw": f64::from(v.reorient_yaw),
        "reorientPitch": f64::from(v.reorient_pitch),
        "reorientRoll": f64::from(v.reorient_roll),
        "horizonLock": match v.horizon_lock {
            HorizonLock::Off => "off",
            HorizonLock::Lock360 => "lock360",
            HorizonLock::Lock45 => "lock45",
        },
        "out": { "width": v.out_w, "height": v.out_h },
        "calibMaxAngleDeg": f64::from(calib),
        "flowstate": v.flowstate,
        "stabMode": stab_mode_name(v.stab_mode),
        "directionLock": v.direction_lock,
        "bake": {
            "stitchType": v.bake.stitch_type.name(),
            "exposure": v.bake.exposure,
            "highlights": v.bake.highlights,
            "shadows": v.bake.shadows,
            "contrast": v.bake.contrast,
            "brightness": v.bake.brightness,
            "blackpoint": v.bake.blackpoint,
            "saturation": v.bake.saturation,
            "vibrance": v.bake.vibrance,
            "warmth": v.bake.warmth,
            "tint": v.bake.tint,
            "definition": v.bake.definition,
            "colorPlus": v.bake.color_plus,
            "colorPlusStrength": f64::from(v.bake.color_plus_strength),
            "deflicker": v.bake.deflicker,
            "defringe": v.bake.defringe,
            "accessory": v.bake.accessory,
        },
        "animated": v.is_animated(),
        "keyframeCopied": !s.state.keyframe_clipboard.is_empty(),
        "keyframeTimes": {
            "yaw": v.yaw.keyframes.iter().map(|k| k.time.0).collect::<Vec<_>>(),
            "pitch": v.pitch.keyframes.iter().map(|k| k.time.0).collect::<Vec<_>>(),
            "roll": v.roll.keyframes.iter().map(|k| k.time.0).collect::<Vec<_>>(),
            "fov": v.fov.keyframes.iter().map(|k| k.time.0).collect::<Vec<_>>(),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A solid-colour frame, for the fuse's order.
    fn solid(w: u32, h: u32, rgba: [u8; 4]) -> VideoFrame {
        VideoFrame::rgba8(w, h, rgba.iter().copied().cycle().take((w * h * 4) as usize).collect())
    }

    /// The fuse itself: the front lens on the left, the rear on the right, at full resolution;
    /// and two lenses that do not agree (a different size) fuse to nothing — the front lens
    /// alone then stands in.
    #[test]
    fn the_lenses_fuse_front_first() {
        let front = solid(32, 32, [255, 0, 0, 255]);
        let rear = solid(32, 32, [0, 0, 255, 255]);
        let fused = fuse(&front, &rear).unwrap();
        assert_eq!((fused.width, fused.height), (64, 32));
        let px = fused.to_rgba8();
        assert_eq!(&px[0..4], &[255, 0, 0, 255], "the front lens is on the left");
        assert_eq!(&px[32 * 4..32 * 4 + 4], &[0, 0, 255, 255], "the rear lens is on the right");
        let odd = solid(16, 32, [0, 255, 0, 255]);
        assert!(fuse(&front, &odd).is_none(), "lenses that do not agree fuse to nothing");
    }

    /// A recording imported beside its second lens: the item reports the fused layout, and the
    /// source hands out one picture — the front lens' scene on the left, the rear lens' on the
    /// right. A recording whose sibling is not on disk imports as the one lens it is.
    #[test]
    fn the_import_fuses_the_two_lenses() {
        use filmcraft_media::{DemoScene, FrameRequest};
        use filmcraft_time::Tick;

        let dir = crate::media_test_util::tmp_dir("insta360-fuse");
        let front = dir.join("VID_20260730_084643_00_001.insv");
        let rear = dir.join("VID_20260730_084643_10_001.insv");
        crate::media_test_util::make_movie(&front, DemoScene::Aurora, 32, 32, 4);
        crate::media_test_util::make_movie(&rear, DemoScene::OceanSunset, 32, 32, 4);
        let (s, items, _) = crate::media_test_util::session_with(&[&front]);
        let clip = s.project.item(items[0]).unwrap().as_media().unwrap();
        let v = clip.info.video.as_ref().unwrap();
        assert_eq!((v.width, v.height), (64, 32), "the item reports the fused layout");

        let src = s.media.source_for(&s.project, items[0], &*s.services).unwrap();
        let fused = src.video_frame(FrameRequest::full(Tick::ZERO)).unwrap();
        assert_eq!((fused.width, fused.height), (64, 32), "the source hands out the fused picture");
        // which lens is on which side: the fused half is closer to that lens' own picture
        let a = s.media.open_file(&front.to_string_lossy(), &*s.services).unwrap();
        let b = s.media.open_file(&rear.to_string_lossy(), &*s.services).unwrap();
        let (fused_px, a_px, b_px) = (
            fused.to_rgba8(),
            a.video_frame(FrameRequest::full(Tick::ZERO)).unwrap().to_rgba8(),
            b.video_frame(FrameRequest::full(Tick::ZERO)).unwrap().to_rgba8(),
        );
        let (mut dl, mut dr) = (0u64, 0u64);
        for y in 0..32usize {
            for x in 0..32usize {
                let fi = (y * 64 + x) * 4;
                let li = y * 32 * 4;
                for c in 0..4 {
                    dl += (fused_px[fi + c] as i64 - a_px[li + x * 4 + c] as i64).unsigned_abs();
                    dr += (fused_px[fi + c] as i64 - b_px[li + x * 4 + c] as i64).unsigned_abs();
                }
            }
        }
        assert!(dl < dr, "the front lens is on the left: {dl} vs {dr}");

        // a lens whose partner the camera never wrote imports as it is
        let solo = dir.join("VID_20260730_090000_00_002.insv");
        crate::media_test_util::make_movie(&solo, DemoScene::Aurora, 32, 32, 4);
        let (s2, items2, _) = crate::media_test_util::session_with(&[&solo]);
        let clip = s2.project.item(items2[0]).unwrap().as_media().unwrap();
        assert_eq!(clip.info.video.as_ref().unwrap().width, 32, "a lens without its partner imports as it is");
    }

    /// Two recordings of the same name from different folders: each item fuses the sibling the
    /// camera wrote beside *it* — the one in its own folder — so the two items' pictures differ
    /// even though their names match, and each picture carries its own front lens on the left.
    #[test]
    fn same_name_files_fuse_their_own_siblings() {
        use filmcraft_media::{DemoScene, FrameRequest};
        use filmcraft_time::Tick;

        let dir_a = crate::media_test_util::tmp_dir("insta360-same-a");
        let dir_b = crate::media_test_util::tmp_dir("insta360-same-b");
        let (front_name, rear_name) = ("VID_20260730_084643_00_001.insv", "VID_20260730_084643_10_001.insv");
        let (fa, ra) = (dir_a.join(front_name), dir_a.join(rear_name));
        let (fb, rb) = (dir_b.join(front_name), dir_b.join(rear_name));
        // the two folders hold the same two scenes with the lens roles swapped
        crate::media_test_util::make_movie(&fa, DemoScene::Aurora, 32, 32, 4);
        crate::media_test_util::make_movie(&ra, DemoScene::OceanSunset, 32, 32, 4);
        crate::media_test_util::make_movie(&fb, DemoScene::OceanSunset, 32, 32, 4);
        crate::media_test_util::make_movie(&rb, DemoScene::Aurora, 32, 32, 4);
        let (s, items, _) = crate::media_test_util::session_with(&[&fa, &fb]);
        for &it in &items {
            let clip = s.project.item(it).unwrap().as_media().unwrap();
            assert_eq!(clip.info.video.as_ref().unwrap().width, 64, "each item reports the fused layout");
        }
        let fused_px = |it: filmcraft_project::ItemId| {
            let src = s.media.source_for(&s.project, it, &*s.services).unwrap();
            src.video_frame(FrameRequest::full(Tick::ZERO)).unwrap().to_rgba8()
        };
        let (a, b) = (fused_px(items[0]), fused_px(items[1]));
        // one fused half of a 64×32 RGBA picture: the left or the right 32 columns, all rows
        let half = |px: &[u8], left: bool| -> Vec<u8> {
            (0..32)
                .flat_map(|y| {
                    let o = (y * 64 + if left { 0 } else { 32 }) * 4;
                    px[o..o + 32 * 4].to_vec()
                })
                .collect()
        };
        let (a_left, a_right, b_left, b_right) = (half(&a, true), half(&a, false), half(&b, true), half(&b, false));
        assert_ne!(a_left, b_left, "the two same-named recordings show different pictures");
        assert_eq!(a_left, b_right, "a's front lens is b's rear lens: each folder's own Aurora");
        assert_eq!(a_right, b_left, "and the other way round: each folder's own Ocean Sunset");
    }

    /// The name rules, from the engine side: a recording's sidecar is found by name and a
    /// recording without one finds none.
    #[test]
    fn the_sidecar_is_found_by_name() {
        assert!(insta360::is_360("VID_20260730_084643_00_004.insv"));
        let sidecar = insta360::lrv_sidecar(Path::new("VID_20260730_084643_00_004.insv"));
        assert_eq!(sidecar.as_deref(), Some(Path::new("LRV_20260730_084643_11_004.lrv")));
    }

    /// Importing a recording whose camera wrote the `.lrv` sidecar attaches that sidecar as the
    /// item's proxy, inside the import itself; a recording without one imports with no proxy,
    /// as before.
    #[test]
    fn the_import_attaches_the_sidecar_as_the_proxy() {
        use filmcraft_media::DemoScene;
        use filmcraft_project::MediaRef;

        let dir = crate::media_test_util::tmp_dir("insta360-proxy");
        let insv = dir.join("VID_20260730_084643_00_001.insv");
        let lrv = dir.join("LRV_20260730_084643_11_001.lrv");
        crate::media_test_util::make_movie(&insv, DemoScene::OceanSunset, 64, 32, 4);
        crate::media_test_util::make_movie(&lrv, DemoScene::OceanSunset, 64, 32, 4);
        let (s, items, _) = crate::media_test_util::session_with(&[&insv]);
        let clip = s.project.item(items[0]).unwrap().as_media().unwrap();
        assert_eq!(clip.proxy, Some(MediaRef::File { path: lrv.to_string_lossy().into_owned() }));

        let bare = crate::media_test_util::tmp_dir("insta360-bare");
        let solo = bare.join("VID_20260730_090000_00_002.insv");
        crate::media_test_util::make_movie(&solo, DemoScene::OceanSunset, 64, 32, 4);
        let (s, items, _) = crate::media_test_util::session_with(&[&solo]);
        assert_eq!(s.project.item(items[0]).unwrap().as_media().unwrap().proxy, None);
    }
}

#[cfg(test)]
mod cmd_tests {
    use super::*;
    use crate::EngineError;
    use crate::media_test_util::{make_movie, session_with, tmp_dir};
    use filmcraft_media::DemoScene;
    use filmcraft_project::BakeSettings;

    /// A session holding a 360 recording on V1/A1, and its clip's id.
    fn session360(name: &str) -> (Session, ItemId, ClipId) {
        let dir = tmp_dir(name);
        let insv = dir.join("VID_20260730_084643_00_001.insv");
        make_movie(&insv, DemoScene::Aurora, 32, 32, 8);
        let (s, _items, seq) = session_with(&[&insv]);
        let c = clip_of(&s, seq);
        (s, seq, c)
    }

    fn clip_of(s: &Session, seq: ItemId) -> ClipId {
        s.project.sequence(seq).unwrap().video_tracks[0].items[0].id
    }

    fn view_of_clip(s: &Session, seq: ItemId) -> Insta360Interpret {
        s.project.sequence(seq).unwrap().video_tracks[0].items[0].insta360.clone().unwrap_or_default()
    }

    /// Every preset of the table sets exactly its angles, mode, locks and calibration — and
    /// nothing else moves: the fields a preset leaves out keep their defaults, nothing is keyed.
    #[test]
    fn every_preset_sets_its_exact_angles() {
        let (mut s, seq, c) = session360("insta360-cmd-presets");
        for preset in PRESET_TABLE {
            s.execute("clip.360Reset", json!({ "clip": c.0, "what": "all" })).unwrap();
            // The reset keeps the lens calibration by design, and Natural View moves it; every
            // preset starts from the true default so the calib assertions below mean something.
            s.execute("clip.360Distortion", json!({ "clip": c.0, "maxAngleDeg": 95.0 })).unwrap();
            let r = s.execute("clip.360Preset", json!({ "clip": c.0, "preset": preset.name })).unwrap();
            let v = view_of_clip(&s, seq);
            let d = Insta360Interpret::default();
            let want_mode = preset.mode.unwrap_or_default();
            assert_eq!(v.mode, want_mode, "{}", preset.name);
            if let Some(y) = preset.yaw {
                assert_eq!(v.yaw.value, ParamValue::Float(f64::from(y)), "{}", preset.name);
            }
            if let Some(x) = preset.pitch {
                assert_eq!(v.pitch.value, ParamValue::Float(f64::from(x)), "{}", preset.name);
            }
            if let Some(f) = preset.fov {
                assert_eq!(v.fov.value, ParamValue::Float(f64::from(f)), "{}", preset.name);
            } else {
                assert_eq!(v.fov.value, d.fov.value, "{} keeps its field of view", preset.name);
            }
            match preset.horizon {
                Some(h) => assert_eq!(v.horizon_lock, h, "{}", preset.name),
                None => assert_eq!(v.horizon_lock, HorizonLock::Off, "{}", preset.name),
            }
            match preset.calib {
                Some(cal) => assert!((v.calib_max_angle_deg - cal).abs() < 1e-4, "{}: {}", preset.name, v.calib_max_angle_deg),
                None => assert_eq!(v.calib_max_angle_deg, 95.0, "{}", preset.name),
            }
            assert!(!v.is_animated(), "{}", preset.name);
            // the command's and the info's reading agree with the stored view
            let info = s.execute("clip.360Info", json!({ "clip": c.0 })).unwrap();
            assert_eq!(r["mode"], json!(mode_name(want_mode)), "{}", preset.name);
            assert_eq!(info["mode"], json!(mode_name(want_mode)), "{}", preset.name);
            if let Some(y) = preset.yaw {
                assert_eq!(info["yaw"], json!(f64::from(y)), "{}", preset.name);
            }
        }
    }

    /// A write clamps to the warp's reach, and one gesture (`merge`, opened with `begin`) is one
    /// undo step: one undo takes the whole gesture back, redo applies it again.
    #[test]
    fn a_gesture_merges_into_one_undo_step() {
        let (mut s, seq, c) = session360("insta360-cmd-merge");
        let undo0 = s.history.undo.len();
        s.execute("clip.360View", json!({ "clip": c.0, "yaw": 200.0, "pitch": 95.0, "fov": 400.0, "begin": true, "merge": true })).unwrap();
        s.execute("clip.360View", json!({ "clip": c.0, "fov": 10.0, "merge": true })).unwrap();
        assert_eq!(s.history.undo.len(), undo0 + 1, "one gesture is one undo step");
        let v = view_of_clip(&s, seq);
        assert_eq!(v.yaw.value, ParamValue::Float(200.0), "yaw is not clamped");
        assert_eq!(v.pitch.value, ParamValue::Float(89.0), "pitch clamps to the warp's reach");
        assert_eq!(v.fov.value, ParamValue::Float(30.0), "fov clamps to the warp's reach");
        s.undo();
        assert_eq!(view_of_clip(&s, seq), Insta360Interpret::default(), "the whole gesture undoes");
        s.redo();
        assert_eq!(view_of_clip(&s, seq).fov.value, ParamValue::Float(30.0), "and redo applies it again");
    }

    /// A keyframed write lands at clip time; the stopwatch keys every view angle at the
    /// playhead; prev/next walk the playhead between the keys; remove clears one time's keys.
    #[test]
    fn keyframes_land_at_clip_time_and_navigate() {
        let (mut s, seq, c) = session360("insta360-cmd-keyframes");
        let rate = s.sequence_rate();
        let (t2, t3) = (rate.tick_of(2), rate.tick_of(3));
        s.execute("clip.360View", json!({ "clip": c.0, "yaw": 45.0, "keyframe": true, "frame": 2 })).unwrap();
        let v = view_of_clip(&s, seq);
        assert_eq!(v.yaw.keyframes.len(), 1);
        assert_eq!(v.yaw.keyframes[0].time, t2);
        assert!(!v.pitch.is_animated(), "only the angle written is keyed");
        // the stopwatch keys every view angle at the playhead; yaw keeps its frame-2 key too
        s.set_playhead(t3);
        s.execute("clip.360KeyframeAdd", json!({ "clip": c.0 })).unwrap();
        let v = view_of_clip(&s, seq);
        let times = |prm: &Param| prm.keyframes.iter().map(|k| k.time).collect::<Vec<_>>();
        assert_eq!(times(&v.yaw), vec![t2, t3], "yaw");
        assert_eq!(times(&v.pitch), vec![t3], "pitch");
        assert_eq!(times(&v.roll), vec![t3], "roll");
        assert_eq!(times(&v.fov), vec![t3], "fov");
        // navigation: back from frame 3 to frame 2, forward again
        let r = s.execute("clip.360KeyframePrev", json!({ "clip": c.0 })).unwrap();
        assert_eq!(r["playhead"].as_i64(), Some(t2.0));
        let r = s.execute("clip.360KeyframeNext", json!({ "clip": c.0 })).unwrap();
        assert_eq!(r["playhead"].as_i64(), Some(t3.0));
        // removing at frame 2 clears that time's keys, the frame-3 ones stay
        s.execute("clip.360KeyframeRemove", json!({ "clip": c.0, "frame": 2 })).unwrap();
        let v = view_of_clip(&s, seq);
        assert_eq!(v.yaw.keyframes.len(), 1, "yaw keeps its frame-3 keyframe");
        assert_eq!(v.yaw.keyframes[0].time, t3);
        assert_eq!(v.fov.keyframes.len(), 1);
        assert_eq!(v.fov.keyframes[0].time, t3);
        // the info reads the keyed view at a time: before its first key the view holds the first
        let info = s.execute("clip.360Info", json!({ "clip": c.0, "frame": 2 })).unwrap();
        assert_eq!(info["animated"], json!(true));
        assert_eq!(info["yaw"].as_f64(), Some(45.0));
    }

    /// Reorient adds a base under the keyed angles and keyframes never overwrite it; reset
    /// reorient clears the base and keeps the keys; reset all takes the view back while the
    /// output size and the calibration ride on.
    #[test]
    fn reorient_rides_on_top_and_reset_clears_it() {
        let (mut s, seq, c) = session360("insta360-cmd-reorient");
        s.execute("clip.360View", json!({ "clip": c.0, "yaw": 45.0, "keyframe": true, "frame": 1 })).unwrap();
        s.execute("clip.360Reorient", json!({ "clip": c.0, "yaw": 30.0 })).unwrap();
        let v = view_of_clip(&s, seq);
        assert_eq!(v.reorient_yaw, 30.0);
        let pose = v.pose_at(v.yaw.keyframes[0].time);
        assert!((pose.yaw - 75.0).abs() < 1e-3, "reorient adds under the keyed angle: {}", pose.yaw);
        assert_eq!(v.yaw.keyframes.len(), 1, "the reorient does not touch the keys");
        assert_eq!(v.yaw.keyframes[0].value, ParamValue::Float(45.0));
        // reset reorient: the base goes, the keyed view stays
        s.execute("clip.360Reset", json!({ "clip": c.0, "what": "reorient" })).unwrap();
        let v = view_of_clip(&s, seq);
        assert_eq!(v.reorient_yaw, 0.0);
        assert_eq!(v.yaw.keyframes.len(), 1);
        // the output size and the calibration (clamped to the lens' reach)
        s.execute("clip.360Output", json!({ "clip": c.0, "width": 64, "height": 32 })).unwrap();
        s.execute("clip.360Distortion", json!({ "clip": c.0, "maxAngleDeg": 300.0 })).unwrap();
        assert_eq!(view_of_clip(&s, seq).calib_max_angle_deg, 120.0);
        // reset all: the view goes back to its default, those two stay
        s.execute("clip.360Reset", json!({ "clip": c.0 })).unwrap();
        let expected = Insta360Interpret { out_w: 64, out_h: 32, calib_max_angle_deg: 120.0, ..Default::default() };
        assert_eq!(view_of_clip(&s, seq), expected);
    }

    /// The gate: a recording that is not a 360 one, or no clip at all, refuses the commands.
    /// Direction Lock implies FlowState; the stabilization mode parses by any casing; the
    /// selection alone addresses the clip.
    #[test]
    fn gating_and_stabilization() {
        let dir = tmp_dir("insta360-cmd-gate");
        let mov = dir.join("movie.mov");
        make_movie(&mov, DemoScene::Aurora, 32, 32, 4);
        let (mut s, _items, seq) = session_with(&[&mov]);
        let c = clip_of(&s, seq);
        let e = s.execute("clip.360Preset", json!({ "clip": c.0, "preset": "Front" })).unwrap_err();
        assert!(matches!(e, EngineError::Disabled(_, _)), "{e:?}");

        let (mut s, seq, c) = session360("insta360-cmd-stab");
        s.execute("clip.360Stabilization", json!({ "clip": c.0, "directionLock": true, "mode": "tiltRecovery" })).unwrap();
        let v = view_of_clip(&s, seq);
        assert!(v.direction_lock && v.flowstate, "Direction Lock implies FlowState");
        assert_eq!(v.stab_mode, StabMode::TiltRecovery);
        // FlowState off takes the direction lock with it
        s.execute("clip.360Stabilization", json!({ "clip": c.0, "flowstate": false })).unwrap();
        let v = view_of_clip(&s, seq);
        assert!(!v.flowstate && !v.direction_lock);
        // the Horizon Lock command and the info reading it back
        s.execute("clip.360HorizonLock", json!({ "clip": c.0, "mode": "lock45" })).unwrap();
        let info = s.execute("clip.360Info", json!({ "clip": c.0 })).unwrap();
        assert_eq!(info["horizonLock"], json!("lock45"));
        assert_eq!(info["stabMode"], json!("tiltRecovery"));
        assert_eq!(info["mode"], json!("flat"));
        assert_eq!(info["animated"], json!(false));
        // the selection alone addresses the clip: no `clip` parameter
        s.state.selection = vec![c];
        s.execute("clip.360Preset", json!({ "preset": "Back" })).unwrap();
        assert_eq!(view_of_clip(&s, seq).yaw.value, ParamValue::Float(180.0));
        // an empty selection with no named clip is refused
        s.state.selection = vec![];
        let e = s.execute("clip.360Preset", json!({ "preset": "Front" })).unwrap_err();
        assert!(matches!(e, EngineError::Disabled(_, _)), "{e:?}");
    }

    /// Clear and Apply Whole end an animation differently: Clear leaves the static view what
    /// it was, Apply Whole folds the view at a time into the static value and clears the keys.
    #[test]
    fn clear_and_apply_whole_end_an_animation_differently() {
        let (mut s, seq, c) = session360("insta360-cmd-clear-apply");
        let rate = s.sequence_rate();
        let t4 = rate.tick_of(4);
        s.execute("clip.360View", json!({ "clip": c.0, "yaw": 30.0 })).unwrap();
        s.execute("clip.360View", json!({ "clip": c.0, "yaw": 60.0, "keyframe": true, "frame": 2 })).unwrap();
        s.set_playhead(t4);
        s.execute("clip.360KeyframeAdd", json!({ "clip": c.0 })).unwrap();
        let v = view_of_clip(&s, seq);
        assert!(v.is_animated(), "the clip is animated after keying");
        assert_eq!(v.yaw.value, ParamValue::Float(30.0), "keying never moves the static value");
        // Clear: every angle's keys go, the static view stays what it was
        s.execute("clip.360KeyframeClear", json!({ "clip": c.0 })).unwrap();
        let v = view_of_clip(&s, seq);
        assert!(!v.is_animated());
        assert_eq!(v.yaw.value, ParamValue::Float(30.0));
        assert!(v.yaw.keyframes.is_empty() && v.fov.keyframes.is_empty());
        // Apply Whole: re-key, then the view at frame 2 (yaw 60) becomes the static one
        s.execute("clip.360View", json!({ "clip": c.0, "yaw": 60.0, "keyframe": true, "frame": 2 })).unwrap();
        s.set_playhead(t4);
        s.execute("clip.360KeyframeAdd", json!({ "clip": c.0 })).unwrap();
        assert!(view_of_clip(&s, seq).is_animated());
        s.execute("clip.360ApplyWhole", json!({ "clip": c.0, "frame": 2 })).unwrap();
        let v = view_of_clip(&s, seq);
        assert!(!v.is_animated());
        assert_eq!(v.yaw.value, ParamValue::Float(60.0), "the view at frame 2 becomes the static one");
        assert_eq!(v.pitch.value, ParamValue::Float(0.0), "the angles without keys fold in too");
        let info = s.execute("clip.360Info", json!({ "clip": c.0 })).unwrap();
        assert_eq!(info["animated"], json!(false));
    }

    /// C2: Copy refuses a time without a key and holds the keys it copies in the session
    /// (surviving undo, like the selection); Paste puts them at the playhead as one edit step.
    #[test]
    fn copy_and_paste_move_a_keyframe_to_the_playhead() {
        let (mut s, seq, c) = session360("insta360-cmd-paste");
        let rate = s.sequence_rate();
        let (t2, t5) = (rate.tick_of(2), rate.tick_of(5));
        s.execute("clip.360View", json!({ "clip": c.0, "yaw": 45.0, "keyframe": true, "frame": 2 })).unwrap();
        let info = s.execute("clip.360Info", json!({ "clip": c.0 })).unwrap();
        assert_eq!(info["keyframeCopied"], json!(false), "nothing copied yet");
        // a time without a key is refused
        let e = s.execute("clip.360KeyframeCopy", json!({ "clip": c.0, "frame": 5 })).unwrap_err();
        assert!(matches!(e, EngineError::BadParams { .. }), "{e:?}");
        // copy at the key's own time (the playhead, pinned to the clip)
        s.set_playhead(t2);
        s.execute("clip.360KeyframeCopy", json!({ "clip": c.0 })).unwrap();
        let info = s.execute("clip.360Info", json!({ "clip": c.0 })).unwrap();
        assert_eq!(info["keyframeCopied"], json!(true));
        // paste at frame 5: the copied key lands there carrying its value
        s.set_playhead(t5);
        let undo0 = s.history.undo.len();
        s.execute("clip.360KeyframePaste", json!({ "clip": c.0 })).unwrap();
        let v = view_of_clip(&s, seq);
        assert_eq!(v.yaw.keyframes.len(), 2);
        assert_eq!(v.yaw.keyframes[1].time, t5);
        assert_eq!(v.yaw.keyframes[1].value, ParamValue::Float(45.0));
        assert!(!v.pitch.is_animated(), "an angle the copy left empty stays un-keyed");
        assert_eq!(s.history.undo.len(), undo0 + 1, "the paste is one edit step");
        // undo takes the paste back but not the copy: the clipboard is state, not an edit
        s.undo();
        let v = view_of_clip(&s, seq);
        assert_eq!(v.yaw.keyframes.len(), 1);
        assert_eq!(v.yaw.keyframes[0].time, t2);
    }

    /// C3's drag: the move takes every angle's key at the grabbed time to its new one — one
    /// edit step, undone as one — and a key dropped before the clip's first frame sits on it.
    #[test]
    fn moving_a_keyframe_drags_the_keys_at_its_time() {
        let (mut s, seq, c) = session360("insta360-cmd-move");
        let rate = s.sequence_rate();
        let (t2, t4) = (rate.tick_of(2), rate.tick_of(4));
        // two angles keyed at the same time, one at another: the move takes the pair only
        s.execute("clip.360View", json!({ "clip": c.0, "yaw": 30.0, "keyframe": true, "frame": 2 })).unwrap();
        s.execute("clip.360View", json!({ "clip": c.0, "pitch": 10.0, "keyframe": true, "frame": 2 })).unwrap();
        s.execute("clip.360View", json!({ "clip": c.0, "yaw": 90.0, "keyframe": true, "frame": 6 })).unwrap();
        let undo0 = s.history.undo.len();
        s.execute("clip.360KeyframeMove", json!({ "clip": c.0, "frame": 2, "delta": (t4 - t2).0 })).unwrap();
        let v = view_of_clip(&s, seq);
        assert_eq!(v.yaw.keyframes.len(), 2);
        assert_eq!(v.yaw.keyframes[0].time, t4, "the pair moved to frame 4");
        assert_eq!(v.yaw.keyframes[0].value, ParamValue::Float(30.0), "the moved key keeps its value");
        assert_eq!(v.yaw.keyframes[1].time, rate.tick_of(6), "the other time stands still");
        assert_eq!(v.pitch.keyframes[0].time, t4, "the pitch key at the grabbed time moved with it");
        assert!(!v.roll.is_animated() && !v.fov.is_animated(), "the angles without keys stay un-keyed");
        assert_eq!(s.history.undo.len(), undo0 + 1, "the move is one edit step");
        s.undo();
        let v = view_of_clip(&s, seq);
        assert_eq!(v.yaw.keyframes[0].time, t2, "undo takes the move back");
        // a key dragged before the clip's first frame sits on it
        s.execute("clip.360KeyframeMove", json!({ "clip": c.0, "time": t2.0, "delta": -(t2.0 + 1) })).unwrap();
        let v = view_of_clip(&s, seq);
        assert_eq!(v.yaw.keyframes[0].time, Tick::ZERO, "the clamped key sits at frame 0");
        assert_eq!(v.yaw.keyframes[0].value, ParamValue::Float(30.0));
    }

    /// The interpretation carries the bake's stabilization flags over as they stand, and the
    /// clip's bake settings — the Color suite, ColorPlus, the switches, the accessory — with
    /// them: a slider left at neutral rides as the SDK's own default (`None`).
    #[test]
    fn the_interpretation_maps_onto_the_bake_request() {
        let (input, output) = (std::path::PathBuf::from("in.insv"), std::path::PathBuf::from("out.mp4"));
        let req = bake_request(vec![input.clone()], output.clone(), filmcraft_mediasdk::StitchType::OptFlow, &Insta360Interpret::default());
        assert_eq!(req.inputs, vec![input], "the job's inputs pass through");
        assert_eq!(req.output, output);
        assert_eq!(req.stitch_type, filmcraft_mediasdk::StitchType::OptFlow);
        assert!(!req.flowstate && !req.directionlock, "a default clip bakes unstabilized");
        assert_eq!(req.color, filmcraft_mediasdk::ColorSuite::default(), "a default clip's sliders ride unset");
        assert_eq!(req.color_plus, None);
        assert!(!req.deflicker && !req.defringe);
        assert_eq!(req.accessory, filmcraft_mediasdk::CameraAccessoryType::AutoDetect);
        let v = Insta360Interpret {
            flowstate: true,
            direction_lock: true,
            bake: BakeSettings {
                stitch_type: StitchType::AiStitch,
                exposure: 10,
                contrast: -25,
                definition: 30,
                color_plus: true,
                color_plus_strength: 0.8,
                deflicker: true,
                accessory: 3,
                ..Default::default()
            },
            ..Default::default()
        };
        let req = bake_request(vec![], output, sdk_stitch_type(v.bake.stitch_type), &v);
        assert!(req.flowstate && req.directionlock, "both flags carry over: {req:?}");
        assert_eq!(req.stitch_type, filmcraft_mediasdk::StitchType::AiStitch, "the project's stitch type maps onto the SDK's");
        assert_eq!(req.color.exposure, Some(10), "a written slider carries over");
        assert_eq!(req.color.contrast, Some(-25));
        assert_eq!(req.color.definition, Some(30));
        assert_eq!(req.color.shadows, None, "a neutral slider rides as the SDK's default");
        assert_eq!(req.color_plus, Some((true, 0.8)), "ColorPlus carries its strength");
        assert!(req.deflicker && !req.defringe);
        assert_eq!(req.accessory, filmcraft_mediasdk::CameraAccessoryType::from_raw(3));
    }

    /// The Accessory table's every raw value round-trips through the SDK's enum, so a renamed
    /// variant cannot silently drift the picker from what the SDK bakes.
    #[test]
    fn the_accessory_table_matches_the_sdk() {
        for a in ACCESSORY_TABLE {
            assert_eq!(filmcraft_mediasdk::CameraAccessoryType::from_raw(a.raw).to_raw(), a.raw, "{}", a.name);
        }
    }

    /// `clip.360BakeSettings` writes each key it is given and clamps the sliders into the
    /// suite's ranges; the info echoes what was written. A call without a setting refuses,
    /// and so does an unknown stitch type.
    #[test]
    fn the_bake_settings_command_writes_and_clamps() {
        let (mut s, seq, c) = session360("insta360-cmd-bake-settings");
        let r = s
            .execute(
                "clip.360BakeSettings",
                json!({ "clip": c.0, "stitchType": "aiStitch", "exposure": 500.0, "definition": -5.0, "colorPlus": true, "accessory": 7777.0 }),
            )
            .unwrap();
        let v = view_of_clip(&s, seq);
        assert_eq!(v.bake.stitch_type, StitchType::AiStitch);
        assert_eq!(v.bake.exposure, 100, "the slider clamps to [-100, 100]");
        assert_eq!(v.bake.definition, 0, "Definition clamps to [0, 100]");
        assert!(v.bake.color_plus);
        assert_eq!(v.bake.accessory, -1, "an unknown accessory canonicalises to auto-detect");
        // the info echoes what was written
        assert_eq!(r["bake"]["stitchType"], json!("aiStitch"));
        assert_eq!(r["bake"]["exposure"], json!(100));
        assert_eq!(r["bake"]["colorPlus"], json!(true));
        assert_eq!(r["bake"]["accessory"], json!(-1));
        // one gesture is one undo step, like the other value edits
        let undo0 = s.history.undo.len();
        s.execute("clip.360BakeSettings", json!({ "clip": c.0, "shadows": 10.0, "begin": true, "merge": true })).unwrap();
        s.execute("clip.360BakeSettings", json!({ "clip": c.0, "shadows": 20.0, "merge": true })).unwrap();
        assert_eq!(s.history.undo.len(), undo0 + 1, "one gesture is one undo step");
        assert_eq!(view_of_clip(&s, seq).bake.shadows, 20);
        s.undo();
        let v = view_of_clip(&s, seq);
        assert_eq!(v.bake.shadows, 0, "the whole gesture undoes");
        assert_eq!(v.bake.exposure, 100, "the standalone write stands");
        // a call without a setting refuses; an unknown stitch type refuses too
        let e = s.execute("clip.360BakeSettings", json!({ "clip": c.0 })).unwrap_err();
        assert!(matches!(e, EngineError::BadParams { .. }), "{e:?}");
        let e = s.execute("clip.360BakeSettings", json!({ "clip": c.0, "stitchType": "nope" })).unwrap_err();
        assert!(matches!(e, EngineError::BadParams { .. }), "{e:?}");
    }

    /// The gyro track the item `media_id` carries, if any.
    fn gyro_of(s: &Session, media_id: ItemId) -> Option<filmcraft_media::gyro::GyroTrack> {
        s.project.item(media_id).unwrap().as_media().unwrap().interpret.gyro.clone()
    }

    /// `fill_gyro` reads the recording's IMU stream: a plain file, or one the MetaDataSDK cannot
    /// parse, carries no track; the real X3 recording integrates into a decimated track whose
    /// clock starts at the video's first frame and whose up vector is unit.
    #[test]
    fn fill_gyro_reads_the_recording_or_nothing() {
        let dir = tmp_dir("insta360-gyro");
        let mp4 = dir.join("movie.mp4");
        make_movie(&mp4, DemoScene::Aurora, 32, 32, 4);
        assert!(fill_gyro(&mp4).is_none(), "a plain file has no gyro track");
        // the camera's name over a file the MetaDataSDK cannot read: still no track
        let fake = dir.join("VID_20260730_084643_00_001.insv");
        std::fs::copy(&mp4, &fake).unwrap();
        assert!(fill_gyro(&fake).is_none(), "a file the SDK cannot read has no track");
        let Ok(path) = std::env::var("FILMCRAFT_360_TEST_INSV") else { return };
        let track = fill_gyro(Path::new(&path)).expect("the test recording's IMU stream integrates");
        assert!(!track.orientations.is_empty(), "the stream integrates into orientations");
        assert!(track.dt > 0.0 && track.dt < 1.0, "the track steps at its decimated rate: {}", track.dt);
        assert!(track.t0 >= 0.0 && track.t0.is_finite(), "the video's first frame sits on the track's clock: {}", track.t0);
        let n = (track.up.iter().map(|c| c * c).sum::<f32>()).sqrt();
        assert!((n - 1.0).abs() < 1e-3, "up is a unit vector: {n}");
    }

    /// The import fills the recording's gyro track, and a clip whose item lost it — a project
    /// saved before the track existed — gets it back lazily from the stabilization command that
    /// reads the recording's motion.
    #[test]
    fn the_gyro_track_fills_at_import_and_lazily() {
        let Ok(path) = std::env::var("FILMCRAFT_360_TEST_INSV") else { return };
        let path = Path::new(&path);
        let (mut s, items, seq) = session_with(&[path]);
        let media_id = items[0];
        let track = gyro_of(&s, media_id).expect("the import integrates the recording's IMU stream");
        let n0 = track.orientations.len();
        assert!(n0 >= 2 && track.dt > 0.0);
        // the item saved without a track: the stabilization command fills it, lazily
        s.edit("drop the track", |p, _| {
            p.item_mut(media_id).and_then(|i| i.as_media_mut()).unwrap().interpret.gyro = None;
            Ok(())
        })
        .unwrap();
        assert!(gyro_of(&s, media_id).is_none());
        let c = clip_of(&s, seq);
        s.execute("clip.360Stabilization", json!({ "clip": c.0, "flowstate": true })).unwrap();
        let track = gyro_of(&s, media_id).expect("the command fills the track it reads");
        assert_eq!(track.orientations.len(), n0, "the lazy fill integrates the same stream");
        // and it fills once: the second command finds the track already there
        let undo0 = s.history.undo.len();
        s.execute("clip.360Stabilization", json!({ "clip": c.0, "mode": "fpv" })).unwrap();
        assert!(s.history.undo.len() > undo0, "the flags still edit");
        assert_eq!(gyro_of(&s, media_id).unwrap().orientations.len(), n0);
    }

    /// The decisive end-to-end check the unit tests could not make: with the FlowState flag on,
    /// a frame *actually rendered* from a real recording changes — the view's pose carries the
    /// gyro-derived correction and the warp honours it. The flag alone passing was the bug.
    #[test]
    fn flowstate_changes_the_rendered_frame_of_a_real_recording() {
        let Ok(path) = std::env::var("FILMCRAFT_360_TEST_INSV") else { return };
        let (mut s, _items, seq) = session_with(&[Path::new(&path)]);
        let c = clip_of(&s, seq);
        s.set_playhead(filmcraft_time::FrameRate::FPS_24.tick_of(48));
        let render = |s: &Session| {
            let provider = s.media.provider(s.project.clone(), s.services.clone());
            filmcraft_render::render_sequence(&s.project, seq, s.playhead(), filmcraft_render::RenderOptions::default(), &provider).to_rgba8()
        };
        let before = render(&s);
        s.execute("clip.360Stabilization", json!({ "clip": c.0, "flowstate": true })).unwrap();
        let gyro = gyro_of(&s, _items[0]).expect("the recording carries a gyro track");
        let v = view_of_clip(&s, seq);
        assert!(v.stab_correction(&gyro, Tick(filmcraft_time::TICKS_PER_SECOND * 2)).is_some(), "the pose the render reads does stabilise at this time");
        let after = render(&s);
        assert_ne!(before, after, "the flowstate flag changes the pixels the monitor shows");
    }

    /// The decisive number, measured on the real recording (FILMCRAFT_360_TEST_INSV): the
    /// per-0.1 s step standard deviation of the displayed reference under the cascade
    /// filter. The same recording and step measured the raw track at 4.97°, the single
    /// ±2 s boxcar at 2.06° and ±3 s at 1.56°; the aligned cascade — Studio's
    /// multi-stabilizer chain — over the chosen ±4 s window must land at ≤1.5° (it
    /// measures 1.42°). The same test A/Bs the lookup at frame-rate steps: the slerp the
    /// cascade reads against the nearest
    /// stored reference it would step between — the 10 ms ladder a nearest pick leaves
    /// in C = S·q⁻¹ is exactly what this metric measures, so the path the monitor walks
    /// has to be the smoother one.
    #[test]
    fn the_cascade_smoothness_metric_on_the_real_recording() {
        let Ok(path) = std::env::var("FILMCRAFT_360_TEST_INSV") else { return };
        use filmcraft_media::gyro::{Quat, quat_mul};
        let (mut s, items, seq) = session_with(&[Path::new(&path)]);
        // the track fills lazily when a stabilization flag asks for it
        let c = clip_of(&s, seq);
        s.execute("clip.360Stabilization", json!({ "clip": c.0, "flowstate": true })).unwrap();
        let gyro = gyro_of(&s, items[0]).expect("the recording carries a gyro track");
        let v = Insta360Interpret { flowstate: true, ..Default::default() };
        let angle = |a: Quat, b: Quat| {
            let dot = (a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3]).abs().min(1.0);
            (2.0 * dot.acos()).to_degrees()
        };
        // the displayed reference at time `t`: the correction composed back onto the live
        // orientation, C·q = S — the reference the flags build
        let shown = |t: f64| -> Quat {
            let q = gyro.orientation_at(t);
            let c = v.stab_correction(&gyro, Tick::from_seconds_f64(t)).unwrap();
            quat_mul([c[0] as f64, c[1] as f64, c[2] as f64, c[3] as f64], q)
        };
        // the nearest-pick lookup: the reference at the storage grid point around `t`
        let dt = gyro.dt as f64;
        let nearest = |t: f64| shown((t / dt).round() * dt);
        let std_of = |f: &dyn Fn(f64) -> Quat, times: &[f64]| {
            let steps: Vec<f64> = times.windows(2).map(|w| angle(f(w[0]), f(w[1]))).collect();
            let n = steps.len() as f64;
            let mean = steps.iter().sum::<f64>() / n;
            (steps.iter().map(|d| (d - mean).powi(2)).sum::<f64>() / n).sqrt()
        };
        let dur = (gyro.orientations.len() - 1) as f64 * dt;
        // the metric step: 0.1 s of the displayed view over the whole recording
        let grid: Vec<f64> = (0..=(dur / 0.1).floor() as usize).map(|k| k as f64 * 0.1).collect();
        // FILMCRAFT_360_GRID: the window ladder that set STAB_WINDOW_S, re-measured for
        // retuning; `interior` skips the clamped-window ends where the mean isn't centred
        if std::env::var("FILMCRAFT_360_GRID").is_ok() {
            let interior: Vec<f64> = grid.iter().copied().filter(|t| *t > 4.0 && *t < dur - 4.0).collect();
            for (w, n) in [(2.0, 0.4), (3.0, 0.4), (4.0, 0.4), (4.0, 1.0), (5.0, 0.4), (4.0, 4.0)] {
                let s = std_of(&(|t| gyro.smoothed_cascade(t, w, n)), &grid);
                let si = std_of(&(|t| gyro.smoothed_cascade(t, w, n)), &interior);
                println!("grid: wide {w} narrow {n} -> {s:.3}° (interior {si:.3}°)");
            }
            for w in [2.0, 3.0, 4.0, 5.0] {
                let s = std_of(&(|t| gyro.smoothed(t, w)), &grid);
                let si = std_of(&(|t| gyro.smoothed(t, w)), &interior);
                println!("grid: single {w} -> {s:.3}° (interior {si:.3}°)");
            }
            return;
        }
        let cascade_std = std_of(&shown, &grid);
        println!("cascade per-0.1 s step std: {cascade_std:.2}° (raw 4.97, single ±2 s 2.06, ±3 s 1.56)");
        assert!(cascade_std <= 1.5, "the cascade's std is {cascade_std:.2}°, over the 1.5° target");
        // the A/B at frame-rate steps: the slerped path against the nearest pick
        let frames: Vec<f64> = (0..=(dur * 30.0) as usize).map(|k| k as f64 / 30.0).collect();
        let (slerp_std, nearest_std) = (std_of(&shown, &frames), std_of(&nearest, &frames));
        println!("frame-rate step std — slerp {slerp_std:.3}°, nearest {nearest_std:.3}°");
        assert!(slerp_std <= nearest_std + 1e-9, "the slerped lookup is no smoother than the nearest pick ({slerp_std:.3} vs {nearest_std:.3})");
    }

    /// Throwaway reproduction of the user's own project: open `test.fcproj`, flip the flag on
    /// its 360 clip and measure how much the rendered frame changes.
    #[test]
    fn user_project_flowstate_reproduces() {
        let Ok(path) = std::env::var("FILMCRAFT_360_TEST_PROJ") else { return };
        let mut s = Session::default();
        s.execute("file.open", json!({ "path": path })).unwrap();
        let seq = s.state.active_sequence.expect("the project has an active sequence");
        let proj = s.project.clone();
        let seq_item = proj.sequence(seq).unwrap();
        let clip = seq_item
            .video_tracks
            .iter()
            .flat_map(|t| &t.items)
            .find(|i| {
                proj.item(i.item)
                    .and_then(|m| m.as_media())
                    .map(|m| match &m.media {
                        filmcraft_project::MediaRef::File { path } => path.contains("VID_") && path.to_lowercase().ends_with(".insv"),
                        _ => false,
                    })
                    .unwrap_or(false)
            })
            .expect("the project has the 360 clip")
            .clone();
        let c = clip.id;
        let t = Tick(clip.start.0 + filmcraft_time::TICKS_PER_SECOND * 3);
        s.set_playhead(t);
        let render = |s: &Session| {
            let provider = s.media.provider(s.project.clone(), s.services.clone());
            filmcraft_render::render_sequence(&s.project, seq, s.playhead(), filmcraft_render::RenderOptions::default(), &provider).to_rgba8()
        };
        s.execute("clip.360Stabilization", json!({ "clip": c.0, "flowstate": false })).unwrap();
        let off = render(&s);
        s.execute("clip.360Stabilization", json!({ "clip": c.0, "flowstate": true })).unwrap();
        let on = render(&s);
        let diff = off.iter().zip(&on).filter(|(x, y)| x != y).count();
        println!("changed bytes: {diff} / {}", off.len());
        assert_ne!(off.len(), 0, "");
    }

    /// The import seeds a 360 recording's media with its camera model's lens calibration —
    /// Studio's out-of-box behaviour — and a clip that grows a view inherits it; the clip's own
    /// calibration, once set, wins. A file the MetaDataSDK cannot parse seeds no view, and the
    /// generic constant stands.
    #[test]
    fn the_calibration_seeds_the_media_and_the_clip_inherits() {
        // the fake recording: a file the SDK cannot read seeds no view
        let dir = tmp_dir("insta360-calib");
        let fake = dir.join("VID_20260730_084643_00_001.insv");
        make_movie(&fake, DemoScene::Aurora, 32, 32, 8);
        let (mut s, items, seq) = session_with(&[&fake]);
        let media = s.project.item(items[0]).unwrap().as_media().unwrap();
        assert!(media.interpret.insta360.is_none(), "a file the SDK cannot read seeds no view");
        let c = clip_of(&s, seq);
        let info = s.execute("clip.360Info", json!({ "clip": c.0 })).unwrap();
        assert_eq!(info["calibMaxAngleDeg"], json!(insta360::MAX_ANGLE_DEG), "the generic constant stands");
        s.execute("clip.360View", json!({ "clip": c.0, "yaw": 30.0 })).unwrap();
        assert_eq!(view_of_clip(&s, seq).calib_max_angle_deg, insta360::MAX_ANGLE_DEG, "the fresh view keeps the generic constant");

        let Ok(path) = std::env::var("FILMCRAFT_360_TEST_INSV") else { return };
        let (mut s, items, seq) = session_with(&[Path::new(&path)]);
        let media = s.project.item(items[0]).unwrap().as_media().unwrap();
        let seeded = media.interpret.insta360.as_ref().expect("the import seeds the recording's view");
        assert_eq!(seeded.pose.max_angle_deg, 94.0, "the test recording is an Insta360 X3");
        let c = clip_of(&s, seq);
        // before the clip has a view of its own, the info reads the media's calibration
        let info = s.execute("clip.360Info", json!({ "clip": c.0 })).unwrap();
        assert_eq!(info["calibMaxAngleDeg"], json!(94.0));
        // the clip grows a view: it inherits the camera's calibration
        s.execute("clip.360View", json!({ "clip": c.0, "yaw": 30.0 })).unwrap();
        assert_eq!(view_of_clip(&s, seq).calib_max_angle_deg, 94.0, "the fresh view inherits the media's calibration");
        // the clip's own calibration wins over the media's
        s.execute("clip.360Distortion", json!({ "clip": c.0, "maxAngleDeg": 100.0 })).unwrap();
        let info = s.execute("clip.360Info", json!({ "clip": c.0 })).unwrap();
        assert_eq!(info["calibMaxAngleDeg"], json!(100.0));
    }
}
