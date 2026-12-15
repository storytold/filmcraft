//! OS media integration (layer L5): hardware video decoding and encoding through the operating
//! system's codecs.
//!
//! [`register`] puts the platform's hardware decoder factory in front of FilmCraft's own decoders
//! (`filmcraft_codecs::register_video_decoder`). Today that is VideoToolbox on macOS for H.264
//! (`avcC`) and HEVC (`hvcC`) streams, 8- and 10-bit, 4:2:0 and 4:2:2; Media Foundation / DXVA on
//! Windows; NVDEC ([`nvdec`], NVIDIA's driver) and VA-API ([`vaapi`]) on Linux for H.264, HEVC
//! and VP9; on other systems (and on
//! Linux with neither) registration does nothing and reports [`Availability::Unavailable`]. It also registers a
//! hardware H.264 encoder factory (`filmcraft_export::register_encoder`) that only acts when an
//! export asks for it (`ExportSettings::hardware_encoding` = `Auto`), see `hardware_encode`; on
//! macOS and on Windows (NVENC, [`nvenc`]) it also makes the H.265 export format available, and on Windows
//! (Main 10) lets HDR sequences export as HDR H.265.
//!
//! Hardware decoding never makes a file undecodable:
//!
//! - the factory declines (falls through to the software decoder) when Settings ▸ Playback ▸
//!   Hardware decoding is Off (`filmcraft_codecs::hw::set_hardware_decoding`), when the stream's
//!   format is one the hardware path does not take, or when the OS cannot create a hardware
//!   session for it (profile, size, no hardware decoder);
//! - a decoder that fails mid-stream switches to the software decoder transparently
//!   ([`HybridDecoder`]) and logs it.
//!
//! Pictures are the software decoder's: same planes (bit-exact on the parity fixtures), colour,
//! pixel aspect, pts and presentation order, so the two are interchangeable.
//!
//! This is the one crate allowed to use `unsafe` (OS FFI), and only in its FFI modules
//! (docs/adr/0001-platform-ffi.md).

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable))]

// Used by the Windows (and, for `biplanar`, Linux) decoders; compiled everywhere so their tests run
// on every system.
#[cfg(target_os = "windows")]
pub mod amf;
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
mod annexb;
#[cfg_attr(not(any(target_os = "windows", target_os = "linux")), allow(dead_code))]
mod biplanar;
pub mod display_color;
#[cfg(target_os = "macos")]
pub mod hardware_encode;
pub mod hybrid;
#[cfg(target_os = "windows")]
pub mod media_foundation;
pub mod memory;
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
pub mod nvdec;
#[cfg(any(target_os = "windows", all(target_os = "linux", target_pointer_width = "64")))]
pub mod nvenc;
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub mod thread_priority;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub mod vaapi;
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub mod videotoolbox;
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub mod videotoolbox_encode;

pub use hybrid::HybridDecoder;
pub use memory::total_physical_memory;

/// What [`register`] made available.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Availability {
    /// A hardware decoder factory was registered (its name).
    Available(&'static str),
    /// Nothing to register on this system (why).
    Unavailable(&'static str),
}

/// Register the platform's hardware video decoders and scale the default GOP frame budget
/// with physical RAM (call once at startup; repeated calls are harmless). Streams they do not
/// take, and every stream while hardware decoding is Off, keep using FilmCraft's own decoders.
pub fn register() -> Availability {
    static MEM_BUDGET_INIT: std::sync::Once = std::sync::Once::new();
    MEM_BUDGET_INIT.call_once(|| {
        if let Some(total_bytes) = memory::total_physical_memory() {
            let budget = memory::default_frame_budget_for_ram(total_bytes);
            let gib = total_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
            log::info!("System RAM: {:.1} GiB, configured GOP frame budget: {} MB", gib, budget >> 20);
            filmcraft_codecs::set_frame_budget(budget);
        }
    });

    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    {
        filmcraft_export::register_encoder(nvenc::export::factory);
    }
    #[cfg(target_os = "macos")]
    {
        filmcraft_codecs::register_video_decoder(videotoolbox_factory);
        filmcraft_export::register_encoder(hardware_encode::videotoolbox_encoder_factory);
        filmcraft_export::register_background_thread_start(|| {
            // a thread the system refuses to lower runs at the default priority, as before ADR 0002
            if let Err(e) = thread_priority::lower_current_thread() {
                log::debug!("could not lower a background thread's priority: {e}");
            }
        });
        filmcraft_export::register_format_probe(filmcraft_export::Format::Hevc, hardware_encode::hevc_available);
        // the probe creates a hardware session (about 0.1 s): answer it now, off the UI thread,
        // before the first draw of the format list asks
        hardware_encode::warm_hevc_probe();
        filmcraft_codecs::hw::set_hw_backend("VideoToolbox");
        Availability::Available("VideoToolbox")
    }
    // Export ▸ H.265: NVENC and AMD AMF are FilmCraft's hardware encoders on Windows
    // (AMD AMF AV1 export is deferred to a follow-up pending RDNA 3/4 hardware verification).
    #[cfg(target_os = "windows")]
    {
        filmcraft_export::register_format_probe(filmcraft_export::Format::Hevc, nvenc::hevc_available);
        filmcraft_export::register_format_probe(filmcraft_export::Format::Hevc, amf::hevc_available);
        // HDR sequences export as HEVC Main 10 (PQ / HLG) only where an encoder has a 10-bit encoder
        filmcraft_export::register_hdr_probe(filmcraft_export::Format::Hevc, nvenc::hevc_hdr_available);
        filmcraft_export::register_hdr_probe(filmcraft_export::Format::Hevc, amf::hevc_hdr_available);
        filmcraft_export::register_format_probe(filmcraft_export::Format::Av1, nvenc::av1_available);
        filmcraft_export::register_hdr_probe(filmcraft_export::Format::Av1, nvenc::av1_hdr_available);
        filmcraft_export::register_cqp_probe(filmcraft_export::Format::H264, nvenc::available);
        filmcraft_export::register_cqp_probe(filmcraft_export::Format::Hevc, nvenc::hevc_available);
        nvenc::warm_hevc_probe();
        amf::warm_hevc_probe();
        nvenc::warm_av1_probe();
    }
    #[cfg(target_os = "windows")]
    {
        static ENCODERS: std::sync::Once = std::sync::Once::new();
        // Hardware encoders in front of the software encoder. Each registration goes in front of
        // the ones before it, so AMF is asked first; it steps aside for H.264 and H.265 where NVENC
        // is present (`amf::export::factory`), so a machine with an AMD iGPU as its default adapter
        // and an NVIDIA card encodes on the card. Asking NVENC first instead would count its
        // "no NVIDIA GPU" answer as a declined hardware export on every AMD machine.
        ENCODERS.call_once(|| {
            filmcraft_export::register_encoder(nvenc::export::factory);
            filmcraft_export::register_encoder(amf::export::factory);
        });
        filmcraft_codecs::register_video_decoder(media_foundation_factory);
        filmcraft_codecs::hw::set_hw_backend("Media Foundation");
        Availability::Available("Media Foundation")
    }
    #[cfg(target_os = "linux")]
    {
        static ONCE: std::sync::Once = std::sync::Once::new();
        let mut available = match vaapi::va::probe() {
            Ok(driver) => {
                ONCE.call_once(|| log::info!("hardware decoding through VA-API: {driver}"));
                filmcraft_codecs::register_video_decoder(vaapi_factory);
                filmcraft_codecs::hw::set_hw_backend("VA-API");
                Availability::Available("VA-API")
            }
            Err(why) => {
                log::info!("no VA-API hardware decoding: {why}");
                Availability::Unavailable("no VA-API driver (libva and a DRM render node) and no NVIDIA driver (NVDEC)")
            }
        };
        // NVIDIA's proprietary driver has no VA-API of its own: NVDEC goes in front, and what it
        // declines still reaches VA-API (a second GPU) and then the software decoders
        #[cfg(target_pointer_width = "64")]
        match nvdec::cuvid::probe() {
            Ok(driver) => {
                static NVDEC: std::sync::Once = std::sync::Once::new();
                NVDEC.call_once(|| log::info!("hardware decoding through NVDEC: {driver}"));
                filmcraft_codecs::register_video_decoder(nvdec_factory);
                filmcraft_codecs::hw::set_hw_backend("NVDEC");
                available = Availability::Available("NVDEC");
            }
            Err(why) => log::info!("no NVDEC hardware decoding: {why}"),
        }
        // NVENC's H.264 encoder factory is already registered above for 64-bit Linux; what is missing is
        // H.265. The format is available where a small HEVC session opens, and HDR sequences export
        // as HEVC Main 10 (PQ / HLG) only where NVENC has a 10-bit encoder; elsewhere they are
        // tone-mapped to SDR, as on macOS.
        //
        // The probe is deliberately **not** warmed here, as it is on Windows. Warming starts a
        // thread that opens a hardware session, and the CLI is short-lived: a fast export finishes
        // and the process exits while the probe is still inside the driver, whose exit handler then
        // waits on a join that the probe cannot reach because it is on a driver mutex. Measured by
        // @tydude001 on Linux with an NVIDIA GPU, `filmcraft-cli --test cli` hung in 21 of 45 runs
        // with the thread started and in 0 of 45 without it. Whoever answers that properly should
        // join the probe before shutdown rather than not starting it.
        #[cfg(target_pointer_width = "64")]
        {
            filmcraft_export::register_format_probe(filmcraft_export::Format::Hevc, nvenc::hevc_available);
            filmcraft_export::register_hdr_probe(filmcraft_export::Format::Hevc, nvenc::hevc_hdr_available);
        }
        available
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        Availability::Unavailable("no hardware video decoder for this system yet")
    }
}

/// Whether [`register`] has put a hardware decoder factory in front of our decoders.
pub fn registered() -> bool {
    #[cfg(target_os = "macos")]
    {
        filmcraft_codecs::video_decoder_registered(videotoolbox_factory)
    }
    #[cfg(target_os = "windows")]
    {
        filmcraft_codecs::video_decoder_registered(media_foundation_factory)
    }
    #[cfg(target_os = "linux")]
    {
        #[cfg(target_pointer_width = "64")]
        if filmcraft_codecs::video_decoder_registered(nvdec_factory) {
            return true;
        }
        filmcraft_codecs::video_decoder_registered(vaapi_factory)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        false
    }
}

/// Whether this system's hardware decoder takes the stream of `entry` (whatever the Hardware
/// decoding setting says): diagnostics and tests.
pub fn hardware_decoder_for(entry: &filmcraft_isobmff::SampleEntry) -> bool {
    #[cfg(target_os = "macos")]
    {
        filmcraft_codecs::hw::NalStreamInfo::from_entry(entry).and_then(|r| r.ok()).is_some_and(|info| videotoolbox::VtDecoder::new(info).is_ok())
    }
    #[cfg(target_os = "windows")]
    {
        media_foundation::stream_info(entry).is_some_and(|info| media_foundation::MfDecoder::new(info).is_ok())
    }
    #[cfg(target_os = "linux")]
    {
        filmcraft_codecs::hw::NalStreamInfo::from_entry(entry).and_then(|r| r.ok()).is_some_and(|info| {
            #[cfg(target_pointer_width = "64")]
            if nvdec::NvDecoder::new(info.clone()).is_ok() {
                return true;
            }
            vaapi::VaDecoder::new(filmcraft_codecs::hw::StreamInfo::Nal(info)).is_ok()
        }) || filmcraft_codecs::hw::FrameStreamInfo::from_entry(entry).and_then(|r| r.ok()).is_some_and(|info| {
            // VaDecoder::new's VP9 pre-filter accepts either profile, because a WebM entry
            // may carry Profile 0 defaults for a Profile 2 stream (settled at its first key
            // frame, in vp9_session): from it alone this would claim the entry's profile on
            // a driver that decodes only the other one. This answer is for the entry, so
            // require the entry's exact declared profile, by the same probe vp9_session
            // uses (no session is made to ask). The decoder itself is unchanged.
            info.codec == filmcraft_codecs::hw::FrameCodec::Vp9
                && vaapi::vp9_driver_supports(info.profile, info.bit_depth)
                && vaapi::VaDecoder::new(filmcraft_codecs::hw::StreamInfo::Frame(info)).is_ok()
        })
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        let _ = entry;
        false
    }
}

/// The VideoToolbox factory: a [`HybridDecoder`] around [`videotoolbox::VtDecoder`] for `avcC` /
/// `hvcC` streams VideoToolbox can decode in hardware, `None` otherwise.
#[cfg(target_os = "macos")]
pub fn videotoolbox_factory(entry: &filmcraft_isobmff::SampleEntry) -> Option<filmcraft_codecs::Result<Box<dyn filmcraft_codecs::VideoDecoder>>> {
    if !filmcraft_codecs::hw::hardware_decoding() {
        return None;
    }
    let info = filmcraft_codecs::hw::NalStreamInfo::from_entry(entry)?.ok()?;
    match videotoolbox::VtDecoder::new(info.clone()) {
        Ok(vt) => Some(Ok(Box::new(HybridDecoder::new(Box::new(vt), entry.clone(), info)))),
        Err(why) => {
            log::info!("hardware decoding declined for {} video: {why}", entry.codec.name());
            filmcraft_codecs::hw::note_hw_declined_because("VideoToolbox", entry, &why);
            None
        }
    }
}

/// The Media Foundation factory: a [`HybridDecoder`] around [`media_foundation::MfDecoder`] for
/// H.264 / HEVC / VP9 / AV1 streams a Direct3D-aware decoder MFT can decode with DXVA on this
/// system's GPU, `None` otherwise.
#[cfg(target_os = "windows")]
pub fn media_foundation_factory(entry: &filmcraft_isobmff::SampleEntry) -> Option<filmcraft_codecs::Result<Box<dyn filmcraft_codecs::VideoDecoder>>> {
    if !filmcraft_codecs::hw::hardware_decoding() {
        return None;
    }
    let info = media_foundation::stream_info(entry)?;
    match media_foundation::MfDecoder::new(info.clone()) {
        Ok(mf) => Some(Ok(Box::new(HybridDecoder::new(Box::new(mf), entry.clone(), info)))),
        Err(why) => {
            log::info!("hardware decoding declined for {} video: {why}", entry.codec.name());
            filmcraft_codecs::hw::note_hw_declined_because("Media Foundation", entry, &why);
            None
        }
    }
}

/// The VA-API factory: a [`HybridDecoder`] around [`vaapi::VaDecoder`] for H.264, HEVC and VP9
/// streams this system's VA-API driver decodes, `None` otherwise (other codecs keep the
/// software decoders).
#[cfg(target_os = "linux")]
pub fn vaapi_factory(entry: &filmcraft_isobmff::SampleEntry) -> Option<filmcraft_codecs::Result<Box<dyn filmcraft_codecs::VideoDecoder>>> {
    if !filmcraft_codecs::hw::hardware_decoding() {
        return None;
    }
    // H.264 / HEVC: length-prefixed NAL streams via NalStreamInfo.
    if let Some(Ok(info)) = filmcraft_codecs::hw::NalStreamInfo::from_entry(entry) {
        match vaapi::VaDecoder::new(filmcraft_codecs::hw::StreamInfo::Nal(info.clone())) {
            Ok(va) => return Some(Ok(Box::new(HybridDecoder::new(Box::new(va), entry.clone(), filmcraft_codecs::hw::StreamInfo::Nal(info))))),
            Err(why) => {
                log::info!("hardware decoding declined for {} video: {why}", entry.codec.name());
                filmcraft_codecs::hw::note_hw_declined_because("VA-API", entry, &why);
                return None;
            }
        }
    }
    // VP9: frame-coded streams via FrameStreamInfo.
    if let Some(Ok(info)) = filmcraft_codecs::hw::FrameStreamInfo::from_entry(entry) {
        // AV1 has no VA-API front end yet: this backend never tries it, so it is not a
        // decline of the driver's (the software decoder keeps the stream).
        if info.codec == filmcraft_codecs::hw::FrameCodec::Av1 {
            return None;
        }
        match vaapi::VaDecoder::new(filmcraft_codecs::hw::StreamInfo::Frame(info.clone())) {
            Ok(va) => return Some(Ok(Box::new(HybridDecoder::new(Box::new(va), entry.clone(), filmcraft_codecs::hw::StreamInfo::Frame(info))))),
            Err(why) => {
                log::info!("hardware decoding declined for {} video: {why}", entry.codec.name());
                filmcraft_codecs::hw::note_hw_declined_because("VA-API", entry, &why);
                return None;
            }
        }
    }
    None
}

/// The NVDEC factory: a [`HybridDecoder`] around [`nvdec::NvDecoder`] for H.264 and HEVC streams
/// this system's NVIDIA GPU decodes, `None` otherwise (VA-API and the software decoders keep those).
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
pub fn nvdec_factory(entry: &filmcraft_isobmff::SampleEntry) -> Option<filmcraft_codecs::Result<Box<dyn filmcraft_codecs::VideoDecoder>>> {
    if !filmcraft_codecs::hw::hardware_decoding() {
        return None;
    }
    let info = filmcraft_codecs::hw::NalStreamInfo::from_entry(entry)?.ok()?;
    match nvdec::NvDecoder::new(info.clone()) {
        Ok(nv) => Some(Ok(Box::new(HybridDecoder::new(Box::new(nv), entry.clone(), info)))),
        Err(why) => {
            log::info!("NVDEC declined {} video: {why}", entry.codec.name());
            // with VA-API behind this factory, that one counts the decline (or takes the stream)
            if !filmcraft_codecs::video_decoder_registered(vaapi_factory) {
                filmcraft_codecs::hw::note_hw_declined_because("NVDEC", entry, &why);
            }
            None
        }
    }
}
