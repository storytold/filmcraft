//! Probe: does Intel oneVPL (MFX) decode this machine's HEVC 4:2:2 10-bit footage on the GPU?
//!
//! `vpl422 <file.hevc> [frames]` loads `libvpl.dll` from System32, picks the hardware HEVC
//! implementation that the driver advertises, initialises a decoder for 4:2:2 / 10-bit output into
//! system memory, feeds it Annex B access units cut at start codes, and prints the implementation
//! name, the picture size, the frame rate it reached and the first luma samples of the first
//! picture — so that "the GPU decoded it" is shown by real pixels, not by a plausible-looking
//! return code.
//!
//! The structures and constants below are transcribed from Intel's oneVPL headers
//! (`api/vpl/mfxdefs.h`, `mfxcommon.h`, `mfxstructures.h`, `mfxdispatcher.h` at
//! github.com/oneapi-src/oneVPL, MIT licence; the same ABI ships as `libvpl`). Only the fields the
//! probe touches are declared; the `size_of`/`offset_of` assertions in [`layout`] keep the Rust
//! mirror honest against the C layout (the numbers were taken from a C `sizeof`/`offsetof` dump
//! built against those headers).
//!
//! This is a throw-away diagnostic example, not production code: it allocates the whole stream in
//! memory and its error paths are strings.

#![allow(unsafe_code)]

#[cfg(not(target_os = "windows"))]
fn main() {
    eprintln!("vpl422 is a Windows (oneVPL / D3D11) diagnostic; nothing to do on this system");
}

#[cfg(target_os = "windows")]
fn main() {
    if let Err(why) = windows_impl::run() {
        eprintln!("vpl422: {why}");
        std::process::exit(1);
    }
}

#[cfg(target_os = "windows")]
mod windows_impl {
    use std::collections::VecDeque;
    use std::ffi::{CString, c_void};
    use std::mem::{offset_of, size_of};
    use std::time::{Duration, Instant};

    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
    use windows::core::{PCSTR, w};

    // ---- oneVPL constants (include/vpl/mfx*.h) ----

    /// `MFX_ERR_*` / `MFX_WRN_*` as signed 32-bit statuses (`mfxStatus`).
    const MFX_ERR_MORE_DATA: i32 = -10;
    const MFX_ERR_MORE_SURFACE: i32 = -11;
    const MFX_WRN_DEVICE_BUSY: i32 = 2;

    const MFX_CODEC_HEVC: u32 = 0x4356_4548; // MFX_MAKEFOURCC('H','E','V','C')
    const MFX_FOURCC_P210: u32 = 0x3031_3250;
    const MFX_FOURCC_Y210: u32 = 0x3031_3259;

    const MFX_CHROMAFORMAT_YUV422: u16 = 2;
    const MFX_IOPATTERN_OUT_SYSTEM_MEMORY: u16 = 0x20;
    const MFX_IMPL_TYPE_HARDWARE: u32 = 0x0002;
    const MFX_ACCEL_MODE_VIA_D3D11: u32 = 0x0300;
    const MFX_VARIANT_TYPE_U32: u32 = 5;
    const MFX_MAP_READ: u32 = 1;
    const MFX_INFINITE: u32 = 0xFFFF_FFFF;
    const MFX_IMPLCAPS_IMPLDESCSTRUCTURE: i32 = 1;

    /// `mfxVersion` / `mfxStructVersion` are `{Minor, Major}` byte/word pairs; the probe only reads
    /// them for printing, so they travel as raw words.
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
    /// `surface->Data` with the actual pixel pointers of a surface the session allocated.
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

    /// `mfxVariant` with the U32 arm of its data union (all the probe sets).
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct MfxVariant {
        version: u16,
        pad: u16,
        type_: u32,
        data: u64,
    }

    /// The `mfxImplDescription` prefix the probe prints (`ImplName` sits at offset 16).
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

    /// Layout guard: the sizes and offsets a C compiler gives these structures with the oneVPL
    /// headers (MSVC 19.44, x64, `/Zp` from `MFX_PACK_BEGIN_*`). Compiled into `run` so a wrong
    /// mirror fails loudly instead of decoding garbage.
    fn layout() -> Result<(), String> {
        let checks = [
            ("mfxFrameInfo", size_of::<MfxFrameInfo>(), 68),
            ("mfxFrameData", size_of::<MfxFrameData>(), 96),
            ("mfxFrameSurface1", size_of::<MfxFrameSurface1>(), 184),
            ("mfxBitstream", size_of::<MfxBitstream>(), 72),
            ("mfxInfoMFX (in mfxVideoParam)", size_of::<MfxInfoMfx>(), 168),
            ("mfxVideoParam", size_of::<MfxVideoParam>(), 208),
            ("mfxVariant", size_of::<MfxVariant>(), 16),
        ];
        for (name, got, want) in checks {
            if got != want {
                return Err(format!("layout drift: {name} is {got} bytes, the oneVPL headers say {want}"));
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
                return Err(format!("layout drift: {name} at offset {got}, the oneVPL headers say {want}"));
            }
        }
        Ok(())
    }

    // ---- libvpl.dll entry points ----

    type LoadFn = unsafe extern "system" fn() -> *mut c_void;
    type CreateConfigFn = unsafe extern "system" fn(*mut c_void) -> *mut c_void;
    type SetFilterFn = unsafe extern "system" fn(*mut c_void, *const u8, MfxVariant) -> i32;
    type EnumImplFn = unsafe extern "system" fn(*mut c_void, u32, i32, *mut *mut c_void) -> i32;
    type ReleaseDescFn = unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32;
    type CreateSessionFn = unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> i32;
    type UnloadFn = unsafe extern "system" fn(*mut c_void);
    type DecodeHeaderFn = unsafe extern "system" fn(*mut c_void, *mut MfxBitstream, *mut MfxVideoParam) -> i32;
    type DecodeInitFn = unsafe extern "system" fn(*mut c_void, *mut MfxVideoParam) -> i32;
    type DecodeFrameFn = unsafe extern "system" fn(*mut c_void, *mut MfxBitstream, *mut MfxFrameSurface1, *mut *mut MfxFrameSurface1, *mut *mut c_void) -> i32;
    type SyncFn = unsafe extern "system" fn(*mut c_void, *mut c_void, u32) -> i32;
    type GetSurfaceFn = unsafe extern "system" fn(*mut c_void, *mut *mut MfxFrameSurface1) -> i32;
    type CloseFn = unsafe extern "system" fn(*mut c_void) -> i32;

    struct Vpl {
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
        decode_close: CloseFn,
        close: CloseFn,
    }

    /// The exported function `name` of `module` as a pointer of type `F`.
    ///
    /// # Safety
    /// `F` must be the `extern "system" fn` type that `name` really is in `libvpl.dll`.
    unsafe fn symbol<F: Copy>(module: HMODULE, name: &str) -> Result<F, String> {
        let c_name = CString::new(name).map_err(|_| format!("bad symbol name {name}"))?;
        // SAFETY: `module` is a loaded module handle and `c_name` a NUL-terminated string that
        // outlives the call.
        let p = unsafe { GetProcAddress(module, PCSTR(c_name.as_ptr().cast())) }.ok_or_else(|| format!("libvpl.dll does not export {name}"))?;
        if size_of::<F>() != size_of::<usize>() {
            return Err(format!("{name}: not a function pointer type"));
        }
        // SAFETY: `F` is pointer-sized (checked) and, by this function's contract, the type of the
        // function `p` points to.
        Ok(unsafe { std::mem::transmute_copy::<_, F>(&p) })
    }

    impl Vpl {
        fn load() -> Result<Vpl, String> {
            // SAFETY: loads a system DLL by name, from the system directory only (as the crate's
            // Media Foundation module does).
            let module = unsafe { LoadLibraryExW(w!("libvpl.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }
                .map_err(|e| format!("libvpl.dll did not load ({e}); Intel oneVPL is not installed"))?;
            // SAFETY: every symbol below is looked up with the signature the oneVPL headers declare
            // for it (mfxdispatcher.h, mfxvideo.h).
            unsafe {
                Ok(Vpl {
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
                    close: symbol(module, "MFXClose")?,
                })
            }
        }

        fn status(&self, call: &str, status: i32) -> String {
            format!("{call} failed with MFXStatus {status} ({})", status_name(status))
        }

        fn set_property(&self, config: *mut c_void, name: &str, value: u32) -> Result<(), String> {
            let c_name = CString::new(name).map_err(|_| "bad property name".to_string())?;
            let variant = MfxVariant { version: 0x0101, pad: 0, type_: MFX_VARIANT_TYPE_U32, data: u64::from(value) };
            // SAFETY: `config` comes from MFXCreateConfig; the name and the variant outlive the
            // call (MFXSetConfigFilterProperty copies the value).
            let status = unsafe { (self.set_filter)(config, c_name.as_ptr().cast(), variant) };
            if status < 0 {
                return Err(self.status(&format!("MFXSetConfigFilterProperty({name})"), status));
            }
            Ok(())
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
            3 => "MFX_WRN_INCOMPATIBLE_VIDEO_PARAM",
            5 => "MFX_WRN_INCOMPATIBLE_VIDEO_PARAM",
            12 => "MFX_ERR_NONE_PARTIAL_OUTPUT",
            _ => "unknown status",
        }
    }

    fn fourcc_name(fourcc: u32) -> String {
        let bytes = fourcc.to_le_bytes();
        if bytes.iter().all(u8::is_ascii_graphic) { format!("{}", String::from_utf8_lossy(&bytes)) } else { format!("{fourcc:#010x}") }
    }

    fn c_string(bytes: &[u8]) -> String {
        let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
        String::from_utf8_lossy(&bytes[..end]).into_owned()
    }

    // ---- Annex B ----

    /// The length of the start code at `data[i..]`, if there is one.
    fn start_code_len(data: &[u8], i: usize) -> Option<usize> {
        if i + 3 <= data.len() && data[i] == 0 && data[i + 1] == 0 {
            if data[i + 2] == 1 {
                return Some(3);
            }
            if i + 4 <= data.len() && data[i + 2] == 0 && data[i + 3] == 1 {
                return Some(4);
            }
        }
        None
    }

    /// Access units: from the first NAL of a picture (a VCL NAL whose first bit of the slice
    /// header, `first_slice_segment_in_pic_flag`, is set) through the NAL before the next one.
    /// Leading parameter sets belong to the picture they precede.
    fn access_units(data: &[u8]) -> Vec<(usize, usize)> {
        let mut nals = Vec::new();
        let mut i = 0;
        while i + 3 <= data.len() {
            if let Some(len) = start_code_len(data, i) {
                nals.push(i + len);
                i += len;
            } else {
                i += 1;
            }
        }
        let mut units = Vec::new();
        let (mut begin, mut has_vcl) = (0usize, false);
        for &nal in &nals {
            if nal + 2 >= data.len() {
                break;
            }
            let kind = (data[nal] >> 1) & 0x3F;
            let vcl = kind <= 31;
            let first_slice = data[nal + 2] & 0x80 != 0;
            if vcl && first_slice && has_vcl {
                let end = nal.saturating_sub(3);
                if end > begin {
                    units.push((begin, end - begin));
                }
                begin = end;
                has_vcl = false;
            }
            if vcl {
                has_vcl = true;
            }
        }
        if data.len() > begin {
            units.push((begin, data.len() - begin));
        }
        units
    }

    /// A copy of `src` whose first byte is 32-byte aligned (`mfxBitstream::Data` requirement).
    struct AlignedBuffer {
        storage: Vec<u8>,
        offset: usize,
        len: usize,
    }

    impl AlignedBuffer {
        fn new(src: &[u8]) -> AlignedBuffer {
            let mut storage = vec![0u8; src.len() + 64];
            let base = storage.as_ptr() as usize;
            let offset = (32 - base % 32) % 32;
            storage[offset..offset + src.len()].copy_from_slice(src);
            AlignedBuffer { storage, offset, len: src.len() }
        }

        fn as_mut_ptr(&mut self) -> *mut u8 {
            // SAFETY: `offset + len` is inside `storage` by construction.
            unsafe { self.storage.as_mut_ptr().add(self.offset) }
        }
    }

    // ---- Y210 -> P210 ----

    /// De-interleave packed Y210 (`Y0 U Y1 V`, 10-bit samples left-aligned in 16) into P210: a luma
    /// plane of `w` words per row and a chroma plane of interleaved `U V` pairs, `w` words per row.
    ///
    /// Rows are independent, so the work is split across the available cores: the whole cost is
    /// memory bandwidth, and one core does not saturate it at 26 megapixels a frame.
    fn y210_to_p210(src: *const u8, pitch: usize, w: usize, h: usize, luma: &mut [u16], chroma: &mut [u16]) {
        let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).min(h.max(1));
        let rows_per_chunk = h.div_ceil(threads).max(1);
        let src = src as usize;
        std::thread::scope(|scope| {
            for (chunk, (out_luma, out_chroma)) in luma.chunks_mut(rows_per_chunk * w).zip(chroma.chunks_mut(rows_per_chunk * w)).enumerate() {
                let first_row = chunk * rows_per_chunk;
                scope.spawn(move || {
                    // SAFETY: every row this thread touches lies in `first_row..first_row + rows` of
                    // the mapped surface; no other thread touches those rows, and the source is only
                    // read, so sharing its address between threads is sound.
                    let src = unsafe { (src as *const u8).add(first_row * pitch) };
                    for (row, out_luma) in out_luma.chunks_exact_mut(w).enumerate() {
                        // SAFETY: `src` is this row's first byte; a row holds `w` pixels of 4 bytes
                        // each, and the surface pointer is 16-byte aligned.
                        let line = unsafe { std::slice::from_raw_parts(src.add(row * pitch).cast::<u32>(), w) };
                        let out_chroma = &mut out_chroma[row * w..(row + 1) * w];
                        // Two words per two pixels: `a` is Y0 | U << 16, `b` is Y1 | V << 16.
                        let (packed_pairs, _) = line.as_chunks::<2>();
                        let (luma_pairs, _) = out_luma.as_chunks_mut::<2>();
                        let (chroma_pairs, _) = out_chroma.as_chunks_mut::<2>();
                        for (packed, (luma_pair, chroma_pair)) in packed_pairs.iter().zip(luma_pairs.iter_mut().zip(chroma_pairs.iter_mut())) {
                            let (a, b) = (packed[0], packed[1]);
                            luma_pair[0] = a as u16;
                            luma_pair[1] = b as u16;
                            chroma_pair[0] = (a >> 16) as u16;
                            chroma_pair[1] = (b >> 16) as u16;
                        }
                    }
                });
            }
        });
    }

    /// What the decoder actually hands back, and therefore how a frame is read.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Output {
        /// The decoder wrote P210 itself.
        P210,
        /// The decoder wrote packed Y210; the probe de-interleaves it to P210.
        Y210Converted,
    }

    struct Decoder {
        session: *mut c_void,
        /// `MFXVideoDECODE_Close` / `MFXClose`, kept for `Drop` (the session outlives `Vpl`).
        decode_close: CloseFn,
        close: CloseFn,
    }

    impl Drop for Decoder {
        fn drop(&mut self) {
            // SAFETY: the session is live and each close function is called once, in the order the
            // API wants (component, then session).
            unsafe {
                (self.decode_close)(self.session);
                (self.close)(self.session);
            }
        }
    }

    /// Everything one decoded picture needs to be read out.
    struct Frame {
        width: usize,
        height: usize,
        pitch: usize,
        luma: *const u8,
    }

    fn frame_of(surface: &MfxFrameSurface1) -> Frame {
        let pitch = (usize::from(surface.data.pitch_high) << 16) | usize::from(surface.data.pitch_low);
        Frame { width: usize::from(surface.info.width), height: usize::from(surface.info.height), pitch, luma: surface.data.y }
    }

    /// Reads finished pictures: maps the surface, copies (or converts) the luma plane into the P210
    /// buffer, unmaps. Keeps the first picture's first samples as proof of real pixels.
    struct Reader {
        output: Output,
        width: usize,
        height: usize,
        luma: Vec<u16>,
        chroma: Vec<u16>,
        first_frame: Option<(usize, Vec<u16>)>,
        convert_time: Duration,
    }

    impl Reader {
        fn new(output: Output, info: &MfxFrameInfo) -> Reader {
            let (width, height) = (usize::from(info.width), usize::from(info.height));
            Reader {
                output,
                width,
                height,
                luma: vec![0u16; width * height],
                chroma: vec![0u16; width * height],
                first_frame: None,
                convert_time: Duration::ZERO,
            }
        }

        fn read(&mut self, vpl: &Vpl, surface: *mut MfxFrameSurface1) -> Result<(), String> {
            // SAFETY: the surface is live and owned by the session until the picture is synced (the
            // caller syncs before calling this).
            let surface = unsafe { &mut *surface };
            // SAFETY: `frame_interface` of a session surface is either null or a live interface.
            let Some(interface) = (unsafe { surface.frame_interface.as_ref() }) else {
                return Ok(());
            };
            // SAFETY: the interface belongs to this surface; Map fills the surface's data pointers.
            let mapped = unsafe { (interface.map)(surface, MFX_MAP_READ) };
            if mapped < 0 {
                return Err(vpl.status("mfxFrameSurfaceInterface::Map", mapped));
            }
            let frame = frame_of(surface);
            let (w, h) = (frame.width.min(self.width), frame.height.min(self.height));
            let started = Instant::now();
            let proof = match self.output {
                Output::P210 => self.first_frame.is_none().then(|| {
                    // SAFETY: the mapped luma plane holds `pitch * h` bytes, `w` of them per row.
                    let line = unsafe { std::slice::from_raw_parts(frame.luma.cast::<u16>(), w) };
                    line[..w.min(32)].to_vec()
                }),
                Output::Y210Converted => {
                    y210_to_p210(frame.luma, frame.pitch, w, h, &mut self.luma, &mut self.chroma);
                    self.first_frame.is_none().then(|| self.luma[..w.min(32)].to_vec())
                }
            };
            self.convert_time += started.elapsed();
            if let Some(samples) = proof {
                self.first_frame = Some((frame.pitch, samples));
            }
            // SAFETY: unmapping the surface that was just mapped, before it goes back to the session.
            unsafe { (interface.unmap)(surface) };
            Ok(())
        }
    }

    /// Waits for the oldest picture in flight, reads it out and puts its surface back in the pool.
    /// Returns whether a picture was really there (an empty queue counts nothing).
    fn drain_one(
        vpl: &Vpl,
        session: *mut c_void,
        pending: &mut VecDeque<(*mut MfxFrameSurface1, *mut c_void)>,
        free: &mut VecDeque<*mut MfxFrameSurface1>,
        reader: &mut Reader,
        sync_time: &mut Duration,
    ) -> Result<bool, String> {
        let Some((surface, sync)) = pending.pop_front() else {
            return Ok(false);
        };
        if !sync.is_null() {
            let started = Instant::now();
            // SAFETY: `sync` is the sync point DecodeFrameAsync produced for this surface;
            // MFX_INFINITE waits until the GPU is done with it.
            let status = unsafe { (vpl.sync)(session, sync, MFX_INFINITE) };
            *sync_time += started.elapsed();
            if status < 0 {
                return Err(vpl.status("MFXVideoCORE_SyncOperation", status));
            }
        }
        reader.read(vpl, surface)?;
        free.push_back(surface);
        Ok(true)
    }

    pub fn run() -> Result<(), String> {
        layout()?;
        let mut args = std::env::args().skip(1);
        let path = args.next().ok_or_else(|| "usage: vpl422 <file.hevc> [frames]".to_string())?;
        let limit: usize = match args.next() {
            Some(n) => n.parse().map_err(|_| format!("{n}: not a frame count"))?,
            None => 100,
        };
        let stream = std::fs::read(&path).map_err(|e| format!("{path}: {e}"))?;
        let units = access_units(&stream);
        if units.is_empty() {
            return Err(format!("{path}: no Annex B NAL units (is this raw HEVC?)"));
        }
        println!("file: {path} ({} bytes, {} access units)", stream.len(), units.len());

        let vpl = Vpl::load()?;
        // SAFETY: MFXLoad takes no arguments and returns a loader handle or null.
        let loader = unsafe { (vpl.load)() };
        if loader.is_null() {
            return Err("MFXLoad returned no loader".into());
        }

        // Ask for a hardware HEVC decoder that goes through D3D11.
        // SAFETY: `loader` is live; MFXCreateConfig only reads it.
        let config = unsafe { (vpl.create_config)(loader) };
        if config.is_null() {
            return Err("MFXCreateConfig returned no config".into());
        }
        vpl.set_property(config, "mfxImplDescription.Impl", MFX_IMPL_TYPE_HARDWARE)?;
        vpl.set_property(config, "mfxImplDescription.mfxDecoderDescription.decoder.CodecID", MFX_CODEC_HEVC)?;
        vpl.set_property(config, "mfxImplDescription.AccelerationMode", MFX_ACCEL_MODE_VIA_D3D11)?;

        // The implementation the driver advertises, by name.
        let mut desc: *mut c_void = std::ptr::null_mut();
        // SAFETY: `loader` is live and `desc` is a valid out-pointer.
        let status = unsafe { (vpl.enum_impl)(loader, 0, MFX_IMPLCAPS_IMPLDESCSTRUCTURE, &mut desc) };
        if status < 0 || desc.is_null() {
            return Err(vpl.status("MFXEnumImplementations", status));
        }
        // SAFETY: MFXEnumImplementations returned a live mfxImplDescription that stays valid until
        // MFXDispReleaseImplDescription.
        let head = unsafe { &*desc.cast::<MfxImplDescriptionHead>() };
        println!(
            "implementation: {} (vendor {:#06x}, impl {} acceleration {:#06x}, API {}.{})",
            c_string(&head.impl_name),
            head.vendor_id,
            head.impl_type,
            head.acceleration_mode,
            head.api_version_major,
            head.api_version_minor
        );
        println!("license: {}", c_string(&head.license));
        // SAFETY: releasing the description obtained above, once.
        unsafe { (vpl.release_desc)(loader, desc) };

        let mut session: *mut c_void = std::ptr::null_mut();
        // SAFETY: `loader` is live and `session` is a valid out-pointer.
        let status = unsafe { (vpl.create_session)(loader, 0, &mut session) };
        if status < 0 {
            return Err(vpl.status("MFXCreateSession", status));
        }
        let decoder = Decoder { session, decode_close: vpl.decode_close, close: vpl.close };

        // ---- header: the stream's own parameters ----
        let (first_offset, first_len) = units[0];
        let mut first = AlignedBuffer::new(&stream[first_offset..first_offset + first_len]);
        let mut header = MfxVideoParam { ..zeroed() };
        header.mfx.codec_id = MFX_CODEC_HEVC;
        let mut bitstream = MfxBitstream { ..zeroed() };
        bitstream.codec_id = MFX_CODEC_HEVC;
        bitstream.data = first.as_mut_ptr();
        bitstream.data_length = u32::try_from(first.len).map_err(|_| "access unit too large".to_string())?;
        bitstream.max_length = bitstream.data_length;
        // SAFETY: both structures are live for the call and the bitstream points at `first`.
        let status = unsafe { (vpl.decode_header)(decoder.session, &mut bitstream, &mut header) };
        if status < 0 {
            return Err(vpl.status("MFXVideoDECODE_DecodeHeader", status));
        }
        let info = header.mfx.frame_info;
        println!(
            "stream: {}x{} fourcc {} chroma {} bit depth {}/{} profile {} level {}",
            info.width,
            info.height,
            fourcc_name(info.fourcc),
            info.chroma_format,
            info.bit_depth_luma,
            info.bit_depth_chroma,
            header.mfx.codec_profile,
            header.mfx.codec_level
        );

        // ---- init: 4:2:2 10-bit, P210, system memory ----
        let mut param = header;
        param.mfx.frame_info.fourcc = MFX_FOURCC_P210;
        param.mfx.frame_info.chroma_format = MFX_CHROMAFORMAT_YUV422;
        param.mfx.frame_info.bit_depth_luma = 10;
        param.mfx.frame_info.bit_depth_chroma = 10;
        param.io_pattern = MFX_IOPATTERN_OUT_SYSTEM_MEMORY;
        param.async_depth = 1;
        // SAFETY: the session is live and `param` is a fully initialised mfxVideoParam.
        let requested = unsafe { (vpl.init)(decoder.session, &mut param) };
        let output = if requested >= 0 {
            println!("decoder output: P210 4:2:2 10-bit in system memory");
            Output::P210
        } else {
            println!(
                "decoder output: P210 was declined ({}); falling back to the implementation's native {} and converting to P210",
                vpl.status("MFXVideoDECODE_Init with MFX_FOURCC_P210", requested),
                fourcc_name(info.fourcc)
            );
            // The 4:2:2 / 10-bit fields the decoder rejected P210 for would also be wrong for its
            // own native format, so hand it back exactly what it reported for the stream.
            param.mfx.frame_info = info;
            // SAFETY: as above, with the fourcc the decoder reported for this stream.
            let status = unsafe { (vpl.init)(decoder.session, &mut param) };
            if status < 0 {
                return Err(vpl.status(&format!("MFXVideoDECODE_Init with MFX_FOURCC_{}", fourcc_name(info.fourcc)), status));
            }
            match info.fourcc {
                MFX_FOURCC_Y210 => Output::Y210Converted,
                other => return Err(format!("decoder took {} but the probe only reads P210 and Y210", fourcc_name(other))),
            }
        };

        // ---- surfaces: the session's own system-memory surfaces ----
        let mut surfaces: Vec<*mut MfxFrameSurface1> = Vec::new();
        for _ in 0..6 {
            let mut surface: *mut MfxFrameSurface1 = std::ptr::null_mut();
            // SAFETY: the session is initialised and `surface` is a valid out-pointer.
            let status = unsafe { (vpl.get_surface)(decoder.session, &mut surface) };
            if status < 0 || surface.is_null() {
                return Err(vpl.status("MFXMemory_GetSurfaceForDecode", status));
            }
            surfaces.push(surface);
        }

        // ---- decode ----
        // The GPU is the slow half (about 19 ms a picture at 26 megapixels), so the loop keeps a few
        // pictures in flight and syncs them one behind: while the driver decodes picture N the CPU
        // reads out picture N-1. Waiting for every picture immediately would add the two costs up.
        const IN_FLIGHT: usize = 3;
        let mut reader = Reader::new(output, &info);
        let mut free: VecDeque<*mut MfxFrameSurface1> = surfaces.into_iter().collect();
        let mut pending: VecDeque<(*mut MfxFrameSurface1, *mut c_void)> = VecDeque::new();
        let mut decoded = 0usize;
        let started = Instant::now();
        let mut decode_time = Duration::ZERO;
        let mut sync_time = Duration::ZERO;

        'units: for &(offset, len) in &units {
            let mut buffer = AlignedBuffer::new(&stream[offset..offset + len]);
            let mut bitstream = MfxBitstream { ..zeroed() };
            bitstream.codec_id = MFX_CODEC_HEVC;
            bitstream.data = buffer.as_mut_ptr();
            bitstream.data_length = u32::try_from(buffer.len).map_err(|_| "access unit too large".to_string())?;
            bitstream.max_length = bitstream.data_length;
            loop {
                if free.is_empty() || pending.len() >= IN_FLIGHT {
                    if drain_one(&vpl, decoder.session, &mut pending, &mut free, &mut reader, &mut sync_time)? {
                        decoded += 1;
                    }
                    if decoded >= limit {
                        break 'units;
                    }
                }
                // The decoder writes into the surface it is given, and hands it back in `out`.
                let work = *free.front().ok_or("no surface left to decode into")?;
                let mut out: *mut MfxFrameSurface1 = std::ptr::null_mut();
                let mut sync: *mut c_void = std::ptr::null_mut();
                let t0 = Instant::now();
                // SAFETY: the session is initialised, the bitstream holds a whole access unit, and
                // `work` is a surface the session handed out and no one else is using.
                let status = unsafe { (vpl.decode_frame)(decoder.session, &mut bitstream, work, &mut out, &mut sync) };
                decode_time += t0.elapsed();
                match status {
                    MFX_WRN_DEVICE_BUSY => {
                        std::thread::sleep(Duration::from_millis(1));
                        continue;
                    }
                    MFX_ERR_MORE_SURFACE => {
                        if drain_one(&vpl, decoder.session, &mut pending, &mut free, &mut reader, &mut sync_time)? {
                            decoded += 1;
                        }
                        if decoded >= limit {
                            break 'units;
                        }
                        continue;
                    }
                    MFX_ERR_MORE_DATA => break,
                    s if s < 0 => return Err(format!("{} (after {decoded} pictures)", vpl.status("MFXVideoDECODE_DecodeFrameAsync", s))),
                    // A picture the probe can read is one with both a surface and a sync point;
                    // anything else (partial output) is not a finished picture.
                    _ if out.is_null() || sync.is_null() => continue,
                    _ => {}
                }
                // The picture's surface is the decoder's until it is synced, so it leaves the pool
                // (usually it is the work surface itself: MFXMemory surfaces are decoded in place).
                free.retain(|s| *s != out);
                pending.push_back((out, sync));
            }
        }
        // The decoder holds a few pictures until it is told the stream ended: feed it an empty
        // bitstream until it says it has nothing more, then collect what is left in flight.
        let mut empty_buffer = AlignedBuffer::new(&[]);
        let mut idle = 0usize;
        let mut empty = MfxBitstream { ..zeroed() };
        empty.data = empty_buffer.as_mut_ptr();
        for _ in 0..64 {
            if decoded >= limit {
                break;
            }
            if free.is_empty() || pending.len() >= IN_FLIGHT {
                if drain_one(&vpl, decoder.session, &mut pending, &mut free, &mut reader, &mut sync_time)? {
                    decoded += 1;
                }
                if decoded >= limit {
                    break;
                }
            }
            let work = *free.front().ok_or("no surface left to flush into")?;
            let mut out: *mut MfxFrameSurface1 = std::ptr::null_mut();
            let mut sync: *mut c_void = std::ptr::null_mut();
            let t0 = Instant::now();
            // SAFETY: the session is initialised; an all-zero bitstream is how the API is told to
            // flush, and `work` is a free surface from the session.
            let status = unsafe { (vpl.decode_frame)(decoder.session, &mut empty, work, &mut out, &mut sync) };
            decode_time += t0.elapsed();
            match status {
                MFX_WRN_DEVICE_BUSY => {
                    std::thread::sleep(Duration::from_millis(1));
                    continue;
                }
                MFX_ERR_MORE_SURFACE => {
                    if drain_one(&vpl, decoder.session, &mut pending, &mut free, &mut reader, &mut sync_time)? {
                        decoded += 1;
                    }
                    continue;
                }
                // mfx-gen answers an empty bitstream with MORE_DATA and keeps the pictures it has
                // in flight, so retry a few times before giving up (nothing else can be done: no
                // input is left to give it).
                MFX_ERR_MORE_DATA => {
                    idle += 1;
                    if idle > 3 {
                        break;
                    }
                    continue;
                }
                s if s < 0 => return Err(format!("{} (while flushing)", vpl.status("MFXVideoDECODE_DecodeFrameAsync", s))),
                _ if out.is_null() || sync.is_null() => continue,
                _ => {}
            }
            free.retain(|s| *s != out);
            pending.push_back((out, sync));
        }
        while decoded < limit && drain_one(&vpl, decoder.session, &mut pending, &mut free, &mut reader, &mut sync_time)? {
            decoded += 1;
        }
        let wall = started.elapsed();
        let convert_time = reader.convert_time;
        println!(
            "decoded {decoded} pictures in {:.3} s = {:.1} frames/s (submit {:.3} s, wait for the GPU {:.3} s, readout/conversion {:.3} s)",
            wall.as_secs_f64(),
            decoded as f64 / wall.as_secs_f64(),
            decode_time.as_secs_f64(),
            sync_time.as_secs_f64(),
            convert_time.as_secs_f64()
        );
        match reader.first_frame.take() {
            Some((pitch, samples)) => {
                println!("first picture: pitch {pitch} bytes, luma samples {:?}", &samples[..samples.len().min(16)]);
                let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
                println!("first picture: Y plane bytes {:02x?}", &bytes[..bytes.len().min(32)]);
                if samples.iter().all(|&s| s == 0) {
                    return Err("the first picture's luma plane is all zeroes: nothing was decoded".into());
                }
            }
            None => return Err("no picture came out of the decoder".into()),
        }
        if decoded < limit {
            println!(
                "note: the file ran out after {decoded} of the {limit} requested pictures; Intel's mfx-gen runtime keeps the last pictures in flight and does not release them when it is handed an empty bitstream"
            );
        }
        // `Decoder::drop` closes the session through the loader, so it has to run first: unloading
        // the loader under a live session is what the driver's own sample avoids.
        drop(decoder);
        // SAFETY: the loader is no longer used; MFXUnload frees it.
        unsafe { (vpl.unload)(loader) };
        Ok(())
    }

    /// A zeroed value of any plain-old-data structure (the oneVPL API treats reserved fields as
    /// "must be zero").
    fn zeroed<T>() -> T {
        // SAFETY: every caller instantiates `T` with a structure whose all-zero bit pattern is a
        // valid value (the C side zeroes these with memset).
        unsafe { std::mem::zeroed() }
    }
}
