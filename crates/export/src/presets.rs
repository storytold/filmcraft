//! Built-in export presets. These are FilmCraft's own functional definitions (names, sizes and
//! bitrates chosen by us for common delivery targets); no preset files from any other product are
//! used. User presets live in the engine (`<data dir>/export-presets.json`).

use filmcraft_time::FrameRate;
use serde::{Deserialize, Serialize};

use crate::settings::{
    AudioCodec, AudioSettings, BitrateMode, ExportEffects, H264Profile, LoudnessNormalization, MxfVideoCodec, Scaling, UncompressedPixelFormat,
};
use crate::{ExportSettings, Format};

/// A named set of export settings (`path` and `range` are left empty).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportPreset {
    pub name: String,
    /// Browser group: "Match Source", "Web & Social", "Broadcast", "Image Sequence", "Animated
    /// GIF", "Audio Only" (user presets default to "User").
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub description: String,
    pub settings: ExportSettings,
    /// Built in (not saved, cannot be deleted).
    #[serde(skip)]
    pub builtin: bool,
}

/// Name comparison key: case- and punctuation-insensitive (so `Match Source - Adaptive High
/// Bitrate` finds `Match Source – Adaptive High Bitrate`).
pub fn preset_key(name: &str) -> String {
    name.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// The default preset (Quick Export, a fresh Export mode).
pub const DEFAULT_PRESET: &str = "Match Source – Adaptive High Bitrate";

fn h264(size: Option<(u32, u32)>, kbps: u32, max_kbps: u32) -> ExportSettings {
    ExportSettings {
        format: Format::H264,
        frame_size: size,
        bitrate_kbps: kbps,
        max_bitrate_kbps: Some(max_kbps),
        bitrate_mode: BitrateMode::Vbr1Pass,
        audio: AudioSettings { codec: AudioCodec::Aac, sample_rate: Some(48_000), channels: 2, bitrate_kbps: 320, bits: 16, ..Default::default() },
        ..Default::default()
    }
}

fn av1(size: Option<(u32, u32)>, kbps: u32, max_kbps: u32) -> ExportSettings {
    ExportSettings {
        format: Format::Av1,
        frame_size: size,
        bitrate_kbps: kbps,
        max_bitrate_kbps: Some(max_kbps),
        bitrate_mode: BitrateMode::Vbr1Pass,
        audio: AudioSettings { codec: AudioCodec::Aac, sample_rate: Some(48_000), channels: 2, bitrate_kbps: 320, bits: 16, ..Default::default() },
        ..Default::default()
    }
}

/// Integrated loudness of the short-form presets: the level the video platforms play speech and
/// music at, so they neither turn the export down nor squash it.
pub const SHORT_FORM_LUFS: f64 = -14.0;
/// True-peak ceiling of the short-form presets, headroom for the platforms' own AAC encode.
pub const SHORT_FORM_PEAK_DBTP: f64 = -1.0;

/// H.264 1080×1920 (9:16) at the sequence's frame rate, scaled to fill, loudness normalized.
fn short_form(kbps: u32, max_kbps: u32) -> ExportSettings {
    let loudness = LoudnessNormalization { enabled: true, target_lufs: SHORT_FORM_LUFS, true_peak_dbtp: SHORT_FORM_PEAK_DBTP };
    ExportSettings { scaling: Scaling::ScaleToFill, effects: ExportEffects { loudness, ..Default::default() }, ..h264(Some((1080, 1920)), kbps, max_kbps) }
}

fn adaptive(bpp: f32) -> ExportSettings {
    ExportSettings { adaptive_bitrate: Some(bpp), max_bitrate_kbps: None, ..h264(None, 10_000, 0) }
}

/// H.264 High 10 at the sequence's size and constant quality `crf`: a 10-bit master or (all-intra)
/// intermediate.
fn high10(crf: f32, intra: bool) -> ExportSettings {
    ExportSettings {
        h264_profile: H264Profile::High10,
        h264_intra_only: intra,
        bitrate_mode: BitrateMode::Crf,
        crf,
        max_bitrate_kbps: None,
        render_at_max_depth: true,
        ..h264(None, 50_000, 0)
    }
}

fn mov(format: Format, profile: &str) -> ExportSettings {
    let mut s = ExportSettings {
        format,
        audio: AudioSettings { codec: AudioCodec::Pcm, sample_rate: Some(48_000), channels: 2, bitrate_kbps: 320, bits: 24, ..Default::default() },
        render_at_max_depth: true,
        ..Default::default()
    };
    match format {
        Format::ProRes => s.prores_profile = profile.into(),
        Format::Apv => s.apv_profile = profile.into(),
        // uncompressed has no profile: its pixel layout is [`UncompressedPixelFormat`]
        Format::Uncompressed => {}
        _ => s.dnx_profile = profile.into(),
    }
    s
}

/// An uncompressed QuickTime movie in the given pixel layout, 24-bit 48 kHz PCM.
fn uncompressed(layout: UncompressedPixelFormat) -> ExportSettings {
    ExportSettings { uncompressed_pixel_format: layout, ..mov(Format::Uncompressed, "") }
}

fn mxf(format: Format, codec: MxfVideoCodec, profile: &str) -> ExportSettings {
    let mut s = ExportSettings { mxf_video_codec: codec, ..mov(format, profile) };
    match codec {
        MxfVideoCodec::ProRes => s.prores_profile = profile.into(),
        MxfVideoCodec::Dnxhr => s.dnx_profile = profile.into(),
        MxfVideoCodec::H264 => {
            s.bitrate_kbps = 50_000;
            s.adaptive_bitrate = Some(0.3);
            s.bitrate_mode = BitrateMode::Vbr1Pass;
        }
    }
    s
}

fn audio_only(format: Format, bits: u16) -> ExportSettings {
    ExportSettings {
        format,
        audio: AudioSettings { codec: AudioCodec::Pcm, sample_rate: Some(48_000), channels: 2, bitrate_kbps: 0, bits, ..Default::default() },
        ..Default::default()
    }
}

fn p(name: &str, category: &str, description: &str, settings: ExportSettings) -> ExportPreset {
    ExportPreset { name: name.into(), category: category.into(), description: description.into(), settings, builtin: true }
}

/// Every built-in preset, in browser order.
pub fn builtin_presets() -> Vec<ExportPreset> {
    presets_for(crate::available(Format::Av1))
}

/// The built-in presets of a machine that can (`with_av1`) or cannot encode AV1.
fn presets_for(with_av1: bool) -> Vec<ExportPreset> {
    let ms = "Match Source";
    let web = "Web & Social";
    let bc = "Broadcast";
    let vertical = ExportSettings { scaling: Scaling::ScaleToFill, ..h264(Some((1080, 1920)), 12_000, 16_000) };
    let mut presets = vec![
        p(DEFAULT_PRESET, ms, "H.264 at the sequence's frame size and rate; bitrate adapts to the frame size (0.2 bits per pixel)", adaptive(0.2)),
        p("Match Source – Adaptive Medium Bitrate", ms, "H.264 at the sequence's frame size and rate; 0.1 bits per pixel", adaptive(0.1)),
        p("Match Source – Adaptive Low Bitrate", ms, "H.264 at the sequence's frame size and rate; 0.05 bits per pixel", adaptive(0.05)),
        p("High Quality 1080p HD", web, "H.264 1920×1080, VBR 1 pass, 20 Mbps target, AAC 320 kbps", h264(Some((1920, 1080)), 20_000, 24_000)),
        p("High Quality 2160p 4K", web, "H.264 3840×2160, VBR 1 pass, 60 Mbps target, AAC 320 kbps", h264(Some((3840, 2160)), 60_000, 72_000)),
        p("YouTube 1080p Full HD", web, "H.264 1920×1080 for video sharing sites, VBR 1 pass, 16 Mbps", h264(Some((1920, 1080)), 16_000, 20_000)),
        p("YouTube 2160p 4K Ultra HD", web, "H.264 3840×2160 for video sharing sites, VBR 1 pass, 45 Mbps", h264(Some((3840, 2160)), 45_000, 54_000)),
        p(
            "Vimeo 1080p Full HD",
            web,
            "H.264 1920×1080, VBR 2 pass, 18 Mbps",
            ExportSettings { bitrate_mode: BitrateMode::Vbr2Pass, ..h264(Some((1920, 1080)), 18_000, 24_000) },
        ),
        p(
            "Vimeo 2160p 4K Ultra HD",
            web,
            "H.264 3840×2160, VBR 2 pass, 50 Mbps",
            ExportSettings { bitrate_mode: BitrateMode::Vbr2Pass, ..h264(Some((3840, 2160)), 50_000, 65_000) },
        ),
        p("Social Vertical 1080×1920", web, "H.264 9:16 portrait for short-form social video, scaled to fill, 12 Mbps", vertical),
        p("TikTok 1080×1920", web, "H.264 9:16 portrait, scaled to fill, VBR 1 pass, 10 Mbps, loudness normalized to −14 LUFS", short_form(10_000, 12_000)),
        p(
            "Instagram Reels 1080×1920",
            web,
            "H.264 9:16 portrait, scaled to fill, VBR 1 pass, 8 Mbps, loudness normalized to −14 LUFS",
            short_form(8_000, 10_000),
        ),
        p(
            "YouTube Shorts 1080×1920",
            web,
            "H.264 9:16 portrait, scaled to fill, VBR 1 pass, 12 Mbps, loudness normalized to −14 LUFS",
            short_form(12_000, 16_000),
        ),
        p("Apple ProRes 422 HQ", bc, "QuickTime, ProRes 422 HQ, 24-bit 48 kHz PCM", mov(Format::ProRes, "hq")),
        p("Apple ProRes 422", bc, "QuickTime, ProRes 422, 24-bit 48 kHz PCM", mov(Format::ProRes, "standard")),
        p("Apple ProRes 422 LT", bc, "QuickTime, ProRes 422 LT, 24-bit 48 kHz PCM", mov(Format::ProRes, "lt")),
        p("Apple ProRes 422 Proxy", bc, "QuickTime, ProRes 422 Proxy, 24-bit 48 kHz PCM", mov(Format::ProRes, "proxy")),
        p("Apple ProRes 4444", bc, "QuickTime, ProRes 4444 (4:4:4), 24-bit 48 kHz PCM", mov(Format::ProRes, "4444")),
        p(
            "Apple ProRes 4444 with Alpha",
            bc,
            "QuickTime, ProRes 4444 (4:4:4) with alpha channel, 24-bit 48 kHz PCM",
            ExportSettings { alpha: true, ..mov(Format::ProRes, "4444") },
        ),
        p("Apple ProRes 4444 XQ", bc, "QuickTime, ProRes 4444 XQ (4:4:4), 24-bit 48 kHz PCM", mov(Format::ProRes, "4444xq")),
        p("Avid DNxHR HQ", bc, "QuickTime, DNxHR HQ (8-bit 4:2:2), 24-bit 48 kHz PCM", mov(Format::DnxHr, "hq")),
        p("Avid DNxHR SQ", bc, "QuickTime, DNxHR SQ (8-bit 4:2:2), 24-bit 48 kHz PCM", mov(Format::DnxHr, "sq")),
        p("Avid DNxHR LB", bc, "QuickTime, DNxHR LB (8-bit 4:2:2), 24-bit 48 kHz PCM", mov(Format::DnxHr, "lb")),
        p(
            "H.264 High 10 Master",
            bc,
            "H.264 High 10 (10-bit 4:2:0) at the sequence's size, constant quality CRF 16, AAC 320 kbps; a 10-bit master",
            high10(16.0, false),
        ),
        p(
            "H.264 High 10 Intra",
            bc,
            "H.264 High 10 Intra (10-bit 4:2:0, every frame a keyframe), CRF 12, AAC 320 kbps; an edit-friendly intermediate",
            high10(12.0, true),
        ),
        p("Uncompressed 8-bit 4:2:2 (UYVY)", bc, "QuickTime, uncompressed 8-bit 4:2:2 (2vuy), 24-bit 48 kHz PCM", uncompressed(UncompressedPixelFormat::Uyvy8)),
        p(
            "Uncompressed 10-bit 4:2:2 (v210)",
            bc,
            "QuickTime, uncompressed 10-bit 4:2:2 (v210) from an 8-bit SDR render, 24-bit 48 kHz PCM",
            uncompressed(UncompressedPixelFormat::V210),
        ),
        p("Uncompressed 8-bit RGB", bc, "QuickTime, uncompressed 24-bit RGB (raw), 24-bit 48 kHz PCM", uncompressed(UncompressedPixelFormat::Rgb24)),
        p("APV 422-10", bc, "QuickTime, APV 422-10 (10-bit 4:2:2), 24-bit 48 kHz PCM", mov(Format::Apv, "422-10")),
        p("APV 422-12", bc, "QuickTime, APV 422-12 (12-bit 4:2:2), 24-bit 48 kHz PCM", mov(Format::Apv, "422-12")),
        p("MXF OP1a DNxHR HQ", bc, "MXF OP1a, DNxHR HQ (8-bit 4:2:2), 24-bit 48 kHz PCM, start timecode", mxf(Format::MxfOp1a, MxfVideoCodec::Dnxhr, "hq")),
        p("MXF OP1a ProRes 422 HQ", bc, "MXF OP1a, ProRes 422 HQ, 24-bit 48 kHz PCM, start timecode", mxf(Format::MxfOp1a, MxfVideoCodec::ProRes, "hq")),
        p("MXF OP1a H.264", bc, "MXF OP1a, H.264 High long GOP (0.3 bits per pixel), 24-bit 48 kHz PCM", mxf(Format::MxfOp1a, MxfVideoCodec::H264, "")),
        p(
            "MXF OP-Atom DNxHR (Avid)",
            bc,
            "Avid-style OP-Atom: DNxHR HQ picture file plus one 24-bit 48 kHz PCM file per channel (_A1, _A2…)",
            mxf(Format::MxfOpAtom, MxfVideoCodec::Dnxhr, "hq"),
        ),
        p(
            "PNG Sequence",
            "Image Sequence",
            "Numbered PNG stills at the sequence's frame size",
            ExportSettings { format: Format::PngSequence, ..Default::default() },
        ),
        p("TIFF Sequence", "Image Sequence", "Numbered TIFF stills (RGB, 8-bit)", ExportSettings { format: Format::TiffSequence, ..Default::default() }),
        p("BMP Sequence", "Image Sequence", "Numbered BMP stills (24-bit)", ExportSettings { format: Format::BmpSequence, ..Default::default() }),
        p("JPEG Sequence", "Image Sequence", "Numbered JPEG stills (quality 90)", ExportSettings { format: Format::JpegSequence, ..Default::default() }),
        p(
            "Targa Sequence",
            "Image Sequence",
            "Numbered Targa stills (24-bit, uncompressed)",
            ExportSettings { format: Format::TgaSequence, ..Default::default() },
        ),
        p("DPX Sequence", "Image Sequence", "Numbered DPX stills (10-bit RGB)", ExportSettings { format: Format::DpxSequence, ..Default::default() }),
        p(
            "OpenEXR Sequence",
            "Image Sequence",
            "Numbered OpenEXR stills (half float, linear, uncompressed)",
            ExportSettings { format: Format::ExrSequence, ..Default::default() },
        ),
        p(
            "Animated GIF 640×360",
            "Animated GIF",
            "Looping GIF, 640×360 at 15 fps",
            ExportSettings { format: Format::Gif, frame_size: Some((640, 360)), frame_rate: Some(FrameRate::new(15, 1)), ..Default::default() },
        ),
        p("Waveform Audio 48 kHz 16-bit", "Audio Only", "WAV, stereo 48 kHz 16-bit PCM", audio_only(Format::Wav, 16)),
        p("Waveform Audio 48 kHz 24-bit", "Audio Only", "WAV, stereo 48 kHz 24-bit PCM", audio_only(Format::Wav, 24)),
        p("AIFF 48 kHz 16-bit", "Audio Only", "AIFF, stereo 48 kHz 16-bit PCM", audio_only(Format::Aiff, 16)),
        p(
            "AAC Audio 48 kHz 320 kbps",
            "Audio Only",
            "MPEG-4 audio (.m4a), stereo 48 kHz AAC-LC at 320 kbps",
            ExportSettings {
                format: Format::Aac,
                audio: AudioSettings { codec: AudioCodec::Aac, sample_rate: Some(48_000), channels: 2, bitrate_kbps: 320, bits: 16, ..Default::default() },
                ..Default::default()
            },
        ),
        p(
            "MP3 48 kHz 320 kbps",
            "Audio Only",
            "MPEG audio (.mp3), joint stereo 48 kHz at 320 kbps",
            ExportSettings {
                format: Format::Mp3,
                audio: AudioSettings { codec: AudioCodec::Mp3, sample_rate: Some(48_000), channels: 2, bitrate_kbps: 320, bits: 16, ..Default::default() },
                ..Default::default()
            },
        ),
        p("FLAC 48 kHz 24-bit", "Audio Only", "FLAC, stereo 48 kHz 24-bit, lossless", audio_only(Format::Flac, 24)),
    ];
    if with_av1 {
        // beside their group: a group is listed once
        let at = presets.iter().rposition(|preset| preset.category == web).map_or(presets.len(), |last| last + 1);
        let av1 = [
            p("AV1 1080p Full HD", web, "AV1 1920×1080, VBR 1 pass, 14 Mbps target, AAC 320 kbps", av1(Some((1920, 1080)), 14_000, 18_000)),
            p("AV1 2160p 4K Ultra HD", web, "AV1 3840×2160, VBR 1 pass, 35 Mbps target, AAC 320 kbps", av1(Some((3840, 2160)), 35_000, 45_000)),
        ];
        presets.splice(at..at, av1);
    }
    presets
}

/// A built-in preset by name ([`preset_key`] comparison).
pub fn find_builtin(name: &str) -> Option<ExportPreset> {
    let k = preset_key(name);
    builtin_presets().into_iter().find(|p| preset_key(&p.name) == k)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A group is one run of presets: a group listed twice repeats its id in the preset browser.
    #[test]
    fn each_preset_group_is_listed_once_with_and_without_av1() {
        for with_av1 in [false, true] {
            let mut groups: Vec<String> = presets_for(with_av1).into_iter().map(|preset| preset.category).collect();
            groups.dedup();
            let mut seen = std::collections::HashSet::new();
            let twice: Vec<&String> = groups.iter().filter(|group| !seen.insert(group.as_str())).collect();
            assert!(twice.is_empty(), "AV1 {with_av1}: listed twice: {twice:?}");
        }
    }
}
