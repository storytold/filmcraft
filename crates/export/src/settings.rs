//! Export settings beyond the basics: the Video / Audio / Multiplexer / Effects / Metadata
//! sections of Export mode, as plain serde data (every field has a default so older settings and
//! presets keep loading), plus the derived values (output size, rate, bitrate) and the estimated
//! file size.

use filmcraft_time::{FrameRate, Tick};
use serde::{Deserialize, Serialize};

use crate::{ExportSettings, Format};

/// How the sequence picture is fitted into a different output frame size.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Scaling {
    /// Whole picture visible, black bars where the aspect ratios differ.
    #[default]
    ScaleToFit,
    /// Frame filled, the picture cropped where the aspect ratios differ.
    ScaleToFill,
    /// Frame filled, the picture distorted.
    StretchToFill,
}

/// Field order of the encoded video. FilmCraft's encoders write progressive frames.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FieldOrder {
    #[default]
    Progressive,
    UpperFirst,
    LowerFirst,
}

impl FieldOrder {
    pub fn label(self) -> &'static str {
        match self {
            FieldOrder::Progressive => "Progressive",
            FieldOrder::UpperFirst => "Upper First",
            FieldOrder::LowerFirst => "Lower First",
        }
    }
}

/// H.264 profile.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum H264Profile {
    Baseline,
    Main,
    #[default]
    High,
    /// High 10: 10-bit 4:2:0 encoding. HDR exports keep their 10-bit precision; SDR exports are
    /// rendered at 8 bits first, so this adds no banding of its own but cannot remove it.
    #[serde(rename = "high10")]
    High10,
}

impl H264Profile {
    pub fn label(self) -> &'static str {
        match self {
            H264Profile::Baseline => "Baseline",
            H264Profile::Main => "Main",
            H264Profile::High => "High",
            H264Profile::High10 => "High 10",
        }
    }

    /// Bits per sample of the coded pictures.
    pub fn bit_depth(self) -> u8 {
        if self == H264Profile::High10 { 10 } else { 8 }
    }
}

/// Export ▸ Hardware encoding: whether H.264 may be encoded by the system's hardware video encoder
/// (VideoToolbox on macOS, NVENC on NVIDIA GPUs on Windows) instead of FilmCraft's own encoder. Off
/// by default: hardware encoders make different streams, and exports are otherwise byte-identical
/// from run to run and machine to machine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HardwareEncoding {
    #[default]
    Off,
    /// Use the hardware encoder when the system has one and it takes the settings; otherwise the
    /// software encoder.
    Auto,
}

/// Whether the picture of an export may be composited on the GPU (`filmcraft-gpu`'s off-screen
/// compositor) instead of the CPU reference renderer. Auto = use the GPU when the app registered
/// a GPU frame renderer and the machine has an adapter; the CPU result is the fallback either
/// way. On an effects-heavy edit it exports 2.4× (1080p) to 3.2× (4K) faster, and a single plain
/// clip takes the same time (`docs/performance.md`). The GPU matches the CPU within the
/// compositor's parity tolerance, not bit for bit, so an export's bytes can depend on the
/// machine's GPU. Off = the CPU reference renderer, byte-reproducible everywhere; Off is the
/// default (opt-in per export) until GPU export has been measured on Windows and macOS.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GpuRendering {
    Auto,
    #[default]
    Off,
}

/// Bitrate encoding of bitrate-driven codecs (H.264).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BitrateMode {
    /// Constant bitrate.
    Cbr,
    /// Variable bitrate, one pass.
    #[default]
    Vbr1Pass,
    /// Variable bitrate, two passes (the picture is rendered and analysed first).
    Vbr2Pass,
    /// Constant quality: every frame is coded at [`ExportSettings::crf`] and the bitrate follows the
    /// picture (H.264, built-in encoder only).
    Crf,
    /// Constant quantizer parameter (QP): fixed quantization for hardware and supported encoders.
    #[serde(rename = "cqp")]
    Cqp,
}

impl BitrateMode {
    pub fn label(self) -> &'static str {
        match self {
            BitrateMode::Cbr => "CBR",
            BitrateMode::Vbr1Pass => "VBR, 1 pass",
            BitrateMode::Vbr2Pass => "VBR, 2 pass",
            BitrateMode::Crf => "CRF (constant quality)",
            BitrateMode::Cqp => "CQP (constant quantizer)",
        }
    }
}

/// Container of H.264 exports.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Multiplexer {
    #[default]
    Mp4,
    /// QuickTime.
    Mov,
    /// Matroska (`.mkv`). Video is H.264, H.265, AV1, ProRes or Motion-JPEG; audio is AAC, FLAC or
    /// uncompressed PCM.
    Mkv,
}

impl Multiplexer {
    pub const ALL: [Multiplexer; 3] = [Multiplexer::Mp4, Multiplexer::Mov, Multiplexer::Mkv];
    pub fn id(self) -> &'static str {
        match self {
            Multiplexer::Mp4 => "mp4",
            Multiplexer::Mov => "mov",
            Multiplexer::Mkv => "mkv",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Multiplexer::Mp4 => "MP4",
            Multiplexer::Mov => "QuickTime",
            Multiplexer::Mkv => "Matroska (MKV)",
        }
    }
    /// Whether this is the Matroska container.
    pub fn is_mkv(self) -> bool {
        self == Multiplexer::Mkv
    }
}

/// Video codec of an MXF export.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MxfVideoCodec {
    /// Avid DNxHR (VC-3, SMPTE ST 2019-4 mapping).
    #[default]
    Dnxhr,
    /// Apple ProRes (RDD 44 mapping).
    ProRes,
    /// H.264 long GOP (ST 381-3 byte-stream mapping).
    H264,
}

impl MxfVideoCodec {
    pub const ALL: [MxfVideoCodec; 3] = [MxfVideoCodec::Dnxhr, MxfVideoCodec::ProRes, MxfVideoCodec::H264];
    pub fn label(self) -> &'static str {
        match self {
            MxfVideoCodec::Dnxhr => "Avid DNxHR",
            MxfVideoCodec::ProRes => "Apple ProRes",
            MxfVideoCodec::H264 => "H.264",
        }
    }
    /// The export format whose encoder this codec uses.
    pub fn encoder_format(self) -> Format {
        match self {
            MxfVideoCodec::Dnxhr => Format::DnxHr,
            MxfVideoCodec::ProRes => Format::ProRes,
            MxfVideoCodec::H264 => Format::H264,
        }
    }
}

/// Audio codec. `Auto` = AAC in MP4 and AAC Audio, PCM in QuickTime / WAV / AIFF; MP3 only in
/// the MP3 format.
/// Compression of OpenEXR stills (the file's `compression` attribute). Every mode is lossless.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExrCompression {
    /// Uncompressed.
    #[default]
    None,
    /// Run-length coded bytes (RLE_COMPRESSION), one scan line per chunk.
    Rle,
    /// zlib (deflate) per scan line (ZIPS_COMPRESSION).
    Zips,
    /// zlib (deflate) per block of 16 scan lines (ZIP_COMPRESSION).
    Zip,
}

impl ExrCompression {
    pub const ALL: [ExrCompression; 4] = [ExrCompression::None, ExrCompression::Rle, ExrCompression::Zips, ExrCompression::Zip];
    pub fn label(self) -> &'static str {
        match self {
            ExrCompression::None => "None",
            ExrCompression::Rle => "RLE",
            ExrCompression::Zips => "ZIP (1 scan line)",
            ExrCompression::Zip => "ZIP (16 scan lines)",
        }
    }
    /// The value of the OpenEXR `compression` attribute.
    #[cfg(test)]
    pub(crate) fn code(self) -> u8 {
        match self {
            ExrCompression::None => 0,
            ExrCompression::Rle => 1,
            ExrCompression::Zips => 2,
            ExrCompression::Zip => 3,
        }
    }
    /// Scan lines per chunk.
    #[cfg(test)]
    pub(crate) fn lines(self) -> usize {
        if self == ExrCompression::Zip { 16 } else { 1 }
    }
}

/// Pixel layout of an uncompressed QuickTime movie ([`Format::Uncompressed`]).
/// The layouts differ in storage size, chroma resolution and sample depth.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UncompressedPixelFormat {
    /// 8-bit 4:2:2 (`2vuy`) stores each pixel pair in four bytes, ordered `U Y0 V Y1`.
    #[default]
    Uyvy8,
    /// 10-bit 4:2:2 (`v210`) from an 8-bit SDR render. Each group uses 16 bytes for 6 pixels.
    /// Rows are padded to a multiple of 48 pixels (128 bytes).
    V210,
    /// 8-bit R, G, B with no chroma subsampling (`raw `), for graphics, keys and mattes.
    Rgb24,
}

impl UncompressedPixelFormat {
    pub const ALL: [UncompressedPixelFormat; 3] = [UncompressedPixelFormat::Uyvy8, UncompressedPixelFormat::V210, UncompressedPixelFormat::Rgb24];

    /// The sample entry fourcc this layout is stored under.
    pub fn fourcc(self) -> [u8; 4] {
        match self {
            UncompressedPixelFormat::Uyvy8 => *b"2vuy",
            UncompressedPixelFormat::V210 => *b"v210",
            UncompressedPixelFormat::Rgb24 => *b"raw ",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            UncompressedPixelFormat::Uyvy8 => "UYVY 8-bit 4:2:2",
            UncompressedPixelFormat::V210 => "v210 10-bit 4:2:2",
            UncompressedPixelFormat::Rgb24 => "RGB 24-bit",
        }
    }

    /// Bytes one `width`-wide row takes: `v210` pads its rows to 48 pixels, the others are tight.
    pub fn row_bytes(self, width: u32) -> usize {
        let w = width as usize;
        match self {
            UncompressedPixelFormat::Uyvy8 => w.div_ceil(2) * 4,
            UncompressedPixelFormat::V210 => (w.div_ceil(48) * 48) / 6 * 16,
            UncompressedPixelFormat::Rgb24 => w * 3,
        }
    }

    /// Bytes a `width`×`height` picture takes, its row padding included.
    pub fn frame_bytes(self, width: u32, height: u32) -> usize {
        self.row_bytes(width) * height as usize
    }
}

/// Audio codec. `Auto` = AAC in MP4, Matroska and AAC Audio, PCM in QuickTime / WAV / AIFF, FLAC
/// in FLAC, MP3 in MP3. MP4, QuickTime and Matroska can also carry FLAC; MXF is always PCM.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AudioCodec {
    #[default]
    Auto,
    Aac,
    Pcm,
    Mp3,
    /// Lossless compression (the FLAC format).
    Flac,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioSettings {
    pub codec: AudioCodec,
    /// Output sample rate (None = the sequence's).
    pub sample_rate: Option<u32>,
    /// 1 (mono), 2 (stereo) or 6 (5.1: L, R, C, LFE, Ls, Rs).
    pub channels: u32,
    /// AAC bitrate.
    pub bitrate_kbps: u32,
    /// PCM and FLAC sample size: 16, 24 or 32 (other values round down to one of them, 16 at least).
    pub bits: u16,
    /// 32-bit floating-point PCM instead of integers (needs `bits` 32; WAV, AIFF and QuickTime).
    pub float: bool,
    /// FLAC compression level, 0 (fastest) to 8 (smallest). Every level is lossless.
    pub flac_level: u8,
}

impl Default for AudioSettings {
    fn default() -> Self {
        AudioSettings { codec: AudioCodec::Auto, sample_rate: None, channels: 2, bitrate_kbps: 320, bits: 16, float: false, flac_level: 5 }
    }
}

impl AudioSettings {
    /// The sample format [`AudioSettings::bits`] and [`AudioSettings::float`] ask for.
    pub fn sample_format(&self) -> SampleFormat {
        match self.bits {
            32.. if self.float => SampleFormat::Float32,
            32.. => SampleFormat::Int32,
            24.. => SampleFormat::Int24,
            _ => SampleFormat::Int16,
        }
    }

    /// Ask for `f` ([`AudioSettings::bits`] and [`AudioSettings::float`]).
    pub fn set_sample_format(&mut self, f: SampleFormat) {
        self.bits = f.bits();
        self.float = f.is_float();
    }
}

/// How PCM and FLAC audio stores its samples. The mix is 32-bit float: the integer formats
/// clip it at full scale, 32-bit float keeps it as it is (peaks above 0 dBFS included).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SampleFormat {
    Int16,
    Int24,
    Int32,
    Float32,
}

impl SampleFormat {
    pub(crate) fn shared(self) -> craft_audio::pcm_export::SampleFormat {
        match self {
            Self::Int16 => craft_audio::pcm_export::SampleFormat::Int16,
            Self::Int24 => craft_audio::pcm_export::SampleFormat::Int24,
            Self::Int32 => craft_audio::pcm_export::SampleFormat::Int32,
            Self::Float32 => craft_audio::pcm_export::SampleFormat::Float32,
        }
    }

    pub const ALL: [SampleFormat; 4] = [SampleFormat::Int16, SampleFormat::Int24, SampleFormat::Int32, SampleFormat::Float32];

    pub fn bits(self) -> u16 {
        match self {
            SampleFormat::Int16 => 16,
            SampleFormat::Int24 => 24,
            SampleFormat::Int32 | SampleFormat::Float32 => 32,
        }
    }

    /// Bytes per sample.
    pub fn bytes(self) -> usize {
        usize::from(self.bits() / 8)
    }

    pub fn is_float(self) -> bool {
        self == SampleFormat::Float32
    }

    /// The name the Export settings show.
    pub fn label(self) -> &'static str {
        match self {
            SampleFormat::Int16 => "16 bit",
            SampleFormat::Int24 => "24 bit",
            SampleFormat::Int32 => "32 bit",
            SampleFormat::Float32 => "32 bit float",
        }
    }

    /// One mix sample as a signed integer of this size, clipped at full scale (0 for
    /// [`SampleFormat::Float32`], which is never quantised). Not-a-number becomes silence.
    pub fn quantise(self, s: f32) -> i32 {
        self.shared().quantise(s)
    }

    /// One mix sample as stored by [`SampleFormat::Float32`]: as it is, NaN as silence and
    /// infinities as the largest finite values.
    pub fn float(s: f32) -> f32 {
        craft_audio::pcm_export::SampleFormat::float(s)
    }
}

/// Where an overlay sits in the frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Placement {
    TopLeft,
    TopCenter,
    TopRight,
    CenterLeft,
    Center,
    CenterRight,
    BottomLeft,
    #[default]
    BottomCenter,
    BottomRight,
}

impl Placement {
    pub const ALL: [Placement; 9] = [
        Placement::TopLeft,
        Placement::TopCenter,
        Placement::TopRight,
        Placement::CenterLeft,
        Placement::Center,
        Placement::CenterRight,
        Placement::BottomLeft,
        Placement::BottomCenter,
        Placement::BottomRight,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Placement::TopLeft => "Top Left",
            Placement::TopCenter => "Top Center",
            Placement::TopRight => "Top Right",
            Placement::CenterLeft => "Center Left",
            Placement::Center => "Center",
            Placement::CenterRight => "Center Right",
            Placement::BottomLeft => "Bottom Left",
            Placement::BottomCenter => "Bottom Center",
            Placement::BottomRight => "Bottom Right",
        }
    }
    /// (x, y) anchor fractions: 0 = left/top, 0.5 = centre, 1 = right/bottom.
    pub fn anchor(self) -> (f32, f32) {
        let i = Placement::ALL.iter().position(|p| *p == self).unwrap_or(7);
        ((i % 3) as f32 * 0.5, (i / 3) as f32 * 0.5)
    }
}

/// Export ▸ Effects ▸ Image Overlay.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ImageOverlay {
    pub enabled: bool,
    /// PNG / JPEG file.
    pub path: String,
    pub placement: Placement,
    /// Offset in output pixels.
    pub offset: (f32, f32),
    /// Width as a percentage of the output width (the image keeps its aspect ratio).
    pub size_percent: f32,
    /// 0–100.
    pub opacity: f32,
}

impl Default for ImageOverlay {
    fn default() -> Self {
        ImageOverlay { enabled: false, path: String::new(), placement: Placement::TopRight, offset: (0.0, 0.0), size_percent: 15.0, opacity: 100.0 }
    }
}

/// Export ▸ Effects ▸ Name Overlay / Timecode Overlay.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TextOverlay {
    pub enabled: bool,
    /// Name overlay: the text (prefix + suffix in one). Timecode overlay: an optional prefix.
    pub text: String,
    pub placement: Placement,
    pub offset: (f32, f32),
    /// Text height as a percentage of the output height.
    pub size_percent: f32,
    /// 0–100 (the text and its backing box).
    pub opacity: f32,
}

impl Default for TextOverlay {
    fn default() -> Self {
        TextOverlay { enabled: false, text: String::new(), placement: Placement::BottomCenter, offset: (0.0, 0.0), size_percent: 5.0, opacity: 100.0 }
    }
}

/// Export ▸ Effects ▸ Video Limiter: keeps luma inside a legal range.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VideoLimiter {
    pub enabled: bool,
    /// Luma floor and ceiling in percent of the video range (0 % = black, 100 % = white).
    pub min_percent: f32,
    pub max_percent: f32,
}

impl Default for VideoLimiter {
    fn default() -> Self {
        VideoLimiter { enabled: false, min_percent: 0.0, max_percent: 100.0 }
    }
}

/// Export ▸ Effects ▸ Loudness Normalization (ITU-R BS.1770-4 integrated loudness).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LoudnessNormalization {
    pub enabled: bool,
    /// Target integrated loudness (LUFS).
    pub target_lufs: f64,
    /// True-peak ceiling (dBTP) enforced by a look-ahead limiter.
    pub true_peak_dbtp: f64,
}

impl Default for LoudnessNormalization {
    fn default() -> Self {
        LoudnessNormalization { enabled: false, target_lufs: -23.0, true_peak_dbtp: -2.0 }
    }
}

/// Export ▸ Effects.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExportEffects {
    pub image_overlay: ImageOverlay,
    pub name_overlay: TextOverlay,
    pub timecode_overlay: TextOverlay,
    pub video_limiter: VideoLimiter,
    pub loudness: LoudnessNormalization,
}

impl ExportEffects {
    pub fn any_video(&self) -> bool {
        self.image_overlay.enabled || self.name_overlay.enabled || self.timecode_overlay.enabled || self.video_limiter.enabled
    }
}

/// Export ▸ Metadata (written to the MP4 / QuickTime `udta`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExportMetadata {
    pub title: String,
    pub creator: String,
    pub copyright: String,
    pub description: String,
    pub comment: String,
}

impl ExportMetadata {
    /// `udta` items (QuickTime `©xxx` keys) plus the encoder name.
    pub fn udta(&self) -> Vec<(String, String)> {
        let mut v: Vec<(String, String)> =
            [("©nam", &self.title), ("©ART", &self.creator), ("©cpy", &self.copyright), ("©des", &self.description), ("©cmt", &self.comment)]
                .into_iter()
                .filter(|(_, s)| !s.trim().is_empty())
                .map(|(k, s)| (k.to_string(), s.trim().to_string()))
                .collect();
        v.push(("©too".into(), format!("FilmCraft {}", env!("CARGO_PKG_VERSION"))));
        v
    }
}

/// Values derived from settings + sequence at export time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Resolved {
    /// Output frame size (even for chroma-subsampled codecs).
    pub width: u32,
    pub height: u32,
    pub rate: FrameRate,
    pub sample_rate: u32,
    pub channels: u32,
    /// Video target / max bitrate (kbps) for bitrate-driven codecs.
    pub target_kbps: u32,
    pub max_kbps: u32,
    /// Keyframe distance (frames).
    pub keyint: u32,
}

impl ExportSettings {
    /// The format whose video encoder runs: the MXF video codec for MXF exports, else the format.
    pub fn video_format(&self) -> Format {
        if self.format.is_mxf() { self.mxf_video_codec.encoder_format() } else { self.format }
    }

    /// The container the export uses: the chosen [`Multiplexer`] where it fits the format. A setting
    /// left over from another format (Matroska on a WAV export, MP4 on ProRes, QuickTime on AV1)
    /// would otherwise steer the audio codec, file extension and summary of an export the Multiplexer
    /// section is hidden for, so it reads as what that format uses instead.
    pub fn effective_multiplexer(&self) -> Multiplexer {
        let mkv = matches!(self.format, Format::H264 | Format::Hevc | Format::Av1 | Format::ProRes | Format::Mjpeg);
        match (self.multiplexer, self.format) {
            (Multiplexer::Mkv, _) if mkv => Multiplexer::Mkv,
            (Multiplexer::Mkv, _) => Multiplexer::Mov,
            (Multiplexer::Mp4, f) if !f.is_mp4_video() => Multiplexer::Mov,
            (Multiplexer::Mov, Format::Av1) => Multiplexer::Mp4,
            (m, _) => m,
        }
    }

    /// Whether the output can carry an alpha channel ([`ExportSettings::alpha`]): PNG, TIFF,
    /// Targa and OpenEXR sequences, GIF (binary transparency), and ProRes 4444 / 4444 XQ movies.
    pub fn supports_alpha(&self) -> bool {
        if self.effective_multiplexer() == Multiplexer::Mkv {
            // Matroska's ProRes mapping here does not signal an alpha channel.
            return false;
        }
        match self.format {
            Format::PngSequence | Format::TiffSequence | Format::TgaSequence | Format::ExrSequence | Format::Gif => true,
            Format::ProRes => crate::prores_profile(&self.prores_profile).chroma() == craft_video::prores::ChromaFormat::Yuv444,
            _ => false,
        }
    }

    /// Whether the exported frames keep their alpha channel instead of being flattened over black.
    pub fn keeps_alpha(&self) -> bool {
        self.alpha && self.supports_alpha()
    }

    /// Whether the video encoder codes more than 8 bits per sample: ProRes, APV and DNxHR HQX, on
    /// their own or in MXF. An SDR export hands these encoded floats instead of RGBA8, which
    /// would leave 8-bit content in a 10-bit file.
    pub fn encodes_above_8_bit(&self) -> bool {
        match self.video_format() {
            Format::ProRes | Format::Apv => true,
            Format::DnxHr => crate::dnx_profile(&self.dnx_profile) == craft_video::dnx::Profile::Hqx,
            _ => false,
        }
    }

    /// Whether the output is a numbered image sequence.
    pub fn is_image_sequence(&self) -> bool {
        self.format.is_image_sequence()
    }

    /// Output size, rate, audio format and bitrate for a sequence of `seq_w`×`seq_h` at `seq_rate`.
    pub fn resolve(&self, seq_w: u32, seq_h: u32, seq_rate: FrameRate, seq_sr: u32) -> Resolved {
        let (mut w, mut h) = match self.frame_size {
            Some((w, h)) => (w.max(2), h.max(2)),
            None => (((seq_w as f32 * self.scale).round() as u32).max(2), ((seq_h as f32 * self.scale).round() as u32).max(2)),
        };
        if !self.is_image_sequence() && self.format != Format::Gif {
            w &= !1;
            h &= !1;
        }
        let rate = self.frame_rate.filter(|r| r.num > 0 && r.den > 0).unwrap_or(seq_rate);
        let fps = rate.num as f64 / rate.den as f64;
        let target = match self.adaptive_bitrate {
            Some(bpp) if bpp > 0.0 => ((w as f64 * h as f64 * fps * bpp as f64) / 1000.0).round() as u32,
            _ => self.bitrate_kbps,
        }
        .max(100);
        let max = match self.bitrate_mode {
            BitrateMode::Cbr => target,
            _ => self.max_bitrate_kbps.filter(|m| *m >= target).unwrap_or_else(|| (u64::from(target) * 3 / 2).min(u64::from(u32::MAX)) as u32),
        };
        let keyint = self.keyframe_distance.filter(|k| *k > 0).unwrap_or_else(|| (fps * 2.0).round().max(1.0) as u32);
        let channels = match self.audio.channels {
            0 | 1 => 1,
            6.. => 6,
            _ => 2,
        };
        Resolved { width: w, height: h, rate, sample_rate: self.audio.sample_rate.unwrap_or(seq_sr), channels, target_kbps: target, max_kbps: max, keyint }
    }

    /// The sample rate, channel count and bit rate (kbit/s) of the MP3 stream these settings
    /// make from a sequence at `seq_sr`: MP3 carries 16-48 kHz (other rates are resampled to the
    /// nearest one above, 48 kHz above 48 kHz), mono or stereo (5.1 is folded to stereo), and the
    /// Layer III bit rate nearest at or below the setting.
    pub fn mp3_stream(&self, seq_sr: u32) -> (u32, u32, u32) {
        let rate = craft_audio::mp3::nearest_sample_rate(self.audio.sample_rate.unwrap_or(seq_sr));
        let channels = if self.audio.channels <= 1 { 1 } else { 2 };
        let kbps = craft_audio::mp3::nearest_bitrate(rate, self.audio.bitrate_kbps).unwrap_or(128);
        (rate, channels, kbps)
    }

    /// Whether the audio codec and container of this export store samples as `f`: PCM in WAV,
    /// AIFF and QuickTime takes all four, MXF integers only; FLAC integers only; AAC and MP3 none.
    pub fn supports_sample_format(&self, f: SampleFormat) -> bool {
        match self.audio_codec() {
            AudioCodec::Aac | AudioCodec::Mp3 => false,
            AudioCodec::Flac => !f.is_float(),
            AudioCodec::Pcm | AudioCodec::Auto => !(f.is_float() && self.format.is_mxf()),
        }
    }

    /// The audio codec actually used.
    pub fn audio_codec(&self) -> AudioCodec {
        if self.effective_multiplexer() == Multiplexer::Mkv {
            // Matroska carries AAC, FLAC and PCM: Auto picks AAC like MP4 does.
            return match self.audio.codec {
                AudioCodec::Auto => AudioCodec::Aac,
                codec => codec,
            };
        }
        match (self.format, self.audio.codec) {
            (Format::Flac, _) => AudioCodec::Flac,
            (Format::Wav | Format::Aiff | Format::MxfOp1a | Format::MxfOpAtom, _) => AudioCodec::Pcm,
            (Format::Aac, _) => AudioCodec::Aac,
            (Format::Mp3, _) => AudioCodec::Mp3,
            // MP4 and QuickTime both carry FLAC (`fLaC` + `dfLa`)
            (_, AudioCodec::Flac) => AudioCodec::Flac,
            (f, _) if f.is_mp4_with(self.effective_multiplexer()) => AudioCodec::Aac,
            (_, AudioCodec::Auto | AudioCodec::Mp3) if self.format.is_mp4_video() => AudioCodec::Aac,
            (_, AudioCodec::Auto | AudioCodec::Mp3) => AudioCodec::Pcm,
            (_, c) => c,
        }
    }

    /// Whether the format carries audio at all.
    pub fn has_audio(&self) -> bool {
        self.include_audio && !self.is_image_sequence() && self.format != Format::Gif
    }

    /// Whether the format carries video.
    pub fn has_video(&self) -> bool {
        !self.format.is_audio_only()
    }

    /// File extension of the output.
    pub fn extension(&self) -> &'static str {
        if self.effective_multiplexer() == Multiplexer::Mkv
            && self.has_video()
            && !self.format.is_mxf()
            && !self.format.is_image_sequence()
            && self.format != Format::Gif
        {
            "mkv"
        } else if self.format.is_h26x() && self.effective_multiplexer() == Multiplexer::Mov {
            "mov"
        } else {
            self.format.extension()
        }
    }

    /// Estimated output size in bytes for `duration` of a sequence (`seq_w`×`seq_h` at `seq_rate`).
    pub fn estimate_bytes(&self, seq_w: u32, seq_h: u32, seq_rate: FrameRate, seq_sr: u32, duration: Tick) -> u64 {
        let r = self.resolve(seq_w, seq_h, seq_rate, seq_sr);
        let secs = duration.seconds().max(0.0);
        let fps = r.rate.num as f64 / r.rate.den as f64;
        let px = r.width as f64 * r.height as f64;
        let video_bps = match self.video_format() {
            Format::Aac | Format::Mp3 => 0.0,
            Format::H264 | Format::Hevc | Format::Av1 => r.target_kbps as f64 * 1000.0,
            Format::ProRes => crate::prores_profile(&self.prores_profile).nominal_mbps_1080p30() * 1e6 * px / (1920.0 * 1080.0) * fps / 29.97,
            Format::DnxHr => {
                // nominal 1080p29.97 data rates of the DNxHR profiles (Mb/s)
                let mbps = match self.dnx_profile.to_ascii_lowercase().as_str() {
                    "lb" => 45.0,
                    "sq" => 145.0,
                    "hqx" => 220.0,
                    _ => 220.0,
                };
                mbps * 1e6 * px / (1920.0 * 1080.0) * fps / 29.97
            }
            Format::Apv => {
                let bpp = match crate::apv_profile(&self.apv_profile) {
                    craft_video::apv::Profile::P422_12 => 3.6,
                    craft_video::apv::Profile::P444_10 => 4.2,
                    craft_video::apv::Profile::P444_12 | craft_video::apv::Profile::P4444_10 | craft_video::apv::Profile::P4444_12 => 5.0,
                    _ => 3.0,
                };
                px * fps * bpp
            }
            Format::Mjpeg | Format::JpegSequence => px * 8.0 * (0.4 + self.quality as f64 / 100.0 * 2.0) * fps / 8.0,
            Format::PngSequence => px * if self.keeps_alpha() { 4.0 } else { 3.0 } * 0.45 * 8.0 * fps,
            // uncompressed: exactly the picture's samples (row padding included), not an estimate
            Format::Uncompressed => self.uncompressed_pixel_format.frame_bytes(r.width, r.height) as f64 * fps * 8.0,
            Format::BmpSequence => px * 3.0 * 8.0 * fps,
            Format::TiffSequence => px * if self.keeps_alpha() { 4.0 } else { 3.0 } * 8.0 * fps,
            Format::TgaSequence => px * if self.keeps_alpha() { 4.0 } else { 3.0 } * 8.0 * fps,
            // 10-bit RGB in one 32-bit word per pixel
            Format::DpxSequence => px * 4.0 * 8.0 * fps,
            // two bytes per half-float channel; lossless compression roughly halves it
            Format::ExrSequence => {
                let k = if self.exr_compression == ExrCompression::None { 1.0 } else { 0.5 };
                px * if self.keeps_alpha() { 8.0 } else { 6.0 } * 8.0 * fps * k
            }
            Format::Gif => px * 0.6 * 8.0 * fps,
            Format::Wav | Format::Aiff | Format::Flac | Format::MxfOp1a | Format::MxfOpAtom => 0.0,
        };
        let audio_bps = if self.has_audio() || self.format.is_audio_only() {
            let pcm = r.sample_rate as f64 * r.channels as f64 * f64::from(self.audio.sample_format().bits());
            match self.audio_codec() {
                AudioCodec::Aac => self.audio.bitrate_kbps as f64 * 1000.0,
                AudioCodec::Mp3 => self.mp3_stream(seq_sr).2 as f64 * 1000.0,
                // typical of music and dialogue; noise compresses less, silence far more
                AudioCodec::Flac => pcm * 0.6,
                _ => pcm,
            }
        } else {
            0.0
        };
        ((video_bps + audio_bps) * secs / 8.0).round() as u64
    }
}

/// The Export-mode Summary panel: one line each for the output video, audio and format.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Summary {
    pub format: String,
    pub video: String,
    pub audio: String,
    pub estimated_bytes: u64,
    pub estimated_size: String,
}

impl ExportSettings {
    /// Whether an AV1 export will use the hardware encoder: this machine has one and the
    /// settings are ones it takes. Constant quality is the software encoder's, and the hardware
    /// AV1 paths write square pixels only, so a non-square pixel aspect is the software
    /// encoder's too. The summary and the encoder walk share this, so the summary names the
    /// encoder that runs.
    pub fn av1_uses_hardware(&self) -> bool {
        crate::hardware_available(Format::Av1) && self.bitrate_mode != BitrateMode::Crf && !self.pixel_aspect.is_some_and(|(n, d)| n != d)
    }

    /// Whether an AV1 export with these settings writes HDR: the machine has a hardware encoder
    /// that writes HDR ([`crate::hdr_available`]) and these settings are ones it takes
    /// ([`ExportSettings::av1_uses_hardware`]). Machine capability alone is not enough: a
    /// non-square pixel aspect or constant quality sends the export to the software encoder,
    /// which writes Main (8-bit) only.
    pub fn av1_writes_hdr(&self) -> bool {
        self.format == Format::Av1 && crate::hdr_available(Format::Av1) && self.av1_uses_hardware()
    }

    /// The error for an HDR AV1 export that would run on the software encoder, naming the
    /// setting to change to keep HDR (or to export as SDR instead).
    pub(crate) fn av1_hdr_software_error(&self) -> crate::ExportError {
        let capable = crate::hdr_available(Format::Av1) && crate::hardware_available(Format::Av1);
        let square_only = capable && self.pixel_aspect.is_some_and(|(n, d)| n != d);
        let crf_only = capable && self.bitrate_mode == BitrateMode::Crf;
        let message = match (square_only, crf_only) {
            (true, true) => {
                "HDR AV1 export requires the hardware encoder, which writes square pixels only and has no CRF mode: choose square pixels and CBR or VBR (1 pass)"
            }
            (true, false) => {
                "HDR AV1 export requires the hardware encoder, which writes square pixels only: choose square pixels, or export as SDR with the software encoder"
            }
            (false, true) => "HDR AV1 export requires the hardware encoder, which has no CRF mode: choose CBR or VBR (1 pass)",
            (false, false) => "HDR AV1 export requires a hardware encoder that writes HDR: export as SDR with the software encoder",
        };
        crate::ExportError::Unsupported(message.into())
    }

    /// Summary lines for a sequence of `seq_w`×`seq_h` at `seq_rate` / `seq_sr` exporting `duration`.
    pub fn summary(&self, seq_w: u32, seq_h: u32, seq_rate: FrameRate, seq_sr: u32, duration: Tick) -> Summary {
        let r = self.resolve(seq_w, seq_h, seq_rate, seq_sr);
        let mbps = |k: u32| format!("{:.2} Mbps", k as f64 / 1000.0);
        let video = if !self.has_video() {
            "No video".to_string()
        } else {
            let par = self.pixel_aspect.map(|(n, d)| format!("{:.2}", n.max(1) as f64 / d.max(1) as f64)).unwrap_or_else(|| "1.0".into());
            let mut v = format!("{}x{} ({par}), {} fps, {}", r.width, r.height, r.rate.label(), self.field_order.label());
            match self.video_format() {
                Format::H264 => {
                    v += &format!(
                        ", {}{} ({}-bit) {}, {}",
                        self.h264_profile.label(),
                        if self.h264_intra_only { " Intra" } else { "" },
                        self.h264_profile.bit_depth(),
                        self.h264_level.map(|l| format!("L{}.{}", l / 10, l % 10)).unwrap_or_else(|| "auto level".into()),
                        self.bitrate_mode.label()
                    );
                    v += &match self.bitrate_mode {
                        BitrateMode::Cbr => format!(", {}", mbps(r.target_kbps)),
                        BitrateMode::Crf => format!(" {}", self.crf),
                        BitrateMode::Cqp => format!(", QP {}", self.qp.unwrap_or(23)),
                        _ => format!(", Target {}, Max {}", mbps(r.target_kbps), mbps(r.max_kbps)),
                    };
                    v += &if self.h264_intra_only { ", every frame a keyframe".to_string() } else { format!(", keyframe every {} frames", r.keyint) };
                }
                Format::Hevc => {
                    // Main 10 only where a registered encoder writes HDR (NVENC); VideoToolbox is 8-bit
                    let profile = if crate::hdr_available(Format::Hevc) { "HEVC Main / Main 10 for HDR" } else { "HEVC Main" };
                    v += &format!(", {profile} (hardware encoder), {}", self.bitrate_mode.label());
                    v += &match self.bitrate_mode {
                        BitrateMode::Cbr => format!(", {}", mbps(r.target_kbps)),
                        BitrateMode::Cqp => format!(", QP {}", self.qp.unwrap_or(23)),
                        _ => format!(", Target {}, Max {}", mbps(r.target_kbps), mbps(r.max_kbps)),
                    };
                    v += &format!(", keyframe every {} frames", r.keyint);
                }
                Format::Av1 => {
                    let hardware = self.av1_uses_hardware();
                    let profile = if self.av1_writes_hdr() { "AV1 Main / Main 10 for HDR" } else { "AV1 Main" };
                    let encoder = if hardware { "hardware encoder" } else { "software encoder" };
                    v += &format!(", {profile} ({encoder}), {}", self.bitrate_mode.label());
                    v += &match self.bitrate_mode {
                        BitrateMode::Cbr => format!(", {}", mbps(r.target_kbps)),
                        BitrateMode::Crf => format!(" {}", self.crf),
                        BitrateMode::Vbr1Pass if !hardware => format!(", Target {}", mbps(r.target_kbps)),
                        BitrateMode::Cqp => format!(", QP {}", self.qp.unwrap_or(23)),
                        _ => format!(", Target {}, Max {}", mbps(r.target_kbps), mbps(r.max_kbps)),
                    };
                    v += &format!(", keyframe every {} frames", r.keyint);
                }
                Format::ProRes => {
                    use craft_video::prores::Profile;
                    v += match crate::prores_profile(&self.prores_profile) {
                        Profile::Proxy => ", ProRes 422 Proxy",
                        Profile::Lt => ", ProRes 422 LT",
                        Profile::Standard => ", ProRes 422",
                        Profile::Hq => ", ProRes 422 HQ",
                        Profile::P4444 => ", ProRes 4444",
                        Profile::P4444Xq => ", ProRes 4444 XQ",
                    }
                }
                Format::DnxHr => v += &format!(", DNxHR {}", if self.dnx_profile.is_empty() { "HQ".into() } else { self.dnx_profile.to_ascii_uppercase() }),
                Format::Apv => v += &format!(", {}", crate::apv_profile(&self.apv_profile).name()),
                Format::Mjpeg | Format::JpegSequence => v += &format!(", quality {}", self.quality),
                Format::Uncompressed => v += &format!(", {}", self.uncompressed_pixel_format.label()),
                Format::DpxSequence => v += ", 10-bit RGB",
                Format::ExrSequence => {
                    v += ", 16-bit half float, linear";
                    match self.exr_compression {
                        ExrCompression::None => v += ", uncompressed",
                        c => v += &format!(", {} compression", c.label()),
                    }
                }
                _ => {}
            }
            v
        };
        let audio = if self.has_audio() || self.format.is_audio_only() {
            let ch = match r.channels {
                1 => "Mono",
                6 => "5.1",
                _ => "Stereo",
            };
            match self.audio_codec() {
                AudioCodec::Aac => format!("AAC, {} kbps, {} Hz, {ch}", self.audio.bitrate_kbps, r.sample_rate),
                AudioCodec::Mp3 => {
                    let (rate, channels, kbps) = self.mp3_stream(seq_sr);
                    format!("MP3, {kbps} kbps, {rate} Hz, {}", if channels == 1 { "Mono" } else { "Stereo" })
                }
                AudioCodec::Flac => {
                    format!("FLAC (lossless) {}-bit, level {}, {} Hz, {ch}", self.audio.sample_format().bits(), self.audio.flac_level.min(8), r.sample_rate)
                }
                _ => {
                    let f = self.audio.sample_format();
                    format!("Uncompressed {}-bit{} PCM, {} Hz, {ch}", f.bits(), if f.is_float() { " float" } else { "" }, r.sample_rate)
                }
            }
        } else {
            "No audio".to_string()
        };
        let container = match self.format {
            _ if self.effective_multiplexer() == Multiplexer::Mkv => "Matroska",
            Format::H264 | Format::Hevc if self.effective_multiplexer() == Multiplexer::Mov => "QuickTime",
            Format::H264 | Format::Hevc | Format::Av1 => "MP4",
            Format::ProRes | Format::DnxHr | Format::Apv | Format::Mjpeg | Format::Uncompressed => "QuickTime",
            Format::MxfOp1a | Format::MxfOpAtom => self.mxf_video_codec.label(),
            f if f.is_image_sequence() => "Image sequence",
            _ => "",
        };
        let format = if container.is_empty() { self.format.label().to_string() } else { format!("{} ({container})", self.format.label()) };
        let estimated_bytes = self.estimate_bytes(seq_w, seq_h, seq_rate, seq_sr, duration);
        Summary { format, video, audio, estimated_bytes, estimated_size: format_bytes(estimated_bytes) }
    }
}

/// A time left, rounded up to the second: `45 s`, `2:05`, `1:02:05`.
pub fn format_eta(d: std::time::Duration) -> String {
    let s = d.as_secs().saturating_add(u64::from(d.subsec_nanos() > 0));
    match s {
        0..=59 => format!("{s} s"),
        60..=3599 => format!("{}:{:02}", s / 60, s % 60),
        _ => format!("{}:{:02}:{:02}", s / 3600, s % 3600 / 60, s % 60),
    }
}

/// `1.2 GB`, `350 MB`, `12 KB`.
pub fn format_bytes(b: u64) -> String {
    let b = b as f64;
    if b >= 1e9 {
        format!("{:.1} GB", b / 1e9)
    } else if b >= 1e6 {
        format!("{:.0} MB", b / 1e6)
    } else {
        format!("{:.0} KB", (b / 1e3).max(1.0))
    }
}
