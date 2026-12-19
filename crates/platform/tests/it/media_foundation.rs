//! Media Foundation / Direct3D 11 decoding against our software decoders (Windows): every picture of H.264 High,
//! HEVC Main and HEVC Main 10 fixtures with B-frames must be identical (bit-exact planes, colour,
//! pixel aspect, pts and presentation order), also after `reset` + reseek and a mid-stream
//! `flush`; a forced mid-stream failure must continue in software with the software decoder's
//! exact output; damaged samples and parameter sets must give errors or fall back, never crash or
//! hang. Skips without ffmpeg (fixture generator) or without a hardware decoder.
#![cfg(target_os = "windows")]

use crate::common;

use std::time::Duration;

use common::*;
use filmcraft_codecs::VideoDecoder;
use filmcraft_codecs::hw::{FrameStreamInfo, NalStreamInfo};
use filmcraft_isobmff::{CodecConfig, FourCc, SampleEntry};
use filmcraft_platform::HybridDecoder;
use filmcraft_platform::media_foundation::MfDecoder;

/// The hardware decoder for a stream, or `None` (skip) when this machine has none for it.
fn hardware(s: &Stream) -> Option<Box<dyn VideoDecoder>> {
    match filmcraft_platform::media_foundation_factory(&s.entry) {
        Some(Ok(d)) => {
            assert!(d.name().starts_with("Media Foundation"), "{}", d.name());
            Some(d)
        }
        Some(Err(e)) => panic!("factory error: {e}"),
        None => {
            eprintln!("SKIPPED: no Media Foundation hardware decoder for {}", s.entry.codec.name());
            None
        }
    }
}

fn software(s: &Stream) -> Box<dyn VideoDecoder> {
    filmcraft_codecs::software_video_decoder(&s.entry).unwrap()
}

/// Every picture of `s` from the hardware decoder equals the software decoder's: whole stream,
/// after `reset` + reseek to each later sync sample, after a mid-stream `flush`, and a full pass
/// after all the resets.
fn parity(name: &str, s: &Stream) {
    let Some(mut hw) = hardware(s) else { return };
    let mut sw = software(s);
    let a = decode_all(hw.as_mut(), &s.samples);
    let b = decode_all(sw.as_mut(), &s.samples);
    assert!(a.len() >= 40, "{name}: {} pictures", a.len());
    assert_same(name, &a, &b);
    assert!(hw.name().starts_with("Media Foundation"), "{name}: stayed in hardware ({})", hw.name());

    // reset + reseek to each later sync sample, decode a stretch, flush mid-stream
    let syncs: Vec<usize> = (1..s.samples.len()).filter(|&i| s.sync[i]).collect();
    assert!(!syncs.is_empty(), "{name}: more than one GOP");
    for &k in syncs.iter().rev() {
        let end = (k + 17).min(s.samples.len());
        for d in [&mut hw, &mut sw] {
            d.reset();
        }
        let a = decode_all(hw.as_mut(), &s.samples[k..end]);
        let b = decode_all(sw.as_mut(), &s.samples[k..end]);
        assert!(!a.is_empty(), "{name}: pictures after seeking to {k}");
        assert_same(&format!("{name} from sample {k}"), &a, &b);
        // The comparison above must have run in hardware on this same decoder: a seek that
        // silently replayed in software would compare bit-exactly while proving nothing.
        assert!(hw.name().starts_with("Media Foundation"), "{name}: stayed in hardware after seeking to {k} ({})", hw.name());
    }
    // back to the start after seeking around: the whole stream again
    hw.reset();
    sw.reset();
    let a = decode_all(hw.as_mut(), &s.samples);
    let b = decode_all(sw.as_mut(), &s.samples);
    assert_same(&format!("{name} after resets"), &a, &b);
    assert!(hw.name().starts_with("Media Foundation"), "{name}: stayed in hardware after resets ({})", hw.name());
    drained_decoder_restarts_only_at_idr(name, s);
    // random-access / disposable answers match the software decoder's
    for (smp, _) in &s.samples {
        assert_eq!(hw.is_random_access(smp), sw.is_random_access(smp), "{name}");
        assert_eq!(hw.is_disposable(smp), sw.is_disposable(smp), "{name}");
    }
}

/// After a `flush` (which drains the MFT) the run can only go on at an IDR picture; from the middle
/// of a GOP the decoder reports an error (the GOP cache seeks after every flush, and the hybrid
/// decoder would replay the run in software). After an IDR the pictures are the software decoder's.
fn drained_decoder_restarts_only_at_idr(name: &str, s: &Stream) {
    use filmcraft_codecs::hw::{NalCodec, StreamInfo};
    let info = filmcraft_platform::media_foundation::stream_info(&s.entry).unwrap();
    let is_idr = |i: usize| match &info {
        StreamInfo::Nal(n) => n.nal_types(&s.samples[i].0).iter().any(|&t| if n.codec == NalCodec::H264 { t == 5 } else { matches!(t, 19 | 20) }),
        StreamInfo::Frame(f) => f.is_random_access(&s.samples[i].0),
    };
    let Ok(mut mf) = MfDecoder::new(info.clone()) else { return };
    let mid = s.samples.len() / 2;
    let Some(idr) = (mid..s.samples.len()).find(|&i| s.sync[i] && is_idr(i)) else { return };
    let mut sw = software(s);
    let before: Vec<_> = s.samples[..mid].iter().flat_map(|(d, p)| mf.decode(d, *p).unwrap()).collect();
    let drained = mf.flush();
    assert!(before.len() + drained.len() >= mid.saturating_sub(1), "{name}: flush returns the held pictures");
    if mid > 0 && !s.sync[mid] {
        assert!(mf.decode(&s.samples[mid].0, s.samples[mid].1).is_err(), "{name}: continuing mid-GOP after a flush is an error");
    }
    // flush, then an IDR: same pictures as software for the run that follows
    mf.reset();
    let _ = decode_all(&mut mf, &s.samples[..idr.min(mid + 2)]);
    let a = decode_all(&mut mf, &s.samples[idr..]);
    let b = decode_all(sw.as_mut(), &s.samples[idr..]);
    assert_same(&format!("{name} flush then IDR {idr}"), &a, &b);
}

#[test]
fn deferred_nv12_outlives_decoder_and_materializes_once() {
    use filmcraft_frame::PixelData;
    let clip = std::env::var_os("FILMCRAFT_MF_TEST_CLIP").map(std::path::PathBuf::from).or_else(|| named(&filmcraft_testkit::ffmpeg()?, "h264_high.mp4"));
    let Some(path) = clip else {
        eprintln!("SKIPPED: H.264 fixture unavailable");
        return;
    };
    let stream = read_stream(&path);
    let Some(info) = filmcraft_platform::media_foundation::stream_info(&stream.entry) else { panic!("H.264 fixture") };
    let Ok(mut decoder) = MfDecoder::new(info) else {
        eprintln!("SKIPPED: no H.264 hardware decoder");
        return;
    };
    decoder.defer_nv12_readback();
    let samples = &stream.samples[..stream.samples.len().min(12)];
    let mut actual = decode_all(&mut decoder, samples);
    assert!(!actual.is_empty());
    assert!(decoder.timings().readback.is_zero());
    drop(decoder);
    // Materialize out of display order, after the MFT has released its sample pool.
    for pic in actual.iter_mut().rev() {
        assert!(matches!(pic.frame.data, PixelData::Nv12(_)));
        let first = pic.frame.cpu_pixels().unwrap();
        let second = pic.frame.cpu_pixels().unwrap();
        let (PixelData::Yuv8 { planes: a, .. }, PixelData::Yuv8 { planes: b, .. }) = (&first.data, &second.data) else {
            panic!("expected planar NV12 download")
        };
        assert!(a.iter().zip(b).all(|(x, y)| std::sync::Arc::ptr_eq(x, y)));
        pic.frame = first;
    }
    assert_same("deferred NV12", &actual, &decode_all(software(&stream).as_mut(), samples));
}

/// Set FILMCRAFT_MF_DX12=1 to require the real interop path. Optionally point
/// FILMCRAFT_MF_DX12_CLIP at a local 8-bit 4:2:0 H.264 MP4 instead of the parity fixture.
#[test]
fn dx12_nv12_matches_planar_h264() {
    use filmcraft_platform::media_foundation::install_dx12;

    if std::env::var("FILMCRAFT_MF_DX12").as_deref() != Ok("1") {
        eprintln!("SKIPPED: direct Media Foundation / DX12 interop disabled");
        return;
    }
    let path = std::env::var_os("FILMCRAFT_MF_DX12_CLIP").map(std::path::PathBuf::from).unwrap_or_else(|| {
        let ff = filmcraft_testkit::ffmpeg().expect("provide FILMCRAFT_MF_DX12_CLIP or ffmpeg");
        named(&ff, "h264_high.mp4").expect("H.264 parity fixture")
    });
    let stream = read_stream(&path);
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor { backends: wgpu::Backends::DX12, ..wgpu::InstanceDescriptor::new_without_display_handle() });
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).expect("DX12 adapter");
    eprintln!("DX12 / NV12 on {}", adapter.get_info().name);
    let required_features = filmcraft_gpu::optional_features(&adapter) | wgpu::Features::TEXTURE_FORMAT_NV12;
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor { required_features, ..Default::default() })).expect("DX12 NV12");
    let _guard = NV12_TARGET.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _registration = install_dx12(&device).expect("register DX12 device");
    verify_nv12(&stream, device, queue, false);
}

#[test]
fn vulkan_nv12_matches_planar_h264() {
    use filmcraft_platform::media_foundation::{install_vulkan, open_vulkan};
    if std::env::var("FILMCRAFT_MF_VULKAN").as_deref() != Ok("1") {
        eprintln!("SKIPPED: Media Foundation Vulkan import disabled");
        return;
    }
    let path = std::env::var_os("FILMCRAFT_MF_VULKAN_CLIP").map(std::path::PathBuf::from).unwrap_or_else(|| {
        let ff = filmcraft_testkit::ffmpeg().expect("provide FILMCRAFT_MF_VULKAN_CLIP or ffmpeg");
        named(&ff, "h264_high.mp4").expect("H.264 parity fixture")
    });
    let stream = read_stream(&path);
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor { backends: wgpu::Backends::VULKAN, ..wgpu::InstanceDescriptor::new_without_display_handle() });
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).expect("Vulkan adapter");
    eprintln!("Vulkan / NV12 on {}", adapter.get_info().name);
    let required_features = filmcraft_gpu::optional_features(&adapter);
    let (device, queue) = open_vulkan(&adapter, &wgpu::DeviceDescriptor { required_features, ..Default::default() }).expect("Vulkan external memory");
    let _guard = NV12_TARGET.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _registration = install_vulkan(&device, &queue).expect("register Vulkan device");
    verify_nv12(&stream, device.clone(), queue.clone(), false);
    verify_nv12(&stream, device, queue, true);
}

// Both opt-in tests replace the same process-wide decoder target.
static NV12_TARGET: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn verify_nv12(stream: &Stream, device: wgpu::Device, queue: wgpu::Queue, cached: bool) {
    use filmcraft_frame::{PixelData, with_resident_nv12};
    use filmcraft_gpu::{GpuCompositor, Nv12Textures};
    use filmcraft_platform::media_foundation::stream_info;
    let mut comp = GpuCompositor::new(&device, &queue);
    let mut mf = MfDecoder::new(stream_info(&stream.entry).expect("stream info")).expect("hardware H.264 decoder");

    for (name, value) in filmcraft_platform::transfers::counters().into_iter().filter(|(k, _)| k.starts_with("mfD3D12")) {
        eprintln!("{name}: {value}");
    }
    // Retain several pictures through the drain to catch reuse of a still-visible decoder surface.
    let samples = &stream.samples[..stream.samples.len().min(8)];
    let counters = || filmcraft_platform::transfers::counters().into_iter().collect::<std::collections::BTreeMap<_, _>>();
    let before = counters();
    if cached {
        mf.defer_nv12_readback();
    }
    let pictures = with_resident_nv12(!cached, || decode_all(&mut mf, samples));
    if cached {
        // The pre-roll of a CPU request is later consumed by a GPU planner.
        // Transition out of order. An already prepared picture stays usable
        // after another consumer materializes its CPU planes.
        for (index, pic) in pictures.iter().rev().enumerate() {
            if index % 2 == 0 {
                pic.frame.cpu_pixels().expect("thumbnail before monitor");
            }
            let PixelData::Nv12(surface) = &pic.frame.data else { panic!("expected retained surface") };
            with_resident_nv12(true, || assert!(surface.textures().is::<Nv12Textures>()));
        }
    }
    let after = counters();
    // Log process-wide deltas for a filtered run. Other MF tests can run concurrently,
    // so the no-readback checks use this decoder and compositor's own counters.
    for key in ["mfResidentFrames", "mfResidentBytes", "mfResidentDeclined", "mfReadbacks", "mfReadbackBytes"] {
        eprintln!("{key}: {}", after[key] - before[key]);
    }
    assert!(!pictures.is_empty());
    assert_eq!(mf.timings().frames, pictures.len() as u64);
    assert!(after["mfResidentFrames"] - before["mfResidentFrames"] >= mf.timings().frames);
    assert!(mf.timings().readback.is_zero() && mf.timings().convert.is_zero(), "unexpected staging copy: {:?}", mf.timings());
    let reference = decode_all(software(stream).as_mut(), samples);
    assert_eq!(pictures.len(), reference.len());
    for (pic, cpu) in pictures.into_iter().zip(reference) {
        assert_eq!(pic.pts, cpu.pts);
        let PixelData::Nv12(surface) = &pic.frame.data else { panic!("expected resident NV12 at pts {}", pic.pts) };
        let textures = surface.textures().downcast_ref::<Nv12Textures>().expect("wgpu NV12 textures");
        assert_eq!(textures.device, device);
        assert!(matches!(cpu.frame.data, PixelData::Yuv8 { .. }));
        if cached {
            let cpu_copy = pic.frame.cpu_pixels().expect("CPU fallback after import");
            assert!(matches!(cpu_copy.data, PixelData::Yuv8 { .. }));
            assert!(monitor_pixels(&mut comp, cpu_copy) == monitor_pixels(&mut comp, cpu.frame.clone()), "wrong CPU fallback picture at {}", pic.pts);
        }
        let before = (comp.plane_uploads, comp.uploaded_bytes, comp.resident_layers);
        let resident = monitor_pixels(&mut comp, pic.frame);
        assert_eq!((comp.plane_uploads, comp.uploaded_bytes, comp.resident_layers), (before.0, before.1, before.2 + 1));
        let planar = monitor_pixels(&mut comp, cpu.frame);
        assert_eq!(resident.len(), planar.len());
        let mismatch = resident.iter().zip(&planar).position(|(a, b)| a != b);
        assert!(mismatch.is_none(), "pts {}: NV12 differs from planar YUV at RGBA byte {mismatch:?}", pic.pts);
    }
    eprintln!("{} resident layers match software H.264. Test-only RGBA readbacks: {}", comp.resident_layers, comp.readback_stats().0);
}

fn monitor_pixels(comp: &mut filmcraft_gpu::GpuCompositor, frame: filmcraft_frame::VideoFrame) -> Vec<u8> {
    use filmcraft_render::Blend;
    use filmcraft_render::plan::{FramePlan, PlanLayer};
    let (width, height) = (frame.width as usize, frame.height as usize);
    let layer = PlanLayer::new(std::sync::Arc::new(frame), Default::default(), 1.0, Blend::Normal);
    let before = comp.readback_stats();
    comp.composite(&FramePlan::Layers { width, height, layers: vec![layer] });
    assert_eq!(comp.readback_stats(), before, "monitor composition should stay on the GPU");
    // Only the test reads the final RGBA result, after the transfer assertions.
    let (w, h, pixels) = comp.read_output().expect("read monitor for comparison");
    assert_eq!((w as usize, h as usize, pixels.len()), (width, height, width * height * 4));
    pixels
}

#[test]
fn bit_exact_with_the_software_decoders() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    for (name, s) in small_streams(&ff) {
        parity(&name, &s);
    }
}

/// The small parity fixtures: H.264 High, HEVC Main (open GOP) and Main 10, VP9 profiles 0 / 2,
/// AV1 8- / 10-bit and VP8 (640x360, B-frames or hidden reference frames, two GOPs or more).
fn small_streams(ff: &std::path::Path) -> Vec<(String, Stream)> {
    let mut out = Vec::new();
    for (name, _) in FIXTURES {
        if let Some(path) = named(ff, name) {
            out.push((name.to_string(), read_stream(&path)));
        }
    }
    for codec in ["vp9", "vp9p2", "av1", "av1p10"] {
        if let Some(path) = frame_fixture(ff, codec, "640x360") {
            out.push((format!("{codec} 640x360"), read_stream(&path)));
        }
    }
    out.push(("vp8 640x360".to_string(), vp8_fixture(ff)));
    out
}

/// VP8 packets from an IVF file made by ffmpeg's libvpx encoder, in the `vp08` sample entry an
/// MP4 carries: the MP4 muxer has no VP8 entry, so it cannot mux this fixture itself. A fixture
/// error fails the test.
fn vp8_fixture(ff: &std::path::Path) -> Stream {
    let name = "mf_vp8.ivf";
    let src = "testsrc2=s=640x360:r=24:d=3,noise=alls=12:allf=t";
    let args = [
        "-f",
        "lavfi",
        "-i",
        src,
        "-c:v",
        "libvpx",
        "-pix_fmt",
        "yuv420p",
        "-g",
        "24",
        "-auto-alt-ref",
        "0",
        "-lag-in-frames",
        "0",
        "-b:v",
        "800k",
        "-deadline",
        "realtime",
        "-f",
        "ivf",
    ];
    let path = fixture(ff, name, &args).unwrap_or_else(|| panic!("{name}: ffmpeg could not encode VP8 (libvpx) from {src}"));
    let ivf = std::fs::read(&path).unwrap_or_else(|e| panic!("{name}: {e}"));
    vp8_stream(name, &ivf)
}

/// The VP8 frames of an IVF file as the `vp08` stream an MP4 would carry: the IVF header's size
/// for the sample entry, each frame's IVF timestamp as its pts, and key frames from the VP8 frame
/// tag (RFC 6386 9.1). Hidden (altref) frames are not samples of their own, so the fixture
/// encoder must not make any.
fn vp8_stream(name: &str, ivf: &[u8]) -> Stream {
    assert!(ivf.len() >= 32 && &ivf[..4] == b"DKIF", "{name}: not an IVF file");
    assert_eq!(&ivf[8..12], b"VP80", "{name}: the IVF codec is not VP8");
    let width = u16::from_le_bytes([ivf[12], ivf[13]]);
    let height = u16::from_le_bytes([ivf[14], ivf[15]]);
    let entry = SampleEntry::video(FourCc(*b"vp08"), CodecConfig::Unknown { fourcc: FourCc(*b"vp08"), raw: Vec::new() }, width, height);
    let info = FrameStreamInfo::from_entry(&entry).expect("a vp08 entry is a VP8 stream").expect("VP8 has no configuration record to reject");
    let mut samples = Vec::new();
    let mut sync = Vec::new();
    let mut at = 32;
    while at < ivf.len() {
        assert!(at + 12 <= ivf.len(), "{name}: truncated IVF frame header");
        let size = u32::from_le_bytes(ivf[at..at + 4].try_into().unwrap()) as usize;
        let pts = i64::from_le_bytes(ivf[at + 4..at + 12].try_into().unwrap());
        let end = at + 12 + size;
        assert!(end <= ivf.len(), "{name}: truncated IVF frame");
        let frame = &ivf[at + 12..end];
        assert!(!frame.is_empty(), "{name}: empty IVF frame");
        assert!(frame[0] & 0x10 != 0, "{name}: hidden VP8 frame (altref); the fixture must have none");
        assert!(pts >= 0, "{name}: IVF timestamp {pts} of frame {}", samples.len());
        assert!(samples.last().is_none_or(|(_, last)| pts > *last), "{name}: IVF timestamps do not increase");
        sync.push(info.is_random_access(frame));
        samples.push((frame.to_vec(), pts));
        at = end;
    }
    assert!(!samples.is_empty(), "{name}: no IVF frames");
    Stream { entry, samples, sync }
}

/// 1920x1080 and 3840x2160 with B-frames and two GOPs: H.264 High, HEVC Main (open GOP) and
/// HEVC Main 10.
fn large_fixture(ff: &std::path::Path, codec: &str, size: &str) -> Option<std::path::PathBuf> {
    let (w, h) = size.split_once('x')?;
    let src = format!("testsrc2=s={size}:r=24:d=2,noise=alls=12:allf=t");
    let (name, args): (String, Vec<&str>) = match codec {
        "h264" => (
            format!("h264_{h}.mp4"),
            vec![
                "-f",
                "lavfi",
                "-i",
                &src,
                "-c:v",
                "libx264",
                "-profile:v",
                "high",
                "-preset",
                "veryfast",
                "-x264-params",
                "bframes=3:b-pyramid=normal:keyint=24:min-keyint=24:scenecut=0",
                "-pix_fmt",
                "yuv420p",
            ],
        ),
        "hevc" => (
            format!("hevc_main_{h}.mp4"),
            vec![
                "-f",
                "lavfi",
                "-i",
                &src,
                "-c:v",
                "libx265",
                "-preset",
                "ultrafast",
                "-tag:v",
                "hvc1",
                "-x265-params",
                "log-level=error:bframes=4:keyint=24:min-keyint=24:scenecut=0:open-gop=1",
                "-pix_fmt",
                "yuv420p",
            ],
        ),
        _ => (
            format!("hevc_main10_{h}.mp4"),
            vec![
                "-f",
                "lavfi",
                "-i",
                &src,
                "-c:v",
                "libx265",
                "-preset",
                "ultrafast",
                "-profile:v",
                "main10",
                "-tag:v",
                "hvc1",
                "-x265-params",
                "log-level=error:bframes=4:keyint=24:min-keyint=24:scenecut=0",
                "-pix_fmt",
                "yuv420p10le",
            ],
        ),
    };
    let _ = w;
    fixture(ff, &name, &args)
}

fn large(codec: &str, size: &str) {
    let ff = filmcraft_testkit::require_ffmpeg!();
    let Some(path) = large_fixture(&ff, codec, size) else { return };
    parity(&format!("{codec} {size}"), &read_stream(&path));
}

#[test]
fn h264_1080p_and_2160p_are_bit_exact() {
    large("h264", "1920x1080");
    large("h264", "3840x2160");
}

#[test]
fn hevc_main_1080p_and_2160p_are_bit_exact() {
    large("hevc", "1920x1080");
    large("hevc", "3840x2160");
}

#[test]
fn hevc_main10_1080p_and_2160p_are_bit_exact() {
    large("hevc10", "1920x1080");
    large("hevc10", "3840x2160");
}

#[test]
fn mid_stream_failure_continues_in_software() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    for (name, s) in small_streams(&ff) {
        let name = name.as_str();
        let info = filmcraft_platform::media_foundation::stream_info(&s.entry).unwrap();
        let Ok(_) = MfDecoder::new(info.clone()) else {
            eprintln!("SKIPPED: no Media Foundation hardware decoder for {name}");
            continue;
        };
        let reference = decode_all(software(&s).as_mut(), &s.samples);
        assert!(!reference.is_empty(), "{name}");
        // fail at the first sample, inside the first GOP, at a sync sample and just after one
        let k = (1..s.samples.len()).find(|&i| s.sync[i]).unwrap();
        for fail_at in [0, 5, k, k + 1, k + 9] {
            let mut vt = MfDecoder::new(info.clone()).unwrap();
            vt.fail_after(fail_at as u64);
            let mut d = HybridDecoder::new(Box::new(vt), s.entry.clone(), info.clone());
            let before = filmcraft_codecs::hw::hw_stats().fallbacks;
            let out = decode_all(&mut d, &s.samples);
            assert!(!d.is_hardware(), "{name}: switched to software");
            assert!(filmcraft_codecs::hw::hw_stats().fallbacks > before, "{name}: fallback counted");
            assert_same(&format!("{name} failing at sample {fail_at}"), &out, &reference);
            // the instance stays in software across seeks
            d.reset();
            assert_same(&format!("{name} after the fallback and a reset"), &decode_all(&mut d, &s.samples), &reference);
        }
    }
}

/// Run `f` on a thread; fail if it panics or takes longer than `limit`.
fn bounded(what: &str, limit: Duration, f: impl FnOnce() + Send + 'static) {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        let _ = tx.send(r.is_ok());
    });
    match rx.recv_timeout(limit) {
        Ok(true) => {}
        Ok(false) => panic!("{what}: panicked"),
        Err(_) => panic!("{what}: hung"),
    }
}

#[test]
fn damaged_samples_and_parameter_sets_never_crash_or_hang() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    for (name, s) in small_streams(&ff) {
        let name = name.as_str();
        if hardware(&s).is_none() {
            continue;
        }
        // damaged samples (bit flips, truncation, corrupt length prefixes) through the hybrid
        for seed in 1..=6u64 {
            let samples = s.samples.clone();
            let entry = s.entry.clone();
            bounded(&format!("{name} seed {seed}"), Duration::from_secs(60), move || {
                let mut seed = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
                let mut d = filmcraft_platform::media_foundation_factory(&entry).unwrap().unwrap();
                for (i, (smp, pts)) in samples.iter().enumerate().take(40) {
                    let mut m = smp.clone();
                    match xorshift(&mut seed) % 4 {
                        0 => {
                            for _ in 0..1 + xorshift(&mut seed) % 8 {
                                let at = (xorshift(&mut seed) as usize) % m.len().max(1);
                                if let Some(b) = m.get_mut(at) {
                                    *b ^= 1 << (xorshift(&mut seed) % 8);
                                }
                            }
                        }
                        1 => m.truncate((xorshift(&mut seed) as usize) % m.len().max(1)),
                        2 if m.len() > 4 => m[..4].copy_from_slice(&(xorshift(&mut seed) as u32).to_be_bytes()),
                        _ => {}
                    }
                    let _ = d.decode(&m, *pts);
                    if i % 13 == 12 {
                        d.reset();
                    }
                }
                let _ = d.flush();
            });
        }
        // damaged parameter sets: the factory declines or the decoder errors / falls back
        let rec = match &s.entry.codec {
            filmcraft_isobmff::CodecConfig::Avc(a) => a.to_bytes(),
            filmcraft_isobmff::CodecConfig::Hevc(c) => c.to_bytes(),
            filmcraft_isobmff::CodecConfig::Av1(c) => {
                damaged_av1c(name, &s, c);
                continue;
            }
            _ => continue,
        };
        let hevc = matches!(s.entry.codec, filmcraft_isobmff::CodecConfig::Hevc(_));
        let mut seed = 0x1234_5678u64;
        for round in 0..24 {
            let mut r = rec.clone();
            if round % 3 == 2 {
                r.truncate(r.len() * (round + 1) / 30);
            } else {
                for _ in 0..1 + round % 4 {
                    let at = 6 + (xorshift(&mut seed) as usize) % r.len().saturating_sub(6).max(1);
                    if let Some(b) = r.get_mut(at) {
                        *b ^= 1 << (xorshift(&mut seed) % 8);
                    }
                }
            }
            let samples: Vec<_> = s.samples.iter().take(12).cloned().collect();
            bounded(&format!("{name} record round {round}"), Duration::from_secs(60), move || {
                let Some(info) = (if hevc { NalStreamInfo::from_hvcc(&r) } else { NalStreamInfo::from_avcc(&r) }).ok() else { return };
                let Ok(mut vt) = MfDecoder::new(info) else { return };
                for (smp, pts) in &samples {
                    if vt.decode(smp, *pts).is_err() {
                        break;
                    }
                }
                let _ = vt.flush();
            });
        }
    }
}

/// 4:2:2 (which our HEVC decoder does not decode): when Media Foundation takes it, its pictures must
/// match ffmpeg's decode exactly; when it does not, the factory declines.
#[test]
fn hevc_422_10bit_matches_ffmpeg_when_the_hardware_takes_it() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    let args = [
        "-f",
        "lavfi",
        "-i",
        "testsrc2=s=640x360:r=24:d=1,noise=alls=12:allf=t",
        "-c:v",
        "libx265",
        "-preset",
        "fast",
        "-tag:v",
        "hvc1",
        "-x265-params",
        "log-level=error:bframes=3:keyint=12:min-keyint=12:scenecut=0",
        "-pix_fmt",
        "yuv422p10le",
    ];
    let Some(path) = fixture(&ff, "hevc_422_10.mp4", &args) else { return };
    let s = read_stream(&path);
    let Some(mut hw) = hardware(&s) else { return };
    let out = decode_all(hw.as_mut(), &s.samples);
    let o =
        std::process::Command::new(&ff).args(["-v", "error", "-i", path.to_str().unwrap(), "-f", "rawvideo", "-pix_fmt", "yuv422p10le", "-"]).output().unwrap();
    let (w, h) = (640usize, 360usize);
    let fsize = (w * h + 2 * (w / 2) * h) * 2;
    assert_eq!(out.len(), o.stdout.len() / fsize, "frame count");
    for (i, f) in out.iter().enumerate() {
        let raw: Vec<u16> = o.stdout[i * fsize..(i + 1) * fsize].as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
        let filmcraft_frame::PixelData::Yuv16 { planes, chroma, bits, .. } = &f.frame.data else { panic!("16-bit planes") };
        assert_eq!((*chroma, *bits), (filmcraft_frame::Chroma::C422, 10));
        let (y, c) = (w * h, (w / 2) * h);
        assert!(planes[0][..] == raw[..y] && planes[1][..] == raw[y..y + c] && planes[2][..] == raw[y + c..], "frame {i} differs from ffmpeg");
    }
}

/// Creating and dropping decoders again and again (every clip on a timeline makes one) neither
/// fails nor leaks Direct3D / Media Foundation objects into the next one.
#[test]
fn repeated_initialisation() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    let Some(path) = named(&ff, "h264_high.mp4") else { return };
    let s = read_stream(&path);
    let reference = decode_all(software(&s).as_mut(), &s.samples[..13]);
    for round in 0..40 {
        let Some(mut hw) = hardware(&s) else { return };
        if round % 8 == 0 {
            assert_same(&format!("round {round}"), &decode_all(hw.as_mut(), &s.samples[..13]), &reference);
        }
    }
}

/// Several decoders at once on different threads (the frame workers) share the device and give the
/// software decoder's pictures.
#[test]
fn concurrent_decoders_share_the_device() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    let jobs: Vec<_> = ["h264_high.mp4", "hevc_main.mp4", "hevc_main10.mp4", "h264_high.mp4", "hevc_main.mp4"]
        .into_iter()
        .filter_map(|n| named(&ff, n))
        .map(|path| {
            std::thread::spawn(move || {
                let s = read_stream(&path);
                let Some(mut hw) = hardware(&s) else { return };
                let n = s.samples.len().min(40);
                let a = decode_all(hw.as_mut(), &s.samples[..n]);
                hw.reset();
                let b = decode_all(hw.as_mut(), &s.samples[..n]);
                let c = decode_all(software(&s).as_mut(), &s.samples[..n]);
                assert_same("concurrent", &a, &c);
                assert_same("concurrent, after a reset", &b, &c);
            })
        })
        .collect();
    for j in jobs {
        j.join().unwrap();
    }
}

/// A decoder dropped, used and moved between threads (decoders migrate between frame workers).
#[test]
fn decoder_moves_between_threads() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    let Some(path) = named(&ff, "hevc_main.mp4") else { return };
    let s = read_stream(&path);
    let Some(mut hw) = hardware(&s) else { return };
    let reference = decode_all(software(&s).as_mut(), &s.samples[..30]);
    let samples = s.samples.clone();
    let (hw, out) = std::thread::spawn(move || {
        let out = decode_all(hw.as_mut(), &samples[..30]);
        (hw, out)
    })
    .join()
    .unwrap();
    assert_same("first thread", &out, &reference);
    let mut hw = hw;
    hw.reset();
    let samples = s.samples.clone();
    let out = std::thread::spawn(move || decode_all(hw.as_mut(), &samples[..30])).join().unwrap();
    assert_same("second thread", &out, &reference);
}

// ---- VP9 and AV1 (frame-coded streams: vpcC / av1C) ----

/// A VP9 / AV1 fixture with hidden reference frames (VP9 alt-ref superframes, AV1 alt-ref and
/// show_existing_frame), two GOPs: `codec` is `vp9`, `vp9p2` (10-bit), `av1` or `av1p10`.
fn frame_fixture(ff: &std::path::Path, codec: &str, size: &str) -> Option<std::path::PathBuf> {
    let (_, h) = size.split_once('x')?;
    let src = format!("testsrc2=s={size}:r=24:d=2,noise=alls=12:allf=t");
    let (name, args): (String, Vec<&str>) = match codec {
        "vp9" => (
            format!("vp9_p0_{h}.mp4"),
            vec![
                "-f",
                "lavfi",
                "-i",
                &src,
                "-c:v",
                "libvpx-vp9",
                "-profile:v",
                "0",
                "-b:v",
                "0",
                "-crf",
                "32",
                "-deadline",
                "good",
                "-cpu-used",
                "8",
                "-g",
                "24",
                "-auto-alt-ref",
                "1",
                "-lag-in-frames",
                "8",
                "-row-mt",
                "1",
                "-pix_fmt",
                "yuv420p",
            ],
        ),
        "vp9p2" => (
            format!("vp9_p2_{h}.mp4"),
            vec![
                "-f",
                "lavfi",
                "-i",
                &src,
                "-c:v",
                "libvpx-vp9",
                "-profile:v",
                "2",
                "-b:v",
                "0",
                "-crf",
                "32",
                "-deadline",
                "good",
                "-cpu-used",
                "8",
                "-g",
                "24",
                "-auto-alt-ref",
                "1",
                "-lag-in-frames",
                "8",
                "-row-mt",
                "1",
                "-pix_fmt",
                "yuv420p10le",
            ],
        ),
        "av1" => (
            format!("av1_p0_{h}.mp4"),
            vec![
                "-f",
                "lavfi",
                "-i",
                &src,
                "-c:v",
                "libaom-av1",
                "-crf",
                "34",
                "-b:v",
                "0",
                "-cpu-used",
                "8",
                "-row-mt",
                "1",
                "-g",
                "24",
                "-lag-in-frames",
                "8",
                "-pix_fmt",
                "yuv420p",
            ],
        ),
        _ => (
            format!("av1_p0_10bit_{h}.mp4"),
            vec![
                "-f",
                "lavfi",
                "-i",
                &src,
                "-c:v",
                "libaom-av1",
                "-crf",
                "34",
                "-b:v",
                "0",
                "-cpu-used",
                "8",
                "-row-mt",
                "1",
                "-g",
                "24",
                "-lag-in-frames",
                "8",
                "-pix_fmt",
                "yuv420p10le",
            ],
        ),
    };
    fixture(ff, &name, &args)
}

fn frame_parity(codec: &str, sizes: &[&str]) {
    let ff = filmcraft_testkit::require_ffmpeg!();
    for size in sizes {
        let Some(path) = frame_fixture(&ff, codec, size) else { continue };
        parity(&format!("{codec} {size}"), &read_stream(&path));
    }
}

#[test]
fn vp9_profile_0_is_bit_exact() {
    frame_parity("vp9", &["640x360", "1920x1080", "3840x2160"]);
}

#[test]
fn vp9_profile_2_10bit_is_bit_exact() {
    frame_parity("vp9p2", &["640x360", "1920x1080", "3840x2160"]);
}

#[test]
fn av1_8bit_is_bit_exact() {
    frame_parity("av1", &["640x360", "1920x1080", "3840x2160"]);
}

#[test]
fn av1_10bit_is_bit_exact() {
    frame_parity("av1p10", &["640x360", "1920x1080", "3840x2160"]);
}

/// Damaged `av1C` sequence headers (bit flips, truncation): the backend declines or the decoder
/// errors / falls back, never crashes or hangs.
fn damaged_av1c(name: &str, s: &Stream, c: &filmcraft_isobmff::Av1Config) {
    let mut seed = 0x9E37_79B9u64;
    for round in 0..24 {
        let mut cfg = c.clone();
        if round % 3 == 2 {
            cfg.config_obus.truncate(cfg.config_obus.len() * (round + 1) / 30);
        } else {
            for _ in 0..1 + round % 4 {
                let at = (xorshift(&mut seed) as usize) % cfg.config_obus.len().max(1);
                if let Some(b) = cfg.config_obus.get_mut(at) {
                    *b ^= 1 << (xorshift(&mut seed) % 8);
                }
            }
        }
        let mut entry = s.entry.clone();
        entry.codec = filmcraft_isobmff::CodecConfig::Av1(cfg);
        let samples: Vec<_> = s.samples.iter().take(12).cloned().collect();
        bounded(&format!("{name} av1C round {round}"), Duration::from_secs(60), move || {
            let Some(info) = filmcraft_platform::media_foundation::stream_info(&entry) else { return };
            let Ok(mut d) = MfDecoder::new(info) else { return };
            for (smp, pts) in &samples {
                if d.decode(smp, *pts).is_err() {
                    break;
                }
            }
            let _ = d.flush();
        });
    }
}

/// A key frame of another size (VP9) / a sequence header unlike the `av1C` one (AV1) appearing in
/// the middle of a stream is something the hardware session was not set up for: the hybrid decoder
/// continues with the software decoder, whose output is the reference.
#[test]
fn in_band_format_changes_fall_back_to_software() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    for codec in ["vp9", "av1"] {
        let (Some(big), Some(small)) = (frame_fixture(&ff, codec, "1920x1080"), frame_fixture(&ff, codec, "640x360")) else { continue };
        let (a, b) = (read_stream(&big), read_stream(&small));
        let Some(mut hw) = hardware(&a) else { continue };
        let mut sw = software(&a);
        // (the second stream's pictures come later in time, as in a real stream)
        let samples: Vec<_> = a.samples[..8].iter().cloned().chain(b.samples[..8].iter().map(|(d, p)| (d.clone(), p + 100_000))).collect();
        let before = filmcraft_codecs::hw::hw_stats().fallbacks;
        let got = decode_all(hw.as_mut(), &samples);
        let want = decode_all(sw.as_mut(), &samples);
        assert!(filmcraft_codecs::hw::hw_stats().fallbacks > before, "{codec}: the change was counted as a fallback");
        assert!(!hw.name().starts_with("Media Foundation"), "{codec}: continued in {}", hw.name());
        assert_same(&format!("{codec} 1080p then 360p"), &got, &want);
        assert!(got.iter().any(|f| f.frame.width == 640) && got.iter().any(|f| f.frame.width == 1920), "{codec}: both sizes came out");
    }
}
