//! Exercise the actual resident output and its lazy CPU fallback with B-frames and a seek.

use filmcraft_codecs::{
    VideoDecoder,
    hw::{NalStreamInfo, StreamInfo},
};
use filmcraft_frame::{PixelData, with_resident_nv12};
use wgpu::{Backends, DeviceDescriptor, Instance, InstanceDescriptor};

use crate::nvdec::{NvDecoder, vulkan};

#[path = "../../../tests/it/common/mod.rs"]
mod fixtures;

#[test]
fn h264_4k_nvdec_feeds_vulkan_plane_textures_without_host_pixels() {
    if std::env::var_os("FILMCRAFT_TEST_NVDEC_VULKAN").is_none() {
        eprintln!("Set FILMCRAFT_TEST_NVDEC_VULKAN=1 on Linux with NVIDIA to require the hardware oracle");
        return;
    }
    let instance = Instance::new(InstanceDescriptor { backends: Backends::VULKAN, ..InstanceDescriptor::new_without_display_handle() });
    let adapters = pollster::block_on(instance.enumerate_adapters(Backends::VULKAN));
    let open = || {
        adapters
            .iter()
            .filter(|a| a.get_info().vendor == 0x10de)
            .find_map(|adapter| vulkan::open_device(adapter, &DeviceDescriptor::default()).expect("open interop device"))
            .expect("matching NVIDIA Vulkan device")
    };
    let (device, queue) = open();
    // first, so the process-wide bridge cannot have been set up by the matching pair
    let (other_device, other_queue) = open();
    assert!(vulkan::install(&device, &other_queue).is_none(), "a queue of another device must be refused");
    // A refused device must leave the bridge free for the matching device installed below.
    assert!(vulkan::install_on_other_gpu(&other_device, &other_queue).is_none(), "a device on another GPU than CUDA's must be refused");
    let enabled = vulkan::install(&device, &queue).expect("install the matching Vulkan device");

    let ffmpeg = filmcraft_testkit::ffmpeg().expect("ffmpeg required for the NVDEC oracle");
    // FilmCraft-generated Rec.709 test pattern with two closed GOPs and B-pictures.
    let path = fixtures::fixture(
        &ffmpeg,
        "nvdec_vulkan_4k.mp4",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=3840x2160:r=60",
            "-frames:v",
            "16",
            "-c:v",
            "libx264",
            "-threads",
            "4",
            "-preset",
            "veryfast",
            "-profile:v",
            "high",
            "-x264-params",
            "bframes=2:keyint=8:min-keyint=8:scenecut=0",
            "-pix_fmt",
            "yuv420p",
            "-color_range",
            "tv",
            "-colorspace",
            "bt709",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
        ],
    )
    .expect("4K H.264 fixture");
    let stream = fixtures::read_stream(&path);
    let info = NalStreamInfo::from_entry(&stream.entry).unwrap().unwrap();
    let mut reference = NvDecoder::new(StreamInfo::Nal(info.clone())).expect("NVDEC reference");
    let mut candidate = NvDecoder::new(StreamInfo::Nal(info)).expect("NVDEC Vulkan candidate");
    let second_key = stream.sync.iter().enumerate().skip(1).find(|(_, sync)| **sync).expect("second GOP").0;
    for start in [0, second_key] {
        let samples = &stream.samples[start..];
        reference.reset();
        candidate.reset();
        let expected = fixtures::decode_all(&mut reference, samples);
        let mut resident = with_resident_nv12(true, || fixtures::decode_all(&mut candidate, samples));
        assert_eq!(resident.len(), samples.len());
        for frame in &mut resident {
            let PixelData::Nv12(surface) = &frame.frame.data else { panic!("NVDEC fell back to the host") };
            assert!(surface.has_gpu_views(), "the playback worker would reject the imported picture");
            enabled.store(false, std::sync::atomic::Ordering::Release);
            let stale = surface.has_gpu_views();
            enabled.store(true, std::sync::atomic::Ordering::Release);
            assert!(!stale, "a disabled bridge must not hide lower tracks");
            frame.frame = frame.frame.cpu_pixels().expect("read Vulkan planes for comparison");
        }
        fixtures::assert_same("resident textures and CPU NVDEC", &resident, &expected);
    }
}
