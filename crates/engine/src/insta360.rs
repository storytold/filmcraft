//! Insta360 recordings at import: the camera's low-resolution sidecar becomes the item's proxy,
//! and the camera's own report of the file ([`filmcraft_mediasdk`]) fills what the container
//! left unsaid. Both are courtesies: a recording whose sidecar is missing or does not match,
//! and a build without the SDK, import exactly as they did before.
//!
//! A dual-fisheye recording's second lens is fused into its first here too: [`wrap_pair`] opens
//! the sibling the camera wrote beside it and hands the two out as one picture — the fused
//! layout [`insta360::fused_uv`] samples — so a recording's view reprojects what the camera saw,
//! not what one lens saw. [`fused_size`] reports that fused layout in the item's info.

use std::path::Path;
use std::sync::Arc;

use filmcraft_frame::{AudioBuffer, PixelData, VideoFrame};
use filmcraft_media::{AudioStreamInfo, FrameRequest, MediaInfo, MediaSource, SharedSource, insta360};

use super::Services;
use super::media_pool::MediaPool;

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
