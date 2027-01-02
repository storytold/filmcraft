//! libva itself (Linux): `libva.so.2` and `libva-drm.so.2` are loaded at run time (a system without
//! them simply has no hardware decoder), a display is opened on a DRM render node, and a [`Session`]
//! (decode configuration, context and surfaces for one stream) decodes pictures and reads them back
//! as NV12 images.
//!
//! A decoded surface can also be handed over as DMABUF (`vaExportSurfaceHandle`, DRM PRIME 2) with
//! [`Display::export_surface`]: the plane layout and the objects' file descriptors, for a compositor
//! that imports them as a texture (no readback). The import itself is not here yet: wgpu's safe API
//! has no external-memory import, so it needs raw Vulkan (`wgpu-hal`) plus the same-GPU rule and a
//! fallback to the readback.
//!
//! FFI module (docs/adr/0001-platform-ffi.md): every `unsafe` block has a `// SAFETY:` comment, the
//! public API is safe, and the one callback into Rust (libva's error messages) runs under
//! `catch_unwind`.

use std::ffi::{CStr, c_char, c_int, c_uint, c_void};
use std::fs::{File, OpenOptions};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use filmcraft_frame::VideoFrame;
use libloading::Library;

use super::Accel;
use super::ffi::{self, VAConfigAttrib, VAImage, VAImageFormat, VASurfaceID};
use crate::biplanar::{self, Biplanar, Geometry};

/// The libva entry points (the libraries stay loaded for the life of the process).
struct Api {
    _va: Library,
    _drm: Library,
    initialize: ffi::vaInitialize,
    terminate: ffi::vaTerminate,
    error_str: ffi::vaErrorStr,
    vendor_string: ffi::vaQueryVendorString,
    set_info_callback: ffi::vaSetInfoCallback,
    set_error_callback: ffi::vaSetErrorCallback,
    get_config_attributes: ffi::vaGetConfigAttributes,
    create_config: ffi::vaCreateConfig,
    destroy_config: ffi::vaDestroyConfig,
    create_surfaces: ffi::vaCreateSurfaces,
    destroy_surfaces: ffi::vaDestroySurfaces,
    create_context: ffi::vaCreateContext,
    destroy_context: ffi::vaDestroyContext,
    create_buffer: ffi::vaCreateBuffer,
    destroy_buffer: ffi::vaDestroyBuffer,
    begin_picture: ffi::vaBeginPicture,
    render_picture: ffi::vaRenderPicture,
    end_picture: ffi::vaEndPicture,
    sync_surface: ffi::vaSyncSurface,
    /// Waits for a coded buffer; optional (older libva).
    sync_buffer: Option<ffi::vaSyncBuffer>,
    create_image: ffi::vaCreateImage,
    destroy_image: ffi::vaDestroyImage,
    get_image: ffi::vaGetImage,
    /// Maps a surface's own memory as an image (no copy into a second image); optional.
    derive_image: Option<ffi::vaDeriveImage>,
    put_image: ffi::vaPutImage,
    map_buffer: ffi::vaMapBuffer,
    unmap_buffer: ffi::vaUnmapBuffer,
    get_display_drm: ffi::vaGetDisplayDRM,
    /// DMABUF export; None on a libva older than 2.1 (the readback stays the only path there).
    export_surface_handle: Option<ffi::vaExportSurfaceHandle>,
}

static API: OnceLock<Result<Api, String>> = OnceLock::new();

fn api() -> Result<&'static Api, String> {
    API.get_or_init(load).as_ref().map_err(Clone::clone)
}

fn load() -> Result<Api, String> {
    // SAFETY: loading libva runs its library initialisers, which only set up libva's own state;
    // it is the system's VA-API runtime, loaded the way every VA-API client loads it.
    let va = unsafe { Library::new("libva.so.2") }.map_err(|e| format!("libva.so.2: {e}"))?;
    // SAFETY: as above, for libva's DRM display library.
    let drm = unsafe { Library::new("libva-drm.so.2") }.map_err(|e| format!("libva-drm.so.2: {e}"))?;
    macro_rules! sym {
        ($lib:expr, $name:ident) => {{
            // SAFETY: `ffi::$name` is the C signature of the libva function of that name,
            // transcribed from va.h and checked against it (abi_tests.rs). The pointer is copied
            // out; the library it points into is kept loaded in `Api` for the life of the process.
            let s = unsafe { $lib.get::<ffi::$name>(concat!(stringify!($name), "\0").as_bytes()) };
            *s.map_err(|e| format!("{}: {e}", stringify!($name)))?
        }};
    }
    // A symbol an older libva may not have: absent is not an error (the caller declines).
    macro_rules! sym_opt {
        ($lib:expr, $name:ident) => {{
            // SAFETY: as `sym!`, but the pointer is kept only when the symbol resolves.
            let s = unsafe { $lib.get::<ffi::$name>(concat!(stringify!($name), "\0").as_bytes()) };
            s.ok().map(|s| *s)
        }};
    }
    Ok(Api {
        initialize: sym!(va, vaInitialize),
        terminate: sym!(va, vaTerminate),
        error_str: sym!(va, vaErrorStr),
        vendor_string: sym!(va, vaQueryVendorString),
        set_info_callback: sym!(va, vaSetInfoCallback),
        set_error_callback: sym!(va, vaSetErrorCallback),
        get_config_attributes: sym!(va, vaGetConfigAttributes),
        create_config: sym!(va, vaCreateConfig),
        destroy_config: sym!(va, vaDestroyConfig),
        create_surfaces: sym!(va, vaCreateSurfaces),
        destroy_surfaces: sym!(va, vaDestroySurfaces),
        create_context: sym!(va, vaCreateContext),
        destroy_context: sym!(va, vaDestroyContext),
        create_buffer: sym!(va, vaCreateBuffer),
        destroy_buffer: sym!(va, vaDestroyBuffer),
        begin_picture: sym!(va, vaBeginPicture),
        render_picture: sym!(va, vaRenderPicture),
        end_picture: sym!(va, vaEndPicture),
        sync_surface: sym!(va, vaSyncSurface),
        sync_buffer: sym_opt!(va, vaSyncBuffer),
        create_image: sym!(va, vaCreateImage),
        destroy_image: sym!(va, vaDestroyImage),
        get_image: sym!(va, vaGetImage),
        derive_image: sym_opt!(va, vaDeriveImage),
        put_image: sym!(va, vaPutImage),
        map_buffer: sym!(va, vaMapBuffer),
        unmap_buffer: sym!(va, vaUnmapBuffer),
        get_display_drm: sym!(drm, vaGetDisplayDRM),
        export_surface_handle: sym_opt!(va, vaExportSurfaceHandle),
        _va: va,
        _drm: drm,
    })
}

/// libva's error messages, into our log (instead of stderr).
extern "C" fn on_error(_user: *mut c_void, message: *const c_char) {
    let _ = std::panic::catch_unwind(|| {
        if message.is_null() {
            return;
        }
        // SAFETY: libva passes a NUL-terminated message that is valid for the duration of the call.
        let text = unsafe { CStr::from_ptr(message) }.to_string_lossy();
        log::warn!("libva: {}", text.trim_end());
    });
}

/// An initialised VA display on a DRM render node.
pub struct Display {
    api: &'static Api,
    dpy: ffi::VADisplay,
    vendor: String,
    /// The render node number (`/dev/dri/renderD<node>`).
    node: u32,
    /// The render node; open for as long as the display uses it.
    _device: File,
}

// SAFETY: a VA display is not tied to the thread that opened it.
unsafe impl Send for Display {}
// SAFETY: libva's functions are thread-safe and so must its drivers' be (va.h, "Multithreading
// Guide"): one display may be used from several threads at once, as long as each VA object
// (context, surfaces, buffers, images) is used by one thread at a time. Every `Session` on a
// shared display has its own configuration, context, surfaces and image, used only through that
// session (`&mut` or `&` of one owner); the display itself is only read (`api`, `dpy`, `vendor`).
unsafe impl Sync for Display {}

/// The display every [`Session`] decodes on. Opening a display takes a few milliseconds with
/// Intel's and Mesa's drivers but 0.2-0.3 s with NVIDIA's (a CUDA context each, about 100 MB of
/// video memory), and terminating one 60-70 ms, on the thread that creates or drops the decoder: a
/// frame worker at every clip on the timeline, the UI thread when media is removed. So one display
/// is opened (by [`probe`] at startup) and kept for the life of the process, like the libraries,
/// and sessions only make and destroy their own configuration, context and surfaces.
static SHARED: Mutex<Option<Arc<Display>>> = Mutex::new(None);
/// Displays opened so far (diagnostics and tests).
static OPENED: AtomicUsize = AtomicUsize::new(0);

/// The number of VA displays this process has opened (one, unless the shared one stopped working).
pub fn displays_opened() -> usize {
    OPENED.load(Ordering::Relaxed)
}

/// The shared display, opened on first use (after [`crate::driver_order`]'s order).
fn shared() -> Result<Arc<Display>, String> {
    let _ = crate::driver_order::ready();
    open_shared()
}

/// [`shared`] without waiting for the driver order: only for that order itself.
fn open_shared() -> Result<Arc<Display>, String> {
    let mut shared = SHARED.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(d) = shared.as_ref() {
        return Ok(d.clone());
    }
    let d = Arc::new(Display::open()?);
    *shared = Some(d.clone());
    Ok(d)
}

/// Share `new` from now on instead of `old` (if `old` is still the shared one). Sessions on `old`
/// keep it until they end.
fn replace_shared(old: &Arc<Display>, new: Arc<Display>) {
    let mut shared = SHARED.lock().unwrap_or_else(PoisonError::into_inner);
    if shared.as_ref().is_none_or(|d| Arc::ptr_eq(d, old)) {
        *shared = Some(new);
    }
}

/// The shared display (see [`SHARED`]), opened on first use.
pub fn shared_display() -> Result<Arc<Display>, String> {
    shared()
}

/// Every DRM render node with a working VA-API driver, the shared display first, opened once and
/// kept for the life of the process. Encoding tries them in order ([`EncSession::new`]): the
/// first GPU may decode everything yet encode no HEVC, while a second GPU encodes it fine.
pub fn all_displays() -> &'static [Arc<Display>] {
    static ALL: OnceLock<Vec<Arc<Display>>> = OnceLock::new();
    ALL.get_or_init(|| {
        let mut out = Vec::new();
        let mut skip = None;
        if let Ok(d) = shared() {
            skip = Some(d.node);
            out.push(d);
        }
        for n in 128..144 {
            if Some(n) == skip {
                continue;
            }
            if let Ok(d) = Display::open_node(n) {
                out.push(Arc::new(d));
            }
        }
        out
    })
}

impl Display {
    /// The first DRM render node with a working VA-API driver.
    pub fn open() -> Result<Self, String> {
        let mut why = "no DRM render node (/dev/dri/renderD*)".to_string();
        for n in 128..144 {
            match Self::open_node(n) {
                Ok(d) => return Ok(d),
                Err(e) => why = e,
            }
        }
        Err(why)
    }

    /// A display on one DRM render node (`/dev/dri/renderD{node}`), or why it has no working
    /// VA-API driver. Encoding tries the nodes one by one ([`all_displays`]): a machine whose
    /// first GPU cannot encode a profile may have a second that can.
    pub fn open_node(node: u32) -> Result<Self, String> {
        let api = api()?;
        let path = format!("/dev/dri/renderD{node}");
        let file = OpenOptions::new().read(true).write(true).open(&path).map_err(|e| format!("{path}: {e}"))?;
        Self::init(api, file, node).map_err(|e| format!("{path}: {e}"))
    }

    /// The render node this display is on.
    pub fn node(&self) -> u32 {
        self.node
    }

    fn init(api: &'static Api, device: File, node: u32) -> Result<Self, String> {
        // SAFETY: the descriptor is an open render node, kept open by `device` (moved into the
        // returned display) for as long as the display exists.
        let dpy = unsafe { (api.get_display_drm)(device.as_raw_fd()) };
        if dpy.is_null() {
            return Err("vaGetDisplayDRM failed".into());
        }
        // From here on `Drop` terminates the display.
        let mut d = Self { api, dpy, vendor: String::new(), node, _device: device };
        // SAFETY: `dpy` is a display from vaGetDisplayDRM; a null info callback turns libva's info
        // messages off, and `on_error` matches `VAMessageCallback` and never unwinds.
        unsafe {
            (api.set_info_callback)(dpy, None, std::ptr::null_mut());
            (api.set_error_callback)(dpy, Some(on_error), std::ptr::null_mut());
        }
        let (mut major, mut minor): (c_int, c_int) = (0, 0);
        // SAFETY: `dpy` is valid; the version outputs point to live locals.
        let st = unsafe { (api.initialize)(dpy, &mut major, &mut minor) };
        d.check(st, "vaInitialize")?;
        OPENED.fetch_add(1, Ordering::Relaxed);
        // SAFETY: `dpy` is an initialised display; the vendor string is NUL-terminated and owned by
        // the driver for the life of the display (copied out here).
        let vendor = unsafe { (api.vendor_string)(dpy) };
        if !vendor.is_null() {
            // SAFETY: non-null, NUL-terminated (see above).
            d.vendor = unsafe { CStr::from_ptr(vendor) }.to_string_lossy().into_owned();
        }
        Ok(d)
    }

    /// The driver's description ("Intel iHD driver …").
    pub fn vendor(&self) -> &str {
        &self.vendor
    }

    /// Make `count` decode surfaces of `rt_format` at `size` (no attributes). The caller destroys
    /// them with [`destroy_surfaces`](Self::destroy_surfaces) or hands them to a session.
    pub fn create_surfaces(&self, rt_format: c_uint, size: (u32, u32), count: usize) -> Result<Vec<VASurfaceID>, String> {
        let count_c = c_uint::try_from(count).map_err(|_| "too many surfaces")?;
        let mut surfaces = vec![ffi::VA_INVALID_SURFACE; count];
        // SAFETY: `surfaces` has room for `count` ids; `self.dpy` is an initialised display; no
        // attributes are passed (null, 0), so the driver picks the layout.
        let st = unsafe { (self.api.create_surfaces)(self.dpy, rt_format, size.0, size.1, surfaces.as_mut_ptr(), count_c, std::ptr::null_mut(), 0) };
        self.check(st, "vaCreateSurfaces")?;
        Ok(surfaces)
    }

    /// Destroy surfaces made by [`create_surfaces`](Self::create_surfaces).
    pub fn destroy_surfaces(&self, surfaces: &mut [VASurfaceID]) -> Result<(), String> {
        if surfaces.is_empty() {
            return Ok(());
        }
        let count = c_int::try_from(surfaces.len()).map_err(|_| "too many surfaces")?;
        // SAFETY: `surfaces` is a live slice of ids this display made, `count` its length.
        let st = unsafe { (self.api.destroy_surfaces)(self.dpy, surfaces.as_mut_ptr(), count) };
        self.check(st, "vaDestroySurfaces")?;
        surfaces.fill(ffi::VA_INVALID_SURFACE);
        Ok(())
    }

    /// Export `surface` as DMABUF (DRM PRIME 2, one layer per plane): the plane layout - format,
    /// object, offset, pitch - and the objects' file descriptors, which the caller owns and which
    /// are closed when the returned value drops. This is what a GPU importer
    /// (`VK_EXT_external_memory_dma_buf` + `VK_EXT_image_drm_format_modifier`) binds as a texture
    /// where the compositor works, instead of a readback. The surface is synchronised first
    /// (`vaSyncSurface`; the export itself does not wait), so the picture is complete when the
    /// importer reads it. `Err` when libva has no `vaExportSurfaceHandle`, the driver refuses the
    /// surface, or what it describes is inconsistent.
    pub fn export_surface(&self, surface: VASurfaceID) -> Result<SurfaceDmabuf, String> {
        let export = self.api.export_surface_handle.ok_or("libva has no vaExportSurfaceHandle (needs libva 2.1)")?;
        // SAFETY: `surface` is an id this display made; vaSyncSurface only waits for its work.
        let st = unsafe { (self.api.sync_surface)(self.dpy, surface) };
        self.check(st, "vaSyncSurface")?;
        // SAFETY: every field is a plain integer, an array of integers or (below) a file
        // descriptor libva fills in; an all-zero descriptor is "nothing exported" and is checked
        // before anything is read from it.
        let mut d: ffi::VADRMPRIMESurfaceDescriptor = unsafe { std::mem::zeroed() };
        // one layer per plane, read-only: the decoder wrote the surface, the importer only reads it
        let flags = ffi::VA_EXPORT_SURFACE_READ_ONLY | ffi::VA_EXPORT_SURFACE_SEPARATE_LAYERS;
        // SAFETY: `self.dpy` is an initialised display, `surface` an id this display made, and `d`
        // is a live descriptor libva fills in. The driver creates the file descriptors it lists and
        // hands them to the caller (va_drmcommon.h: the driver does not close them).
        let st = unsafe { export(self.dpy, surface, ffi::VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2, flags, &mut d) };
        self.check(st, "vaExportSurfaceHandle")?;
        // What the driver describes is input-derived: check the counts before they are used as
        // lengths, and every index before it indexes an object.
        let objects = (d.num_objects as usize).min(d.objects.len());
        let layers = (d.num_layers as usize).min(d.layers.len());
        // Own every descriptor the driver handed over before checking anything, so an error below
        // closes them all instead of leaking the ones not yet looked at.
        // SAFETY: libva hands each listed descriptor to the caller (it does not close it), so this
        // takes ownership: each is closed exactly once, when its `OwnedFd` is dropped.
        let fds: Vec<Option<OwnedFd>> = d.objects.iter().take(objects).map(|o| (o.fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(o.fd) })).collect();
        if objects == 0 {
            return Err("vaExportSurfaceHandle described no objects".into());
        }
        let mut out_objects = Vec::with_capacity(objects);
        for (o, fd) in d.objects.iter().zip(fds) {
            let fd = fd.ok_or("vaExportSurfaceHandle described an invalid file descriptor")?;
            out_objects.push(DmabufObject { fd, size: o.size, modifier: o.drm_format_modifier });
        }
        let mut planes = Vec::new();
        for l in d.layers.iter().take(layers) {
            let n = l.num_planes as usize;
            for (p, ((&object, &offset), &pitch)) in l.object_index.iter().zip(&l.offset).zip(&l.pitch).take(n).enumerate() {
                let object = object as usize;
                if object >= objects {
                    return Err(format!("vaExportSurfaceHandle described plane {p} in object {object} of {objects}"));
                }
                planes.push(DmabufPlane { format: l.drm_format, object, offset, pitch });
            }
        }
        if planes.is_empty() {
            return Err("vaExportSurfaceHandle described no planes".into());
        }
        Ok(SurfaceDmabuf { fourcc: d.fourcc, width: d.width, height: d.height, objects: out_objects, planes })
    }

    fn check(&self, st: ffi::VAStatus, what: &str) -> Result<(), String> {
        if st == ffi::VA_STATUS_SUCCESS {
            return Ok(());
        }
        // SAFETY: vaErrorStr takes any status and returns a static NUL-terminated string.
        let text = unsafe { (self.api.error_str)(st) };
        let text = if text.is_null() {
            String::new()
        } else {
            // SAFETY: non-null static NUL-terminated string (see above).
            unsafe { CStr::from_ptr(text) }.to_string_lossy().into_owned()
        };
        Err(format!("{what}: {text} ({st:#x})"))
    }
}

impl Drop for Display {
    fn drop(&mut self) {
        // SAFETY: `dpy` came from vaGetDisplayDRM and is terminated exactly once, here, after
        // every session object made on it was destroyed (`Session` drops its objects first).
        unsafe { (self.api.terminate)(self.dpy) };
    }
}

/// One stream's decoder: a VLD configuration of a profile, its surfaces and context, and the image
/// pictures are read back through.
pub struct Session {
    /// The shared display (see [`SHARED`]), or the one that replaced it.
    display: Arc<Display>,
    config: ffi::VAConfigID,
    context: ffi::VAContextID,
    surfaces: Vec<VASurfaceID>,
    image: Option<VAImage>,
    /// Whether to read pictures through `vaDeriveImage` (cleared the first time it fails).
    derive: bool,
    /// Coded size of the surfaces (luma samples).
    size: (u32, u32),
    geometry: Geometry,
}

/// The surface and image formats of 8-bit (NV12) or 10-bit (P010) 4:2:0 pictures:
/// (render-target format, image fourcc, bits per pixel of the image).
fn formats(bits: u32) -> Result<(c_uint, u32, u32), String> {
    match bits {
        8 => Ok((ffi::VA_RT_FORMAT_YUV420, ffi::VA_FOURCC_NV12, 12)),
        10 => Ok((ffi::VA_RT_FORMAT_YUV420_10, ffi::VA_FOURCC_P010, 24)),
        _ => Err(format!("{bits}-bit pictures are not decoded through VA-API")),
    }
}

/// Whether a [`Session::on`] failure may mean the shared display stopped working, so trying
/// again on a fresh display is worth opening one (see [`Session::new`]).
///
/// `on`'s failures are either plain messages of its own (no libva status: a bit depth it does
/// not decode, a profile that does not decode to the stream's format, a size or surface count)
/// or `Display::check` messages (`"<call>: <libva error> (<status>)"`). The plain ones and the
/// unsupported profile / entrypoint / rt-format / resolution statuses are properties of the
/// stream and the driver, which a fresh display would answer the same way, so they are not
/// retried: opening a display is the expensive part (see [`SHARED`]). A libva call failing on
/// the shared display with any other status may mean the display stopped working (a GPU
/// reset). This classifier only sees [`Session::on`] failures: a failure to open the shared
/// display returns from [`Session::new`] via `shared()?` before `on` is tried, so it never
/// reaches here.
fn fresh_display_may_help(error: &str) -> bool {
    if [
        ffi::VA_STATUS_ERROR_UNSUPPORTED_PROFILE,
        ffi::VA_STATUS_ERROR_UNSUPPORTED_ENTRYPOINT,
        ffi::VA_STATUS_ERROR_UNSUPPORTED_RT_FORMAT,
        ffi::VA_STATUS_ERROR_RESOLUTION_NOT_SUPPORTED,
    ]
    .iter()
    .any(|st| error.ends_with(&format!("({st:#x})")))
    {
        return false;
    }
    // `check` messages end in the status in hex; the plain messages above do not.
    error.ends_with(')') && error.contains(": ")
}

impl Session {
    /// A decoder for the first of `profiles` the driver decodes (VLD, 4:2:0 of `geometry.bits`:
    /// 8 or 10), with `count` surfaces of `size` (coded luma samples); pictures read back are cut
    /// to `geometry`.
    pub fn new(profiles: &[ffi::VAProfile], size: (u32, u32), count: usize, geometry: Geometry) -> Result<Self, String> {
        let display = shared()?;
        match Self::on(display.clone(), profiles, size, count, geometry) {
            Ok(s) => Ok(s),
            Err(first) => {
                if !fresh_display_may_help(&first) {
                    return Err(first);
                }
                // The shared display may have stopped working (a GPU reset): try a new one, and
                // share that one from now on if it works.
                let fresh = Arc::new(Display::open().map_err(|e| format!("{first}; a new display: {e}"))?);
                let s = Self::on(fresh.clone(), profiles, size, count, geometry).map_err(|_| first)?;
                replace_shared(&display, fresh);
                Ok(s)
            }
        }
    }

    fn on(display: Arc<Display>, profiles: &[ffi::VAProfile], size: (u32, u32), count: usize, geometry: Geometry) -> Result<Self, String> {
        let (rt_format, _, _) = formats(geometry.bits)?;
        let api = display.api;
        let dpy = display.dpy;
        let mut config = None;
        let mut why = "no VA-API profile for the stream".to_string();
        for &profile in profiles {
            let mut attr = VAConfigAttrib { type_: ffi::VAConfigAttribRTFormat, value: 0 };
            // SAFETY: `dpy` is initialised; `attr` is one live attribute (count 1).
            let st = unsafe { (api.get_config_attributes)(dpy, profile, ffi::VAEntrypointVLD, &mut attr, 1) };
            if let Err(e) = display.check(st, "vaGetConfigAttributes") {
                why = e;
                continue;
            }
            if attr.value & rt_format == 0 {
                why = format!("profile {profile} does not decode to {}-bit 4:2:0", geometry.bits);
                continue;
            }
            attr.value = rt_format;
            let mut id = ffi::VA_INVALID_ID;
            // SAFETY: as above; `id` is a live output.
            let st = unsafe { (api.create_config)(dpy, profile, ffi::VAEntrypointVLD, &mut attr, 1, &mut id) };
            match display.check(st, "vaCreateConfig") {
                Ok(()) => {
                    config = Some(id);
                    break;
                }
                Err(e) => why = e,
            }
        }
        let config = config.ok_or(why)?;
        // From here on `Drop` releases what was made.
        let mut s = Self { display, config, context: ffi::VA_INVALID_ID, surfaces: Vec::new(), image: None, derive: true, size, geometry };
        let surfaces = s.display.create_surfaces(rt_format, size, count)?;
        s.surfaces = surfaces;
        let (w, h) = (c_int::try_from(size.0).map_err(|_| "picture too wide")?, c_int::try_from(size.1).map_err(|_| "picture too tall")?);
        let n = c_int::try_from(count).map_err(|_| "too many surfaces")?;
        let mut context = ffi::VA_INVALID_ID;
        // SAFETY: `config` and the `count` surfaces were made on this display; `context` is a live output.
        let st = unsafe { (api.create_context)(dpy, s.config, w, h, ffi::VA_PROGRESSIVE, s.surfaces.as_mut_ptr(), n, &mut context) };
        s.display.check(st, "vaCreateContext")?;
        s.context = context;
        Ok(s)
    }

    pub fn vendor(&self) -> &str {
        self.display.vendor()
    }

    /// A buffer of `ty` holding a copy of `len` bytes at `data`.
    fn buffer(&self, ty: ffi::VABufferType, data: *const c_void, len: usize) -> Result<ffi::VABufferID, String> {
        let size = c_uint::try_from(len).map_err(|_| "buffer too large")?;
        let mut id = ffi::VA_INVALID_ID;
        // SAFETY: `data` points to `len` readable bytes (the callers pass a live value or slice);
        // libva copies them into the new buffer and never writes through the pointer.
        let st = unsafe { (self.display.api.create_buffer)(self.display.dpy, self.context, ty, size, 1, data.cast_mut(), &mut id) };
        self.display.check(st, "vaCreateBuffer")?;
        Ok(id)
    }

    fn value_buffer<T>(&self, ty: ffi::VABufferType, value: &T) -> Result<ffi::VABufferID, String> {
        self.buffer(ty, (value as *const T).cast(), std::mem::size_of::<T>())
    }

    fn render(&self, buffers: &mut [ffi::VABufferID]) -> Result<(), String> {
        let n = c_int::try_from(buffers.len()).map_err(|_| "too many buffers")?;
        // SAFETY: `buffers` are live buffer ids made on this context, `n` of them.
        let st = unsafe { (self.display.api.render_picture)(self.display.dpy, self.context, buffers.as_mut_ptr(), n) };
        self.display.check(st, "vaRenderPicture")
    }

    /// Decode one picture into `surface`: the picture parameters `pic`, the scaling matrices `iq`
    /// when given, and a parameter + data buffer per slice; the buffers made go into `buffers`.
    fn decode_into<P, Q, S, D: AsRef<[u8]>>(
        &self,
        surface: VASurfaceID,
        buffers: &mut Vec<ffi::VABufferID>,
        pic: &P,
        iq: Option<&Q>,
        slices: &[(S, D)],
    ) -> Result<(), String> {
        buffers.push(self.value_buffer(ffi::VAPictureParameterBufferType, pic)?);
        if let Some(iq) = iq {
            buffers.push(self.value_buffer(ffi::VAIQMatrixBufferType, iq)?);
        }
        let head = buffers.len();
        for (params, data) in slices {
            let data = data.as_ref();
            buffers.push(self.value_buffer(ffi::VASliceParameterBufferType, params)?);
            buffers.push(self.buffer(ffi::VASliceDataBufferType, data.as_ptr().cast(), data.len())?);
        }
        let api = self.display.api;
        // SAFETY: `surface` is one of this context's render targets.
        let st = unsafe { (api.begin_picture)(self.display.dpy, self.context, surface) };
        self.display.check(st, "vaBeginPicture")?;
        let (picture, slice_buffers) = buffers.split_at_mut(head);
        let mut rendered = self.render(picture);
        for pair in slice_buffers.chunks_mut(2) {
            if rendered.is_err() {
                break;
            }
            rendered = self.render(pair);
        }
        // a begun picture is always ended, so the context stays usable
        // SAFETY: the picture was begun on this context above.
        let st = unsafe { (api.end_picture)(self.display.dpy, self.context) };
        rendered?;
        self.display.check(st, "vaEndPicture")
    }

    fn image(&mut self) -> Result<VAImage, String> {
        if let Some(image) = self.image {
            return Ok(image);
        }
        let (_, fourcc, bits_per_pixel) = formats(self.geometry.bits)?;
        let mut format = VAImageFormat { fourcc, byte_order: 1, bits_per_pixel, ..Default::default() };
        let mut image = VAImage { image_id: ffi::VA_INVALID_ID, buf: ffi::VA_INVALID_ID, ..Default::default() };
        let (w, h) = (c_int::try_from(self.size.0).map_err(|_| "picture too wide")?, c_int::try_from(self.size.1).map_err(|_| "picture too tall")?);
        // SAFETY: `format` and `image` are live; the driver fills `image` in.
        let st = unsafe { (self.display.api.create_image)(self.display.dpy, &mut format, w, h, &mut image) };
        self.display.check(st, "vaCreateImage")?;
        self.image = Some(image);
        Ok(image)
    }

    /// The picture in surface `index`, copied into the session's image once decoded.
    fn get_image(&mut self, index: usize) -> Result<VAImage, String> {
        let surface = *self.surfaces.get(index).ok_or("surface out of range")?;
        let image = self.image()?;
        let api = self.display.api;
        // SAFETY: `surface` is one of this session's surfaces.
        let st = unsafe { (api.sync_surface)(self.display.dpy, surface) };
        self.display.check(st, "vaSyncSurface")?;
        // SAFETY: the image and the surface were made on this display, with the same size.
        let st = unsafe { (api.get_image)(self.display.dpy, surface, 0, 0, self.size.0, self.size.1, image.image_id) };
        self.display.check(st, "vaGetImage")?;
        Ok(image)
    }

    /// The picture in surface `index`, read through an image derived from the surface itself:
    /// the driver maps the decoded memory instead of copying it into a second image first, which
    /// is most of `vaGetImage`'s cost at 4K. An error leaves the caller to use `vaGetImage`.
    fn read_derived(&mut self, index: usize) -> Result<VideoFrame, String> {
        let derive = self.display.api.derive_image.ok_or("libva has no vaDeriveImage")?;
        let surface = *self.surfaces.get(index).ok_or("surface out of range")?;
        let api = self.display.api;
        // SAFETY: `surface` is one of this session's surfaces.
        let st = unsafe { (api.sync_surface)(self.display.dpy, surface) };
        self.display.check(st, "vaSyncSurface")?;
        let mut image = VAImage { image_id: ffi::VA_INVALID_ID, buf: ffi::VA_INVALID_ID, ..Default::default() };
        // SAFETY: `surface` was made on this display; `image` is a live output the driver fills in.
        let st = unsafe { derive(self.display.dpy, surface, &mut image) };
        self.display.check(st, "vaDeriveImage")?;
        let frame = self.read_image(&image);
        // SAFETY: the image was derived above on this display and is destroyed once; its buffer
        // has been unmapped by `read_image`.
        let st = unsafe { (api.destroy_image)(self.display.dpy, image.image_id) };
        // a derived image the driver cannot free would pile up: stop deriving (the caller falls
        // back to vaGetImage)
        self.display.check(st, "vaDestroyImage (derived image)")?;
        frame
    }

    /// Every sample of `image` set to mid-gray: 128 in NV12, 512 (0x8000 in the high bits of
    /// little-endian 16-bit words) in P010.
    fn write_gray(&self, image: &VAImage) -> Result<(), String> {
        let api = self.display.api;
        let mut ptr: *mut c_void = std::ptr::null_mut();
        // SAFETY: `image.buf` is the data buffer of an image made on this display; `ptr` is a live output.
        let st = unsafe { (api.map_buffer)(self.display.dpy, image.buf, &mut ptr) };
        self.display.check(st, "vaMapBuffer")?;
        if !ptr.is_null() {
            // SAFETY: a mapped image buffer holds `data_size` writable bytes at `ptr` until it is
            // unmapped below; the slice does not outlive this block.
            let data = unsafe { std::slice::from_raw_parts_mut(ptr.cast::<u8>(), image.data_size as usize) };
            if self.geometry.bits > 8 {
                for w in data.as_chunks_mut::<2>().0 {
                    w.copy_from_slice(&0x8000u16.to_le_bytes());
                }
            } else {
                data.fill(128);
            }
        }
        // SAFETY: the buffer was mapped above.
        let st = unsafe { (api.unmap_buffer)(self.display.dpy, image.buf) };
        self.display.check(st, "vaUnmapBuffer")?;
        if ptr.is_null() { Err("vaMapBuffer returned no data".into()) } else { Ok(()) }
    }

    fn decode_picture<P, Q, S, D: AsRef<[u8]>>(&mut self, target: usize, pic: &P, iq: Option<&Q>, slices: &[(S, D)]) -> Result<(), String> {
        let surface = *self.surfaces.get(target).ok_or("surface out of range")?;
        let mut buffers = Vec::with_capacity(2 + 2 * slices.len());
        let decoded = self.decode_into(surface, &mut buffers, pic, iq, slices);
        for id in buffers {
            // SAFETY: each id is a buffer made above on this display, destroyed once; vaEndPicture
            // has returned, so the driver no longer reads it.
            unsafe { (self.display.api.destroy_buffer)(self.display.dpy, id) };
        }
        decoded
    }

    fn read_image(&self, image: &VAImage) -> Result<VideoFrame, String> {
        let api = self.display.api;
        let mut ptr: *mut c_void = std::ptr::null_mut();
        // SAFETY: `image.buf` is the data buffer of an image made on this display; `ptr` is a live output.
        let st = unsafe { (api.map_buffer)(self.display.dpy, image.buf, &mut ptr) };
        self.display.check(st, "vaMapBuffer")?;
        let result = if ptr.is_null() {
            Err("vaMapBuffer returned no data".to_string())
        } else {
            // SAFETY: a mapped image buffer holds `data_size` bytes at `ptr` until it is unmapped
            // below; the slice does not outlive this block.
            let data = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>().cast_const(), image.data_size as usize) };
            biplanar_view(image, data).and_then(|b| biplanar::to_frame(&b, &self.geometry))
        };
        // SAFETY: the buffer was mapped above; `data` is no longer used.
        let st = unsafe { (api.unmap_buffer)(self.display.dpy, image.buf) };
        let frame = result?;
        self.display.check(st, "vaUnmapBuffer")?;
        Ok(frame)
    }
}

/// The two planes of a mapped NV12 / P010 image.
fn biplanar_view<'a>(image: &VAImage, data: &'a [u8]) -> Result<Biplanar<'a>, String> {
    if !matches!(image.format.fourcc, ffi::VA_FOURCC_NV12 | ffi::VA_FOURCC_P010) || image.num_planes < 2 {
        return Err(format!("the read-back image is not NV12 / P010 (fourcc {:#x}, {} planes)", image.format.fourcc, image.num_planes));
    }
    let [p0, p1, _] = image.pitches;
    let luma = data.get(image.offsets[0] as usize..).ok_or("NV12 luma offset out of range")?;
    let chroma = data.get(image.offsets[1] as usize..).ok_or("NV12 chroma offset out of range")?;
    Ok(Biplanar { luma, chroma, stride: p0 as usize, chroma_stride: p1 as usize, rows: usize::from(image.height) })
}

impl Accel for Session {
    fn surfaces(&self) -> &[VASurfaceID] {
        &self.surfaces
    }

    fn decode_h264(
        &mut self,
        target: usize,
        pic: &ffi::VAPictureParameterBufferH264,
        iq: &ffi::VAIQMatrixBufferH264,
        slices: &[(ffi::VASliceParameterBufferH264, Vec<u8>)],
    ) -> Result<(), String> {
        self.decode_picture(target, pic, Some(iq), slices)
    }

    fn decode_hevc(
        &mut self,
        target: usize,
        pic: &ffi::VAPictureParameterBufferHEVC,
        iq: Option<&ffi::VAIQMatrixBufferHEVC>,
        slices: &[(ffi::VASliceParameterBufferHEVC, Vec<u8>)],
    ) -> Result<(), String> {
        self.decode_picture(target, pic, iq, slices)
    }

    /// Decode one VP9 picture: the frame header goes in `pic`, the frame data (uncompressed
    /// header + partitions) goes in the slice buffers.
    fn decode_vp9(&mut self, target: usize, pic: &ffi::VAPictureParameterBufferVP9, slices: &[(ffi::VASliceParameterBufferVP9, &[u8])]) -> Result<(), String> {
        self.decode_picture(target, pic, None::<&ffi::VAIQMatrixBufferHEVC>, slices)
    }

    /// Decode one AV1 picture: the frame header goes in `pic`, the OBU data goes in the slice
    /// buffers.
    fn decode_av1(&mut self, target: usize, pic: &ffi::VAPictureParameterBufferAV1, slices: &[(ffi::VASliceParameterBufferAV1, &[u8])]) -> Result<(), String> {
        self.decode_picture(target, pic, None::<&ffi::VAIQMatrixBufferHEVC>, slices)
    }

    /// Decode one VP8 frame into surface `target`.
    ///
    /// `data` is the frame after its header, not the whole frame: the VP8 front end passes
    /// `&frame[hdr_offset..]`, where `hdr_offset` is 3 (the frame tag) for an inter frame and
    /// 10 for a key frame (the tag, the 3-byte start code and the 2+2 dimension bytes).
    /// `slice` is built to match: `slice_data_offset` is 0, `slice_data_size` is `data.len()`
    /// and `macroblock_offset` is the bool decoder's bit offset within the compressed header
    /// starting at `data[0]`, so it is counted from there, not from the frame tag.
    fn decode_vp8(
        &mut self,
        target: usize,
        pic: &ffi::VAPictureParameterBufferVP8,
        iq: &ffi::VAIQMatrixBufferVP8,
        prob: &ffi::VAProbabilityDataBufferVP8,
        slice: &ffi::VASliceParameterBufferVP8,
        data: &[u8],
    ) -> Result<(), String> {
        let surface = *self.surfaces.get(target).ok_or("target surface out of range")?;
        let mut buffers = Vec::with_capacity(5);
        let api = self.display.api;
        let r = (|| -> Result<(), String> {
            buffers.push(self.value_buffer(ffi::VAPictureParameterBufferType, pic)?);
            buffers.push(self.value_buffer(ffi::VAIQMatrixBufferType, iq)?);
            buffers.push(self.value_buffer(ffi::VAProbabilityBufferType, prob)?);
            buffers.push(self.value_buffer(ffi::VASliceParameterBufferType, slice)?);
            buffers.push(self.buffer(ffi::VASliceDataBufferType, data.as_ptr().cast(), data.len())?);
            // SAFETY: `surface` is one of this context's render targets.
            let st = unsafe { (api.begin_picture)(self.display.dpy, self.context, surface) };
            self.display.check(st, "vaBeginPicture")?;
            let rendered = self.render(&mut buffers);
            // SAFETY: `vaBeginPicture` succeeded above.
            let end = self.display.check(unsafe { (api.end_picture)(self.display.dpy, self.context) }, "vaEndPicture");
            rendered.and(end)
        })();
        for id in buffers {
            // SAFETY: each id is a buffer made above on this display, destroyed once.
            unsafe { (api.destroy_buffer)(self.display.dpy, id) };
        }
        r
    }

    fn read(&mut self, index: usize) -> Result<VideoFrame, String> {
        if self.derive {
            match self.read_derived(index) {
                Ok(frame) => return Ok(frame),
                Err(e) => {
                    log::info!("VA-API: reading pictures with vaGetImage ({e})");
                    self.derive = false;
                }
            }
        }
        let image = self.get_image(index)?;
        self.read_image(&image)
    }

    fn fill(&mut self, index: usize, from: Option<usize>) -> Result<(), String> {
        let surface = *self.surfaces.get(index).ok_or("surface out of range")?;
        let image = match from {
            Some(from) => self.get_image(from)?,
            None => {
                let image = self.image()?;
                self.write_gray(&image)?;
                image
            }
        };
        let (w, h) = self.size;
        // SAFETY: the image and the surface were made on this display, with the same size.
        let st = unsafe { (self.display.api.put_image)(self.display.dpy, surface, image.image_id, 0, 0, w, h, 0, 0, w, h) };
        self.display.check(st, "vaPutImage")
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let (api, dpy) = (self.display.api, self.display.dpy);
        // SAFETY: each object below was made on this display and is destroyed once, by this
        // session only; the display itself is terminated when its last user lets it go (the
        // shared one never is).
        unsafe {
            if let Some(image) = self.image.take() {
                (api.destroy_image)(dpy, image.image_id);
            }
            if self.context != ffi::VA_INVALID_ID {
                (api.destroy_context)(dpy, self.context);
            }
            if !self.surfaces.is_empty() {
                let n = c_int::try_from(self.surfaces.len()).unwrap_or(0);
                (api.destroy_surfaces)(dpy, self.surfaces.as_mut_ptr(), n);
            }
            if self.config != ffi::VA_INVALID_ID {
                (api.destroy_config)(dpy, self.config);
            }
        }
    }
}

/// One stream's encoder: an `EncSlice` configuration of a profile (packed headers supplied by
/// the caller, at rate-control mode `rc`), its context, one input surface and the reconstruction surfaces
/// pictures are encoded from. The first display in [`all_displays`] whose driver takes the
/// configuration wins, so an AMD card encodes HEVC on a machine whose Intel iGPU does not.
///
/// Pictures go in as biplanar rows ([`write`](Self::write), through `vaPutImage`); the coded
/// bitstream comes back in [`read_coded`](Self::read_coded) as Annex B bytes.
pub struct EncSession {
    display: Arc<Display>,
    config: ffi::VAConfigID,
    context: ffi::VAContextID,
    /// Surface 0 is the input; the rest are reconstruction surfaces, in rotation.
    surfaces: Vec<VASurfaceID>,
    image: Option<VAImage>,
    rgba_image: Option<VAImage>,
    size: (u32, u32),
    bits: u32,
    /// Buffers (parameter buffers of begun pictures, and coded buffers whose encoding
    /// synchronised) destroyed by the cleanup worker.
    pending_destroy: std::sync::Mutex<Vec<ffi::VABufferID>>,
    /// Coded buffers whose encoding never synchronised. The cleanup worker synchronises
    /// each one boundedly before destroying it, so no destroy collects outstanding
    /// feedback untimed on any thread.
    pending_unsynced_coded: std::sync::Mutex<Vec<ffi::VABufferID>>,
}

impl EncSession {
    /// An encoder for `profile` at `rc` (a `VA_RC_*` value) and `bits`-bit 4:2:0, on the first
    /// display whose driver takes it, with `size` pictures. Each attempt opens a fresh
    /// display handle on the node (the cached [`all_displays`] list only supplies node
    /// order): session teardown runs encoder cleanup on this session's own display,
    /// never on the shared display the decoder uses.
    pub fn new(profile: ffi::VAProfile, rc: u32, bits: u32, size: (u32, u32)) -> Result<Self, String> {
        let (rt_format, _, _) = formats(bits)?;
        let mut why = "no VA-API display".to_string();
        for listed in all_displays() {
            let node = listed.node;
            let display = match Display::open_node(node) {
                Ok(d) => Arc::new(d),
                Err(e) => {
                    why = format!("/dev/dri/renderD{node}: {e}");
                    continue;
                }
            };
            match Self::on(display, profile, rc, rt_format, bits, size) {
                Ok(s) => return Ok(s),
                Err(e) => why = format!("/dev/dri/renderD{node}: {e}"),
            }
        }
        Err(why)
    }

    /// An encoder session on one given display (the node loop in `VaEncoder::new` tries each
    /// display in turn and keeps the first that encodes a trial picture).
    pub(crate) fn new_on_display(display: Arc<Display>, profile: ffi::VAProfile, rc: u32, bits: u32, size: (u32, u32)) -> Result<Self, String> {
        let (rt_format, _, _) = formats(bits)?;
        Self::on(display, profile, rc, rt_format, bits, size)
    }

    fn on(display: Arc<Display>, profile: ffi::VAProfile, rc: u32, rt_format: c_uint, bits: u32, size: (u32, u32)) -> Result<Self, String> {
        let api = display.api;
        let dpy = display.dpy;
        // Some Intel drivers (Ubuntu's intel-media-va-driver) expose only the low-power
        // EncSliceLP entrypoint, not EncSlice. Fall back to it for H.264 only: an HEVC LP
        // session hung the GPU in tester reports (i915 hang on sync), while H.264 LP encoded
        // cleanly on the same machines. The trial encode in `VaEncoder::new` still gates
        // every node before a session is trusted.
        let entrypoint = if matches!(profile, ffi::VAProfileH264Main | ffi::VAProfileH264High | ffi::VAProfileH264ConstrainedBaseline) {
            let mut probe = VAConfigAttrib { type_: ffi::VAConfigAttribRTFormat, value: 0 };
            // SAFETY: `dpy` is initialised; `probe` is one live attribute (count 1).
            let st = unsafe { (api.get_config_attributes)(dpy, profile, ffi::VAEntrypointEncSlice, &mut probe, 1) };
            if st == ffi::VA_STATUS_ERROR_UNSUPPORTED_ENTRYPOINT { ffi::VAEntrypointEncSliceLP } else { ffi::VAEntrypointEncSlice }
        } else {
            ffi::VAEntrypointEncSlice
        };
        // The render-target format and the rate-control mode must be offered for the entrypoint.
        // Packed headers are the application's (sequence, picture and slice; the Mesa and
        // Intel drivers write no SPS/PPS of their own without them), so those modes must be
        // offered too.
        // Raw-data buffers are not used (only packed sequence, picture and slice headers), so
        // they are not wanted: a driver that offers the three used modes without raw data
        // (Intel HEVC) must still qualify.
        let packed_want = ffi::VA_ENC_PACKED_HEADER_SEQUENCE | ffi::VA_ENC_PACKED_HEADER_PICTURE | ffi::VA_ENC_PACKED_HEADER_SLICE;
        for (type_, want) in
            [(ffi::VAConfigAttribRTFormat, rt_format), (ffi::VAConfigAttribRateControl, rc), (ffi::VAConfigAttribEncPackedHeaders, packed_want)]
        {
            let mut attr = VAConfigAttrib { type_, value: 0 };
            // SAFETY: `dpy` is initialised; `attr` is one live attribute (count 1).
            let st = unsafe { (api.get_config_attributes)(dpy, profile, entrypoint, &mut attr, 1) };
            display.check(st, "vaGetConfigAttributes")?;
            if attr.value & want != want {
                return Err(format!("profile {profile} does not encode {bits}-bit ({want:#x} not offered, {attr:#x} is)", attr = attr.value));
            }
        }
        let mut attribs = [
            VAConfigAttrib { type_: ffi::VAConfigAttribRTFormat, value: rt_format },
            VAConfigAttrib { type_: ffi::VAConfigAttribRateControl, value: rc },
            VAConfigAttrib { type_: ffi::VAConfigAttribEncPackedHeaders, value: packed_want },
        ];
        let mut config = ffi::VA_INVALID_ID;
        // SAFETY: `dpy` is initialised; `attribs` are live attributes (count 3); `config` is a live output.
        let st = unsafe { (api.create_config)(dpy, profile, entrypoint, attribs.as_mut_ptr(), 3, &mut config) };
        display.check(st, "vaCreateConfig")?;
        // From here on `Drop` releases what was made.
        let mut s = Self {
            display: display.clone(),
            config,
            context: ffi::VA_INVALID_ID,
            surfaces: Vec::new(),
            image: None,
            rgba_image: None,
            size,
            bits,
            pending_destroy: std::sync::Mutex::new(Vec::new()),
            pending_unsynced_coded: std::sync::Mutex::new(Vec::new()),
        };
        s.surfaces = s.display.create_surfaces(rt_format, size, 3)?;
        let (w, h) = (c_int::try_from(size.0).map_err(|_| "picture too wide")?, c_int::try_from(size.1).map_err(|_| "picture too tall")?);
        let mut context = ffi::VA_INVALID_ID;
        // SAFETY: `config` and the surfaces were made on this display; `context` is a live output.
        let st = unsafe { (api.create_context)(dpy, s.config, w, h, ffi::VA_PROGRESSIVE, s.surfaces.as_mut_ptr(), 3, &mut context) };
        s.display.check(st, "vaCreateContext")?;
        s.context = context;
        Ok(s)
    }

    pub fn vendor(&self) -> &str {
        self.display.vendor()
    }

    /// The input surface pictures are written into ([`write`](Self::write)).
    pub fn input_surface(&self) -> VASurfaceID {
        self.surfaces.first().copied().unwrap_or(ffi::VA_INVALID_SURFACE)
    }

    /// Reconstruction surface `index` (0 or 1): where the driver writes the decoded picture the
    /// next pictures reference.
    pub fn recon_surface(&self, index: usize) -> Result<VASurfaceID, String> {
        self.surfaces.get(index + 1).copied().ok_or_else(|| "reconstruction surface out of range".to_string())
    }

    fn buffer(&self, ty: ffi::VABufferType, data: *const c_void, len: usize) -> Result<ffi::VABufferID, String> {
        let size = c_uint::try_from(len).map_err(|_| "buffer too large")?;
        let mut id = ffi::VA_INVALID_ID;
        // SAFETY: `data` points to `len` readable bytes (the callers pass a live value or slice);
        // libva copies them into the new buffer and never writes through the pointer.
        let st = unsafe { (self.display.api.create_buffer)(self.display.dpy, self.context, ty, size, 1, data.cast_mut(), &mut id) };
        self.display.check(st, "vaCreateBuffer")?;
        Ok(id)
    }

    fn value_buffer<T>(&self, ty: ffi::VABufferType, value: &T) -> Result<ffi::VABufferID, String> {
        self.buffer(ty, (value as *const T).cast(), std::mem::size_of::<T>())
    }

    /// A buffer of `ty` holding a copy of `data`.
    pub fn data_buffer(&self, ty: ffi::VABufferType, data: &[u8]) -> Result<ffi::VABufferID, String> {
        self.buffer(ty, data.as_ptr().cast(), data.len())
    }

    /// An empty buffer of `ty` (a coded buffer the driver fills).
    pub fn empty_buffer(&self, ty: ffi::VABufferType, size: u32) -> Result<ffi::VABufferID, String> {
        let mut id = ffi::VA_INVALID_ID;
        // SAFETY: `id` is a live output; null data makes libva allocate `size` uninitialised bytes.
        let st = unsafe { (self.display.api.create_buffer)(self.display.dpy, self.context, ty, size, 1, std::ptr::null_mut(), &mut id) };
        self.display.check(st, "vaCreateBuffer")?;
        Ok(id)
    }

    /// A parameter buffer of `ty` holding `value`.
    pub fn param_buffer<T>(&self, ty: ffi::VABufferType, value: &T) -> Result<ffi::VABufferID, String> {
        self.value_buffer(ty, value)
    }

    /// The H.264 sequence-parameter buffer for this session's context.
    pub(crate) fn sequence_buffer_h264(&self, value: &ffi::VAEncSequenceParameterBufferH264) -> Result<ffi::VABufferID, String> {
        self.param_buffer(ffi::VAEncSequenceParameterBufferType, value)
    }

    /// The HEVC sequence-parameter buffer for this session's context.
    pub(crate) fn sequence_buffer_hevc(&self, value: &ffi::VAEncSequenceParameterBufferHEVC) -> Result<ffi::VABufferID, String> {
        self.param_buffer(ffi::VAEncSequenceParameterBufferType, value)
    }

    /// Destroy a buffer this session made, once.
    pub fn destroy_buffer(&self, id: ffi::VABufferID) {
        if id != ffi::VA_INVALID_ID {
            // SAFETY: `id` was made on this context and is destroyed once, by this session only;
            // the encoding that read it has been synchronised ([`sync_coded`](Self::sync_coded)).
            unsafe { (self.display.api.destroy_buffer)(self.display.dpy, id) };
        }
    }

    pub fn begin(&self, surface: VASurfaceID) -> Result<(), String> {
        // SAFETY: `surface` is one of this session's surfaces.
        let st = unsafe { (self.display.api.begin_picture)(self.display.dpy, self.context, surface) };
        self.display.check(st, "vaBeginPicture")
    }

    pub fn render(&self, buffers: &mut [ffi::VABufferID]) -> Result<(), String> {
        let n = c_int::try_from(buffers.len()).map_err(|_| "too many buffers")?;
        // SAFETY: `buffers` are live buffer ids made on this context, `n` of them.
        let st = unsafe { (self.display.api.render_picture)(self.display.dpy, self.context, buffers.as_mut_ptr(), n) };
        self.display.check(st, "vaRenderPicture")
    }

    pub fn end(&self) -> Result<(), String> {
        // SAFETY: the picture was begun on this context by [`begin`](Self::begin).
        let st = unsafe { (self.display.api.end_picture)(self.display.dpy, self.context) };
        self.display.check(st, "vaEndPicture")
    }

    fn image(&mut self) -> Result<VAImage, String> {
        if let Some(image) = self.image {
            return Ok(image);
        }
        let (_, fourcc, bits_per_pixel) = formats(self.bits)?;
        let mut format = VAImageFormat { fourcc, byte_order: 1, bits_per_pixel, ..Default::default() };
        let mut image = VAImage { image_id: ffi::VA_INVALID_ID, buf: ffi::VA_INVALID_ID, ..Default::default() };
        let (w, h) = (c_int::try_from(self.size.0).map_err(|_| "picture too wide")?, c_int::try_from(self.size.1).map_err(|_| "picture too tall")?);
        // SAFETY: `format` and `image` are live; the driver fills `image` in.
        let st = unsafe { (self.display.api.create_image)(self.display.dpy, &mut format, w, h, &mut image) };
        self.display.check(st, "vaCreateImage")?;
        self.image = Some(image);
        Ok(image)
    }

    /// Write one biplanar picture into the input surface: `luma` rows of `luma_stride` bytes
    /// (`width * sample_bytes` used) and the interleaved chroma rows likewise, `sample_bytes`
    /// 1 (NV12) or 2 (P010). Goes through an image and `vaPutImage`, as the decoder's fill does.
    pub fn write(&mut self, luma: &[u8], luma_stride: usize, chroma: &[u8], chroma_stride: usize, sample_bytes: usize) -> Result<(), String> {
        let (w, h) = self.size;
        let expected = match self.bits {
            8 => 1,
            10 => 2,
            bits => return Err(format!("{bits}-bit pictures are not encoded through VA-API")),
        };
        if sample_bytes != expected {
            return Err(format!("sample stride is {sample_bytes} bytes but this session encodes {}-bit samples", self.bits));
        }
        let used = usize::try_from(w).ok().and_then(|w| w.checked_mul(sample_bytes)).ok_or("picture size overflows")?;
        if luma_stride < used || chroma_stride < used {
            return Err("row stride smaller than the picture width".into());
        }
        let image = self.image()?;
        let api = self.display.api;
        let mut ptr: *mut c_void = std::ptr::null_mut();
        // SAFETY: `image.buf` is the data buffer of an image made on this display; `ptr` is a live output.
        let st = unsafe { (api.map_buffer)(self.display.dpy, image.buf, &mut ptr) };
        self.display.check(st, "vaMapBuffer")?;
        let written = if ptr.is_null() {
            Err("vaMapBuffer returned no data".to_string())
        } else {
            // SAFETY: a mapped image buffer holds `data_size` writable bytes at `ptr` until it is
            // unmapped below; the slice does not outlive this block.
            let data = unsafe { std::slice::from_raw_parts_mut(ptr.cast::<u8>(), image.data_size as usize) };
            let src = Biplanar { luma, chroma, stride: luma_stride, chroma_stride, rows: h as usize };
            write_biplanar(image, data, &src, used)
        };
        // SAFETY: the buffer was mapped above; `data` is no longer used.
        let st = unsafe { (api.unmap_buffer)(self.display.dpy, image.buf) };
        written?;
        self.display.check(st, "vaUnmapBuffer")?;
        let surface = self.input_surface();
        // SAFETY: the image and the input surface were made on this display, with the same size.
        let st = unsafe { (api.put_image)(self.display.dpy, surface, image.image_id, 0, 0, w, h, 0, 0, w, h) };
        self.display.check(st, "vaPutImage")
    }

    fn rgba_image(&mut self) -> Result<VAImage, String> {
        if let Some(image) = self.rgba_image {
            return Ok(image);
        }
        let mut format = VAImageFormat { fourcc: ffi::VA_FOURCC_RGBA, byte_order: 1, bits_per_pixel: 32, ..Default::default() };
        let mut image = VAImage { image_id: ffi::VA_INVALID_ID, buf: ffi::VA_INVALID_ID, ..Default::default() };
        let (w, h) = (c_int::try_from(self.size.0).map_err(|_| "picture too wide")?, c_int::try_from(self.size.1).map_err(|_| "picture too tall")?);
        // SAFETY: `format` and `image` are live; the driver fills `image` in.
        let st = unsafe { (self.display.api.create_image)(self.display.dpy, &mut format, w, h, &mut image) };
        self.display.check(st, "vaCreateImage")?;
        self.rgba_image = Some(image);
        Ok(image)
    }

    /// Write one packed RGBA8888 picture into the input surface. Unlike [`write`](Self::write)
    /// no colour conversion happens on the CPU: `vaPutImage` hands the driver an RGBA image for
    /// an NV12 surface and the driver converts (on the GPU) as it copies.
    pub fn write_rgba(&mut self, rgba: &[u8], stride: usize) -> Result<(), String> {
        let image = self.rgba_image()?;
        let (w, h) = self.size;
        let used = usize::try_from(w).ok().and_then(|w| w.checked_mul(4)).ok_or("picture size overflows")?;
        if stride < used {
            return Err("RGBA row stride smaller than the picture".into());
        }
        let api = self.display.api;
        let mut ptr: *mut c_void = std::ptr::null_mut();
        // SAFETY: `image.buf` is the data buffer of an image made on this display; `ptr` is a live output.
        let st = unsafe { (api.map_buffer)(self.display.dpy, image.buf, &mut ptr) };
        self.display.check(st, "vaMapBuffer")?;
        let written = if ptr.is_null() {
            Err("vaMapBuffer returned no data".to_string())
        } else {
            // SAFETY: a mapped image buffer holds `data_size` writable bytes at `ptr` until it is
            // unmapped below; the slice does not outlive this block.
            let data = unsafe { std::slice::from_raw_parts_mut(ptr.cast::<u8>(), image.data_size as usize) };
            let (pitch, offset) = (image.pitches[0] as usize, image.offsets[0] as usize);
            let mut rows = Ok(());
            for y in 0..h as usize {
                let (Some(src), Some(dst)) = (rgba.get(y * stride..y * stride + used), data.get_mut(offset + y * pitch..offset + y * pitch + used)) else {
                    rows = Err("RGBA picture or image smaller than the picture size".into());
                    break;
                };
                dst.copy_from_slice(src);
            }
            rows
        };
        // SAFETY: the buffer was mapped above; `data` is no longer used.
        let st = unsafe { (api.unmap_buffer)(self.display.dpy, image.buf) };
        written?;
        self.display.check(st, "vaUnmapBuffer")?;
        let surface = self.input_surface();
        // SAFETY: the image and the input surface were made on this display, with the same size.
        let st = unsafe { (api.put_image)(self.display.dpy, surface, image.image_id, 0, 0, w, h, 0, 0, w, h) };
        self.display.check(st, "vaPutImage")
    }

    /// Wait until the encoding into `coded` is complete, collecting the driver's
    /// feedback, with a finite bound. Finite `vaSyncBuffer` timeouts are the bounded
    /// completion path (Mesa 24.3+ and iHD accept them). Mesa up to 24.2 has no finite
    /// completion signal at all: zero timeouts report `TIMEDOUT` before any completion
    /// check, finite nonzero timeouts return `UNIMPLEMENTED`, and mapping a coded
    /// buffer does not collect encoder feedback there (`coded_size` stays zero, so a
    /// map looks like an empty encode). The only completion that version offers is an
    /// unbounded wait, so a driver answering `UNIMPLEMENTED` here is declined (the
    /// caller falls back to the next node or the software encoder) rather than risk
    /// hanging an export or a probe on a stalled picture. A driver without
    /// `vaSyncBuffer` declines the same way.
    pub fn sync_coded(&self, coded: ffi::VABufferID, _surface: VASurfaceID) -> Result<(), String> {
        let api = self.display.api;
        let Some(sync) = api.sync_buffer else {
            return Err("vaSyncBuffer missing: cannot wait boundedly for the encoding".into());
        };
        for _ in 0..30 {
            // SAFETY: `coded` is a live coded buffer of this context.
            let st = unsafe { sync(self.display.dpy, coded, 100_000_000) };
            if st == ffi::VA_STATUS_ERROR_TIMEDOUT {
                continue;
            }
            if st == ffi::VA_STATUS_ERROR_UNIMPLEMENTED {
                return Err("vaSyncBuffer finite timeouts unimplemented: this driver offers no bounded completion, declining it".into());
            }
            return self.display.check(st, "vaSyncBuffer");
        }
        Err("vaSyncBuffer: timed out waiting for the encoding".into())
    }

    /// Retain a buffer for destruction by the cleanup worker (never on the caller
    /// thread: an untimed `vaDestroyBuffer` there could wait on the driver mutex a
    /// concurrent cleanup holds, past every bound the trial promises).
    pub fn defer_destroy(&self, coded: ffi::VABufferID) {
        if let Ok(mut pending) = self.pending_destroy.lock() {
            pending.push(coded);
        }
    }

    /// Retain a coded buffer whose encoding did not synchronise. It is destroyed only
    /// after a synchronisation: a later picture's successful sync on this context (the
    /// worker then destroys it with the other retained buffers), or — if the session
    /// ends first — a bounded sync by the cleanup worker itself before the destroy.
    /// Destroying it unsynchronised could block untimed in the driver's feedback
    /// collection (Mesa's destroy path), and libva requires the client to destroy
    /// coded buffers itself: context teardown does not release them.
    pub fn defer_unsynced_coded(&self, coded: ffi::VABufferID) {
        if let Ok(mut pending) = self.pending_unsynced_coded.lock() {
            pending.push(coded);
        }
    }

    /// Hand every retained buffer to the cleanup worker for destruction (called after a
    /// successful sync, when their encodings are known complete — a later picture's
    /// sync on this context completes the earlier ones too). Destroying them here
    /// would still be an untimed driver call on the caller thread — it can wait on the
    /// driver mutex a concurrent cleanup holds — so the worker destroys them instead;
    /// `vaDestroyBuffer` needs only the display, which the queued item retains.
    pub fn queue_pending_destroy(&self) {
        let mut pending: Vec<ffi::VABufferID> = match self.pending_destroy.lock() {
            Ok(mut pending) => pending.drain(..).collect(),
            Err(_) => Vec::new(),
        };
        if let Ok(mut unsynced) = self.pending_unsynced_coded.lock() {
            pending.append(&mut unsynced);
        }
        if pending.is_empty() {
            return;
        }
        defer_teardown(DeferredTeardown {
            display: self.display.clone(),
            buffers: pending,
            sync_first: Vec::new(),
            context: ffi::VA_INVALID_ID,
            surfaces: Vec::new(),
            config: ffi::VA_INVALID_ID,
            image: None,
            rgba_image: None,
        });
    }

    /// The coded bitstream of `coded` (after [`sync_coded`](Self::sync_coded)) as Annex B
    /// bytes: the segments concatenated, each at its byte-aligned `bit_offset`.
    pub fn read_coded(&self, coded: ffi::VABufferID) -> Result<Vec<u8>, String> {
        let api = self.display.api;
        let mut ptr: *mut c_void = std::ptr::null_mut();
        // SAFETY: `coded` is a live coded buffer of this context; `ptr` is a live output.
        let st = unsafe { (api.map_buffer)(self.display.dpy, coded, &mut ptr) };
        self.display.check(st, "vaMapBuffer")?;
        let read = if ptr.is_null() {
            Err("vaMapBuffer returned no data".to_string())
        } else {
            // SAFETY: the mapped coded buffer is a `VACodedBufferSegment` list (va.h) that stays
            // valid until it is unmapped below; each segment's `buf` holds `size` bytes of
            // bitstream. The walk is bounded and every pointer is checked before use.
            unsafe { read_segments(ptr.cast::<ffi::VACodedBufferSegment>()) }
        };
        // SAFETY: the buffer was mapped above; the segments are no longer used.
        let st = unsafe { (api.unmap_buffer)(self.display.dpy, coded) };
        let bytes = read?;
        self.display.check(st, "vaUnmapBuffer")?;
        Ok(bytes)
    }
}

/// Copy biplanar rows (`src`: luma rows of `stride` bytes, interleaved chroma rows of
/// `chroma_stride` bytes, `rows` luma rows) into a mapped image buffer at the image's own
/// pitches and offsets, `used` bytes per row.
fn write_biplanar(image: VAImage, data: &mut [u8], src: &Biplanar<'_>, used: usize) -> Result<(), String> {
    let planes = [
        (image.offsets[0] as usize, image.pitches[0] as usize, src.luma, src.stride, src.rows),
        (image.offsets[1] as usize, image.pitches[1] as usize, src.chroma, src.chroma_stride, src.rows / 2),
    ];
    for (offset, pitch, src, stride, rows) in planes {
        if pitch == 0 && rows > 0 {
            return Err("the image has no pitch".into());
        }
        for row in 0..rows {
            let dst = data.get_mut(offset + pitch * row..offset + pitch * row + used).ok_or("image row out of range")?;
            let from = src.get(stride * row..stride * row + used).ok_or("picture row out of range")?;
            dst.copy_from_slice(from);
        }
    }
    Ok(())
}

/// Concatenate the segments of a mapped coded buffer; see [`EncSession::read_coded`].
///
/// # Safety
/// `head` is the first segment of a mapped coded buffer (or null); the list and the segment
/// buffers stay valid for the call.
unsafe fn read_segments(head: *const ffi::VACodedBufferSegment) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut seg = head;
    // A coded buffer holds one picture; more segments than this is a corrupt driver list.
    for _ in 0..4096 {
        if seg.is_null() {
            return Ok(out);
        }
        // SAFETY: `seg` was checked non-null and walks the caller's list (see the fn contract).
        let seg_ref = unsafe { &*seg };
        if seg_ref.status & (ffi::VA_CODED_BUF_STATUS_FRAME_SIZE_OVERFLOW | ffi::VA_CODED_BUF_STATUS_BAD_BITSTREAM) != 0 {
            return Err(format!("the driver reports a bad coded buffer (status {:#x})", seg_ref.status));
        }
        if seg_ref.bit_offset % 8 != 0 {
            return Err(format!("coded segment starts at bit {} (not byte-aligned)", seg_ref.bit_offset));
        }
        let skip = (seg_ref.bit_offset / 8) as usize;
        // Read at most up to `buf + size`: whether a driver counts `size` from the buffer
        // start or from the first data byte, the read stays inside the segment. (Drivers
        // measured so far report bit_offset 0 for our byte-aligned headers, where the two
        // readings agree.) An offset past the segment end is a corrupt segment, not an
        // empty one: reject it rather than return a shorter bitstream as success.
        if skip > seg_ref.size as usize {
            return Err(format!("coded segment offset {} past its size {}", seg_ref.bit_offset, seg_ref.size));
        }
        let size = seg_ref.size as usize - skip;
        if size > 0 {
            if seg_ref.buf.is_null() {
                return Err("coded segment has no buffer".into());
            }
            // SAFETY: `buf` holds the segment's `size` bytes at `skip` (the fn contract).
            let bytes = unsafe { std::slice::from_raw_parts((seg_ref.buf as *const u8).add(skip), size) };
            out.extend_from_slice(bytes);
        }
        seg = seg_ref.next.cast_const().cast::<ffi::VACodedBufferSegment>();
    }
    Err("coded buffer segment list is too long".into())
}

/// A dropped session's remains, destroyed off the caller's path (see `Drop for EncSession`).
struct DeferredTeardown {
    display: Arc<Display>,
    buffers: Vec<ffi::VABufferID>,
    /// Coded buffers whose encoding never synchronised: the worker synchronises each
    /// boundedly, then destroys it, before the buffers above.
    sync_first: Vec<ffi::VABufferID>,
    context: ffi::VAContextID,
    surfaces: Vec<VASurfaceID>,
    config: ffi::VAConfigID,
    image: Option<VAImage>,
    rgba_image: Option<VAImage>,
}

/// One render node's cleanup queue: its worker's sender (once spawned) and the
/// teardowns retained while no worker could be started. Ownership stays in `retained`
/// until a worker runs an item, so a failed spawn never drops the IDs.
struct DisplayCleanup {
    tx: Option<std::sync::mpsc::Sender<DeferredTeardown>>,
    retained: Vec<DeferredTeardown>,
}

/// Cleanup workers, one per render node. A stalled destroy on one node's display then
/// blocks only that node's reclamation — another node keeps freeing its buffers —
/// while FIFO order within a node still destroys a session's buffers before its
/// context. Workers are daemon threads for the life of the process (a handful of
/// render nodes at most); the map lock is held across each spawn attempt, so a
/// concurrent deferral always sees the spawn result and can retry a transient
/// failure itself instead of skipping its own attempt.
static CLEANUP_WORKERS: std::sync::LazyLock<Mutex<std::collections::HashMap<u32, DisplayCleanup>>> =
    std::sync::LazyLock::new(|| Mutex::new(std::collections::HashMap::new()));

/// Poll `vaSyncBuffer` for `coded` with the same finite bound as
/// [`EncSession::sync_coded`], ignoring the outcome. On the cleanup worker nothing
/// counts the time but the queue behind this item (a stalled driver delays only this
/// node's reclamation), and a buffer whose sync still times out is destroyed anyway:
/// retaining it forever would leak it to the context destroy that follows.
fn sync_bounded(api: &Api, dpy: ffi::VADisplay, coded: ffi::VABufferID) {
    let Some(sync) = api.sync_buffer else { return };
    for _ in 0..30 {
        // SAFETY: `coded` is a live coded buffer of a session on this display.
        let st = unsafe { sync(dpy, coded, 100_000_000) };
        if st != ffi::VA_STATUS_ERROR_TIMEDOUT {
            return;
        }
    }
}

fn run_teardown(mut item: DeferredTeardown) {
    let (api, dpy) = (item.display.api, item.display.dpy);
    // Unsynchronised coded buffers first: synchronise boundedly (collecting the
    // feedback a destroy would otherwise collect untimed), then destroy. Destroying
    // them here — not at the context destroy below — is what releases them: libva
    // requires the client to call `vaDestroyBuffer`.
    for id in &item.sync_first {
        if *id != ffi::VA_INVALID_ID {
            sync_bounded(api, dpy, *id);
        }
    }
    // SAFETY: each object was made on this display by the dropped session and is destroyed
    // once, here; the display `Arc` keeps the display initialised until they are gone.
    unsafe {
        for id in &item.sync_first {
            if *id != ffi::VA_INVALID_ID {
                (api.destroy_buffer)(dpy, *id);
            }
        }
        for id in &item.buffers {
            if *id != ffi::VA_INVALID_ID {
                (api.destroy_buffer)(dpy, *id);
            }
        }
        if let Some(image) = item.image.take() {
            (api.destroy_image)(dpy, image.image_id);
        }
        if let Some(image) = item.rgba_image.take() {
            (api.destroy_image)(dpy, image.image_id);
        }
        if item.context != ffi::VA_INVALID_ID {
            (api.destroy_context)(dpy, item.context);
        }
        if !item.surfaces.is_empty() {
            let n = c_int::try_from(item.surfaces.len()).unwrap_or(0);
            (api.destroy_surfaces)(dpy, item.surfaces.as_mut_ptr(), n);
        }
        if item.config != ffi::VA_INVALID_ID {
            (api.destroy_config)(dpy, item.config);
        }
    }
}

/// Queue a teardown for its node's cleanup worker, starting that worker if needed.
/// Bounded: the map lock, at most one spawn attempt, and channel sends. If the spawn
/// fails the item stays retained (ownership kept) and the next deferral to this node
/// retries; the lock is held across the attempt, so no concurrent deferral can miss
/// a failed start.
fn defer_teardown(item: DeferredTeardown) {
    let node = item.display.node();
    let mut workers = CLEANUP_WORKERS.lock().unwrap_or_else(|e| e.into_inner());
    let entry = workers.entry(node).or_insert(DisplayCleanup { tx: None, retained: Vec::new() });
    if entry.tx.is_none() {
        let (tx, rx) = std::sync::mpsc::channel::<DeferredTeardown>();
        match std::thread::Builder::new().name(format!("vaapi-cleanup-{node}")).spawn(move || {
            while let Ok(item) = rx.recv() {
                run_teardown(item);
            }
        }) {
            Ok(_) => entry.tx = Some(tx),
            Err(_) => {
                entry.retained.push(item);
                return;
            }
        }
    }
    // Send everything retained while no worker ran (oldest first), then this item. A
    // broken channel (the worker thread died) retains the failed item and everything
    // behind it for the next spawn retry instead of dropping the IDs.
    let mut pending: std::collections::VecDeque<DeferredTeardown> = entry.retained.drain(..).collect();
    pending.push_back(item);
    let Some(tx) = entry.tx.take() else {
        // Unreachable after the spawn check above; retain rather than drop, anyway.
        entry.retained.extend(pending);
        return;
    };
    while let Some(it) = pending.pop_front() {
        if let Err(e) = tx.send(it) {
            let mut rest = vec![e.0];
            rest.extend(pending);
            entry.retained = rest;
            return;
        }
    }
    entry.tx = Some(tx);
}

impl Drop for EncSession {
    fn drop(&mut self) {
        // The whole teardown goes to the cleanup worker, always: even with nothing
        // pending, destroying the context can collect outstanding feedback or wait on
        // the driver mutex a concurrent cleanup holds, and Drop must return boundedly
        // (a trial encode dropping its encoder must not hang node selection, and an
        // export session dropped while an earlier cleanup runs must not wait on it).
        // The worker destroys in order — buffers, images, context, surfaces, config —
        // holding an `Arc` clone of the display until done.
        let pending: Vec<ffi::VABufferID> = match self.pending_destroy.lock() {
            Ok(mut pending) => pending.drain(..).collect(),
            Err(_) => Vec::new(),
        };
        // Coded buffers that never synchronised travel separately: the worker
        // synchronises each boundedly before destroying it (see `run_teardown`).
        let unsynced: Vec<ffi::VABufferID> = match self.pending_unsynced_coded.lock() {
            Ok(mut pending) => pending.drain(..).collect(),
            Err(_) => Vec::new(),
        };
        defer_teardown(DeferredTeardown {
            display: self.display.clone(),
            buffers: pending,
            sync_first: unsynced,
            context: std::mem::replace(&mut self.context, ffi::VA_INVALID_ID),
            surfaces: std::mem::take(&mut self.surfaces),
            config: std::mem::replace(&mut self.config, ffi::VA_INVALID_ID),
            image: self.image.take(),
            rgba_image: self.rgba_image.take(),
        });
    }
}

/// One DMABUF object of an exported surface: its file descriptor (owned: closed on drop), its size
/// in bytes and the DRM format modifier the driver decoded the surface with.
#[derive(Debug)]
pub struct DmabufObject {
    pub fd: OwnedFd,
    pub size: u32,
    pub modifier: u64,
}

/// One plane of an exported surface: the DRM format, which object holds it, the offset inside that
/// object and the pitch in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DmabufPlane {
    pub format: u32,
    pub object: usize,
    pub offset: u32,
    pub pitch: u32,
}

/// A decoded surface as DMABUF ([`Display::export_surface`]): what a GPU importer needs to bind the
/// picture as a texture with no GPU → CPU readback. The objects' file descriptors are owned here.
#[derive(Debug)]
pub struct SurfaceDmabuf {
    /// `VA_FOURCC_*` of the whole surface (NV12, P010, …).
    pub fourcc: u32,
    pub width: u32,
    pub height: u32,
    pub objects: Vec<DmabufObject>,
    pub planes: Vec<DmabufPlane>,
}

/// Whether the loaded libva can export a surface as DMABUF (`vaExportSurfaceHandle`, libva 2.1):
/// the prerequisite of a zero-copy GPU path. Checked without opening a display.
pub fn can_export_surface() -> bool {
    matches!(api(), Ok(a) if a.export_surface_handle.is_some())
}

/// Whether this system has a working VA-API driver on a DRM render node (checked once), with the
/// driver's description, or why not.
pub fn probe() -> &'static Result<String, String> {
    // the driver order opens the display (through `open_shared_probe`) before CUDA starts
    let _ = crate::driver_order::ready();
    open_shared_probe()
}

static PROBE: OnceLock<Result<String, String>> = OnceLock::new();

/// [`probe`] without waiting for the driver order: only for [`crate::driver_order`] itself.
pub(crate) fn open_shared_probe() -> &'static Result<String, String> {
    // the display opened to answer is the one sessions share
    PROBE.get_or_init(|| open_shared().map(|d| d.vendor().to_string()))
}

/// Whether the driver decodes `profile` (VLD entrypoint) to the 4:2:0 format of `bits`-bit
/// pictures: a cheap question that makes no session, for deciding whether a decoder can be made
/// before the stream's parameters are known.
pub fn supports(profile: ffi::VAProfile, bits: u32) -> bool {
    let Ok(display) = shared() else { return false };
    let Ok((rt_format, _, _)) = formats(bits) else { return false };
    let mut attr = VAConfigAttrib { type_: ffi::VAConfigAttribRTFormat, value: 0 };
    // SAFETY: `display`'s `dpy` is initialised; `attr` is one live attribute (count 1).
    let st = unsafe { (display.api.get_config_attributes)(display.dpy, profile, ffi::VAEntrypointVLD, &mut attr, 1) };
    display.check(st, "vaGetConfigAttributes").is_ok() && attr.value & rt_format != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh display is only opened for failures a fresh display may fix: a libva call
    /// failing on the shared display, which may have stopped working. A status or message
    /// naming what the driver does not take for this stream is not retried, because a new
    /// display would refuse it the same way (the status suffixes are `Display::check`'s).
    #[test]
    fn fresh_display_may_help_only_for_display_failures() {
        for error in
            ["vaCreateContext: invalid VA display (0x4)", "vaGetConfigAttributes: invalid VA display (0x4)", "vaCreateSurfaces: operation failed (0x8)"]
        {
            assert!(fresh_display_may_help(error), "{error}");
        }
        for error in [
            format!("vaGetConfigAttributes: unsupported profile ({:#x})", ffi::VA_STATUS_ERROR_UNSUPPORTED_PROFILE),
            format!("vaGetConfigAttributes: unsupported entrypoint ({:#x})", ffi::VA_STATUS_ERROR_UNSUPPORTED_ENTRYPOINT),
            format!("vaCreateConfig: unsupported rt format ({:#x})", ffi::VA_STATUS_ERROR_UNSUPPORTED_RT_FORMAT),
            format!("vaCreateContext: resolution not supported ({:#x})", ffi::VA_STATUS_ERROR_RESOLUTION_NOT_SUPPORTED),
            "no VA-API profile for the stream".to_string(),
            "profile 14 does not decode to 8-bit 4:2:0".to_string(),
            "12-bit pictures are not decoded through VA-API".to_string(),
            "picture too wide".to_string(),
            "too many surfaces".to_string(),
        ] {
            assert!(!fresh_display_may_help(&error), "{error}");
        }
    }

    /// `read_segments` over synthetic segments: pins the `size`/`bit_offset` semantics
    /// (bytes are read from `buf + bit_offset/8` up to `buf + size` for byte-aligned
    /// offsets; other offsets, bad statuses and missing buffers are errors, not misreads).
    #[test]
    fn read_segments_honours_offset_status_and_buffer() {
        fn seg(data: &[u8], size: u32, bit_offset: u32, status: u32, next: *mut ffi::VACodedBufferSegment) -> *mut ffi::VACodedBufferSegment {
            let buf = Box::leak(data.to_vec().into_boxed_slice()).as_mut_ptr().cast::<c_void>();
            Box::leak(Box::new(ffi::VACodedBufferSegment {
                size,
                bit_offset,
                status,
                reserved: 0,
                buf,
                next: next.cast::<c_void>(),
                va_reserved: [0; ffi::VA_PADDING_LOW],
            }))
        }
        let null = std::ptr::null_mut();
        // SAFETY: the segments and buffers are leaked synthetics that outlive every call;
        // `read_segments` only reads them.
        unsafe {
            let tail = seg(&[0xEE, 1, 2, 3], 3, 8, 0, null);
            let head = seg(&[9, 8, 7], 3, 0, 0, tail);
            assert_eq!(read_segments(head).unwrap(), vec![9, 8, 7, 1, 2], "bytes from buf + bit_offset/8 up to buf + size, segments concatenated");
            let odd = seg(&[1, 2, 3], 3, 4, 0, null);
            assert!(read_segments(odd).is_err(), "a non-byte-aligned offset is rejected");
            let past = seg(&[1], 1, 16, 0, null);
            assert!(read_segments(past).is_err(), "an offset past the segment size is rejected, not skipped");
            let bad = seg(&[1], 1, 0, ffi::VA_CODED_BUF_STATUS_FRAME_SIZE_OVERFLOW, null);
            assert!(read_segments(bad).is_err(), "an overflow status is rejected");
            let mut missing = seg(&[1, 2], 2, 0, 0, null);
            (*missing).buf = std::ptr::null_mut();
            assert!(read_segments(missing).is_err(), "a missing buffer with nonzero size is rejected");
            let _ = &mut missing;
        }
    }

    /// `EncSession::new` never lands on the shared decoder display: its teardown cleanup
    /// runs on its own handle. Skips without a driver that encodes H.264.
    #[test]
    fn enc_session_new_uses_its_own_display() {
        if probe().is_err() {
            eprintln!("no VA-API driver, skipping");
            return;
        }
        let Ok(session) = EncSession::new(ffi::VAProfileH264Main, ffi::VA_RC_CQP, 8, (320, 240)) else {
            eprintln!("no H.264 encode session here, skipping");
            return;
        };
        let shared = shared().expect("probe opened the shared display");
        assert!(!Arc::ptr_eq(&session.display, &shared), "encoder session must not sit on the shared decoder display");
    }

    /// The DMABUF export describes a decoded surface's planes and hands over its objects: the first
    /// half of the zero-copy path, checked on the real driver. Skips without one (and without
    /// `vaExportSurfaceHandle`).
    #[test]
    fn surface_export_describes_the_planes() {
        let Ok(vendor) = probe() else {
            eprintln!("no VA-API driver, skipping");
            return;
        };
        let Ok(d) = shared() else {
            eprintln!("no shared display, skipping");
            return;
        };
        if !can_export_surface() {
            eprintln!("{vendor}: libva without vaExportSurfaceHandle, skipping");
            return;
        }
        // 8-bit 4:2:0: NV12, two planes (luma, interleaved chroma), at least one byte per sample
        let mut s8 = d.create_surfaces(ffi::VA_RT_FORMAT_YUV420, (64, 64), 1).unwrap();
        {
            let e = d.export_surface(s8[0]).unwrap();
            assert_eq!(e.fourcc, ffi::VA_FOURCC_NV12, "{e:?}");
            assert_eq!((e.width, e.height), (64, 64));
            assert_eq!(e.planes.len(), 2, "{e:?}");
            assert!(e.planes.iter().all(|p| p.pitch >= 64), "{e:?}");
            assert!(e.objects.iter().all(|o| o.size > 0), "{e:?}");
            // the descriptors are real dmabufs: they fstat like any file
            for o in &e.objects {
                let f = File::from(o.fd.try_clone().unwrap());
                assert!(f.metadata().unwrap().len() > 0, "{e:?}");
            }
        }
        d.destroy_surfaces(&mut s8).unwrap();
        // 10-bit 4:2:0: a 10-bit format (P010 or wider), still two planes
        let mut s10 = match d.create_surfaces(ffi::VA_RT_FORMAT_YUV420_10, (64, 64), 1) {
            Ok(s) => s,
            // a driver without 10-bit 4:2:0 surfaces: the 8-bit half above is the whole test
            Err(e) if e.ends_with(&format!("({:#x})", ffi::VA_STATUS_ERROR_UNSUPPORTED_RT_FORMAT)) => {
                eprintln!("{vendor}: no 10-bit 4:2:0 surfaces ({e}), skipping the 10-bit export");
                return;
            }
            Err(e) => panic!("{vendor}: 10-bit surfaces: {e}"),
        };
        {
            let e = d.export_surface(s10[0]).unwrap();
            assert_ne!(e.fourcc, ffi::VA_FOURCC_NV12, "10-bit surface as 8-bit: {e:?}");
            assert_eq!(e.planes.len(), 2, "{e:?}");
            assert!(e.planes.iter().all(|p| p.pitch >= 128), "10-bit pitch in bytes: {e:?}");
            assert!(e.objects.iter().all(|o| o.size > 0), "{e:?}");
            eprintln!("{vendor}: 8-bit NV12 and 10-bit 0x{:08x} exported over DMABUF", e.fourcc);
        }
        d.destroy_surfaces(&mut s10).unwrap();
    }
}
