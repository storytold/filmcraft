//! Intel oneVPL (MFX) hardware decoding of HEVC 4:2:2 10-bit on Windows.
//!
//! ```text
//! hvcC sample ──► Annex B ──► oneVPL HEVC decoder (GPU) ──► Y210 surface in system memory
//!                                                                 │ map, de-interleave, unmap
//!                                                                 ▼
//!                                            planar Yuv16 4:2:2 10-bit VideoFrame ──► HybridDecoder
//! ```
//!
//! Intel's drivers decode HEVC 4:2:2 10-bit (profile Main 4:2:2 10) only through oneVPL: Media
//! Foundation's HEVC decoders, NVDEC and VA-API take 4:2:0, and FilmCraft's own HEVC decoder takes
//! 4:2:0 as well. This backend is therefore the one hardware path for that footage — Fujifilm
//! X-H2 / X-T5 10-bit 4:2:2, for instance — and it is the only thing here: streams of any other
//! format are declined so the existing backends and the software decoders keep them.
//!
//! The oneVPL runtime on this class of machine offers exactly one output format for such a
//! stream, packed Y210; anything else is rejected with `MFX_ERR_INVALID_VIDEO_PARAM`. A session
//! whose driver does take another format is declined rather than read wrongly: the FFI session
//! checks the output fourcc after `MFXVideoDECODE_Init` and errors when it is not Y210.
//!
//! The session is set up from the first access unit, not from the sample entry: `DecodeHeader`
//! parses the picture from the bitstream. That is why [`OneVplDecoder::new`] only creates the
//! dispatcher session (so a machine without oneVPL or without a driver declines at the factory)
//! and the first [`VideoDecoder::decode`] reads the header and initialises the decoder. A stream
//! whose header the driver rejects fails that call, and [`crate::HybridDecoder`] continues in
//! software.

#[allow(unsafe_code)]
mod ffi;
mod y210;

use filmcraft_codecs::hw::{NalCodec, NalStreamInfo};
use filmcraft_codecs::{CodecError, DecodedFrame, Result, VideoDecoder};
use filmcraft_frame::VideoFrame;
use filmcraft_isobmff::SampleEntry;

use self::ffi::{Frame, Session};
use crate::annexb::to_annex_b;

/// Largest picture the backend takes (as the other hardware backends).
const MAX_SIDE: u32 = 8192;

/// What the decoder calls itself: `HybridDecoder` passes it on and the tests check the prefix.
pub const NAME: &str = "oneVPL HEVC 4:2:2 10-bit";

/// The stream description of a sample entry this backend takes (HEVC 4:2:2 10-bit), or `None` for
/// every other stream.
pub fn stream_info(entry: &SampleEntry) -> Option<NalStreamInfo> {
    let info = NalStreamInfo::from_entry(entry).and_then(std::result::Result::ok)?;
    takes(&info).then_some(info)
}

/// Whether this backend is for the stream: HEVC, 4:2:2, 10-bit luma and chroma, frame-coded, and
/// a picture size oneVPL surfaces can hold.
fn takes(info: &NalStreamInfo) -> bool {
    info.codec == NalCodec::Hevc && info.chroma_format_idc == 2 && info.bit_depth_luma == 10 && info.bit_depth_chroma == 10 && !info.interlaced && {
        let (_, _, w, h) = info.crop;
        let (cw, ch) = info.coded;
        w > 0 && h > 0 && w <= MAX_SIDE && h <= MAX_SIDE && cw <= MAX_SIDE && ch <= MAX_SIDE
    }
}

/// The oneVPL decoder for one HEVC 4:2:2 10-bit stream.
pub struct OneVplDecoder {
    session: Session,
    /// The stream as the hybrid decoder's tests (random access, disposable) see it.
    info: NalStreamInfo,
    /// The next sample must carry the stream's parameter sets (first of a run, after a reset or a
    /// flush).
    need_headers: bool,
    /// Whether the header was read and the decoder initialised (needs the first sample).
    started: bool,
    /// A reset could not make a new session: every decode fails and the hybrid decoder continues
    /// in software.
    broken: bool,
    /// The decoder has to be initialised again even though the session is still set up: a flush
    /// left it drained, and only `MFXVideoDECODE_Init` (or a reset) puts it back.
    needs_init: bool,
    /// The scale level the unpacked frames are made at (0 = full size). The decoder cannot decode
    /// smaller — no hardware decoder scales — so this only decides how much of each picture
    /// [`y210`] reads (see [`to_frame_at_level`](y210::to_frame_at_level)).
    level: u8,
}

impl OneVplDecoder {
    /// A decoder for `info`'s stream, or why this machine does not take it (no oneVPL, no driver,
    /// no hardware HEVC implementation).
    pub fn new(info: NalStreamInfo) -> std::result::Result<Self, String> {
        if !takes(&info) {
            return Err(format!("{}-bit {} HEVC", info.bit_depth_luma, info.chroma_format_idc));
        }
        let session = Session::open()?;
        Ok(Self { session, info, need_headers: true, started: false, broken: false, needs_init: false, level: 0 })
    }

    /// Read the stream header from `annex_b` and initialise the decoder for Y210 output.
    fn start(&mut self, annex_b: &[u8]) -> Result<()> {
        self.session.read_header(annex_b).map_err(CodecError::Decode)?;
        if self.session.inited() && !self.needs_init {
            // after a reset the decoder is already set up for the same stream: rewinding it is
            // enough, and another `MFXVideoDECODE_Init` would only cost the driver work
            self.started = true;
            return Ok(());
        }
        let layout = self.session.init().map_err(CodecError::Decode)?;
        log::info!("hardware decoding: {NAME} {}", layout.describe());
        self.needs_init = false;
        self.started = true;
        Ok(())
    }
}

impl VideoDecoder for OneVplDecoder {
    fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        if self.broken {
            return Err(CodecError::Decode("the oneVPL session could not be made again after a seek".into()));
        }
        let annex_b = to_annex_b(&self.info, sample, self.need_headers || !self.started).map_err(CodecError::Decode)?;
        if !self.started {
            self.start(&annex_b)?;
        }
        let info = &self.info;
        let level = self.level;
        let frames = match self.session.decode_au(&annex_b, pts as u64, |f| convert(info, f, level)) {
            Ok(frames) => frames,
            Err(why) => {
                // A driver that stopped answering does not come back in this session: remember that,
                // so the next frame goes straight to the software decoder instead of waiting out
                // the timeout again.
                self.broken = self.session.wedged();
                return Err(CodecError::Decode(why));
            }
        };
        self.need_headers = false;
        Ok(frames)
    }

    fn flush(&mut self) -> Vec<DecodedFrame> {
        if !self.started || self.broken || self.session.wedged() {
            return Vec::new();
        }
        let info = &self.info;
        let level = self.level;
        let frames = self.session.flush(|f| convert(info, f, level));
        // what follows a flush is a new run: the decoder is given the parameter sets again, and it
        // was left drained, so a decode without a reset has to initialise it again
        self.need_headers = true;
        self.needs_init = true;
        frames
    }

    fn reset(&mut self) {
        self.need_headers = true;
        self.started = false;
        // a reset rewinds the decoder to its initialised state, so no `init` is needed after it
        self.needs_init = false;
        if self.session.restart().is_err() {
            self.broken = true;
        }
    }

    fn name(&self) -> &str {
        NAME
    }

    fn is_random_access(&self, sample: &[u8]) -> Option<bool> {
        self.info.is_random_access(sample)
    }

    fn is_disposable(&self, sample: &[u8]) -> bool {
        self.info.is_disposable(sample)
    }

    fn set_scale(&mut self, level: u8) {
        // A hardware decoder cannot decode smaller — the picture is always full size — so the level
        // only decides how much of it `to_frame_at_level` reads out. Without this the field stayed
        // 0 and every preview paid for 25 megapixels: a quarter-size monitor kept 103.8 MB plans
        // and uploaded a 50 MB luma plane per frame.
        self.level = level.min(4);
    }
}

/// One mapped Y210 picture as the planar frame the rest of FilmCraft uses, unpacked at `level`.
fn convert(info: &NalStreamInfo, f: &Frame<'_>, level: u8) -> std::result::Result<DecodedFrame, String> {
    let frame: VideoFrame = y210::to_frame_at_level(f.plane, f.pitch, f.rows, f.crop, level, info.color, info.par)?;
    Ok(DecodedFrame { pts: f.pts as i64, frame, draft: false })
}
