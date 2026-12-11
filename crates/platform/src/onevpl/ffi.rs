//! The oneVPL side of the Windows HEVC 4:2:2 decoder: `libvpl.dll` loaded at run time, the mfx
//! structures the decoder touches, and a [`Session`] that owns the MFX session, its surfaces and
//! the pictures in flight.
//!
//! The dispatcher API (`MFXLoad` / `MFXCreateConfig` / `MFXCreateSession`) picks Intel's hardware
//! HEVC implementation the driver advertises; the decoder is then driven at the level of single
//! access units (`MFXVideoDECODE_DecodeFrameAsync`), out of the session's own system-memory
//! surfaces, and every finished picture is mapped through `mfxFrameSurfaceInterface` for as long
//! as the caller's conversion closure runs. A few pictures stay in flight so the GPU decodes
//! picture N while the CPU reads out picture N-1.
//!
//! The structures and constants are transcribed from Intel's oneVPL headers (`api/vpl/mfxdefs.h`,
//! `mfxcommon.h`, `mfxstructures.h`, `mfxdispatcher.h`, `mfxvideo.h` at
//! github.com/oneapi-src/oneVPL, MIT licence; the same ABI ships as `libvpl`). Only the fields the
//! decoder touches are declared, and [`check_layout`] holds the mirror to the C layout the headers
//! give it, so layout drift fails loudly instead of decoding garbage.
//!
//! FFI module (docs/adr/0001-platform-ffi.md): every `unsafe` block has a `// SAFETY:` comment, and
//! the public items are safe and return `Result<_, String>`. `libvpl.dll` is loaded at run time
//! with `LOAD_LIBRARY_SEARCH_SYSTEM32` instead of being linked, so a machine without oneVPL still
//! starts and decodes in software.

use std::collections::VecDeque;
use std::ffi::{CString, c_void};
use std::mem::{offset_of, size_of};
use std::ptr::null_mut;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HMODULE;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows::core::{PCSTR, w};

// ---- oneVPL constants (include/vpl/mfx*.h) ----

/// `MFX_MAKEFOURCC('H','E','V','C')`.
const MFX_CODEC_HEVC: u32 = 0x4356_4548;
/// `MFX_FOURCC_Y210`: 10-bit 4:2:2 packed, four 16-bit words per two pixels.
const MFX_FOURCC_Y210: u32 = 0x3031_3259;

const MFX_CHROMAFORMAT_YUV422: u16 = 2;
const MFX_IOPATTERN_OUT_SYSTEM_MEMORY: u16 = 0x20;
const MFX_IMPL_TYPE_HARDWARE: u32 = 0x0002;
const MFX_ACCEL_MODE_VIA_D3D11: u32 = 0x0300;
const MFX_VARIANT_TYPE_U32: u32 = 5;
const MFX_MAP_READ: u32 = 1;
const MFX_IMPLCAPS_IMPLDESCSTRUCTURE: i32 = 1;

/// `mfxBitstream::DataFlag`: the buffer holds a whole access unit.
const MFX_BITSTREAM_COMPLETE_FRAME: u16 = 0x0001;
const MFX_ERR_NULL_PTR: i32 = -2;
const MFX_ERR_MORE_DATA: i32 = -10;
const MFX_ERR_MORE_SURFACE: i32 = -11;
const MFX_ERR_DEVICE_LOST: i32 = -13;
const MFX_ERR_DEVICE_FAILED: i32 = -17;
const MFX_WRN_DEVICE_BUSY: i32 = 2;

/// Pictures the decoder may have submitted but not read out: the GPU is the slow half, so it
/// decodes picture N while the CPU converts picture N-1.
const IN_FLIGHT: usize = 3;
/// Surfaces the session hands out up front: the pictures in flight plus the one being decoded
/// into. Each is a full-size Y210 picture — 52 MB at 6240×4160 — and every live decoder holds its
/// own, so this number is memory, not a free parameter: eight of them cost 415 MB per decoder and
/// a timeline with ten cached decoders ran the application into the gigabytes.
const SURFACES: usize = IN_FLIGHT + 1;
/// How long one `MFXVideoCORE_SyncOperation` wait runs before the decoder asks again: the wait
/// must not be `MFX_INFINITE`, because a driver reset or a wedged GPU engine then blocks the
/// decode thread for good — the app freezes with nothing in the log to explain it.
const SYNC_SLICE_MS: u32 = 100;
/// How long a picture may stay in flight before its session is given up as wedged.
const SYNC_DEADLINE: Duration = Duration::from_secs(6);
/// How long `DecodeFrameAsync` may keep answering `MFX_WRN_DEVICE_BUSY` before that is a hang.
const BUSY_DEADLINE: Duration = Duration::from_secs(3);
/// Attempts to tell a drained decoder that the stream ended.
const FLUSH_ATTEMPTS: usize = 64;

// ---- the mfx structures (only the fields the decoder touches) ----

#[repr(C)]
#[derive(Clone, Copy)]
struct MfxFrameId {
    temporal_id: u16,
    priority_id: u16,
    dependency_id: u16,
    quality_id: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MfxFrameInfo {
    reserved: [u32; 4],
    channel_id: u16,
    bit_depth_luma: u16,
    bit_depth_chroma: u16,
    shift: u16,
    frame_id: MfxFrameId,
    fourcc: u32,
    width: u16,
    height: u16,
    crop_x: u16,
    crop_y: u16,
    crop_w: u16,
    crop_h: u16,
    frame_rate_ext_n: u32,
    frame_rate_ext_d: u32,
    reserved3: u16,
    aspect_ratio_w: u16,
    aspect_ratio_h: u16,
    pic_struct: u16,
    chroma_format: u16,
    reserved2: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MfxFrameData {
    ext_param: *mut *mut c_void,
    num_ext_param: u16,
    reserved: [u16; 9],
    mem_type: u16,
    pitch_high: u16,
    time_stamp: u64,
    frame_order: u32,
    locked: u16,
    pitch_low: u16,
    y: *mut u8,
    uv: *mut u8,
    cr: *mut u8,
    a: *mut u8,
    mem_id: *mut c_void,
    corrupted: u16,
    data_flag: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MfxFrameSurface1 {
    frame_interface: *mut MfxFrameSurfaceInterface,
    version: u16,
    reserved1: [u16; 3],
    info: MfxFrameInfo,
    data: MfxFrameData,
}

/// The first five methods of `mfxFrameSurfaceInterface` (oneVPL 2.x). `Map` fills
/// `surface->Data` with the pixel pointers of a surface the session allocated.
#[repr(C)]
struct MfxFrameSurfaceInterface {
    context: *mut c_void,
    version: u16,
    reserved1: [u16; 3],
    add_ref: unsafe extern "system" fn(*mut MfxFrameSurface1) -> i32,
    release: unsafe extern "system" fn(*mut MfxFrameSurface1) -> i32,
    get_ref_counter: unsafe extern "system" fn(*mut MfxFrameSurface1, *mut u32) -> i32,
    map: unsafe extern "system" fn(*mut MfxFrameSurface1, u32) -> i32,
    unmap: unsafe extern "system" fn(*mut MfxFrameSurface1) -> i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MfxBitstream {
    encrypted_data: *mut c_void,
    ext_param: *mut *mut c_void,
    num_ext_param: u16,
    reserved1: u16,
    codec_id: u32,
    decode_time_stamp: i64,
    time_stamp: u64,
    data: *mut u8,
    data_offset: u32,
    data_length: u32,
    max_length: u32,
    pic_struct: u16,
    frame_type: u16,
    data_flag: u16,
    reserved2: u16,
}

/// `mfxInfoMFX` is 136 bytes but `mfxVideoParam`'s union with `mfxInfoVPP` is 168; the tail is
/// kept as raw bytes so the mirror matches the union the C structure really has.
#[repr(C)]
#[derive(Clone, Copy)]
struct MfxInfoMfx {
    reserved: [u32; 7],
    low_power: u16,
    brc_param_multiplier: u16,
    frame_info: MfxFrameInfo,
    codec_id: u32,
    codec_profile: u16,
    codec_level: u16,
    num_thread: u16,
    union_tail: [u8; 58],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MfxVideoParam {
    alloc_id: u32,
    reserved: [u32; 2],
    reserved3: u16,
    async_depth: u16,
    mfx: MfxInfoMfx,
    protected: u16,
    io_pattern: u16,
    ext_param: *mut *mut c_void,
    num_ext_param: u16,
    reserved2: u16,
}

/// `mfxVariant` with the U32 arm of its data union (all the filters set here).
#[repr(C)]
#[derive(Clone, Copy)]
struct MfxVariant {
    version: u16,
    pad: u16,
    type_: u32,
    data: u64,
}

/// The `mfxImplDescription` prefix that names the implementation.
#[repr(C)]
struct MfxImplDescriptionHead {
    version: u16,
    pad: u16,
    impl_type: u32,
    acceleration_mode: u32,
    api_version_minor: u16,
    api_version_major: u16,
    impl_name: [u8; 32],
    license: [u8; 128],
    keywords: [u8; 128],
    vendor_id: u32,
    vendor_impl_id: u32,
}

/// A zeroed value of any plain-old-data structure (the API treats reserved fields as "must be
/// zero", and the C side zeroes these with `memset`).
fn zeroed<T: Copy>() -> T {
    // SAFETY: every caller instantiates `T` with one of the plain-old-data structures above, for
    // which the all-zero bit pattern is a valid value (the C headers document them as memset-able).
    unsafe { std::mem::zeroed() }
}

/// The sizes and offsets a C compiler gives these structures with the oneVPL headers (MSVC, x64,
/// `/Zp` from `MFX_PACK_BEGIN_*`).
fn check_layout() -> Result<(), String> {
    let sizes = [
        ("mfxFrameInfo", size_of::<MfxFrameInfo>(), 68),
        ("mfxFrameData", size_of::<MfxFrameData>(), 96),
        ("mfxFrameSurface1", size_of::<MfxFrameSurface1>(), 184),
        ("mfxBitstream", size_of::<MfxBitstream>(), 72),
        ("mfxInfoMFX (in mfxVideoParam)", size_of::<MfxInfoMfx>(), 168),
        ("mfxVideoParam", size_of::<MfxVideoParam>(), 208),
        ("mfxVariant", size_of::<MfxVariant>(), 16),
    ];
    for (name, got, want) in sizes {
        if got != want {
            return Err(format!("oneVPL layout drift: {name} is {got} bytes, the headers say {want}"));
        }
    }
    let offsets = [
        ("mfxFrameInfo::FourCC", offset_of!(MfxFrameInfo, fourcc), 32),
        ("mfxFrameInfo::ChromaFormat", offset_of!(MfxFrameInfo, chroma_format), 64),
        ("mfxFrameData::Y", offset_of!(MfxFrameData, y), 48),
        ("mfxFrameSurface1::Info", offset_of!(MfxFrameSurface1, info), 16),
        ("mfxFrameSurface1::Data", offset_of!(MfxFrameSurface1, data), 88),
        ("mfxBitstream::Data", offset_of!(MfxBitstream, data), 40),
        ("mfxVideoParam::mfx", offset_of!(MfxVideoParam, mfx), 16),
        ("mfxVideoParam::IOPattern", offset_of!(MfxVideoParam, io_pattern), 186),
        ("mfxInfoMFX::FrameInfo", offset_of!(MfxInfoMfx, frame_info), 32),
        ("mfxInfoMFX::CodecId", offset_of!(MfxInfoMfx, codec_id), 100),
    ];
    for (name, got, want) in offsets {
        if got != want {
            return Err(format!("oneVPL layout drift: {name} at offset {got}, the headers say {want}"));
        }
    }
    Ok(())
}

// ---- libvpl.dll entry points (mfxdispatcher.h, mfxvideo.h) ----

type LoadFn = unsafe extern "system" fn() -> *mut c_void;
type CreateConfigFn = unsafe extern "system" fn(*mut c_void) -> *mut c_void;
/// `MFXSetConfigFilterProperty(mfxConfig, const mfxU8* name, mfxVariant value)`: the variant goes
/// by value in mfxdispatcher.h, not by pointer.
type SetFilterFn = unsafe extern "system" fn(*mut c_void, *const u8, MfxVariant) -> i32;
type EnumImplFn = unsafe extern "system" fn(*mut c_void, u32, i32, *mut *mut c_void) -> i32;
type ReleaseDescFn = unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32;
type CreateSessionFn = unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> i32;
/// `void MFXUnload(mfxLoader loader)`: no status comes back from it (mfxdispatcher.h).
type UnloadFn = unsafe extern "system" fn(*mut c_void);
type DecodeHeaderFn = unsafe extern "system" fn(*mut c_void, *mut MfxBitstream, *mut MfxVideoParam) -> i32;
type DecodeInitFn = unsafe extern "system" fn(*mut c_void, *mut MfxVideoParam) -> i32;
type DecodeFrameFn = unsafe extern "system" fn(*mut c_void, *mut MfxBitstream, *mut MfxFrameSurface1, *mut *mut MfxFrameSurface1, *mut *mut c_void) -> i32;
type SyncFn = unsafe extern "system" fn(*mut c_void, *mut c_void, u32) -> i32;
type GetSurfaceFn = unsafe extern "system" fn(*mut c_void, *mut *mut MfxFrameSurface1) -> i32;
type CloseComponentFn = unsafe extern "system" fn(*mut c_void) -> i32;
/// `MFXVideoDECODE_Reset(mfxSession, mfxVideoParam*)`: back to the state Init left, without
/// tearing the session down.
type ResetFn = unsafe extern "system" fn(*mut c_void, *mut MfxVideoParam) -> i32;

struct Api {
    load: LoadFn,
    create_config: CreateConfigFn,
    set_filter: SetFilterFn,
    enum_impl: EnumImplFn,
    release_desc: ReleaseDescFn,
    create_session: CreateSessionFn,
    unload: UnloadFn,
    decode_header: DecodeHeaderFn,
    init: DecodeInitFn,
    decode_frame: DecodeFrameFn,
    sync: SyncFn,
    get_surface: GetSurfaceFn,
    decode_close: CloseComponentFn,
    decode_reset: ResetFn,
    close: CloseComponentFn,
}

/// The exported function `name` of `module` as a pointer of type `F`.
///
/// # Safety
/// `F` must be the `extern "system" fn` type that `name` really is in `libvpl.dll`.
unsafe fn symbol<F: Copy>(module: HMODULE, name: &str) -> Result<F, String> {
    let c_name = CString::new(name).map_err(|_| format!("bad symbol name {name}"))?;
    if size_of::<F>() != size_of::<usize>() {
        return Err(format!("{name}: not a function pointer type"));
    }
    // SAFETY: `module` is a loaded module handle and `c_name` a NUL-terminated string that
    // outlives the call.
    let p = unsafe { GetProcAddress(module, PCSTR(c_name.as_ptr().cast())) }.ok_or_else(|| format!("libvpl.dll does not export {name}"))?;
    // SAFETY: `F` is pointer-sized (checked above) and, by this function's contract, the type of
    // the function `p` points to.
    Ok(unsafe { std::mem::transmute_copy::<_, F>(&p) })
}

/// oneVPL, loaded once for the process.
fn api() -> Result<&'static Api, String> {
    static API: OnceLock<Result<Api, String>> = OnceLock::new();
    API.get_or_init(load).as_ref().map_err(Clone::clone)
}

/// Serialises opening a session, as before the loader experiments: oneVPL's dispatcher keeps
/// per-loader state while a configuration is built and a session made from it.
fn opening_lock() -> std::sync::MutexGuard<'static, ()> {
    static OPENING: Mutex<()> = Mutex::new(());
    OPENING.lock().unwrap_or_else(|e| e.into_inner())
}

fn load() -> Result<Api, String> {
    check_layout()?;
    // SAFETY: loads a system DLL by name, from the system directory only (as the crate's Media
    // Foundation module does).
    let module = unsafe { LoadLibraryExW(w!("libvpl.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }
        .map_err(|e| format!("libvpl.dll did not load ({e}): Intel oneVPL is not installed"))?;
    // SAFETY: each symbol is looked up with the signature the oneVPL headers declare for it
    // (mfxdispatcher.h, mfxvideo.h).
    unsafe {
        Ok(Api {
            load: symbol(module, "MFXLoad")?,
            create_config: symbol(module, "MFXCreateConfig")?,
            set_filter: symbol(module, "MFXSetConfigFilterProperty")?,
            enum_impl: symbol(module, "MFXEnumImplementations")?,
            release_desc: symbol(module, "MFXDispReleaseImplDescription")?,
            create_session: symbol(module, "MFXCreateSession")?,
            unload: symbol(module, "MFXUnload")?,
            decode_header: symbol(module, "MFXVideoDECODE_DecodeHeader")?,
            init: symbol(module, "MFXVideoDECODE_Init")?,
            decode_frame: symbol(module, "MFXVideoDECODE_DecodeFrameAsync")?,
            sync: symbol(module, "MFXVideoCORE_SyncOperation")?,
            get_surface: symbol(module, "MFXMemory_GetSurfaceForDecode")?,
            decode_close: symbol(module, "MFXVideoDECODE_Close")?,
            decode_reset: symbol(module, "MFXVideoDECODE_Reset")?,
            close: symbol(module, "MFXClose")?,
        })
    }
}

fn status_name(status: i32) -> &'static str {
    match status {
        0 => "MFX_ERR_NONE",
        -1 => "MFX_ERR_UNKNOWN",
        -2 => "MFX_ERR_NULL_PTR",
        -3 => "MFX_ERR_UNSUPPORTED",
        -4 => "MFX_ERR_MEMORY_ALLOC",
        -5 => "MFX_ERR_NOT_ENOUGH_BUFFER",
        -6 => "MFX_ERR_INVALID_HANDLE",
        -7 => "MFX_ERR_LOCK_MEMORY",
        -8 => "MFX_ERR_NOT_INITIALIZED",
        -9 => "MFX_ERR_NOT_FOUND",
        -10 => "MFX_ERR_MORE_DATA",
        -11 => "MFX_ERR_MORE_SURFACE",
        -12 => "MFX_ERR_ABORTED",
        -13 => "MFX_ERR_DEVICE_LOST",
        -14 => "MFX_ERR_INCOMPATIBLE_VIDEO_PARAM",
        -15 => "MFX_ERR_INVALID_VIDEO_PARAM",
        -16 => "MFX_ERR_UNDEFINED_BEHAVIOR",
        -17 => "MFX_ERR_DEVICE_FAILED",
        1 => "MFX_WRN_PARTIAL_ACCELERATION",
        2 => "MFX_WRN_DEVICE_BUSY",
        3 | 5 => "MFX_WRN_INCOMPATIBLE_VIDEO_PARAM",
        4 => "MFX_WRN_IN_EXECUTION",
        12 => "MFX_ERR_NONE_PARTIAL_OUTPUT",
        _ => "unknown status",
    }
}

fn status_error(call: &str, status: i32) -> String {
    format!("{call} failed with MFXStatus {status} ({})", status_name(status))
}

fn fourcc_name(fourcc: u32) -> String {
    let bytes = fourcc.to_le_bytes();
    if bytes.iter().all(u8::is_ascii_graphic) { String::from_utf8_lossy(&bytes).into_owned() } else { format!("{fourcc:#010x}") }
}

fn c_string(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

/// What the driver reported for the stream: picture size, crop, output format and bit depths.
#[derive(Clone, Copy, Debug)]
pub struct StreamLayout {
    pub coded: (u32, u32),
    pub crop: (u32, u32, u32, u32),
    pub fourcc: u32,
    pub chroma_format: u32,
    pub bit_depth: (u32, u32),
}

impl StreamLayout {
    fn of(info: &MfxFrameInfo) -> Self {
        let (w, h) = (u32::from(info.width), u32::from(info.height));
        let crop = if info.crop_w == 0 || info.crop_h == 0 {
            (0, 0, w, h)
        } else {
            (u32::from(info.crop_x), u32::from(info.crop_y), u32::from(info.crop_w), u32::from(info.crop_h))
        };
        Self {
            coded: (w, h),
            crop,
            fourcc: info.fourcc,
            chroma_format: u32::from(info.chroma_format),
            bit_depth: (u32::from(info.bit_depth_luma), u32::from(info.bit_depth_chroma)),
        }
    }

    /// The output format as the log line spells it.
    pub fn describe(&self) -> String {
        format!(
            "{} {}x{} ({}x{} coded) {} at {}/{} bits",
            fourcc_name(self.fourcc),
            self.crop.2,
            self.crop.3,
            self.coded.0,
            self.coded.1,
            self.chroma_format,
            self.bit_depth.0,
            self.bit_depth.1
        )
    }
}

/// A mapped decoded picture: packed Y210 rows in the decoder's own memory, valid only while the
/// callback that receives it runs.
pub struct Frame<'a> {
    /// `rows` packed rows of `pitch` bytes each (four 16-bit words per two pixels).
    pub plane: &'a [u8],
    pub pitch: usize,
    pub rows: usize,
    /// Output rectangle in luma samples: x, y, width, height.
    pub crop: (usize, usize, usize, usize),
    /// The presentation time the access unit was submitted with.
    pub pts: u64,
}

/// A submitted picture the GPU may still be working on.
struct Pending {
    surface: *mut MfxFrameSurface1,
    sync: *mut c_void,
}

/// One MFX session and the surfaces it handed out: the only thing that calls into oneVPL.
pub struct Session {
    api: &'static Api,
    /// The dispatcher loader the session was made from: one per process, never unloaded.
    loader: *mut c_void,
    handle: *mut c_void,
    /// `MFXVideoDECODE_DecodeHeader`'s answer, kept for the re-initialisation `init` needs.
    param: Option<MfxVideoParam>,
    surfaces: Vec<*mut MfxFrameSurface1>,
    free: VecDeque<usize>,
    /// Surfaces handed to the driver that it has not given back: `MFX_ERR_MORE_SURFACE` and a
    /// picture that is not the surface it was asked to decode into both leave one behind. They
    /// return to `free` when the driver unlocks them ([`Session::reclaim`]).
    submitted: Vec<usize>,
    pending: VecDeque<Pending>,
    /// The aligned copy of the access unit currently being submitted.
    buf: Vec<u8>,
    inited: bool,
    /// The driver stopped answering (a device-lost error, or a picture that would not sync inside
    /// [`SYNC_DEADLINE`]). Nothing is called on such a session again and it is not closed either:
    /// `MFXVideoDECODE_Close` blocks on a wedged driver too, and a leaked session beats a frozen
    /// one. The decoder makes a new one on the next reset.
    wedged: bool,
    /// `MFXVideoDECODE_Reset` was refused once, so this session stops asking (mfx-gen answers
    /// `MFX_ERR_INVALID_VIDEO_PARAM` to both the null pointer and the structure `Init` left; other
    /// Intel drivers take it, and there a seek no longer rebuilds the session).
    reset_refused: bool,
}

// SAFETY: the MFX session, its surfaces and its sync points are reached only through `&mut self`,
// and oneVPL keeps no thread affinity: a decoder moves between threads (the frame workers do
// that) by moving the session with it.
unsafe impl Send for Session {}

impl Session {
    /// A session on the hardware HEVC decoder the driver advertises, or why this machine has none
    /// (no oneVPL, no driver, no hardware implementation, a different oneVPL than the headers this
    /// binding was written against).
    pub fn open() -> Result<Session, String> {
        let api = api()?;
        // One loader per session, as before: a process-wide loader shared by decoders that come and
        // go kept the app at 100 % CPU with nothing on screen, and unloading per session is what
        // the driver's own sample code does.
        // SAFETY: MFXLoad takes no arguments and returns a loader handle or null.
        let loader = unsafe { (api.load)() };
        if loader.is_null() {
            return Err("MFXLoad returned no loader".into());
        }
        let mut session = Self {
            api,
            loader,
            handle: null_mut(),
            param: None,
            surfaces: Vec::new(),
            free: VecDeque::new(),
            submitted: Vec::new(),
            pending: VecDeque::new(),
            buf: Vec::new(),
            inited: false,
            wedged: false,
            reset_refused: false,
        };
        session.attach()?;
        log::debug!("oneVPL: session opened");
        Ok(session)
    }

    /// The loader and the session itself: ask for a hardware HEVC implementation that goes through
    /// D3D11 and create the dispatcher session.
    fn attach(&mut self) -> Result<(), String> {
        let api = self.api;
        // The loader is process-wide, and the dispatcher keeps per-loader state while a
        // configuration is built and a session made from it: two decoders starting on two threads
        // at once raced into an access violation (the integration tests, which open several
        // decoders on several threads, crashed without this lock).
        let _opening = opening_lock();
        // SAFETY: `self.loader` is live; MFXCreateConfig only reads it, and returns a
        // configuration the loader owns for the life of the process (this libvpl has no release
        // function, and the loader is never unloaded).
        let config = unsafe { (api.create_config)(self.loader) };
        if config.is_null() {
            return Err("MFXCreateConfig returned no config".into());
        }
        self.filter(config, "mfxImplDescription.Impl", MFX_IMPL_TYPE_HARDWARE)?;
        self.filter(config, "mfxImplDescription.mfxDecoderDescription.decoder.CodecID", MFX_CODEC_HEVC)?;
        self.filter(config, "mfxImplDescription.AccelerationMode", MFX_ACCEL_MODE_VIA_D3D11)?;
        log::info!("oneVPL: {}", self.implementation()?);
        let mut handle: *mut c_void = null_mut();
        // SAFETY: `self.loader` is live and `handle` is a valid out-pointer.
        let status = unsafe { (api.create_session)(self.loader, 0, &mut handle) };
        if status < 0 || handle.is_null() {
            return Err(status_error("MFXCreateSession", status));
        }
        self.handle = handle;
        Ok(())
    }

    fn filter(&self, config: *mut c_void, name: &str, value: u32) -> Result<(), String> {
        let c_name = CString::new(name).map_err(|_| "bad filter name".to_string())?;
        let variant = MfxVariant { version: 0x0101, pad: 0, type_: MFX_VARIANT_TYPE_U32, data: u64::from(value) };
        // SAFETY: `config` comes from MFXCreateConfig; the name and the variant outlive the call,
        // which copies the value.
        let status = unsafe { (self.api.set_filter)(config, c_name.as_ptr().cast(), variant) };
        if status < 0 {
            return Err(status_error(&format!("MFXSetConfigFilterProperty({name})"), status));
        }
        Ok(())
    }

    /// The implementation the driver advertises, by name.
    fn implementation(&self) -> Result<String, String> {
        let api = self.api;
        let mut desc: *mut c_void = null_mut();
        // SAFETY: the loader is live and `desc` is a valid out-pointer.
        let status = unsafe { (api.enum_impl)(self.loader, 0, MFX_IMPLCAPS_IMPLDESCSTRUCTURE, &mut desc) };
        if status < 0 || desc.is_null() {
            return Err(status_error("MFXEnumImplementations", status));
        }
        // SAFETY: MFXEnumImplementations returned a live mfxImplDescription, valid until
        // MFXDispReleaseImplDescription, which runs below once the fields are copied out.
        let head = unsafe { &*desc.cast::<MfxImplDescriptionHead>() };
        let name = format!("{} (vendor {:#06x}, API {}.{})", c_string(&head.impl_name), head.vendor_id, head.api_version_major, head.api_version_minor);
        // SAFETY: releasing the description obtained above, once.
        unsafe { (api.release_desc)(self.loader, desc) };
        Ok(name)
    }

    /// The stream's own parameters, from its first access unit (the driver parses the picture from
    /// the bitstream, so this needs real stream bytes, not the sample entry).
    pub fn read_header(&mut self, au: &[u8]) -> Result<StreamLayout, String> {
        let api = self.api;
        let mut bs = self.bitstream(au, 0)?;
        let mut param: MfxVideoParam = zeroed();
        param.mfx.codec_id = MFX_CODEC_HEVC;
        // SAFETY: the session is live, `bs` points into `self.buf` for its whole length, and
        // `param` is a zeroed mfxVideoParam with the codec set (the API fills in the rest).
        let status = unsafe { (api.decode_header)(self.handle, &mut bs, &mut param) };
        if status < 0 {
            return Err(status_error("MFXVideoDECODE_DecodeHeader", status));
        }
        let layout = StreamLayout::of(&param.mfx.frame_info);
        self.param = Some(param);
        Ok(layout)
    }

    /// Initialise the decoder for 4:2:2 10-bit output in system memory and take its surfaces.
    pub fn init(&mut self) -> Result<StreamLayout, String> {
        let api = self.api;
        let Some(header) = self.param else {
            return Err("no stream header was read".into());
        };
        let mut param = header;
        param.mfx.frame_info.fourcc = MFX_FOURCC_Y210;
        param.mfx.frame_info.chroma_format = MFX_CHROMAFORMAT_YUV422;
        param.mfx.frame_info.bit_depth_luma = 10;
        param.mfx.frame_info.bit_depth_chroma = 10;
        param.io_pattern = MFX_IOPATTERN_OUT_SYSTEM_MEMORY;
        // One operation at a time: with more, mfx-gen neither overlapped the GPU with the CPU
        // readout nor kept the speed (measured at 6K: 29-36 pictures/s against 34-37 here).
        param.async_depth = 1;
        // SAFETY: the session is live and `param` is a fully initialised mfxVideoParam.
        let requested = unsafe { (api.init)(self.handle, &mut param) };
        let param = if requested >= 0 {
            param
        } else {
            // Hand back exactly what the driver reported for the stream: the 4:2:2 / 10-bit
            // fields Y210 was rejected for would be just as wrong in its own native format.
            let mut native = header;
            native.io_pattern = MFX_IOPATTERN_OUT_SYSTEM_MEMORY;
            native.async_depth = 1;
            // SAFETY: as above, with the parameters DecodeHeader reported.
            let status = unsafe { (api.init)(self.handle, &mut native) };
            if status < 0 {
                return Err(format!("{}; Y210 was declined ({})", status_error("MFXVideoDECODE_Init", status), status_name(requested)));
            }
            native
        };
        let layout = StreamLayout::of(&param.mfx.frame_info);
        if layout.fourcc != MFX_FOURCC_Y210 {
            return Err(format!("the driver decodes to {}, not Y210", fourcc_name(layout.fourcc)));
        }
        self.param = Some(param);
        self.surfaces()?;
        self.inited = true;
        Ok(layout)
    }

    fn surfaces(&mut self) -> Result<(), String> {
        let api = self.api;
        for _ in 0..SURFACES {
            let mut surface: *mut MfxFrameSurface1 = null_mut();
            // SAFETY: the session is initialised and `surface` is a valid out-pointer.
            let status = unsafe { (api.get_surface)(self.handle, &mut surface) };
            if status < 0 || surface.is_null() {
                return Err(status_error("MFXMemory_GetSurfaceForDecode", status));
            }
            self.surfaces.push(surface);
            self.free.push_back(self.surfaces.len() - 1);
        }
        Ok(())
    }

    /// The access unit `au` in a 32-byte aligned copy (the `mfxBitstream::Data` requirement),
    /// stamped `pts`.
    fn bitstream(&mut self, au: &[u8], pts: u64) -> Result<MfxBitstream, String> {
        let len = u32::try_from(au.len()).map_err(|_| "access unit too large".to_string())?;
        self.buf.clear();
        self.buf.resize(au.len() + 64, 0);
        let base = self.buf.as_ptr() as usize;
        let offset = (32 - base % 32) % 32;
        self.buf[offset..offset + au.len()].copy_from_slice(au);
        let data = self.buf.as_mut_ptr().wrapping_add(offset);
        // MFX_BITSTREAM_COMPLETE_FRAME: the buffer holds a whole access unit, so the decoder must
        // decode all of it (a 6K picture here is two slices) rather than wait for more.
        let data_flag = if au.is_empty() { 0 } else { MFX_BITSTREAM_COMPLETE_FRAME };
        Ok(MfxBitstream { codec_id: MFX_CODEC_HEVC, time_stamp: pts, data, data_offset: 0, data_length: len, max_length: len, data_flag, ..zeroed() })
    }

    /// Feed one access unit and read out the pictures that finished; `convert` runs on each while
    /// its surface is mapped.
    pub fn decode_au<R>(&mut self, au: &[u8], pts: u64, mut convert: impl FnMut(&Frame<'_>) -> Result<R, String>) -> Result<Vec<R>, String> {
        if !self.inited {
            return Err("the oneVPL session is not initialised".into());
        }
        if self.wedged {
            return Err("the oneVPL session was given up after the driver stopped answering".into());
        }
        let api = self.api;
        let mut bs = self.bitstream(au, pts)?;
        let mut out = Vec::new();
        let mut idle = 0;
        let mut busy: Option<Instant> = None;
        loop {
            if self.free.is_empty() {
                self.reclaim();
            }
            if self.free.is_empty() || self.pending.len() >= IN_FLIGHT {
                self.drain(&mut out, &mut convert)?;
                self.reclaim();
            }
            let Some(free) = self.free.pop_front() else {
                return Err("the decoder holds every surface".into());
            };
            let work = self.surfaces[free];
            let before = bs.data_offset;
            let (mut picture, mut sync) = (null_mut(), null_mut());
            // SAFETY: the session is initialised, `bs` holds one whole access unit in memory the
            // session may read, and `work` is a surface this session handed out that nothing else
            // is using (it came out of the free list).
            let status = unsafe { (api.decode_frame)(self.handle, &mut bs, work, &mut picture, &mut sync) };
            match status {
                MFX_WRN_DEVICE_BUSY => {
                    self.free.push_front(free);
                    // A busy device is normal once; a device that stays busy is a driver that
                    // stopped answering, and looping on it forever freezes the decode thread.
                    let since = *busy.get_or_insert_with(Instant::now);
                    if since.elapsed() >= BUSY_DEADLINE {
                        return Err(self.wedge("the decoder kept answering MFX_WRN_DEVICE_BUSY".into()));
                    }
                    std::thread::sleep(Duration::from_millis(1));
                    continue;
                }
                MFX_ERR_MORE_SURFACE => {
                    // the driver kept `work` for this access unit and wants another surface: give
                    // it one it does not hold, never the same surface again (which is the same
                    // answer for ever)
                    self.submit(free);
                    self.drain(&mut out, &mut convert)?;
                    self.reclaim();
                    if self.free.is_empty() {
                        return Err("the decoder asked for another surface while holding every one it was given".into());
                    }
                    continue;
                }
                MFX_ERR_MORE_DATA => {
                    self.free.push_front(free);
                    // "More data" with bytes of this access unit still untaken means the decoder
                    // wants the rest of it, which is already in the bitstream: a 6K slice-heavy
                    // picture is handed over in several calls, and stopping here decodes only the
                    // part the driver took (measured: the right third of the picture was garbage).
                    if bs.data_offset < bs.data_length {
                        if bs.data_offset > before {
                            continue;
                        }
                        idle += 1;
                        if idle < 2 {
                            continue;
                        }
                    }
                    break;
                }
                s if s < 0 => {
                    self.free.push_front(free);
                    return Err(status_error("MFXVideoDECODE_DecodeFrameAsync", s));
                }
                _ => {}
            }
            idle = 0;
            busy = None;
            if picture.is_null() || sync.is_null() {
                // a partial output: no picture to read out, the work surface stays free
                self.free.push_front(free);
            } else {
                // the picture is not always the surface it was decoded into: when it is another
                // one, the driver kept `work` for a later access unit, and it returns to the pool
                // when the driver unlocks it
                if picture != work {
                    self.submit(free);
                }
                self.take(picture, sync);
            }
            if bs.data_offset >= bs.data_length {
                break;
            }
        }
        Ok(out)
    }

    /// Tell the decoder the stream ended and read out everything left in flight: the pictures of
    /// the last access units come back here, not from the next `decode_au`.
    ///
    /// A drain is two things for mfx-gen: an empty bitstream ends the stream, and from then on a
    /// null bitstream pointer asks for the pictures it still holds for reordering. It hands those
    /// over one per call, and holds every one of them when it is only given empty bitstreams
    /// (measured: the last four pictures of a 24-picture stream never came out that way). What
    /// follows a flush is a new run, which expects the parameter sets again; a seek goes through
    /// [`Session::restart`] and a new session instead.
    pub fn flush<R>(&mut self, mut convert: impl FnMut(&Frame<'_>) -> Result<R, String>) -> Vec<R> {
        let mut out = Vec::new();
        if !self.inited {
            return out;
        }
        let api = self.api;
        let mut idle = 0;
        let mut attempt = 0;
        for _ in 0..FLUSH_ATTEMPTS {
            let Ok(mut bs) = self.bitstream(&[], 0) else { break };
            let bs_ptr: *mut MfxBitstream = if attempt == 0 { &mut bs } else { null_mut() };
            attempt += 1;
            // An empty bitstream is a drain: the API takes no work surface for it.
            let work: *mut MfxFrameSurface1 = null_mut();
            let (mut picture, mut sync) = (null_mut(), null_mut());
            // SAFETY: as in `decode_au`, with an empty bitstream (and, after the first attempt, a
            // null bitstream pointer), which is how the API is told the stream ended; the work
            // surface may be null because there is no input to decode into it.
            let mut status = unsafe { (api.decode_frame)(self.handle, bs_ptr, work, &mut picture, &mut sync) };
            if status == MFX_ERR_NULL_PTR && attempt > 1 {
                // a driver that does not take a null bitstream for a drain: an empty one is all
                // that is left to offer it
                // SAFETY: as above, with the empty bitstream pointer.
                status = unsafe { (api.decode_frame)(self.handle, &mut bs, work, &mut picture, &mut sync) };
            }
            match status {
                MFX_WRN_DEVICE_BUSY => {
                    std::thread::sleep(Duration::from_millis(1));
                    continue;
                }
                MFX_ERR_MORE_SURFACE => {}
                s if s < 0 && s != MFX_ERR_MORE_DATA => {
                    log::warn!("{}", status_error("MFXVideoDECODE_DecodeFrameAsync (flush)", s));
                    break;
                }
                _ => {
                    if !picture.is_null() && !sync.is_null() {
                        self.take(picture, sync);
                    }
                }
            }
            // at the end of a stream there is nothing to overlap: read every picture out at once
            if let Err(why) = self.drain_all(&mut out, &mut convert) {
                log::warn!("oneVPL: {why} while flushing");
                break;
            }
            if status == MFX_ERR_MORE_DATA {
                idle += 1;
                if idle > 2 {
                    break;
                }
            } else {
                idle = 0;
            }
        }
        // A session that wedged on a sync timeout has already been given up: asking the driver for
        // the pictures after it stopped answering blocks in the same place.
        if !self.wedged
            && let Err(why) = self.drain_all(&mut out, &mut convert)
        {
            log::warn!("oneVPL: {why} while flushing");
        }
        out
    }

    /// Read every picture in flight out.
    fn drain_all<R>(&mut self, out: &mut Vec<R>, convert: &mut impl FnMut(&Frame<'_>) -> Result<R, String>) -> Result<(), String> {
        while !self.pending.is_empty() {
            self.drain(out, convert)?;
        }
        Ok(())
    }

    /// The picture's surface leaves the free list (the decoder owns it until it is synced) and
    /// joins the pictures in flight.
    fn take(&mut self, picture: *mut MfxFrameSurface1, sync: *mut c_void) {
        if let Some(i) = self.index_of(picture) {
            self.free.retain(|f| *f != i);
            self.submitted.retain(|s| *s != i);
        }
        self.pending.push_back(Pending { surface: picture, sync });
    }

    /// Wait for the oldest picture in flight, read it out and put its surface back in the pool.
    fn drain<R>(&mut self, out: &mut Vec<R>, convert: &mut impl FnMut(&Frame<'_>) -> Result<R, String>) -> Result<(), String> {
        let Some(p) = self.pending.pop_front() else { return Ok(()) };
        if !p.sync.is_null()
            && let Err(why) = self.wait(p.sync)
        {
            self.release(p.surface);
            return Err(why);
        }
        let read = self.read(p.surface, convert);
        self.release(p.surface);
        out.push(read?);
        Ok(())
    }

    /// Hand a surface to the driver and forget it until it comes back unlocked.
    fn submit(&mut self, index: usize) {
        if !self.submitted.contains(&index) {
            self.submitted.push(index);
        }
    }

    /// Take back the surfaces the driver has finished with: it clears `mfxFrameData::Locked` when it
    /// stops using one, and a surface it kept for reordering or for a later access unit is exactly
    /// what `MFX_ERR_MORE_SURFACE` asked for. Without this the pool loses a slot per such return
    /// until `decode_au` can no longer find a surface.
    fn reclaim(&mut self) {
        let mut i = 0;
        while i < self.submitted.len() {
            let index = self.submitted[i];
            // SAFETY: `index` is one of this session's surfaces, and the driver only writes the
            // surface's data while it holds it: here it is being asked whether it still does.
            let locked = unsafe { (*self.surfaces[index]).data.locked };
            if locked == 0 {
                self.submitted.swap_remove(i);
                self.to_free(index);
            } else {
                i += 1;
            }
        }
    }

    fn release(&mut self, surface: *mut MfxFrameSurface1) {
        if let Some(i) = self.index_of(surface) {
            // a surface that came back as a picture is no longer one the driver holds: leaving it
            // in `submitted` would let `reclaim` return it to the pool a second time, and the same
            // surface would then be handed to two access units at once (eliets2 on #5381)
            self.submitted.retain(|s| *s != i);
            self.to_free(i);
        }
    }

    /// Put a surface back in the free list, once: an index in there twice is handed out twice, and
    /// the same surface would then be decoded into by two access units at once.
    fn to_free(&mut self, index: usize) {
        let held = self.pending.iter().any(|p| p.surface == self.surfaces[index]);
        if held || self.free.contains(&index) {
            log::error!("oneVPL: surface {index} returned to the pool while it is still in use");
            return;
        }
        self.free.push_back(index);
    }

    fn index_of(&self, surface: *mut MfxFrameSurface1) -> Option<usize> {
        self.surfaces.iter().position(|s| *s == surface)
    }

    /// Wait for one sync point, in bounded slices: `MFX_INFINITE` would let a driver reset or a
    /// wedged GPU engine hold this thread for good, and the application freezes with no error in
    /// the log to explain it. Past [`SYNC_DEADLINE`] the session is given up.
    fn wait(&mut self, sync: *mut c_void) -> Result<(), String> {
        let since = Instant::now();
        loop {
            // SAFETY: `sync` is a sync point this session returned for one of its surfaces, and the
            // session is live (the caller stops calling after a wedge).
            let status = unsafe { (self.api.sync)(self.handle, sync, SYNC_SLICE_MS) };
            if status == 0 {
                return Ok(());
            }
            if status < 0 {
                let lost = status == MFX_ERR_DEVICE_LOST || status == MFX_ERR_DEVICE_FAILED;
                let why = status_error("MFXVideoCORE_SyncOperation", status);
                return Err(if lost { self.wedge(why) } else { why });
            }
            // MFX_WRN_IN_EXECUTION: still running, ask again until the deadline
            if since.elapsed() >= SYNC_DEADLINE {
                let why = format!("the GPU did not finish a picture within {} s", SYNC_DEADLINE.as_secs());
                return Err(self.wedge(why));
            }
        }
    }

    /// Wait out the pictures still in flight without reading them (a reset throws them away).
    fn settle(&mut self) -> bool {
        while let Some(p) = self.pending.pop_front() {
            if !p.sync.is_null() && self.wait(p.sync).is_err() {
                return false;
            }
            self.release(p.surface);
        }
        true
    }

    /// Map the surface, hand its packed rows to `convert`, unmap.
    fn read<R>(&mut self, surface: *mut MfxFrameSurface1, convert: &mut impl FnMut(&Frame<'_>) -> Result<R, String>) -> Result<R, String> {
        // SAFETY: the picture was synced before this call, and the surface is out of the free list
        // while it is in flight, so this is the only access to it. The interface pointer is copied
        // out and no reference to the surface is held across `Map`, which writes the surface's data
        // pointers: a shared borrow alive over that write would be the aliasing the rules forbid.
        let interface = unsafe { (*surface).frame_interface };
        if interface.is_null() {
            return Err("the decoded surface has no frame interface".into());
        }
        // SAFETY: `interface` belongs to this surface and is live for as long as it is; Map fills
        // the surface's data pointers with the pixels of the picture, and the Unmap below runs
        // before the surface goes back to the session.
        let mapped = unsafe { ((*interface).map)(surface, MFX_MAP_READ) };
        if mapped < 0 {
            return Err(status_error("mfxFrameSurfaceInterface::Map", mapped));
        }
        // SAFETY: Map has returned, so the only access to the surface now is this read; the borrow
        // it takes ends before Unmap, which is the next call to touch the surface.
        let read = unsafe { self.pixels(&*surface, convert) };
        // SAFETY: unmapping the surface that was just mapped, once, before it is reused.
        let unmapped = unsafe { ((*interface).unmap)(surface) };
        if unmapped < 0 && read.is_ok() {
            return Err(status_error("mfxFrameSurfaceInterface::Unmap", unmapped));
        }
        read
    }

    fn pixels<R>(&self, s: &MfxFrameSurface1, convert: &mut impl FnMut(&Frame<'_>) -> Result<R, String>) -> Result<R, String> {
        let pitch = (usize::from(s.data.pitch_high) << 16) | usize::from(s.data.pitch_low);
        let rows = usize::from(s.info.height);
        if pitch == 0 || rows == 0 || s.data.y.is_null() {
            return Err("the mapped surface has no pixel data".into());
        }
        // SAFETY: a mapped Y210 surface is one buffer of `pitch` bytes per row for the surface's
        // `rows` rows, valid until the Unmap that follows this call.
        let plane = unsafe { std::slice::from_raw_parts(s.data.y, pitch * rows) };
        convert(&Frame { plane, pitch, rows, crop: crop_of(&s.info), pts: s.data.time_stamp })
    }

    /// Put the decoder back to the state `init` left it in (a seek, a new run of the same stream).
    ///
    /// The session, its surfaces and the dispatcher stay: tearing an MFX session down and building
    /// another one for every scrub is the churn a driver is least happy with — measured at ten
    /// sessions for a few seeks — and it is also the slowest part of a seek. Only a session that
    /// cannot be reset, or one the driver already gave up on, is closed and rebuilt.
    pub fn restart(&mut self) -> Result<(), String> {
        if !self.wedged
            && !self.reset_refused
            && self.inited
            && !self.handle.is_null()
            && self.settle()
            && let Some(mut param) = self.param
        {
            let api = self.api;
            // mfx-gen refuses the parameters `init` left behind (`MFX_ERR_INVALID_VIDEO_PARAM`), so
            // ask with the null pointer it documents first, then with the structure it was given.
            // SAFETY: the session is live and initialised; the first call passes the documented
            // null pointer, the second the exact structure `MFXVideoDECODE_Init` was given.
            let status = unsafe { (api.decode_reset)(self.handle, null_mut()) };
            let status = if status >= 0 {
                status
            } else {
                // SAFETY: as above, with a valid structure Init has seen before.
                unsafe { (api.decode_reset)(self.handle, &mut param) }
            };
            if status >= 0 {
                self.free.clear();
                self.submitted.clear();
                self.free.extend(0..self.surfaces.len());
                return Ok(());
            }
            log::info!("oneVPL: MFXVideoDECODE_Reset answered {}; new sessions from here on", status_name(status));
            self.reset_refused = true;
        }
        self.close_session();
        self.param = None;
        self.inited = false;
        self.wedged = false;
        self.attach()
    }

    /// Whether the decoder is initialised (and so a reset only has to rewind it, not re-init).
    pub fn inited(&self) -> bool {
        self.inited && !self.wedged
    }

    /// Whether the driver stopped answering and this session is unusable from now on.
    pub fn wedged(&self) -> bool {
        self.wedged
    }

    /// Give this session up: the driver stopped answering, so every later call either hangs the
    /// same way or returns the same error. Logged once; the caller gets the reason back.
    fn wedge(&mut self, why: String) -> String {
        if !self.wedged {
            self.wedged = true;
            log::warn!("oneVPL: {why} — this decoder session is given up");
        }
        why
    }

    fn close_session(&mut self) {
        if !self.handle.is_null() {
            if self.wedged {
                // Closing a session whose driver stopped answering blocks in the driver too, and a
                // leaked session is a far smaller problem than a frozen application.
                log::warn!("oneVPL: a session was left to the driver after it stopped answering");
                self.handle = null_mut();
            } else {
                let api = self.api;
                // SAFETY: the handle is a live session; its component is closed first, then the
                // session itself, and the handle is cleared so neither is closed twice.
                unsafe {
                    (api.decode_close)(self.handle);
                    (api.close)(self.handle);
                }
                self.handle = null_mut();
            }
        }
        self.surfaces.clear();
        self.free.clear();
        self.submitted.clear();
        self.pending.clear();
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        log::debug!("oneVPL: session closed (wedged: {})", self.wedged);
        self.close_session();
        if !self.loader.is_null() {
            // SAFETY: the loader was made by MFXLoad in `open`, the session created from it is
            // closed, and MFXUnload is called once for it.
            unsafe { (self.api.unload)(self.loader) };
        }
    }
}

/// The output rectangle of a surface in luma samples (the whole surface when it declares none).
fn crop_of(info: &MfxFrameInfo) -> (usize, usize, usize, usize) {
    let (w, h) = (usize::from(info.width), usize::from(info.height));
    if info.crop_w == 0 || info.crop_h == 0 {
        return (0, 0, w, h);
    }
    (usize::from(info.crop_x), usize::from(info.crop_y), usize::from(info.crop_w), usize::from(info.crop_h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mirror_matches_the_onevpl_headers() {
        check_layout().unwrap();
    }
}
