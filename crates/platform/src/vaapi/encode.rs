//! VA-API hardware encoding (Linux): H.264 and H.265 (HEVC) on whatever GPU's driver takes
//! them — AMD (Mesa radeonsi) and Intel (iHD) both do, and [`super::va::EncSession`] tries every
//! render node in turn.
//!
//! The configuration is the headers' own: the caller fills the sequence, picture and slice
//! parameters and supplies the packed SPS/PPS (and VPS) — the Mesa and Intel drivers write
//! no SPS/PPS of their own into the coded buffer, they only take the ones handed to them
//! (Mesa regenerates them from the parameters it parsed out of the packed ones); slice
//! headers they do generate, from the slice parameters. One slice per picture, no B-frames
//! (so coded order is display order); the
//! Annex B bitstream comes back, the parameter sets are kept for the `avcC` / `hvcC` record
//! and the slices length-prefixed. [`export`] plugs it into Export the way NVENC is plugged in:
//! H.264 only when hardware encoding is asked for (the built-in software encoder otherwise),
//! H.265 whenever the format is chosen (there is no software HEVC encoder).
//!
//! Safe code: every libva call goes through [`super::va::EncSession`]'s safe API.

pub mod export;

use std::sync::Arc;

use filmcraft_isobmff::HevcConfig;

use super::ffi::{self, VABufferID, VAPictureH264, VAPictureHEVC, VASurfaceID};
use super::va::{Display, EncSession, all_displays};

/// The H.264 or HEVC profile to encode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    H264Baseline,
    H264Main,
    H264High,
    HevcMain,
    HevcMain10,
}

impl Profile {
    fn va_profile(self) -> ffi::VAProfile {
        match self {
            Profile::H264Baseline => ffi::VAProfileH264ConstrainedBaseline,
            Profile::H264Main => ffi::VAProfileH264Main,
            Profile::H264High => ffi::VAProfileH264High,
            Profile::HevcMain => ffi::VAProfileHEVCMain,
            Profile::HevcMain10 => ffi::VAProfileHEVCMain10,
        }
    }

    fn bits(self) -> u32 {
        match self {
            Profile::HevcMain10 => 10,
            _ => 8,
        }
    }

    fn hevc(self) -> bool {
        matches!(self, Profile::HevcMain | Profile::HevcMain10)
    }
}

/// Rate control: constant bitrate, variable bitrate (target with a ceiling), constant QP.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RcMode {
    Cbr,
    Vbr,
    Cqp,
}

impl RcMode {
    fn va_value(self) -> u32 {
        match self {
            RcMode::Cbr => ffi::VA_RC_CBR,
            RcMode::Vbr => ffi::VA_RC_VBR,
            RcMode::Cqp => ffi::VA_RC_CQP,
        }
    }
}

/// What to encode.
#[derive(Clone, Debug)]
pub struct Config {
    pub width: u32,
    pub height: u32,
    pub fps_num: u32,
    pub fps_den: u32,
    pub bitrate_kbps: u32,
    pub max_bitrate_kbps: u32,
    pub rc: RcMode,
    /// QP for CQP (and the starting QP otherwise), 0..51.
    pub qp: u32,
    pub profile: Profile,
    /// Pictures per IDR.
    pub keyint: u32,
    /// Sample aspect ratio (`None` or square: 1:1).
    pub pixel_aspect: Option<(u32, u32)>,
    /// Explicit H.264 level (`level_idc`, e.g. 41 for 4.1); `None` infers the lowest level
    /// that fits the picture, frame rate and peak bitrate.
    pub level: Option<u8>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            width: 1920,
            height: 1080,
            fps_num: 30,
            fps_den: 1,
            bitrate_kbps: 8000,
            max_bitrate_kbps: 12000,
            rc: RcMode::Vbr,
            qp: 26,
            profile: Profile::H264High,
            keyint: 60,
            pixel_aspect: None,
            level: None,
        }
    }
}

/// The parameter sets the driver wrote (without start codes), captured from its coded buffer.
#[derive(Clone, Debug, Default)]
pub struct ParamSets {
    pub vps: Vec<u8>,
    pub sps: Vec<u8>,
    pub pps: Vec<u8>,
}

/// A VA-API encoder for one export: its session, the picture counters the parameter buffers
/// need (frame number, picture order count, pictures since the last IDR) and the previous
/// picture's reconstruction surface.
pub struct VaEncoder {
    session: EncSession,
    cfg: Config,
    frame: u64,
    since_idr: u32,
    /// (surface, picture order count, frame number) of the last encoded picture.
    prev: Option<(VASurfaceID, u32, u16)>,
    /// Reconstruction surfaces in rotation (0, 1, 0, …).
    recon_next: usize,
    sets: ParamSets,
    hevc_config: Option<HevcConfig>,
    /// A submitted picture failed to synchronise: the context is unusable, and further
    /// pictures are rejected instead of retaining more buffers that nothing drains
    /// until a sync succeeds or the encoder is dropped.
    failed_sync: bool,
}

/// Why [`VaEncoder::new`] refused every node for a non-CQP request: the only nodes that
/// could encode at all were Intel ones, whose driver corrupts sample values in CBR/VBR
/// (measured on HEVC: solid gray encodes to magenta, primaries shift; CQP is exact, and
/// Mesa radeonsi is correct in every mode). The encoder never silently substitutes CQP
/// for the requested mode; a caller that wants CQP asks for it explicitly with
/// `RcMode::Cqp` (the export paths pass this refusal through: H.264 falls back to the
/// software encoder, HEVC reports the error so the user can choose CQP).
pub(crate) const INTEL_NEEDS_CQP: &str = "intel-cqp-required";

/// Whether this node must be skipped for `rc`: an Intel driver asked for CBR/VBR cannot
/// honour the mode without corrupting colours, so the loop moves on to a later node
/// that can (or reports [`INTEL_NEEDS_CQP`] when none does).
fn intel_rc_blocked(rc: RcMode, vendor: &str) -> bool {
    rc != RcMode::Cqp && vendor.contains("Intel")
}

/// Trial sessions kept alive, one per render node: destroying a VA context and then
/// encoding on the next session created on the same node wedges Mesa radeonsi's VCN
/// engine (RX 7800 XT, measured: the following session's picture submissions time out
/// in `vaSyncBuffer` and the kernel resets the ring; an independent FFmpeg encode on
/// the same stack is fine). Keeping a session alive across that gap — the trial's own
/// session, replaced only after a later trial has encoded — avoids the wedge while
/// that node's driver is in use. One small (320x240) session per node tried is
/// retained for the life of the process.
static TRIAL_SESSIONS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<u32, EncSession>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

/// Retain a successful trial's session for `node`, queueing the replaced session's
/// deferred teardown only now that its replacement has encoded.
fn retain_trial_session(node: u32, session: EncSession) {
    let _replaced = TRIAL_SESSIONS.lock().unwrap_or_else(|e| e.into_inner()).insert(node, session);
}

impl VaEncoder {
    /// Open an encoder for `cfg` on the first display whose driver takes it.
    pub fn new(cfg: Config) -> Result<Self, String> {
        let (w, h) = (cfg.width, cfg.height);
        if w == 0 || h == 0 || w % 2 != 0 || h % 2 != 0 {
            return Err(format!("{w}x{h}: VA-API encoding needs nonzero even dimensions"));
        }
        if cfg.profile.hevc() && (w % 8 != 0 || h % 8 != 0) {
            return Err(format!("{w}x{h}: VA-API HEVC encoding needs dimensions that are multiples of 8"));
        }
        if u16::try_from(w).is_err() || u16::try_from(h).is_err() {
            return Err(format!("{w}x{h} does not fit a VA-API picture"));
        }
        if cfg.fps_num == 0 || cfg.fps_den == 0 {
            return Err("frame rate".into());
        }
        let mut cfg = cfg;
        if !cfg.profile.hevc() {
            let Some(required) = h264_level_idc(w, h, cfg.fps_num, cfg.fps_den, seq_peak_bps(&cfg), cfg.profile == Profile::H264High) else {
                return Err(format!("{w}x{h} at {} fps exceeds the H.264 level 6.2 limits", cfg.fps_num));
            };
            // A level below what the stream needs is raised (the ExportSettings contract);
            // an explicit level above the minimum stands.
            cfg.level = Some(cfg.level.unwrap_or(0).max(required));
        }
        let cfg = Config { qp: cfg.qp.min(51), keyint: cfg.keyint.max(1), ..cfg };
        // Try each render node in turn, and keep the first that encodes a trial picture: a
        // driver that opens a context it cannot encode on must not shadow a later node that
        // can. The trial runs before the export session is created, so a failed trial leaves
        // only its own (off-caller-thread) teardown behind — no second session on this
        // display exists yet whose synchronous destruction could wait on the driver mutex
        // the cleanup holds. A successful trial's session stays alive on its node
        // (`retain_trial_session`), so the export session never encodes right after a
        // teardown on that node.
        let mut why = "no VA-API display".to_string();
        let mut intel_rc_skipped: Option<u32> = None;
        for display in all_displays() {
            let node_cfg = cfg.clone();
            if intel_rc_blocked(node_cfg.rc, display.vendor()) {
                // Not honoured here: silently substituting CQP would lose the
                // requested bitrate targeting even when a later node could honour
                // it, so Intel nodes are skipped for CBR/VBR and reported (below)
                // when nothing else can take the export.
                intel_rc_skipped = Some(display.node());
                continue;
            }
            if !Self::trial_encodes(display.node(), &node_cfg) {
                why = format!("/dev/dri/renderD{}: cannot encode a trial picture", display.node());
                continue;
            }
            // The export session gets its own display handle on this node, never the
            // cached shared one the decoder uses: encoder cleanup (which can stall in
            // an untimed driver destroy on a background worker) then runs on a handle
            // decoder setup never touches.
            match Display::open_node(display.node())
                .map(Arc::new)
                .and_then(|d| EncSession::new_on_display(d, node_cfg.profile.va_profile(), node_cfg.rc.va_value(), node_cfg.profile.bits(), (w, h)))
            {
                Ok(session) => {
                    return Ok(Self {
                        session,
                        cfg: node_cfg,
                        frame: 0,
                        since_idr: 0,
                        prev: None,
                        recon_next: 0,
                        sets: ParamSets::default(),
                        hevc_config: None,
                        failed_sync: false,
                    });
                }
                Err(e) => {
                    why = format!("/dev/dri/renderD{}: {e}", display.node());
                    continue;
                }
            }
        }
        if let Some(node) = intel_rc_skipped {
            return Err(format!(
                "{INTEL_NEEDS_CQP}: /dev/dri/renderD{node}: Intel VA-API corrupts colours in CBR/VBR encode and no other node honours the requested mode; retry with explicitly requested CQP"
            ));
        }
        Err(why)
    }

    /// Whether a minimal encoder for `cfg` on render node `node` encodes one small
    /// picture: the per-node trial behind [`new`](Self::new)'s node selection. It runs
    /// on its own fresh display handle (see [`new`](Self::new)).
    fn trial_encodes(node: u32, cfg: &Config) -> bool {
        // 320x240, not a token size: some drivers refuse tiny encode surfaces.
        let (w, h) = (320u32, 240u32);
        let Ok(display) = Display::open_node(node).map(Arc::new) else {
            return false;
        };
        let Ok(session) = EncSession::new_on_display(display, cfg.profile.va_profile(), cfg.rc.va_value(), cfg.profile.bits(), (w, h)) else {
            return false;
        };
        let mut trial = Self {
            session,
            cfg: Config { width: w, height: h, ..cfg.clone() },
            frame: 0,
            since_idr: 0,
            prev: None,
            recon_next: 0,
            sets: ParamSets::default(),
            hevc_config: None,
            failed_sync: false,
        };
        let encoded = if cfg.profile.bits() == 8 {
            let rgba = vec![128u8; (w * h * 4) as usize];
            trial.encode_rgba(&rgba, (w * 4) as usize).map(|(d, _)| !d.is_empty()).unwrap_or(false)
        } else {
            let luma = vec![0u8; (w * h * 2) as usize];
            let chroma = vec![0u8; (w * h * 2 / 2) as usize];
            trial.encode_biplanar(&luma, (w * 2) as usize, &chroma, (w * 2) as usize, 2).map(|(d, _)| !d.is_empty()).unwrap_or(false)
        };
        if encoded {
            // Keep the trial session alive on this node (see `TRIAL_SESSIONS`): the
            // export session created next must not encode right after a teardown.
            retain_trial_session(node, trial.session);
        }
        encoded
    }

    pub fn vendor(&self) -> &str {
        self.session.vendor()
    }

    pub fn parameter_sets(&self) -> &ParamSets {
        &self.sets
    }

    /// The `hvcC` record built from the driver's parameter sets (HEVC only, once an IDR ran).
    pub fn hevc_config(&self) -> Option<&HevcConfig> {
        self.hevc_config.as_ref()
    }

    pub fn profile(&self) -> Profile {
        self.cfg.profile
    }

    /// Reject further pictures once a submitted picture has failed to synchronise:
    /// every retry would retain another coded buffer (and its parameter buffers) that
    /// nothing drains, and the context state after a timeout is not trusted.
    fn ensure_usable(failed_sync: bool) -> Result<(), String> {
        if failed_sync { Err("VA-API encoder: a submitted picture failed to synchronise; this encoder is unusable".into()) } else { Ok(()) }
    }

    /// Encode one biplanar picture (`sample_bytes` 1 for NV12, 2 for P010 rows) and return its
    /// packet: length-prefixed slice NAL units (parameter sets and access unit delimiters
    /// removed, into [`parameter_sets`](Self::parameter_sets)) and whether it is an IDR.
    pub fn encode_biplanar(
        &mut self,
        luma: &[u8],
        luma_stride: usize,
        chroma: &[u8],
        chroma_stride: usize,
        sample_bytes: usize,
    ) -> Result<(Vec<u8>, bool), String> {
        Self::ensure_usable(self.failed_sync)?;
        let idr = self.frame == 0 || self.since_idr >= self.cfg.keyint;
        let since = if idr { 0 } else { self.since_idr };
        self.session.write(luma, luma_stride, chroma, chroma_stride, sample_bytes)?;
        self.finish_picture(idr, since, sample_bytes)
    }

    /// Encode one packed RGBA8888 picture: the driver converts it to the surface's NV12 in
    /// `vaPutImage`, so no colour conversion runs on the CPU. Returns the same packet as
    /// [`encode_biplanar`](Self::encode_biplanar).
    pub fn encode_rgba(&mut self, rgba: &[u8], stride: usize) -> Result<(Vec<u8>, bool), String> {
        Self::ensure_usable(self.failed_sync)?;
        if self.cfg.profile.bits() != 8 {
            return Err("RGBA pictures are 8-bit (use encode_biplanar for 10-bit)".into());
        }
        let idr = self.frame == 0 || self.since_idr >= self.cfg.keyint;
        let since = if idr { 0 } else { self.since_idr };
        self.session.write_rgba(rgba, stride)?;
        self.finish_picture(idr, since, 1)
    }

    /// Render the picture already written to the input surface and read its packet back.
    fn finish_picture(&mut self, idr: bool, since: u32, sample_bytes: usize) -> Result<(Vec<u8>, bool), String> {
        let recon = self.session.recon_surface(self.recon_next)?;
        let coded_size = coded_buffer_size(self.cfg.width, self.cfg.height, sample_bytes);
        let coded = self.session.empty_buffer(ffi::VAEncCodedBufferType, coded_size)?;
        let mut buffers: Vec<VABufferID> = Vec::with_capacity(4);
        let made = self.fill_buffers(coded, recon, idr, since, &mut buffers);
        let input = self.session.input_surface();
        let begun = made.and_then(|()| self.session.begin(input));
        let begun_ok = begun.is_ok();
        let rendered = begun.and_then(|()| self.session.render(&mut buffers));
        // A begun picture is always ended, so the context stays usable.
        let ended = if begun_ok { self.session.end() } else { Ok(()) };
        // No buffer is destroyed on this thread: an untimed driver destroy here could
        // block in feedback collection or on the driver mutex a cleanup holds, past
        // every bound the trial promises. All of this picture's buffers are retained
        // and handed to the cleanup worker (after a successful sync below, or at
        // teardown) instead.
        for id in &buffers {
            self.session.defer_destroy(*id);
        }
        // The coded buffer is destroyed only after a successful sync: destroying a
        // still-pending coded buffer can block untimed in the driver's feedback
        // collection (Mesa's destroy path), past the bound sync_coded promises, and its
        // safety contract requires a synchronised encoding. So every outcome below
        // retains the coded buffer before returning — no failure path can lose it:
        // synchronised, it is handed to the cleanup worker with this picture's other
        // buffers; unsynchronised (a fill/begin/render/end failure, or a sync timeout
        // — after which nothing maps it: sync_coded returns the timeout boundedly),
        // it is retained until a later picture synchronises, or the cleanup worker
        // synchronises it boundedly at teardown before destroying it. Either way it
        // is released by an explicit destroy, never leaked to the context destroy.
        let synced = rendered.and(ended).and_then(|()| self.session.sync_coded(coded, input));
        let result = match &synced {
            Ok(()) => self.session.read_coded(coded),
            Err(e) => Err(e.clone()),
        };
        if synced.is_ok() {
            self.session.defer_destroy(coded);
            self.session.queue_pending_destroy();
        } else {
            self.session.defer_unsynced_coded(coded);
        }
        if synced.is_err() && begun_ok {
            // The picture was submitted but never synchronised: reject every later
            // picture instead of retaining another undrained buffer set per call.
            // (Failures before submission — buffer fills, begin — do not latch this.)
            self.failed_sync = true;
        }
        let annexb = result?;
        let packet = packet_from_annexb(&annexb, self.cfg.profile.hevc(), &mut self.sets)?;
        if self.cfg.profile.hevc() && self.hevc_config.is_none() {
            self.hevc_config = Some(build_hevc_config(&self.sets, (self.cfg.width, self.cfg.height), self.cfg.profile.bits())?);
        }
        self.prev = Some((recon, since, (since & 0xff) as u16));
        self.recon_next = 1 - self.recon_next;
        self.since_idr = since + 1;
        self.frame += 1;
        Ok((packet, idr))
    }

    /// One packed header (parameter buffer + data buffer) of `ty` holding `data` (a
    /// header NAL unit with emulation-prevention bytes, which the parameter buffer declares).
    fn push_packed(&self, buffers: &mut Vec<VABufferID>, ty: u32, data: &[u8]) -> Result<(), String> {
        let param = ffi::VAEncPackedHeaderParameterBuffer {
            type_: ty,
            bit_length: u32::try_from(data.len().saturating_mul(8)).unwrap_or(u32::MAX),
            has_emulation_bytes: 1,
            va_reserved: [0; ffi::VA_PADDING_LOW],
        };
        buffers.push(self.session.param_buffer(ffi::VAEncPackedHeaderParameterBufferType, &param)?);
        buffers.push(self.session.data_buffer(ffi::VAEncPackedHeaderDataBufferType, data)?);
        Ok(())
    }

    /// The buffers of one picture: sequence and rate-control parameters on the first picture;
    /// packed sequence/picture headers on every IDR (the drivers write no SPS/PPS of their
    /// own — see the module docs); the picture parameters; a packed slice header (the
    /// drivers take the slice type and order counts from it — without it Mesa encodes
    /// every picture as an IDR); then the slice parameters.
    fn fill_buffers(&self, coded: VABufferID, recon: VASurfaceID, idr: bool, since: u32, buffers: &mut Vec<VABufferID>) -> Result<(), String> {
        if self.frame == 0 {
            let buf = match self.sequence_params() {
                SeqParams::H264(s) => self.session.sequence_buffer_h264(&s)?,
                SeqParams::Hevc(s) => self.session.sequence_buffer_hevc(&s)?,
            };
            buffers.push(buf);
            let rc = rc_misc_buffer(&self.cfg);
            let buf = self.session.data_buffer(ffi::VAEncMiscParameterBufferType, &rc)?;
            buffers.push(buf);
        }
        if idr {
            match self.cfg.profile {
                Profile::HevcMain | Profile::HevcMain10 => {
                    self.push_packed(buffers, ffi::VAEncPackedHeaderSequence, &Self::hevc_vps(&self.cfg))?;
                    self.push_packed(buffers, ffi::VAEncPackedHeaderSequence, &Self::hevc_sps(&self.cfg))?;
                    self.push_packed(buffers, ffi::VAEncPackedHeaderPicture, &self.hevc_pps())?;
                }
                _ => {
                    self.push_packed(buffers, ffi::VAEncPackedHeaderSequence, &Self::h264_sps(&self.cfg))?;
                    self.push_packed(buffers, ffi::VAEncPackedHeaderPicture, &self.h264_pps())?;
                }
            }
        }
        // Each buffer joins `buffers` (the cleanup list) as soon as it exists, so a failure
        // part-way through leaves nothing untracked; submission order is kept by holding the
        // slice parameters back until after the packed slice header.
        if self.cfg.profile.hevc() {
            let pic = self.hevc_pic_params(coded, recon, idr, since);
            buffers.push(self.session.param_buffer(ffi::VAEncPictureParameterBufferType, &pic)?);
            let slice = self.session.param_buffer(ffi::VAEncSliceParameterBufferType, &self.hevc_slice_params(idr))?;
            if let Err(e) = self.push_packed(buffers, ffi::VAEncPackedHeaderSlice, &self.hevc_slice_header(idr, since)) {
                buffers.push(slice);
                return Err(e);
            }
            buffers.push(slice);
        } else {
            let pic = self.h264_pic_params(coded, recon, idr, since);
            buffers.push(self.session.param_buffer(ffi::VAEncPictureParameterBufferType, &pic)?);
            let slice = self.session.param_buffer(ffi::VAEncSliceParameterBufferType, &self.h264_slice_params(idr, since))?;
            if let Err(e) = self.push_packed(buffers, ffi::VAEncPackedHeaderSlice, &self.h264_slice_header(idr, since)) {
                buffers.push(slice);
                return Err(e);
            }
            buffers.push(slice);
        }
        Ok(())
    }

    fn sequence_params(&self) -> SeqParams {
        if self.cfg.profile.hevc() { SeqParams::Hevc(self.hevc_seq_params()) } else { SeqParams::H264(Box::new(self.h264_seq_params())) }
    }
}

/// The two sequence-parameter shapes, so one `param_buffer` call serves both codecs. The
/// H.264 shape is boxed (it carries the 256-entry offset table, over a kilobyte).
enum SeqParams {
    H264(Box<ffi::VAEncSequenceParameterBufferH264>),
    Hevc(ffi::VAEncSequenceParameterBufferHEVC),
}

impl VaEncoder {
    fn h264_pic(&self, surface: VASurfaceID, poc: u32, frame_num: u16) -> VAPictureH264 {
        VAPictureH264 {
            picture_id: surface,
            frame_idx: u32::from(frame_num),
            flags: ffi::VA_PICTURE_H264_SHORT_TERM_REFERENCE,
            TopFieldOrderCnt: poc as i32,
            BottomFieldOrderCnt: poc as i32,
            va_reserved: [0; ffi::VA_PADDING_LOW],
        }
    }

    fn h264_seq_params(&self) -> ffi::VAEncSequenceParameterBufferH264 {
        use ffi::{enc_h264_seq_bits as b, enc_h264_vui_bits as v};
        let (w, h) = (self.cfg.width, self.cfg.height);
        let mb_w = w.div_ceil(16);
        let mb_h = h.div_ceil(16);
        let bps = seq_bits_per_second(&self.cfg);
        let (sar_w, sar_h, aspect_idc) = match self.cfg.pixel_aspect {
            Some((n, d)) if n != d => (n, d, 255),
            _ => (1, 1, 1),
        };
        ffi::VAEncSequenceParameterBufferH264 {
            seq_parameter_set_id: 0,
            level_idc: Self::h264_level(&self.cfg),
            intra_period: self.cfg.keyint,
            intra_idr_period: self.cfg.keyint,
            ip_period: 1,
            bits_per_second: bps,
            max_num_ref_frames: 1,
            picture_width_in_mbs: mb_w as u16,
            picture_height_in_mbs: mb_h as u16,
            seq_fields: (1 << b::CHROMA_FORMAT_IDC)
                | (1 << b::FRAME_MBS_ONLY)
                | ((self.cfg.profile == Profile::H264High) as u32) << b::DIRECT_8X8_INFERENCE
                | (4 << b::LOG2_MAX_FRAME_NUM_MINUS4)
                | (0 << b::PIC_ORDER_CNT_TYPE)
                | (4 << b::LOG2_MAX_PIC_ORDER_CNT_LSB_MINUS4)
                | (1 << b::DELTA_PIC_ORDER_ALWAYS_ZERO),
            bit_depth_luma_minus8: 0,
            bit_depth_chroma_minus8: 0,
            num_ref_frames_in_pic_order_cnt_cycle: 0,
            offset_for_non_ref_pic: 0,
            offset_for_top_to_bottom_field: 0,
            offset_for_ref_frame: [0; 256],
            frame_cropping_flag: if mb_w * 16 != w || mb_h * 16 != h { 1 } else { 0 },
            frame_crop_left_offset: 0,
            frame_crop_right_offset: (mb_w * 16 - w) / 2,
            frame_crop_top_offset: 0,
            frame_crop_bottom_offset: (mb_h * 16 - h) / 2,
            vui_parameters_present_flag: 1,
            vui_fields: (1 << v::ASPECT_RATIO_INFO_PRESENT) | (1 << v::TIMING_INFO_PRESENT) | (1 << v::FIXED_FRAME_RATE),
            aspect_ratio_idc: aspect_idc,
            sar_width: sar_w,
            sar_height: sar_h,
            num_units_in_tick: self.cfg.fps_den,
            time_scale: h264_time_scale(self.cfg.fps_num),
            va_reserved: [0; ffi::VA_PADDING_LOW],
        }
    }

    fn h264_pic_params(&self, coded: VABufferID, recon: VASurfaceID, idr: bool, since: u32) -> ffi::VAEncPictureParameterBufferH264 {
        use ffi::enc_h264_pic_bits as b;
        let poc = since * 2;
        let frame_num = (since & 0xff) as u16;
        let mut refs = [VAPictureH264::INVALID; 16];
        if !idr && let Some((surface, p_poc, p_fn)) = self.prev {
            refs[0] = self.h264_pic(surface, p_poc * 2, p_fn);
        }
        ffi::VAEncPictureParameterBufferH264 {
            CurrPic: self.h264_pic(recon, poc, frame_num),
            ReferenceFrames: refs,
            coded_buf: coded,
            pic_parameter_set_id: 0,
            seq_parameter_set_id: 0,
            last_picture: 0,
            frame_num,
            pic_init_qp: self.cfg.qp as u8,
            num_ref_idx_l0_active_minus1: 0,
            num_ref_idx_l1_active_minus1: 0,
            chroma_qp_index_offset: 0,
            second_chroma_qp_index_offset: 0,
            pic_fields: (idr as u32) << b::IDR_PIC
                | (1 << b::REFERENCE_PIC)
                | ((self.cfg.profile != Profile::H264Baseline) as u32) << b::ENTROPY_CODING_MODE
                | ((self.cfg.profile == Profile::H264High) as u32) << b::TRANSFORM_8X8_MODE
                | (1 << b::DEBLOCKING_FILTER_CONTROL_PRESENT),
            va_reserved: [0; ffi::VA_PADDING_LOW],
        }
    }

    fn h264_slice_params(&self, idr: bool, since: u32) -> ffi::VAEncSliceParameterBufferH264 {
        let mb_w = self.cfg.width.div_ceil(16);
        let mb_h = self.cfg.height.div_ceil(16);
        let mut list0 = [VAPictureH264::INVALID; 32];
        if !idr && let Some((surface, p_poc, p_fn)) = self.prev {
            list0[0] = self.h264_pic(surface, p_poc * 2, p_fn);
        }
        ffi::VAEncSliceParameterBufferH264 {
            macroblock_address: 0,
            num_macroblocks: mb_w * mb_h,
            macroblock_info: ffi::VA_INVALID_ID,
            slice_type: if idr { 2 } else { 0 },
            pic_parameter_set_id: 0,
            idr_pic_id: 0,
            pic_order_cnt_lsb: ((since * 2) & 0xff) as u16,
            delta_pic_order_cnt_bottom: 0,
            delta_pic_order_cnt: [0; 2],
            direct_spatial_mv_pred_flag: 0,
            num_ref_idx_active_override_flag: if idr { 0 } else { 1 },
            num_ref_idx_l0_active_minus1: 0,
            num_ref_idx_l1_active_minus1: 0,
            RefPicList0: list0,
            RefPicList1: [VAPictureH264::INVALID; 32],
            luma_log2_weight_denom: 0,
            chroma_log2_weight_denom: 0,
            luma_weight_l0_flag: 0,
            luma_weight_l0: [0; 32],
            luma_offset_l0: [0; 32],
            chroma_weight_l0_flag: 0,
            chroma_weight_l0: [[0; 2]; 32],
            chroma_offset_l0: [[0; 2]; 32],
            luma_weight_l1_flag: 0,
            luma_weight_l1: [0; 32],
            luma_offset_l1: [0; 32],
            chroma_weight_l1_flag: 0,
            chroma_weight_l1: [[0; 2]; 32],
            chroma_offset_l1: [[0; 2]; 32],
            cabac_init_idc: 0,
            slice_qp_delta: 0,
            disable_deblocking_filter_idc: 0,
            slice_alpha_c0_offset_div2: 0,
            slice_beta_offset_div2: 0,
            va_reserved: [0; ffi::VA_PADDING_LOW],
        }
    }

    fn hevc_pic(&self, surface: VASurfaceID, poc: u32, reference: bool) -> VAPictureHEVC {
        VAPictureHEVC {
            picture_id: surface,
            pic_order_cnt: poc as i32,
            flags: if reference { ffi::VA_PICTURE_HEVC_RPS_ST_CURR_BEFORE } else { 0 },
            va_reserved: [0; ffi::VA_PADDING_LOW],
        }
    }

    fn hevc_seq_params(&self) -> ffi::VAEncSequenceParameterBufferHEVC {
        use ffi::{enc_hevc_seq_bits as b, enc_hevc_vui_bits as v};
        let (w, h) = (self.cfg.width, self.cfg.height);
        let bits = self.cfg.profile.bits();
        let (level_idc, tier) = match crate::nvenc::hevc::main_tier_level(w, h, (self.cfg.fps_num, self.cfg.fps_den), seq_peak_bps(&self.cfg) / 1000) {
            Some(l) => (crate::nvenc::hevc::level_code(l).unwrap_or(120), 0),
            None => (186, 1),
        };
        ffi::VAEncSequenceParameterBufferHEVC {
            general_profile_idc: if bits == 10 { 2 } else { 1 },
            general_level_idc: level_idc,
            general_tier_flag: tier,
            intra_period: self.cfg.keyint,
            intra_idr_period: self.cfg.keyint,
            ip_period: 1,
            bits_per_second: seq_bits_per_second(&self.cfg),
            pic_width_in_luma_samples: w as u16,
            pic_height_in_luma_samples: h as u16,
            seq_fields: (1 << b::CHROMA_FORMAT_IDC)
                | ((bits - 8) << b::BIT_DEPTH_LUMA_MINUS8)
                | ((bits - 8) << b::BIT_DEPTH_CHROMA_MINUS8)
                | (1 << b::AMP_ENABLED)
                | (1 << b::LOW_DELAY_SEQ),
            log2_min_luma_coding_block_size_minus3: 0,
            log2_diff_max_min_luma_coding_block_size: 3,
            log2_min_transform_block_size_minus2: 0,
            log2_diff_max_min_transform_block_size: 3,
            max_transform_hierarchy_depth_inter: 2,
            max_transform_hierarchy_depth_intra: 2,
            pcm_sample_bit_depth_luma_minus1: 0,
            pcm_sample_bit_depth_chroma_minus1: 0,
            log2_min_pcm_luma_coding_block_size_minus3: 0,
            log2_max_pcm_luma_coding_block_size_minus3: 0,
            vui_parameters_present_flag: 1,
            vui_fields: (1 << v::ASPECT_RATIO_INFO_PRESENT) | (1 << v::VUI_TIMING_INFO_PRESENT),
            aspect_ratio_idc: 1,
            sar_width: 1,
            sar_height: 1,
            vui_num_units_in_tick: self.cfg.fps_den,
            vui_time_scale: self.cfg.fps_num,
            min_spatial_segmentation_idc: 0,
            max_bytes_per_pic_denom: 0,
            max_bits_per_min_cu_denom: 0,
            scc_fields: 0,
            va_reserved: [0; ffi::VA_PADDING_MEDIUM - 1],
        }
    }

    fn hevc_pic_params(&self, coded: VABufferID, recon: VASurfaceID, idr: bool, since: u32) -> ffi::VAEncPictureParameterBufferHEVC {
        use ffi::enc_hevc_pic_bits as b;
        let mut refs = [VAPictureHEVC::INVALID; 15];
        if !idr && let Some((surface, p_poc, _)) = self.prev {
            refs[0] = self.hevc_pic(surface, p_poc, true);
        }
        ffi::VAEncPictureParameterBufferHEVC {
            decoded_curr_pic: self.hevc_pic(recon, since, false),
            reference_frames: refs,
            coded_buf: coded,
            collocated_ref_pic_index: 0,
            last_picture: 0,
            pic_init_qp: self.cfg.qp as u8,
            diff_cu_qp_delta_depth: 0,
            pps_cb_qp_offset: 0,
            pps_cr_qp_offset: 0,
            num_tile_columns_minus1: 0,
            num_tile_rows_minus1: 0,
            column_width_minus1: [0; 19],
            row_height_minus1: [0; 21],
            log2_parallel_merge_level_minus2: 0,
            ctu_max_bitsize_allowed: 0,
            num_ref_idx_l0_default_active_minus1: 0,
            num_ref_idx_l1_default_active_minus1: 0,
            slice_pic_parameter_set_id: 0,
            nal_unit_type: if idr { 19 } else { 1 },
            // No PPS_LOOP_FILTER_ACROSS_SLICES_ENABLED: see hevc_pps (one slice per picture, and
            // Intel's IDR slice-header alignment quirk).
            pic_fields: (idr as u32) << b::IDR_PIC | ((if idr { 1 } else { 2 }) << b::CODING_TYPE) | (1 << b::REFERENCE_PIC),
            hierarchical_level_plus1: 0,
            va_byte_reserved: 0,
            scc_fields: 0,
            va_reserved: [0; 15],
        }
    }

    fn hevc_slice_params(&self, idr: bool) -> ffi::VAEncSliceParameterBufferHEVC {
        use ffi::enc_hevc_slice_bits as b;
        let ctu_cols = self.cfg.width.div_ceil(64);
        let ctu_rows = self.cfg.height.div_ceil(64);
        let mut list0 = [VAPictureHEVC::INVALID; 15];
        if !idr && let Some((surface, p_poc, _)) = self.prev {
            list0[0] = self.hevc_pic(surface, p_poc, true);
        }
        ffi::VAEncSliceParameterBufferHEVC {
            slice_segment_address: 0,
            num_ctu_in_slice: ctu_cols * ctu_rows,
            slice_type: if idr { 2 } else { 1 },
            slice_pic_parameter_set_id: 0,
            num_ref_idx_l0_active_minus1: 0,
            num_ref_idx_l1_active_minus1: 0,
            ref_pic_list0: list0,
            ref_pic_list1: [VAPictureHEVC::INVALID; 15],
            luma_log2_weight_denom: 0,
            delta_chroma_log2_weight_denom: 0,
            delta_luma_weight_l0: [0; 15],
            luma_offset_l0: [0; 15],
            delta_chroma_weight_l0: [[0; 2]; 15],
            chroma_offset_l0: [[0; 2]; 15],
            delta_luma_weight_l1: [0; 15],
            luma_offset_l1: [0; 15],
            delta_chroma_weight_l1: [[0; 2]; 15],
            chroma_offset_l1: [[0; 2]; 15],
            max_num_merge_cand: 5,
            slice_qp_delta: 0,
            slice_cb_qp_offset: 0,
            slice_cr_qp_offset: 0,
            slice_beta_offset_div2: 0,
            slice_tc_offset_div2: 0,
            slice_fields: (1 << b::LAST_SLICE_OF_PIC) | ((!idr as u32) << b::NUM_REF_IDX_ACTIVE_OVERRIDE),
            pred_weight_table_bit_offset: 0,
            pred_weight_table_bit_length: 0,
            va_reserved: [0; ffi::VA_PADDING_MEDIUM - 2],
        }
    }
}

/// Bits per second for the sequence parameters: the target for CBR, the ceiling for VBR,
/// none for CQP (the QP drives it).
fn seq_bits_per_second(cfg: &Config) -> u32 {
    match cfg.rc {
        RcMode::Cbr => cfg.bitrate_kbps.saturating_mul(1000),
        RcMode::Vbr => cfg.max_bitrate_kbps.saturating_mul(1000),
        RcMode::Cqp => 0,
    }
}

/// The peak bitrate a level must allow (bits per second).
fn seq_peak_bps(cfg: &Config) -> u32 {
    match cfg.rc {
        RcMode::Cbr => cfg.bitrate_kbps.saturating_mul(1000),
        _ => cfg.max_bitrate_kbps.max(cfg.bitrate_kbps).saturating_mul(1000),
    }
}

/// The lowest H.264 level (`level_idc`) whose macroblock, macroblock-rate and bitrate limits
/// take this picture at this frame rate and peak bitrate; 5.2 beyond. The bitrate column is
/// the Main-profile Table A-1 column; High profile multiplies it by 1.25.
fn h264_level_idc(w: u32, h: u32, fps_num: u32, fps_den: u32, peak_bps: u32, high_profile: bool) -> Option<u8> {
    // (level_idc, MaxFS in macroblocks, MaxMBPS in macroblocks/s, MaxBR in kbit/s).
    // MaxBR is the Main-profile column of Table A-1 (the same values craft-video's
    // `pick_level` uses); the inference must not invent a higher minimum than the
    // stream needs, or it would override an explicit level that already fits.
    const LEVELS: [(u8, u64, u64, u64); 17] = [
        (10, 99, 1_485, 64),
        (11, 396, 1_485, 192),
        (20, 396, 14_850, 2_000),
        (21, 792, 19_800, 4_000),
        (22, 1_620, 20_250, 4_000),
        (30, 1_620, 40_500, 10_000),
        (31, 3_600, 108_000, 14_000),
        (32, 5_120, 216_000, 20_000),
        (40, 8_192, 245_760, 20_000),
        (41, 8_192, 245_760, 50_000),
        (42, 8_704, 522_240, 50_000),
        (50, 22_080, 589_824, 135_000),
        (51, 36_864, 983_040, 240_000),
        (52, 36_864, 2_073_600, 240_000),
        (60, 36_864, 4_177_920, 240_000),
        (61, 36_864, 8_355_840, 480_000),
        (62, 36_864, 16_711_680, 800_000),
    ];
    let fs = (u64::from(w).div_ceil(16) * u64::from(h).div_ceil(16)).max(1);
    let mbps = fs.saturating_mul(u64::from(fps_num)).div_ceil(u64::from(fps_den.max(1)));
    let br = u64::from(peak_bps).div_ceil(1000);
    let br_factor: u64 = if high_profile { 5 } else { 4 };
    for &(idc, max_fs, max_mbps, max_br) in &LEVELS {
        if fs <= max_fs && mbps <= max_mbps && br * 4 <= max_br * br_factor {
            return Some(idc);
        }
    }
    None
}

/// The H.264 VUI clock rate for `fps_num`/`fps_den`: `time_scale` counts half-frame ticks
/// (the H.264 convention), so it is twice the frame rate numerator.
fn h264_time_scale(fps_num: u32) -> u32 {
    fps_num.checked_mul(2).unwrap_or(fps_num)
}

/// Coded-buffer size for one picture: a luma-sized buffer at least, capped.
fn coded_buffer_size(w: u32, h: u32, sample_bytes: usize) -> u32 {
    let want = u64::from(w).saturating_mul(u64::from(h)).saturating_mul(sample_bytes as u64);
    want.clamp(1 << 20, 1 << 28) as u32
}

/// The misc rate-control buffer for the first picture: the type word, then the
/// `VAEncMiscParameterRateControl` fields as little-endian native `u32`s (all of them, so the
/// byte layout is the struct's on the little-endian hosts libva targets).
fn rc_misc_buffer(cfg: &Config) -> Vec<u8> {
    let target_pct = match cfg.rc {
        RcMode::Vbr if cfg.max_bitrate_kbps > 0 => (u64::from(cfg.bitrate_kbps) * 100 / u64::from(cfg.max_bitrate_kbps)).clamp(1, 100) as u32,
        _ => 100,
    };
    // 32 words: the type word, the rate-control fields, and zero padding out to (past) the
    // struct's reserved tail, so a driver reading trailing fields never sees a short buffer.
    let mut fields = [0u32; 32];
    fields[..5].copy_from_slice(&[ffi::VAEncMiscParameterTypeRateControl, seq_bits_per_second(cfg), target_pct, 1000, cfg.qp]);
    let mut out = Vec::with_capacity(fields.len() * 4);
    for f in fields {
        out.extend_from_slice(&f.to_le_bytes());
    }
    out
}

/// Start-code positions of an Annex B stream as `(payload_start, payload_end)` ranges,
/// preferring the four-byte prefix where the stream uses it.
fn annexb_ranges(data: &[u8]) -> Vec<(usize, usize)> {
    let mut starts: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i + 2 < data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            if i > 0 && data[i - 1] == 0 {
                starts.push((i - 1, 4));
            } else {
                starts.push((i, 3));
            }
            i += 3;
            continue;
        }
        i += 1;
    }
    let mut ranges = Vec::with_capacity(starts.len());
    for (k, &(pos, prefix)) in starts.iter().enumerate() {
        let begin = pos + prefix;
        let end = starts.get(k + 1).map_or(data.len(), |&(p, _)| p);
        if begin < end {
            ranges.push((begin, end));
        }
    }
    ranges
}

fn nal_type(nal: &[u8], hevc: bool) -> Option<u8> {
    let first = *nal.first()?;
    Some(if hevc { (first >> 1) & 0x3f } else { first & 0x1f })
}

/// One picture's Annex B coded buffer as a length-prefixed packet: parameter sets captured
/// into `sets` (first seen wins) and removed, access unit delimiters removed, the rest kept.
fn packet_from_annexb(data: &[u8], hevc: bool, sets: &mut ParamSets) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut slices = 0u32;
    for (begin, end) in annexb_ranges(data) {
        let nal = &data[begin..end];
        let Some(ty) = nal_type(nal, hevc) else { continue };
        match (hevc, ty) {
            (false, 7) if sets.sps.is_empty() => sets.sps = nal.to_vec(),
            (false, 8) if sets.pps.is_empty() => sets.pps = nal.to_vec(),
            (true, 32) if sets.vps.is_empty() => sets.vps = nal.to_vec(),
            (true, 33) if sets.sps.is_empty() => sets.sps = nal.to_vec(),
            (true, 34) if sets.pps.is_empty() => sets.pps = nal.to_vec(),
            (false, 7) | (false, 8) | (true, 32..=34) => {}
            // Access unit delimiters, and filler data (the drivers pad the coded buffer to
            // alignment with a filler NAL of 0xFF bytes).
            (false, 9) | (true, 35) | (false, 12) | (true, 38) => {}
            _ => {
                let len = u32::try_from(nal.len()).map_err(|_| "NAL unit too large".to_string())?;
                out.extend_from_slice(&len.to_be_bytes());
                out.extend_from_slice(nal);
                // Only VCL units make this a picture: SEI and filler ride along in a
                // picture's packet but must not let an empty buffer pass as one.
                let vcl = if hevc { ty <= 21 } else { ty == 1 || ty == 5 };
                if vcl {
                    slices += 1;
                }
            }
        }
    }
    if slices == 0 {
        return Err("the driver produced no slice NAL units".into());
    }
    Ok(out)
}

/// The `hvcC` record of the driver's own parameter sets, refused if they are not the HEVC
/// Main / Main 10 stream that was asked for (the NVENC backend's builder, same check).
fn build_hevc_config(sets: &ParamSets, size: (u32, u32), bits: u32) -> Result<HevcConfig, String> {
    // The drivers signal a decoded picture buffer of one (see `raise_sps_dpb`): correct the
    // stored SPS so hardware decoders other than the encoder's own driver can read the stream,
    // and lift the stored VPS with it so each SPS sub-layer stays within its VPS bound.
    let sps = crate::nvenc::hevc::raise_sps_dpb(&sets.sps);
    let floor = crate::nvenc::hevc::sps_dpb_values(&sps).and_then(|v| v.into_iter().max()).unwrap_or(4).max(4);
    let vps = crate::nvenc::hevc::raise_vps_dpb(&sets.vps, floor);
    crate::nvenc::hevc::hevc_config(&vps, &sps, &sets.pps, size, bits as u8).map_err(|e| format!("the driver's HEVC parameter sets were refused: {e}"))
}

/// Whether an encoder of `profile` at `rc` opens on this machine and encodes one gray
/// 640×360 picture: the probe behind every `*_available` below.
fn probe(profile: Profile, rc: RcMode) -> bool {
    let (w, h) = (640u32, 360u32);
    let cfg = Config { width: w, height: h, bitrate_kbps: 2000, max_bitrate_kbps: 3000, rc, profile, ..Default::default() };
    let mut enc = match VaEncoder::new(cfg) {
        Ok(e) => e,
        Err(why) if rc != RcMode::Cqp && why.starts_with(INTEL_NEEDS_CQP) => {
            // Availability asks whether an encoder can be made at all: an
            // Intel-only machine can encode in CQP, so a CBR/VBR probe checks
            // the CQP capability. Exporting CBR/VBR there still declines or
            // reports the refusal instead of switching modes.
            return probe(profile, RcMode::Cqp);
        }
        Err(why) => {
            log::info!("no VA-API {} encoder: {why}", if profile.hevc() { "HEVC" } else { "H.264" });
            return false;
        }
    };
    let sample: &[u8] = if profile.bits() == 10 { &[0x00, 0x80] } else { &[128] };
    let sample_bytes = sample.len();
    let luma = sample.repeat((w * h) as usize);
    let chroma = sample.repeat((w * (h / 2)) as usize);
    match enc.encode_biplanar(&luma, w as usize * sample_bytes, &chroma, w as usize * sample_bytes, sample_bytes) {
        Ok((data, key)) if !data.is_empty() && key && !enc.parameter_sets().sps.is_empty() => {
            log::info!("VA-API {} encoding on {}", if profile.hevc() { "HEVC" } else { "H.264" }, enc.vendor());
            true
        }
        Ok(_) => false,
        Err(why) => {
            log::info!("VA-API {} probe encode failed: {why}", if profile.hevc() { "HEVC" } else { "H.264" });
            false
        }
    }
}

/// Whether this system's VA-API can encode H.264 (asked once, the answer kept).
pub fn h264_available() -> bool {
    static YES: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *YES.get_or_init(|| probe(Profile::H264High, RcMode::Cbr))
}

/// Whether this system's VA-API can encode H.264 in constant-QP mode.
pub fn h264_cqp_available() -> bool {
    static YES: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *YES.get_or_init(|| probe(Profile::H264High, RcMode::Cqp))
}

/// Whether this system's VA-API can encode HEVC Main: what makes the H.265 export format
/// available where NVENC is absent.
pub fn hevc_available() -> bool {
    static YES: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *YES.get_or_init(|| probe(Profile::HevcMain, RcMode::Cbr))
}

/// Whether this system's VA-API can encode HEVC Main 10 (10-bit): HDR H.265 exports.
pub fn hevc_hdr_available() -> bool {
    static YES: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *YES.get_or_init(|| hevc_available() && probe(Profile::HevcMain10, RcMode::Cbr))
}

/// Whether this system's VA-API can encode HEVC in constant-QP mode.
pub fn hevc_cqp_available() -> bool {
    static YES: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *YES.get_or_init(|| probe(Profile::HevcMain, RcMode::Cqp))
}

/// A minimal MSB-first bit writer for RBSP header syntax (headers are small; clarity over speed).
struct BitWriter {
    bytes: Vec<u8>,
    cur: u32,
    nbits: u32,
}

impl BitWriter {
    fn new() -> Self {
        Self { bytes: Vec::new(), cur: 0, nbits: 0 }
    }

    fn bit(&mut self, b: bool) {
        self.cur = (self.cur << 1) | u32::from(b);
        self.nbits += 1;
        if self.nbits == 8 {
            self.bytes.push(self.cur as u8);
            self.cur = 0;
            self.nbits = 0;
        }
    }

    fn u(&mut self, val: u64, bits: u32) {
        for i in (0..bits).rev() {
            self.bit((val >> i) & 1 == 1);
        }
    }

    fn ue(&mut self, val: u32) {
        let code = val.saturating_add(1);
        let len = 32 - code.leading_zeros();
        for _ in 1..len {
            self.bit(false);
        }
        self.u(u64::from(code), len);
    }

    fn se(&mut self, val: i32) {
        self.ue(if val <= 0 { (-2 * val) as u32 } else { (2 * val - 1) as u32 });
    }

    /// `rbsp_trailing_bits` (or CABAC alignment, the same shape): a 1 bit, then zeros to the byte.
    fn trailing(&mut self) {
        self.bit(true);
        while self.nbits != 0 {
            self.bit(false);
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.nbits != 0 {
            self.cur <<= 8 - self.nbits;
            self.bytes.push(self.cur as u8);
        }
        self.bytes
    }
}

/// Emulation prevention over an RBSP: a `0x03` after every two zero bytes when the next byte
/// would make a start code lookalike.
fn emulation_prevent(rbsp: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rbsp.len() + rbsp.len() / 16);
    let mut zeros = 0u32;
    for &b in rbsp {
        if zeros >= 2 && b <= 3 {
            out.push(3);
            zeros = 0;
        }
        out.push(b);
        zeros = if b == 0 { zeros + 1 } else { 0 };
    }
    out
}

/// A packed NAL unit: four-byte start code, `header` bytes, then the RBSP with emulation
/// prevention bytes (the packed-header parameter buffer says they are present).
fn nal(header: &[u8], rbsp: &[u8]) -> Vec<u8> {
    let mut out = vec![0, 0, 0, 1];
    out.extend_from_slice(header);
    out.extend_from_slice(&emulation_prevent(rbsp));
    out
}

impl VaEncoder {
    /// H.264 profile/level from the configuration (the SPS and the sequence parameters agree).
    fn h264_profile_idc(cfg: &Config) -> u64 {
        match cfg.profile {
            Profile::H264Baseline => 66,
            Profile::H264Main => 77,
            _ => 100,
        }
    }

    fn h264_level(cfg: &Config) -> u8 {
        // `new` refused a picture no level fits (when no level was asked for), so the
        // inferred fallback here is unreachable for encoders `new` accepted.
        cfg.level.unwrap_or_else(|| {
            h264_level_idc(cfg.width, cfg.height, cfg.fps_num, cfg.fps_den, seq_peak_bps(cfg), cfg.profile == Profile::H264High).unwrap_or(52)
        })
    }

    /// (macroblock width, macroblock height, crop right in samples, crop bottom) for the size.
    fn h264_mbs_crop(cfg: &Config) -> (u32, u32, u32, u32) {
        let mb_w = cfg.width.div_ceil(16);
        let mb_h = cfg.height.div_ceil(16);
        (mb_w, mb_h, (mb_w * 16 - cfg.width) / 2, (mb_h * 16 - cfg.height) / 2)
    }

    /// The packed SPS for this configuration (what the sequence parameters also say).
    fn h264_sps(cfg: &Config) -> Vec<u8> {
        let profile = cfg.profile;
        let high = profile == Profile::H264High;
        let (mb_w, mb_h, crop_r, crop_b) = Self::h264_mbs_crop(cfg);
        let (sar_w, sar_h, aspect_idc) = match cfg.pixel_aspect {
            Some((n, d)) if n != d => (n, d, 255),
            _ => (1, 1, 1),
        };
        let mut bw = BitWriter::new();
        bw.u(Self::h264_profile_idc(cfg), 8);
        bw.u(0, 8);
        bw.u(u64::from(Self::h264_level(cfg)), 8);
        bw.ue(0);
        if high {
            bw.ue(1);
            bw.ue(0);
            bw.ue(0);
            bw.bit(false);
            bw.bit(false);
        }
        bw.ue(4);
        bw.ue(0);
        bw.ue(4);
        bw.ue(1);
        bw.bit(false);
        bw.ue(mb_w - 1);
        bw.ue(mb_h - 1);
        bw.bit(true);
        bw.bit(high);
        // No direct_8x8_inference_flag bit here, deliberately: Mesa radeonsi's packed
        // SPS frontend parser does not read one, so a spec-layout SPS makes it read
        // the cropping flag from the direct_8x8 bit and emits garbage crop offsets
        // (reproduced: crop 2 135 ..., ffmpeg rejects the stream). The layout below
        // is the one that parser reads; Intel's driver takes its SPS fields from the
        // sequence parameter buffer instead and is unaffected either way.
        if crop_r != 0 || crop_b != 0 {
            bw.bit(true);
            bw.ue(0);
            bw.ue(crop_r);
            bw.ue(0);
            bw.ue(crop_b);
        } else {
            bw.bit(false);
        }
        bw.bit(true);
        bw.bit(true);
        bw.u(aspect_idc, 8);
        if aspect_idc == 255 {
            bw.u(u64::from(sar_w), 16);
            bw.u(u64::from(sar_h), 16);
        }
        bw.bit(false);
        bw.bit(false);
        bw.bit(false);
        bw.bit(true);
        bw.u(u64::from(cfg.fps_den), 32);
        bw.u(u64::from(h264_time_scale(cfg.fps_num)), 32);
        bw.bit(true);
        // Four tail bits, not the spec's three (nal_hrd, vcl_hrd, bitstream_restriction
        // with both HRD flags off): the radeonsi frontend parser reads the trailing
        // stop bit as bitstream_restriction_flag on a three-bit tail and spins in
        // vaRenderPicture reading restriction fields out of the zero padding
        // (reproduced). Keep the four-bit tail it reads sanely.
        bw.bit(false);
        bw.bit(false);
        bw.bit(false);
        bw.bit(false);
        bw.trailing();
        nal(&[(3 << 5) | 7], &bw.finish())
    }

    /// The packed PPS for this configuration.
    fn h264_pps(&self) -> Vec<u8> {
        let cabac = self.cfg.profile != Profile::H264Baseline;
        let mut bw = BitWriter::new();
        bw.ue(0);
        bw.ue(0);
        bw.bit(cabac);
        bw.bit(false);
        bw.ue(0);
        bw.ue(0);
        bw.ue(0);
        bw.bit(false);
        bw.u(0, 2);
        bw.se(self.cfg.qp as i32 - 26);
        bw.se(0);
        bw.se(0);
        bw.bit(true);
        bw.bit(false);
        bw.bit(false);
        bw.bit(self.cfg.profile == Profile::H264High);
        bw.bit(false);
        bw.se(0);
        bw.trailing();
        nal(&[(3 << 5) | 8], &bw.finish())
    }
}

/// `profile_tier_level` (general tier, one sub-layer) shared by VPS and SPS.
fn profile_tier_level(bw: &mut BitWriter, profile_idc: u64, compat: u32, tier: u64, level_idc: u64) {
    bw.u(0, 2);
    bw.u(tier, 1);
    bw.u(profile_idc, 5);
    bw.u(u64::from(compat), 32);
    bw.bit(true);
    bw.bit(false);
    bw.bit(false);
    bw.bit(true);
    bw.u(0, 44);
    bw.u(level_idc, 8);
    // One sub-layer (max_sub_layers_minus1 = 1): no sub-layer profile or level follows.
    // (One, not zero: with zero the Mesa frontend's PTL parser reads no reserved bits at
    // all where the spec reads eight pairs, and the rest of the SPS shifts under it.)
    bw.bit(false);
    bw.bit(false);
    for _ in 1..8 {
        bw.u(0, 2);
    }
}

impl VaEncoder {
    /// (profile_idc, compatibility flags, tier, level_idc) as the SPS/VPS and the sequence
    /// parameters both state them.
    fn hevc_ptl(cfg: &Config) -> (u64, u32, u64, u64) {
        let bits = cfg.profile.bits();
        let (level_idc, tier) = match crate::nvenc::hevc::main_tier_level(cfg.width, cfg.height, (cfg.fps_num, cfg.fps_den), seq_peak_bps(cfg) / 1000) {
            Some(l) => (u64::from(crate::nvenc::hevc::level_code(l).unwrap_or(120)), 0),
            None => (186, 1),
        };
        (if bits == 10 { 2 } else { 1 }, if bits == 10 { 0x2000_0000 } else { 0x6000_0000 }, tier, level_idc)
    }

    /// The packed VPS for this configuration.
    fn hevc_vps(cfg: &Config) -> Vec<u8> {
        let (profile, compat, tier, level) = Self::hevc_ptl(cfg);
        let mut bw = BitWriter::new();
        bw.u(0, 4);
        bw.bit(true);
        bw.bit(true);
        bw.u(0, 6);
        bw.u(1, 3);
        bw.bit(true);
        bw.u(0xffff, 16);
        profile_tier_level(&mut bw, profile, compat, tier, level);
        bw.bit(true);
        for _ in 0..=1 {
            bw.ue(4); // vps_max_dec_pic_buffering_minus1: covers the SPS DPB below
            bw.ue(0); // vps_max_num_reorder_pics
            bw.ue(0); // vps_max_latency_increase_plus1
        }
        bw.u(0, 6);
        bw.ue(0);
        bw.bit(false);
        bw.bit(false);
        bw.trailing();
        nal(&[0x40, 0x01], &bw.finish())
    }

    /// The packed SPS for this configuration (what the sequence parameters also say).
    fn hevc_sps(cfg: &Config) -> Vec<u8> {
        let (profile, compat, tier, level) = Self::hevc_ptl(cfg);
        let bits = cfg.profile.bits();
        let mut bw = BitWriter::new();
        bw.u(0, 4);
        bw.u(1, 3);
        bw.bit(true);
        profile_tier_level(&mut bw, profile, compat, tier, level);
        bw.ue(0);
        bw.ue(1);
        bw.ue(cfg.width);
        bw.ue(cfg.height);
        bw.bit(false);
        bw.ue(bits - 8);
        bw.ue(bits - 8);
        bw.ue(4);
        bw.bit(true);
        for _ in 0..=1 {
            // A buffer of five pictures, the same floor `raise_sps_dpb` applies to the
            // driver's stored SPS: it covers the one-picture short-term RPS below (the
            // reference-count bound) and keeps other decoders from reading a buffer of
            // one (radeonsi's VCN decoder page-faults on that).
            bw.ue(4); // sps_max_dec_pic_buffering_minus1
            bw.ue(0); // sps_max_num_reorder_pics
            bw.ue(0); // sps_max_latency_increase_plus1
        }
        bw.ue(0);
        bw.ue(3);
        bw.ue(0);
        bw.ue(3);
        bw.ue(2);
        bw.ue(2);
        bw.bit(false);
        bw.bit(true);
        bw.bit(false);
        bw.bit(false);
        // One short-term set: the previous picture (poc - 1), used by every P picture.
        // (The hardware writes slice headers that reference SPS set 0; with none in the
        // SPS the stream's P pictures point at a set that does not exist.)
        bw.ue(1); // num_short_term_ref_pic_sets
        bw.ue(1); // num_negative_pics[0]: the previous picture
        bw.ue(0); // num_positive_pics[0]
        bw.ue(0); // delta_poc_s0_minus1[0][0]
        bw.bit(true); // used_by_curr_pic_s0_flag[0][0]
        bw.bit(false); // long_term_ref_pics_present_flag
        bw.bit(false); // sps_temporal_mvp_enabled_flag
        bw.bit(true); // strong_intra_smoothing_enabled_flag
        bw.bit(true); // vui_parameters_present_flag
        bw.bit(true); // aspect_ratio_info_present_flag
        bw.u(1, 8);
        bw.bit(false);
        bw.bit(false);
        bw.bit(false);
        bw.bit(false);
        bw.bit(false);
        bw.bit(false);
        bw.bit(false);
        bw.bit(true);
        bw.u(u64::from(cfg.fps_den), 32);
        bw.u(u64::from(cfg.fps_num), 32);
        bw.bit(false);
        bw.bit(false);
        bw.bit(false);
        // sps_extension_present_flag: off. Without it the trailing stop bit is read as
        // the flag (1) and a strict reader expects extension data after it.
        bw.bit(false);
        bw.trailing();
        nal(&[0x42, 0x01], &bw.finish())
    }

    /// The packed PPS for this configuration.
    fn hevc_pps(&self) -> Vec<u8> {
        let mut bw = BitWriter::new();
        bw.ue(0);
        bw.ue(0);
        bw.bit(false);
        bw.bit(false);
        bw.u(0, 3);
        bw.bit(false);
        bw.bit(false);
        bw.ue(0);
        bw.ue(0);
        bw.se(self.cfg.qp as i32 - 26);
        bw.bit(false);
        bw.bit(false);
        bw.bit(false);
        bw.se(0);
        bw.se(0);
        bw.bit(false);
        bw.bit(false);
        bw.bit(false);
        bw.bit(false);
        bw.bit(false);
        bw.bit(false);
        // pps_loop_filter_across_slices_enabled_flag: off. With one slice per picture it changes
        // nothing, and on (as the picture parameters also said) Intel's driver produced IDR
        // slice headers ending exactly on a byte boundary, where it writes no
        // alignment_bit_equal_to_one after the header — a byte_alignment() must always carry
        // its one bit, and strict parsers (ffmpeg's, ours) reject the header without it.
        // Off, the IDR header is one bit shorter than a byte and the driver aligns it properly.
        bw.bit(false);
        bw.bit(false);
        bw.bit(false);
        bw.bit(false);
        bw.ue(0);
        bw.bit(false);
        bw.bit(false);
        bw.trailing();
        nal(&[0x44, 0x01], &bw.finish())
    }
}

impl VaEncoder {
    /// The packed slice header for one picture (no slice data: the driver writes that).
    fn h264_slice_header(&self, idr: bool, since: u32) -> Vec<u8> {
        let cabac = self.cfg.profile != Profile::H264Baseline;
        let mut bw = BitWriter::new();
        bw.ue(0);
        bw.ue(if idr { 2 } else { 0 });
        bw.ue(0);
        bw.u(u64::from(since & 0xff), 8);
        if idr {
            bw.ue(0);
        }
        bw.u(u64::from((since * 2) & 0xff), 8);
        if !idr {
            bw.bit(true);
            bw.ue(0);
            bw.bit(false);
        }
        if idr {
            bw.bit(false);
            bw.bit(false);
        } else {
            bw.bit(false);
        }
        if cabac && !idr {
            bw.ue(0);
        }
        bw.se(0);
        bw.ue(0);
        bw.se(0);
        bw.se(0);
        bw.trailing();
        nal(&[if idr { (3 << 5) | 5 } else { (2 << 5) | 1 }], &bw.finish())
    }

    /// The packed slice segment header for one picture (the first and only slice segment).
    fn hevc_slice_header(&self, idr: bool, since: u32) -> Vec<u8> {
        let mut bw = BitWriter::new();
        bw.bit(true);
        if idr {
            bw.bit(false);
        }
        bw.ue(0);
        bw.ue(if idr { 2 } else { 1 });
        if !idr {
            bw.u(u64::from(since & 0xff), 8);
            bw.bit(true);
        }
        if !idr {
            bw.bit(true);
            bw.ue(0);
            bw.ue(0);
        }
        bw.se(0);
        if !idr {
            bw.bit(true);
        }
        bw.trailing();
        nal(if idr { &[0x26, 0x01] } else { &[0x02, 0x01] }, &bw.finish())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn annexb_splitting_takes_parameter_sets_out() {
        // SPS(0x67) PPS(0x68) IDR slice(0x65) with a 4-byte prefix, then a P slice (0x41)
        // with a 3-byte prefix; the trailing bytes of each NAL survive intact.
        let mut data = Vec::new();
        for (prefix, nal) in [(4usize, &[0x67u8, 1, 2][..]), (4, &[0x68u8, 3][..]), (4, &[0x65u8, 9, 0][..]), (3, &[0x41u8, 7][..])] {
            if prefix == 4 {
                data.extend_from_slice(&[0, 0, 0, 1]);
            } else {
                data.extend_from_slice(&[0, 0, 1]);
            }
            data.extend_from_slice(nal);
        }
        let mut sets = ParamSets::default();
        let packet = packet_from_annexb(&data, false, &mut sets).unwrap();
        assert_eq!(sets.sps, [0x67, 1, 2]);
        assert_eq!(sets.pps, [0x68, 3]);
        // The IDR's trailing zero is the next prefix's leading zero (the four-byte form
        // wins), so the slice keeps its first two bytes.
        assert_eq!(packet, [0, 0, 0, 2, 0x65, 9, 0, 0, 0, 2, 0x41, 7]);
        // AUD (type 9) is dropped, an empty buffer is an error, never a panic.
        let aud = [0, 0, 0, 1, 0x09, 0xf0, 0, 0, 1, 0x65, 1];
        let mut sets2 = ParamSets::default();
        assert_eq!(packet_from_annexb(&aud, false, &mut sets2).unwrap(), [0, 0, 0, 2, 0x65, 1]);
        assert!(packet_from_annexb(&[], false, &mut ParamSets::default()).is_err());
        assert!(packet_from_annexb(&[1, 2, 3], true, &mut ParamSets::default()).is_err());
        // An SEI alone is not a picture, even though SEI rides along in a real packet.
        let sei_only = [0, 0, 0, 1, 0x06, 0x05, 0x01, 0x02];
        assert!(packet_from_annexb(&sei_only, false, &mut ParamSets::default()).is_err());
    }

    #[test]
    fn intel_nodes_are_skipped_only_for_bitrate_modes() {
        assert!(intel_rc_blocked(RcMode::Cbr, "Intel iHD driver for Intel(R) Gen Graphics"));
        assert!(intel_rc_blocked(RcMode::Vbr, "Intel iHD driver for Intel(R) Gen Graphics"));
        assert!(!intel_rc_blocked(RcMode::Cqp, "Intel iHD driver for Intel(R) Gen Graphics"));
        assert!(!intel_rc_blocked(RcMode::Cbr, "Mesa Gallium driver radeonsi for AMD"));
        assert!(!intel_rc_blocked(RcMode::Vbr, "Mesa Gallium driver radeonsi for AMD"));
    }

    /// `VaEncoder::new` never silently substitutes CQP for a requested CBR/VBR: on a
    /// machine with a capable node behind the Intel one it returns a CBR encoder, and
    /// with only Intel nodes it reports the explicit-CQP requirement instead. (This
    /// machine has both, Intel first in `all_displays` order.)
    #[test]
    fn requested_cbr_is_never_silently_switched_to_cqp() {
        let cfg = Config { profile: Profile::HevcMain, rc: RcMode::Cbr, width: 320, height: 240, ..Default::default() };
        match VaEncoder::new(cfg) {
            Ok(enc) => assert_eq!(enc.cfg.rc, RcMode::Cbr, "the requested mode is honoured, not switched"),
            Err(e) => assert!(
                e.starts_with(INTEL_NEEDS_CQP) || e.contains("no VA-API display") || e.contains("cannot encode a trial"),
                "refusal is the reported limitation (or no usable driver here): {e}"
            ),
        }
    }

    #[test]
    fn a_failed_sync_latches_the_encoder_unusable() {
        assert!(VaEncoder::ensure_usable(false).is_ok());
        let err = VaEncoder::ensure_usable(true).unwrap_err();
        assert!(err.contains("unusable"), "the rejection names the latch: {err}");
    }

    /// A minimal RBSP bit reader for the strict packed-SPS/VPS walks below: the walks
    /// follow the syntax field by field and assert the tail flags and the trailing
    /// alignment, which lenient parsers (and the drivers) do not check.
    struct BR<'a> {
        data: &'a [u8],
        pos: usize,
    }

    impl BR<'_> {
        fn bit(&mut self) -> u64 {
            let b = u64::from((self.data[self.pos / 8] >> (7 - self.pos % 8)) & 1);
            self.pos += 1;
            b
        }
        fn bits(&mut self, n: usize) -> u64 {
            let mut v = 0u64;
            for _ in 0..n {
                v = (v << 1) | self.bit();
            }
            v
        }
        fn ue(&mut self) -> u64 {
            let mut zeros = 0usize;
            while self.bit() == 0 {
                zeros += 1;
            }
            (1u64 << zeros) - 1 + self.bits(zeros)
        }
        fn flag(&mut self) -> bool {
            self.bit() == 1
        }
        /// The rbsp_trailing_bits pattern from here: one stop bit, then zeros to a byte.
        fn trailing_ok(&self) -> bool {
            let rem = self.data.len() * 8 - self.pos;
            if !(1..=8).contains(&rem) {
                return false;
            }
            let mut r = BR { data: self.data, pos: self.pos };
            r.bit() == 1 && (0..rem - 1).all(|_| r.bit() == 0)
        }
    }

    fn ptl_skip(r: &mut BR<'_>, max_sub: usize) {
        r.bits(96); // general profile_tier_level
        let mut present = Vec::new();
        for _ in 0..max_sub {
            present.push((r.flag(), r.flag()));
        }
        if max_sub > 0 {
            for _ in max_sub..8 {
                r.bits(2);
            }
        }
        for (p, l) in present {
            if p {
                r.bits(88);
            }
            if l {
                r.bits(8);
            }
        }
    }

    fn walk_hevc_sps_head(r: &mut BR<'_>) -> Vec<u64> {
        assert_eq!(r.bits(4), 0, "sps_video_parameter_set_id");
        assert_eq!(r.bits(3), 1, "sps_max_sub_layers_minus1");
        assert!(r.flag(), "sps_temporal_id_nesting_flag");
        ptl_skip(r, 1);
        assert_eq!(r.ue(), 0, "sps_seq_parameter_set_id");
        assert_eq!(r.ue(), 1, "chroma_format_idc");
        assert_eq!(r.ue(), 1280, "pic_width_in_luma_samples");
        assert_eq!(r.ue(), 720, "pic_height_in_luma_samples");
        assert!(!r.flag(), "conformance_window_flag");
        assert_eq!(r.ue(), 0, "bit_depth_luma_minus8");
        assert_eq!(r.ue(), 0, "bit_depth_chroma_minus8");
        assert_eq!(r.ue(), 4, "log2_max_pic_order_cnt_lsb_minus4");
        assert!(r.flag(), "sps_sub_layer_ordering_info_present_flag");
        let mut dpb = Vec::new();
        for _ in 0..=1 {
            dpb.push(r.ue());
            r.ue();
            r.ue();
        }
        for _ in 0..6 {
            r.ue(); // log2 coding/transform block sizes and hierarchy depths
        }
        assert!(!r.flag(), "scaling_list_enabled_flag");
        assert!(r.flag(), "amp_enabled_flag");
        assert!(!r.flag(), "sample_adaptive_offset_enabled_flag");
        assert!(!r.flag(), "pcm_enabled_flag");
        assert_eq!(r.ue(), 1, "num_short_term_ref_pic_sets");
        let negative = r.ue();
        let positive = r.ue();
        assert_eq!(negative, 1, "num_negative_pics[0] (the previous picture)");
        assert_eq!(positive, 0, "num_positive_pics[0]");
        let refs = negative + positive;
        assert!(dpb.iter().all(|&v| refs <= v), "short-term RPS reference count {refs} exceeds sps_max_dec_pic_buffering_minus1 {dpb:?}");
        assert_eq!(r.ue(), 0, "delta_poc_s0_minus1[0][0]");
        assert!(r.flag(), "used_by_curr_pic_s0_flag[0][0]");
        dpb
    }

    fn walk_hevc_sps_tail(r: &mut BR<'_>) {
        assert!(!r.flag(), "long_term_ref_pics_present_flag");
        assert!(!r.flag(), "sps_temporal_mvp_enabled_flag");
        assert!(r.flag(), "strong_intra_smoothing_enabled_flag");
        assert!(r.flag(), "vui_parameters_present_flag");
        assert!(r.flag(), "aspect_ratio_info_present_flag");
        assert_eq!(r.bits(8), 1, "aspect_ratio_idc");
        assert!(!r.flag(), "overscan_info_present_flag");
        assert!(!r.flag(), "video_signal_type_present_flag");
        assert!(!r.flag(), "chroma_loc_info_present_flag");
        assert!(!r.flag(), "neutral_chroma_indication_flag");
        assert!(!r.flag(), "field_seq_flag");
        assert!(!r.flag(), "frame_field_info_present_flag");
        assert!(!r.flag(), "default_display_window_flag");
        assert!(r.flag(), "vui_timing_info_present_flag");
        assert_eq!(r.bits(32), 1, "num_units_in_tick");
        assert_eq!(r.bits(32), 24, "time_scale");
        assert!(!r.flag(), "poc_proportional_to_timing_info_flag");
        assert!(!r.flag(), "vui_hrd_parameters_present_flag");
        assert!(!r.flag(), "bitstream_restriction_flag");
        assert!(!r.flag(), "sps_extension_present_flag must be written, not left to the trailing stop bit");
        assert!(r.trailing_ok(), "rbsp_trailing_bits align after the extension flag");
        // No craft-video Sps::parse assert here: its VUI consumption diverges by a bit
        // from the syntax on this SPS (it reads vui_timing_info_present as absent and
        // runs off the end), while the field-by-field walk above reads every value the
        // writer wrote at its syntax position. The walk is the strict check.
    }

    #[test]
    fn packed_hevc_sps_writes_the_extension_flag_and_trailing_bits() {
        let cfg = Config { profile: Profile::HevcMain, width: 1280, height: 720, fps_num: 24, fps_den: 1, ..Default::default() };
        let nal = VaEncoder::hevc_sps(&cfg);
        let rbsp = filmcraft_bitstream::unescape_rbsp(&nal[6..]);
        let mut r = BR { data: &rbsp, pos: 0 };
        walk_hevc_sps_head(&mut r);
        walk_hevc_sps_tail(&mut r);
    }

    #[test]
    fn packed_hevc_vps_tail_is_syntax_exact() {
        let cfg = Config { profile: Profile::HevcMain, width: 1280, height: 720, fps_num: 24, fps_den: 1, ..Default::default() };
        let nal = VaEncoder::hevc_vps(&cfg);
        let rbsp = filmcraft_bitstream::unescape_rbsp(&nal[6..]);
        craft_video::hevc::decode::params::Vps::parse(&rbsp).expect("packed HEVC VPS parses");
        let mut r = BR { data: &rbsp, pos: 0 };
        assert_eq!(r.bits(4), 0, "vps_video_parameter_set_id");
        r.bits(2);
        assert_eq!(r.bits(6), 0, "vps_max_layers_minus1");
        assert_eq!(r.bits(3), 1, "vps_max_sub_layers_minus1");
        assert!(r.flag(), "vps_temporal_id_nesting_flag");
        r.bits(16);
        ptl_skip(&mut r, 1);
        assert!(r.flag(), "vps_sub_layer_ordering_info_present_flag");
        let mut vps_dpb = Vec::new();
        for _ in 0..=1 {
            vps_dpb.push(r.ue());
            assert_eq!(r.ue(), 0, "vps_max_num_reorder_pics");
            assert_eq!(r.ue(), 0, "vps_max_latency_increase_plus1");
        }
        assert_eq!(r.bits(6), 0, "vps_max_layer_id");
        assert_eq!(r.ue(), 0, "vps_num_layer_sets_minus1");
        // layer_id_included_flag[i][j] runs j from i+1 to vps_max_layer_id: with a max
        // layer id of 0 there are none (the driver fixtures read the same way).
        assert!(!r.flag(), "vps_timing_info_present_flag");
        assert!(!r.flag(), "vps_extension_flag");
        assert!(r.trailing_ok(), "rbsp_trailing_bits align after the extension flag");
        // The VPS bound must cover the SPS DPB entry for the same sub-layer.
        let sps = VaEncoder::hevc_sps(&cfg);
        let sps_rbsp = filmcraft_bitstream::unescape_rbsp(&sps[6..]);
        let mut sr = BR { data: &sps_rbsp, pos: 0 };
        let sps_dpb = walk_hevc_sps_head(&mut sr);
        assert_eq!(vps_dpb.len(), sps_dpb.len(), "one DPB entry per sub-layer");
        assert!(vps_dpb.iter().zip(&sps_dpb).all(|(v, s)| v >= s), "VPS DPB {vps_dpb:?} must cover SPS DPB {sps_dpb:?}");
    }

    fn walk_h264_sps_head(r: &mut BR<'_>) {
        assert_eq!(r.bits(8), 100, "profile_idc");
        r.bits(8);
        r.bits(8);
        assert_eq!(r.ue(), 0, "seq_parameter_set_id");
        assert_eq!(r.ue(), 1, "chroma_format_idc");
        assert_eq!(r.ue(), 0, "bit_depth_luma_minus8");
        assert_eq!(r.ue(), 0, "bit_depth_chroma_minus8");
        assert!(!r.flag(), "qpprime_y_zero_transform_bypass_flag");
        assert!(!r.flag(), "seq_scaling_matrix_present_flag");
        assert_eq!(r.ue(), 4, "log2_max_frame_num_minus4");
        assert_eq!(r.ue(), 0, "pic_order_cnt_type");
        assert_eq!(r.ue(), 4, "log2_max_pic_order_cnt_lsb_minus4");
        assert_eq!(r.ue(), 1, "max_num_ref_frames");
        assert!(!r.flag(), "gaps_in_frame_num_value_allowed_flag");
        assert_eq!(r.ue(), 39, "pic_width_in_mbs_minus1");
        assert_eq!(r.ue(), 22, "pic_height_in_map_units_minus1");
        assert!(r.flag(), "frame_mbs_only_flag");
        assert!(r.flag(), "mb_adaptive_frame_field_flag (High)");
        assert!(r.flag(), "frame_cropping_flag (360 is not a multiple of 16)");
        assert_eq!(r.ue(), 0, "frame_crop_left_offset");
        assert_eq!(r.ue(), 0, "frame_crop_right_offset");
        assert_eq!(r.ue(), 0, "frame_crop_top_offset");
        assert_eq!(r.ue(), 4, "frame_crop_bottom_offset");
    }

    fn walk_h264_sps_tail(r: &mut BR<'_>) {
        assert!(r.flag(), "vui_parameters_present_flag");
        assert!(r.flag(), "aspect_ratio_info_present_flag");
        assert_eq!(r.bits(8), 1, "aspect_ratio_idc");
        assert!(!r.flag(), "overscan_info_present_flag");
        assert!(!r.flag(), "video_signal_type_present_flag");
        assert!(!r.flag(), "chroma_loc_info_present_flag");
        assert!(r.flag(), "timing_info_present_flag");
        assert_eq!(r.bits(32), 1, "num_units_in_tick");
        assert_eq!(r.bits(32), u64::from(h264_time_scale(30)), "time_scale");
        assert!(r.flag(), "fixed_frame_rate_flag");
        assert!(!r.flag(), "nal_hrd_parameters_present_flag");
        assert!(!r.flag(), "vcl_hrd_parameters_present_flag");
        assert!(!r.flag(), "third tail bit (radeonsi frontend layout)");
        assert!(!r.flag(), "fourth tail bit (radeonsi frontend layout)");
        assert!(r.trailing_ok(), "rbsp_trailing_bits align after the four tail bits");
    }

    #[test]
    fn packed_h264_sps_keeps_the_radeonsi_frontend_layout() {
        let cfg = Config { profile: Profile::H264High, width: 640, height: 360, fps_num: 30, fps_den: 1, ..Default::default() };
        let nal = VaEncoder::h264_sps(&cfg);
        let rbsp = filmcraft_bitstream::unescape_rbsp(&nal[5..]);
        craft_video::h264::decode::params::Sps::parse(&rbsp).expect("packed H.264 SPS parses");
        let mut r = BR { data: &rbsp, pos: 0 };
        walk_h264_sps_head(&mut r);
        walk_h264_sps_tail(&mut r);
    }

    #[test]
    fn levels_fit_the_picture() {
        assert_eq!(h264_level_idc(640, 360, 30, 1, 2_000_000, false), Some(30));
        assert_eq!(h264_level_idc(1920, 1080, 30, 1, 8_000_000, false), Some(40));
        assert_eq!(h264_level_idc(1920, 1080, 30, 1, 40_000_000, false), Some(41), "Level 4.1 takes 40 Mbit/s (Table A-1)");
        assert_eq!(h264_level_idc(1920, 1080, 30, 1, 60_000_000, true), Some(41), "High profile multiplies MaxBR by 1.25");
        assert_eq!(h264_level_idc(1920, 1080, 30, 1, 60_000_000, false), Some(50), "Main at 60 Mbit/s needs 5.0");
        assert_eq!(h264_level_idc(352, 288, 30, 1, 5_000_000, false), Some(30), "Level 2.2 Main MaxBR is 4000 kbit/s (Table A-1)");
        assert_eq!(h264_level_idc(3840, 2160, 30, 1, 60_000_000, false), Some(51));
        assert_eq!(h264_level_idc(3840, 2160, 60, 1, 150_000_000, false), Some(52));
        assert_eq!(h264_level_idc(7680, 4320, 60, 1, 150_000_000, false), None, "8K exceeds every level's frame-size limit");
    }
}
