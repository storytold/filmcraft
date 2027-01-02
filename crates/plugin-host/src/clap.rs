//! CLAP hosting: load a `.clap` module, list its audio effects and their parameters, and run an
//! instance. Written for FilmCraft from the CLAP headers (MIT) through the `clap-sys` bindings.
//!
//! Parameter values are the plug-in's own (`clap_param_info` min..max); changes go to the plug-in
//! as `CLAP_EVENT_PARAM_VALUE` events at the start of the next block.
//!
//! Threads: CLAP's main-thread calls (`init`, the audio-port, parameter and latency queries,
//! `activate`, `deactivate`, `destroy`, `on_main_thread`) all run on a dedicated thread, one per
//! module, that FilmCraft treats as that module's main thread ([`main_thread`]), whichever thread
//! scans, starts or drops an instance; `start_processing`, `process`, `reset` and `stop_processing` run on the
//! renderer's thread that owns the instance (CLAP's audio thread). A plug-in's
//! `request_callback` wakes its main thread, which then calls its `on_main_thread`. Editor windows
//! ([`editor`], Linux) run on their module's main thread too, on an instance of their own, so no
//! plug-in needs the app's own UI thread.
//!
//! Audio ports: the first input and output ports are the main ones (mono or stereo); further
//! ports (side-chains, auxiliary outputs) are given buffers of their declared width, silent inputs
//! and outputs that are not read. A layout outside that (no ports, a main port wider than stereo,
//! more ports or channels than [`MAX_PORTS`] / [`MAX_PORT_CHANNELS`]) is refused.

use std::ffi::{CStr, CString, c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use clap_sys::audio_buffer::clap_audio_buffer;
use clap_sys::entry::clap_plugin_entry;
use clap_sys::events::{CLAP_CORE_EVENT_SPACE_ID, CLAP_EVENT_PARAM_VALUE, clap_event_header, clap_event_param_value, clap_input_events, clap_output_events};
use clap_sys::ext::audio_ports::{CLAP_EXT_AUDIO_PORTS, clap_audio_port_info, clap_plugin_audio_ports};
use clap_sys::ext::latency::{CLAP_EXT_LATENCY, clap_plugin_latency};
use clap_sys::ext::params::{
    CLAP_EXT_PARAMS, CLAP_PARAM_IS_BYPASS, CLAP_PARAM_IS_ENUM, CLAP_PARAM_IS_HIDDEN, CLAP_PARAM_IS_READONLY, CLAP_PARAM_IS_STEPPED, clap_param_info,
    clap_plugin_params,
};
use clap_sys::ext::render::{CLAP_EXT_RENDER, CLAP_RENDER_OFFLINE, clap_plugin_render};
use clap_sys::ext::tail::{CLAP_EXT_TAIL, clap_plugin_tail};
use clap_sys::factory::plugin_factory::{CLAP_PLUGIN_FACTORY_ID, clap_plugin_factory};
use clap_sys::host::clap_host;
use clap_sys::plugin::clap_plugin;
use clap_sys::process::{CLAP_PROCESS_ERROR, clap_process};
use clap_sys::version::{CLAP_VERSION, clap_version_is_compatible};
use filmcraft_project::plugin::{PluginDescriptor, PluginFormat, PluginParam, PluginParamKind};
use filmcraft_render::plugins::PluginInstance;

/// Plug-ins read from one module, at most.
const MAX_PLUGINS: u32 = 256;
/// Parameters listed per plug-in, at most.
const MAX_PARAMS: u32 = 2048;
/// Stepped parameters with more steps than this are numbers, not choices.
const MAX_CHOICES: f64 = 128.0;
/// Audio ports per direction, at most.
const MAX_PORTS: u32 = 16;
/// Channels of one audio port, at most.
const MAX_PORT_CHANNELS: u32 = 64;

#[cfg(target_os = "linux")]
pub(crate) mod editor;
#[cfg(target_os = "linux")]
pub(crate) mod x11;

// ------------------------------------------------------------------ the main thread

type Job = Box<dyn FnOnce() + Send>;

struct MainThread {
    jobs: Mutex<Vec<Job>>,
    /// Set by a plug-in's `request_callback` (see [`Host::callback`]).
    callbacks: AtomicBool,
    /// Its thread, set once it runs.
    thread: OnceLock<std::thread::Thread>,
}

impl MainThread {
    /// Wakes the thread for new jobs or callbacks.
    fn wake(&self) {
        if let Some(t) = self.thread.get() {
            t.unpark();
        }
    }

    /// Whether this is the thread running.
    fn is_current(&self) -> bool {
        self.thread.get().is_some_and(|t| t.id() == std::thread::current().id())
    }
}

/// The live plug-ins' hosts, read and changed on the main thread only.
struct Hosts(Vec<(*const Host, &'static MainThread)>);
// SAFETY: the pointers are only dereferenced on the main thread, while their plug-ins live (a host
// is removed before its plug-in is destroyed, on that thread).
unsafe impl Send for Hosts {}

fn hosts() -> &'static Mutex<Hosts> {
    static H: OnceLock<Mutex<Hosts>> = OnceLock::new();
    H.get_or_init(|| Mutex::new(Hosts(Vec::new())))
}

/// The thread FilmCraft treats as the main thread of the module at `path`, started on first use.
///
/// One per module, and always the same one for a module: a scan that waits in one module's entry
/// code holds up that module only, never another's plug-ins (starting one, restarting one).
/// (Modules stay loaded for the life of the process, so their threads do too.)
fn main_thread(path: &Path) -> Option<&'static MainThread> {
    static M: OnceLock<Mutex<Vec<(PathBuf, &'static MainThread)>>> = OnceLock::new();
    let mut list = M.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, m)) = list.iter().find(|(p, _)| p == path) {
        return Some(m);
    }
    let m: &'static MainThread = Box::leak(Box::new(MainThread { jobs: Mutex::new(Vec::new()), callbacks: AtomicBool::new(false), thread: OnceLock::new() }));
    let spawned = std::thread::Builder::new().name("clap-main".into()).spawn(move || {
        loop {
            let jobs = std::mem::take(&mut *m.jobs.lock().unwrap_or_else(|e| e.into_inner()));
            for job in jobs {
                // a panic in our code must not stop the thread the module's plug-ins need
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
            }
            if m.callbacks.swap(false, Ordering::AcqRel) {
                let _ = std::panic::catch_unwind(|| run_callbacks(m));
            }
            #[cfg(target_os = "linux")]
            if crate::editor::any() {
                crate::editor::tick_all();
                std::thread::park_timeout(crate::editor::TICK);
                continue;
            }
            std::thread::park_timeout(std::time::Duration::from_secs(1));
        }
    });
    match spawned {
        Ok(h) => {
            let _ = m.thread.set(h.thread().clone());
            list.push((path.to_path_buf(), m));
            Some(m)
        }
        Err(e) => {
            log::warn!("CLAP: cannot start the plug-ins' main thread: {e}");
            None
        }
    }
}

/// Calls `on_main_thread` of every plug-in that asked for it (on the main thread).
fn run_callbacks(m: &'static MainThread) {
    let live: Vec<(*const Host, &'static MainThread)> = hosts().lock().unwrap_or_else(|e| e.into_inner()).0.clone();
    // another module's hosts are not touched: its thread may destroy them meanwhile
    for (h, _) in live.into_iter().filter(|(_, of)| std::ptr::eq(*of, m)) {
        // SAFETY: a live host (see `Hosts`) of this thread's module; this is its main thread.
        let h = unsafe { &*h };
        if !h.callback.swap(false, Ordering::AcqRel) {
            continue;
        }
        let p = h.plugin.load(Ordering::Acquire);
        if p.is_null() {
            continue;
        }
        // SAFETY: an initialised plug-in (`plugin` is set after `init`); this is its main thread.
        if let Some(f) = unsafe { (*p).on_main_thread } {
            // SAFETY: as above.
            unsafe { f(p) };
        }
    }
}

/// Runs `f` on a module's main thread and waits for it (at once when already there). `None` when
/// it could not run (`f` panicked).
fn on_main<R: Send + 'static>(m: &'static MainThread, f: impl FnOnce() -> R + Send + 'static) -> Option<R> {
    if m.is_current() {
        return Some(f());
    }
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    m.jobs.lock().unwrap_or_else(|e| e.into_inner()).push(Box::new(move || {
        let _ = tx.send(f());
    }));
    m.wake();
    rx.recv().ok()
}

/// A pointer moved to the main thread for one call.
struct SendPtr(*const clap_plugin);
// SAFETY: only used for calls CLAP allows on the main thread, while the plug-in lives.
unsafe impl Send for SendPtr {}

fn cstr(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: a non-null pointer from the plug-in to a NUL-terminated string.
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

fn read_c8(s: &[c_char]) -> String {
    let bytes: Vec<u8> = s.iter().take_while(|c| **c != 0).map(|c| *c as u8).collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

// ------------------------------------------------------------------ modules

struct Module {
    factory: *const clap_plugin_factory,
    _lib: libloading::Library,
}

// SAFETY: the plug-in factory is thread-safe by the CLAP spec ("[thread-safe]" on every factory
// call); the library is only kept loaded.
unsafe impl Send for Module {}
// SAFETY: as above.
unsafe impl Sync for Module {}

/// Loaded modules, never unloaded (`deinit` is not called: instances may still run).
/// With the identity of each binary as it was loaded ([`crate::folders::identity`]).
fn modules() -> &'static Mutex<Vec<(PathBuf, Option<(u64, std::time::SystemTime)>, Arc<Module>)>> {
    static M: OnceLock<Mutex<Vec<(PathBuf, Option<(u64, std::time::SystemTime)>, Arc<Module>)>>> = OnceLock::new();
    M.get_or_init(Default::default)
}

/// The identity each loaded module's binary had when it was loaded, by path: what
/// [`executable_identity`] reads, under a lock of its own, so that a playback thread never waits
/// for the module list.
fn loaded_identities() -> &'static Mutex<Vec<(PathBuf, Option<(u64, std::time::SystemTime)>)>> {
    static L: OnceLock<Mutex<Vec<(PathBuf, Option<(u64, std::time::SystemTime)>)>>> = OnceLock::new();
    L.get_or_init(Default::default)
}

/// The binary of a `.clap` bundle (macOS) or the file itself.
fn binary_of(path: &Path) -> PathBuf {
    if cfg!(target_os = "macos") && path.is_dir() {
        return crate::bundle::macos_executable(path);
    }
    path.to_path_buf()
}

/// The identity of the module's binary as loaded, or as on disk while it is not loaded.
pub(crate) fn executable_identity(path: &Path) -> Option<(String, u64, u128)> {
    let exe = binary_of(path);
    let list = loaded_identities().lock().unwrap_or_else(|e| e.into_inner());
    let loaded = list.iter().find(|(p, _)| p == path).map(|(_, id)| *id);
    drop(list);
    crate::folders::identity_for_key(&exe, loaded.unwrap_or_else(|| crate::folders::identity(&exe)))
}

/// The module at `path`, loaded on first use. Call on its [`main_thread`]: that makes loads of one
/// module take turns, so the module list is not locked while a library loads and initialises.
fn load(path: &Path) -> Result<Arc<Module>, String> {
    let list = modules().lock().unwrap_or_else(|e| e.into_inner());
    let exe = binary_of(path);
    if let Some((_, loaded, m)) = list.iter().find(|(p, _, _)| p == path) {
        // the module loaded is the one on disk now: never an old binary read as the new version
        if *loaded != crate::folders::identity(&exe) {
            return Err(crate::folders::changed_since_loaded(&exe));
        }
        return Ok(Arc::clone(m));
    }
    drop(list);
    let loaded = crate::folders::identity(&exe);
    // SAFETY: loading a shared library runs its static initialisers. That is inherent to
    // hosting plug-ins; we only load files the scan found in the user's plug-in folders (`Host::instantiate`).
    let lib = unsafe { libloading::Library::new(&exe) }.map_err(|e| e.to_string())?;
    // SAFETY: `clap_entry` is the CLAP export: a `clap_plugin_entry` struct.
    let entry = *unsafe { lib.get::<*const clap_plugin_entry>(b"clap_entry\0") }.map_err(|e| e.to_string())?;
    // SAFETY: a non-null entry lives as long as the library.
    let entry = unsafe { entry.as_ref() }.ok_or("no CLAP entry")?;
    if !clap_version_is_compatible(entry.clap_version) {
        return Err("an incompatible CLAP version".into());
    }
    let path_c = CString::new(path.to_string_lossy().into_owned()).map_err(|_| "bad path")?;
    let (Some(init), Some(get_factory)) = (entry.init, entry.get_factory) else { return Err("an incomplete CLAP entry".into()) };
    // SAFETY: `init` is called once per module, with the plug-in's path.
    if !unsafe { init(path_c.as_ptr()) } {
        return Err("the module did not initialise".into());
    }
    // SAFETY: an initialised entry; the id is a C string.
    let factory = unsafe { get_factory(CLAP_PLUGIN_FACTORY_ID.as_ptr()) }.cast::<clap_plugin_factory>();
    if factory.is_null() {
        // `init` succeeded: `deinit` pairs with it before the library is unloaded
        if let Some(deinit) = entry.deinit {
            // SAFETY: an initialised entry, deinitialised once, while its library is still loaded.
            unsafe { deinit() };
        }
        return Err("the module has no plug-in factory".into());
    }
    let module = Arc::new(Module { factory, _lib: lib });
    modules().lock().unwrap_or_else(|e| e.into_inner()).push((path.to_path_buf(), loaded, Arc::clone(&module)));
    loaded_identities().lock().unwrap_or_else(|e| e.into_inner()).push((path.to_path_buf(), loaded));
    Ok(module)
}

// ------------------------------------------------------------------ the host

/// The `clap_host` given to plug-ins; it offers extensions to editor instances only.
/// `host_data` points at it.
struct Host {
    host: clap_host,
    /// Its module's main thread.
    main: &'static MainThread,
    _strings: [CString; 4],
    /// The plug-in asked for `on_main_thread`.
    callback: AtomicBool,
    /// The plug-in asked to be restarted (deactivated and activated again, e.g. a new latency).
    restart: AtomicBool,
    /// The plug-in, once initialised.
    plugin: AtomicPtr<clap_plugin>,
    /// An editor instance's state ([`editor`]); `None` for a processing one.
    #[cfg(target_os = "linux")]
    gui: Option<Box<editor::Shared>>,
}

unsafe extern "C" fn get_extension(host: *const clap_host, id: *const c_char) -> *const c_void {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: our own `clap_host`, and the C string the plug-in asks for.
        unsafe { editor::extension(host, id) }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (host, id);
        std::ptr::null()
    }
}
unsafe extern "C" fn request_nothing(_host: *const clap_host) {}

/// `request_restart` (any thread): only recorded; the instance restarts before its next block.
unsafe extern "C" fn request_restart(host: *const clap_host) {
    // SAFETY: our own `clap_host`, whose `host_data` is its `Host`, alive while the plug-in is.
    let Some(h) = (unsafe { host.as_ref() }).and_then(|host| unsafe { host.host_data.cast::<Host>().as_ref() }) else { return };
    h.restart.store(true, Ordering::Release);
}

/// `request_callback` (any thread, the audio thread included): no lock, no allocation.
unsafe extern "C" fn request_callback(host: *const clap_host) {
    // SAFETY: our own `clap_host`, whose `host_data` is its `Host`, alive while the plug-in is.
    let Some(h) = (unsafe { host.as_ref() }).and_then(|host| unsafe { host.host_data.cast::<Host>().as_ref() }) else { return };
    h.callback.store(true, Ordering::Release);
    h.main.callbacks.store(true, Ordering::Release);
    h.main.wake();
}

fn new_host(main: &'static MainThread) -> Box<Host> {
    let strings = [c"FilmCraft".to_owned(), c"FilmCraft".to_owned(), c"https://github.com/storytold/filmcraft".to_owned(), c"1".to_owned()];
    let host = clap_host {
        clap_version: CLAP_VERSION,
        host_data: std::ptr::null_mut(),
        name: strings[0].as_ptr(),
        vendor: strings[1].as_ptr(),
        url: strings[2].as_ptr(),
        version: strings[3].as_ptr(),
        get_extension: Some(get_extension),
        request_restart: Some(request_restart),
        request_process: Some(request_nothing),
        request_callback: Some(request_callback),
    };
    let mut h = Box::new(Host {
        host,
        main,
        _strings: strings,
        callback: AtomicBool::new(false),
        restart: AtomicBool::new(false),
        plugin: AtomicPtr::new(std::ptr::null_mut()),
        #[cfg(target_os = "linux")]
        gui: None,
    });
    let at: *mut Host = &mut *h;
    h.host.host_data = at.cast();
    h
}

/// A created plug-in, destroyed on drop (on the main thread).
struct Plugin {
    plugin: *const clap_plugin,
    host: Box<Host>,
    _module: Arc<Module>,
}

// SAFETY: a plug-in is moved between threads, never shared; its main-thread calls are made on
// the main thread (`create` is called there, `Drop` sends `destroy` there).
unsafe impl Send for Plugin {}

impl Plugin {
    /// Creates and initialises the plug-in; call on `main`, the module's main thread.
    fn create(main: &'static MainThread, module: &Arc<Module>, id: &CStr) -> Option<Plugin> {
        Self::create_with(main, module, id, new_host(main))
    }

    /// [`Self::create`] with the host the plug-in is given.
    fn create_with(main: &'static MainThread, module: &Arc<Module>, id: &CStr, host: Box<Host>) -> Option<Plugin> {
        debug_assert!(main.is_current());
        // SAFETY: a valid factory.
        let create = unsafe { (*module.factory).create_plugin }?;
        // SAFETY: a valid factory, host and plug-in id; the host lives as long as the plug-in.
        let plugin = unsafe { create(module.factory, &host.host, id.as_ptr()) };
        if plugin.is_null() {
            return None;
        }
        let host_ptr: *const Host = &*host;
        hosts().lock().unwrap_or_else(|e| e.into_inner()).0.push((host_ptr, main));
        let p = Plugin { plugin, host, _module: Arc::clone(module) };
        // SAFETY: a fresh plug-in; `init` is its first call, on the main thread.
        let init = unsafe { (*plugin).init }?;
        // SAFETY: as above.
        if !unsafe { init(plugin) } {
            return None;
        }
        // from now on its requested callbacks are delivered
        p.host.plugin.store(plugin.cast_mut(), Ordering::Release);
        if p.host.callback.load(Ordering::Acquire) {
            main.callbacks.store(true, Ordering::Release);
        }
        Some(p)
    }

    /// The channel count of every audio port (`input`: the inputs), the main one first; a
    /// plug-in without the extension has one stereo port.
    fn ports(&self, input: bool) -> Result<Vec<u32>, String> {
        let Some(ports) = self.extension::<clap_plugin_audio_ports>(CLAP_EXT_AUDIO_PORTS) else { return Ok(vec![2]) };
        let (Some(count), Some(get)) = (ports.count, ports.get) else { return Err("incomplete audio ports".into()) };
        let side = if input { "inputs" } else { "outputs" };
        // SAFETY: a valid plug-in and its own extension, on the main thread.
        let n = unsafe { count(self.plugin, input) };
        if n == 0 || n > MAX_PORTS {
            return Err(format!("{n} audio {side} ports (FilmCraft runs effects with 1 to {MAX_PORTS})"));
        }
        let mut out = Vec::new();
        for i in 0..n {
            // SAFETY: plain data; all-zero is valid.
            let mut info: clap_audio_port_info = unsafe { std::mem::zeroed() };
            // SAFETY: an index below the count; `info` is writable.
            if !unsafe { get(self.plugin, i, input, &mut info) } {
                return Err(format!("audio {side} port {i} could not be read"));
            }
            if info.channel_count > MAX_PORT_CHANNELS {
                return Err(format!("audio {side} port {i} has {} channels", info.channel_count));
            }
            out.push(info.channel_count);
        }
        // the main port is the first (CLAP_AUDIO_PORT_IS_MAIN, "always at index 0")
        if !(1..=2).contains(&out[0]) {
            return Err(format!("its main audio {side} have {} channels (FilmCraft runs mono and stereo effects)", out[0]));
        }
        Ok(out)
    }

    fn extension<T>(&self, id: &CStr) -> Option<&T> {
        // SAFETY: a valid plug-in.
        let get = unsafe { (*self.plugin).get_extension }?;
        // SAFETY: a valid, initialised plug-in; the result is the extension's struct of type `T`
        // (by the id) or null, valid while the plug-in lives.
        unsafe { get(self.plugin, id.as_ptr()).cast::<T>().as_ref() }
    }

    /// Tells the plug-in (through `clap.render`, when it has it) that what it renders is not
    /// heard as it runs. One that can only run in real time is left so; so is one that refuses.
    /// Call on the main thread, before `activate`.
    fn render_offline(&self) {
        let Some(render) = self.extension::<clap_plugin_render>(CLAP_EXT_RENDER) else { return };
        // SAFETY: a valid plug-in and its own extension, on the main thread.
        if render.has_hard_realtime_requirement.is_some_and(|f| unsafe { f(self.plugin) }) {
            return;
        }
        if let Some(set) = render.set {
            // SAFETY: as above.
            unsafe { set(self.plugin, CLAP_RENDER_OFFLINE) };
        }
    }

    fn params(&self) -> Vec<PluginParam> {
        let Some(ext) = self.extension::<clap_plugin_params>(CLAP_EXT_PARAMS) else { return Vec::new() };
        let (Some(count), Some(get_info)) = (ext.count, ext.get_info) else { return Vec::new() };
        // SAFETY: a valid plug-in and its own extension.
        let n = unsafe { count(self.plugin) }.min(MAX_PARAMS);
        let mut out = Vec::new();
        for i in 0..n {
            // SAFETY: plain data; all-zero is valid.
            let mut info: clap_param_info = unsafe { std::mem::zeroed() };
            // SAFETY: an index below the count; `info` is writable.
            if !unsafe { get_info(self.plugin, i, &mut info) } {
                continue;
            }
            if info.flags & (CLAP_PARAM_IS_HIDDEN | CLAP_PARAM_IS_READONLY | CLAP_PARAM_IS_BYPASS) != 0 {
                continue;
            }
            let (min, max) = (info.min_value, info.max_value);
            if !(min.is_finite() && max.is_finite()) || max < min {
                continue;
            }
            let stepped = info.flags & CLAP_PARAM_IS_STEPPED != 0;
            let kind = if stepped && min == 0.0 && max == 1.0 && info.flags & CLAP_PARAM_IS_ENUM == 0 {
                PluginParamKind::Toggle
            } else if stepped && max - min <= MAX_CHOICES {
                let options = (min.round() as i64..=max.round() as i64)
                    .map(|v| (self.value_text(ext, info.id, v as f64).unwrap_or_else(|| v.to_string()), v as f64))
                    .collect();
                PluginParamKind::Choice { options }
            } else {
                PluginParamKind::Number { unit: String::new(), integer: stepped }
            };
            let default = if info.default_value.is_finite() { info.default_value.clamp(min, max) } else { min };
            out.push(PluginParam { id: info.id.to_string(), name: read_c8(&info.name), min, max, default, kind, display: Vec::new() });
        }
        out
    }

    fn value_text(&self, ext: &clap_plugin_params, id: u32, value: f64) -> Option<String> {
        let f = ext.value_to_text?;
        let mut buf = [0 as c_char; 128];
        // SAFETY: a valid plug-in; `buf` is writable for its length.
        unsafe { f(self.plugin, id, value, buf.as_mut_ptr(), buf.len() as u32) }.then(|| read_c8(&buf)).filter(|s| !s.is_empty())
    }
}

impl Drop for Plugin {
    fn drop(&mut self) {
        let host: *const Host = &*self.host;
        let p = SendPtr(self.plugin);
        let host = HostPtr(host);
        let main = self.host.main;
        let destroyed = on_main(main, move || {
            let (p, host) = (p, host);
            // no callback after this point
            hosts().lock().unwrap_or_else(|e| e.into_inner()).0.retain(|(h, _)| !std::ptr::eq(*h, host.0));
            // SAFETY: a valid plug-in, deactivated by its owner; `destroy` is its last call, on
            // the main thread.
            if let Some(destroy) = unsafe { (*p.0).destroy } {
                // SAFETY: as above.
                unsafe { destroy(p.0) };
            }
        });
        if destroyed.is_none() {
            // never leave a host pointer to freed memory behind (the plug-in is leaked instead)
            hosts().lock().unwrap_or_else(|e| e.into_inner()).0.retain(|(h, _)| !std::ptr::eq(*h, host.0));
            std::mem::forget(std::mem::replace(&mut self.host, new_host(main)));
        }
    }
}

/// A host pointer moved to the main thread for one call.
#[derive(Clone, Copy)]
struct HostPtr(*const Host);
// SAFETY: only compared and removed from `Hosts`.
unsafe impl Send for HostPtr {}

// ------------------------------------------------------------------ scanning

/// The audio effects in one `.clap` module (read on the main thread).
pub(crate) fn scan(path: &Path) -> Result<(Vec<PluginDescriptor>, Vec<String>), String> {
    let path = path.to_path_buf();
    let main = main_thread(&path).ok_or("no thread to scan on")?;
    on_main(main, move || scan_here(main, &path)).unwrap_or_else(|| Err("the scan failed".into()))
}

fn scan_here(main: &'static MainThread, path: &Path) -> Result<(Vec<PluginDescriptor>, Vec<String>), String> {
    let module = load(path)?;
    let f = module.factory;
    // SAFETY: a valid factory (thread-safe calls).
    let (Some(count), Some(get_desc)) = (unsafe { (*f).get_plugin_count }, unsafe { (*f).get_plugin_descriptor }) else {
        return Err("an incomplete plug-in factory".into());
    };
    // SAFETY: as above.
    let n = unsafe { count(f) }.min(MAX_PLUGINS);
    let mut out = Vec::new();
    let mut refused = Vec::new();
    for i in 0..n {
        // SAFETY: an index below the count; the descriptor lives as long as the module.
        let Some(d) = (unsafe { get_desc(f, i).as_ref() }) else { continue };
        let mut features = Vec::new();
        let mut at = d.features;
        while !at.is_null() && features.len() < 64 {
            // SAFETY: a null-terminated array of C strings.
            let p = unsafe { *at };
            if p.is_null() {
                break;
            }
            features.push(cstr(p));
            // SAFETY: still inside the array (its terminator was not reached).
            at = unsafe { at.add(1) };
        }
        if features.iter().any(|x| x == "instrument" || x == "note-effect") {
            continue;
        }
        let id = cstr(d.id);
        let Ok(id_c) = CString::new(id.clone()) else { continue };
        let Some(plugin) = Plugin::create(main, &module, &id_c) else { continue };
        let (inputs, outputs) = match (plugin.ports(true), plugin.ports(false)) {
            (Ok(i), Ok(o)) => (i[0], o[0]),
            (Err(e), _) | (_, Err(e)) => {
                refused.push(format!("{}: {e}", cstr(d.name)));
                continue;
            }
        };
        out.push(PluginDescriptor {
            format: PluginFormat::Clap,
            uid: id,
            name: cstr(d.name),
            vendor: cstr(d.vendor),
            version: cstr(d.version),
            path: path.to_string_lossy().into_owned(),
            params: plugin.params(),
            inputs,
            outputs,
            native_layout: String::new(),
        });
    }
    // the effects it runs, and why the others were left out
    Ok((out, refused))
}

// ------------------------------------------------------------------ processing

/// The parameter events of one block.
struct Events {
    list: Vec<clap_event_param_value>,
}

unsafe extern "C" fn events_size(list: *const clap_input_events) -> u32 {
    // SAFETY: our own list, whose `ctx` is the `Events` of the running instance.
    unsafe { (*list).ctx.cast::<Events>().as_ref() }.map_or(0, |e| e.list.len() as u32)
}

unsafe extern "C" fn events_get(list: *const clap_input_events, index: u32) -> *const clap_event_header {
    // SAFETY: as in `events_size`.
    let Some(e) = (unsafe { (*list).ctx.cast::<Events>().as_ref() }) else { return std::ptr::null() };
    e.list.get(index as usize).map_or(std::ptr::null(), |ev| (ev as *const clap_event_param_value).cast())
}

unsafe extern "C" fn events_push(_list: *const clap_output_events, _event: *const clap_event_header) -> bool {
    true // a processing instance's own parameter changes are not taken back (the editor has its own instance)
}

/// Adds `value` for parameter `id` to `list`, replacing one already waiting.
fn push_param(list: &mut Vec<clap_event_param_value>, id: u32, value: f64) {
    if let Some(e) = list.iter_mut().find(|e| e.param_id == id) {
        e.value = value;
        return;
    }
    list.push(clap_event_param_value {
        header: clap_event_header {
            size: std::mem::size_of::<clap_event_param_value>() as u32,
            time: 0,
            space_id: CLAP_CORE_EVENT_SPACE_ID,
            type_: CLAP_EVENT_PARAM_VALUE,
            flags: 0,
        },
        param_id: id,
        cookie: std::ptr::null_mut(),
        note_id: -1,
        port_index: -1,
        channel: -1,
        key: -1,
        value,
    });
}

/// Buffers for every audio port of one direction, and the `clap_audio_buffer`s pointing at them.
struct Ports {
    data: Vec<Vec<Vec<f32>>>,
    /// The channel pointers `buffers` point at (kept alive here).
    _ptrs: Vec<Vec<*mut f32>>,
    buffers: Vec<clap_audio_buffer>,
}

impl Ports {
    fn new(widths: &[u32], max_block: usize) -> Ports {
        let mut data: Vec<Vec<Vec<f32>>> = widths.iter().map(|w| (0..*w).map(|_| vec![0.0; max_block]).collect()).collect();
        let mut ptrs: Vec<Vec<*mut f32>> = data.iter_mut().map(|port| port.iter_mut().map(|c| c.as_mut_ptr()).collect()).collect();
        // the channel buffers and pointer lists are never resized: these pointers stay valid
        let buffers = ptrs
            .iter_mut()
            .map(|p| clap_audio_buffer { data32: p.as_mut_ptr(), data64: std::ptr::null_mut(), channel_count: p.len() as u32, latency: 0, constant_mask: 0 })
            .collect();
        Ports { data, _ptrs: ptrs, buffers }
    }
}

struct ClapInstance {
    /// `None` only while dropping.
    plugin: Option<Plugin>,
    raw: *const clap_plugin,
    ids: Vec<u32>,
    events: Box<Events>,
    in_events: clap_input_events,
    out_events: clap_output_events,
    ins: Ports,
    outs: Ports,
    steady: i64,
    latency: usize,
    processing: bool,
    sample_rate: f32,
    max_block: usize,
    /// A restart failed (or its new layout cannot run): the audio passes through. Why, for
    /// [`PluginInstance::failure`].
    broken: Option<&'static str>,
    /// Why the last block was not processed (start or process failed), for
    /// [`PluginInstance::block_failure`].
    dry: Option<&'static str>,
    /// Activated (and not deactivated since): only then does `Drop` deactivate it.
    active: bool,
}

// SAFETY: one thread at a time drives the instance (the renderer moves it but never shares it);
// the pointers point into the instance's own buffers; main-thread calls go to the main thread.
unsafe impl Send for ClapInstance {}

pub(crate) fn instantiate(d: &PluginDescriptor, sample_rate: f32, channels: usize, max_block: usize, offline: bool) -> Result<Box<dyn PluginInstance>, String> {
    let _ = channels;
    let d = d.clone();
    let main = main_thread(Path::new(&d.path)).ok_or("no thread to start it on")?;
    on_main(main, move || instantiate_here(main, &d, sample_rate, max_block, offline)).unwrap_or_else(|| Err("starting the plug-in failed".into()))
}

/// Creates, checks and activates the plug-in (on the main thread).
fn instantiate_here(
    main: &'static MainThread,
    d: &PluginDescriptor,
    sample_rate: f32,
    max_block: usize,
    offline: bool,
) -> Result<Box<dyn PluginInstance>, String> {
    let module = load(Path::new(&d.path))?;
    let id = CString::new(d.uid.clone()).map_err(|_| "bad plug-in id")?;
    let plugin = Plugin::create(main, &module, &id).ok_or("the plug-in could not be created")?;
    let (ins, outs) = (plugin.ports(true)?, plugin.ports(false)?);
    if offline {
        plugin.render_offline();
    }
    // SAFETY: a valid plug-in.
    let activate = unsafe { (*plugin.plugin).activate }.ok_or("no activate")?;
    // SAFETY: an initialised, inactive plug-in, on the main thread.
    if !unsafe { activate(plugin.plugin, f64::from(sample_rate), 1, max_block as u32) } {
        return Err("the plug-in did not start".into());
    }
    let latency = plugin.extension::<clap_plugin_latency>(CLAP_EXT_LATENCY).and_then(|l| l.get).map_or(0, |get| {
        // SAFETY: an active plug-in and its own extension, on the main thread.
        unsafe { get(plugin.plugin) as usize }
    });
    let ids = d.params.iter().map(|p| p.id.parse::<u32>().unwrap_or(u32::MAX)).collect();
    let mut events = Box::new(Events { list: Vec::with_capacity(d.params.len()) });
    let ctx: *mut Events = &mut *events;
    let raw = plugin.plugin;
    Ok(Box::new(ClapInstance {
        plugin: Some(plugin),
        raw,
        ids,
        events,
        in_events: clap_input_events { ctx: ctx.cast(), size: Some(events_size), get: Some(events_get) },
        out_events: clap_output_events { ctx: std::ptr::null_mut(), try_push: Some(events_push) },
        ins: Ports::new(&ins, max_block),
        outs: Ports::new(&outs, max_block),
        steady: 0,
        latency,
        processing: false,
        sample_rate,
        max_block,
        broken: None,
        dry: None,
        active: true,
    }))
}

impl ClapInstance {
    /// What the plug-in asked for with `request_restart`: stop, deactivate and activate again on
    /// the main thread, then read its ports and latency anew (they may have changed). Rare; the
    /// renderer's thread waits for it.
    fn restart(&mut self) {
        let p = self.raw;
        if self.processing {
            // SAFETY: a processing plug-in, stopped on the thread that processed.
            if let Some(stop) = unsafe { (*p).stop_processing } {
                // SAFETY: as above.
                unsafe { stop(p) };
            }
            self.processing = false;
        }
        let Some(plugin) = self.plugin.take() else {
            self.broken = Some("it could not restart");
            return;
        };
        let (sr, max_block) = (self.sample_rate, self.max_block);
        let restarted = on_main(plugin.host.main, move || {
            let pp = plugin.plugin;
            // SAFETY: an active, stopped plug-in, on the main thread.
            if let Some(deactivate) = unsafe { (*pp).deactivate } {
                // SAFETY: as above.
                unsafe { deactivate(pp) };
            }
            let ports = plugin.ports(true).and_then(|i| plugin.ports(false).map(|o| (i, o)));
            // SAFETY: an initialised, inactive plug-in, on the main thread.
            let active = ports.is_ok() && unsafe { (*pp).activate }.is_some_and(|a| unsafe { a(pp, f64::from(sr), 1, max_block as u32) });
            let latency = plugin.extension::<clap_plugin_latency>(CLAP_EXT_LATENCY).and_then(|l| l.get).filter(|_| active).map_or(0, |get| {
                // SAFETY: an active plug-in and its own extension, on the main thread.
                unsafe { get(pp) as usize }
            });
            (plugin, ports.ok().filter(|_| active), latency)
        });
        match restarted {
            // a main port wider than stereo cannot run (as at the scan): pass through
            Some((plugin, Some((ins, outs)), _)) if ins.first().or(outs.first()).is_some_and(|&w| w > 2) => {
                self.plugin = Some(plugin);
                self.broken = Some("after a restart its main ports are wider than stereo");
            }
            Some((plugin, Some((ins, outs)), latency)) => {
                self.plugin = Some(plugin);
                if self.ins.buffers.iter().map(|b| b.channel_count).ne(ins.iter().copied()) {
                    self.ins = Ports::new(&ins, max_block);
                }
                if self.outs.buffers.iter().map(|b| b.channel_count).ne(outs.iter().copied()) {
                    self.outs = Ports::new(&outs, max_block);
                }
                self.latency = latency;
            }
            Some((plugin, None, _)) => {
                // not active again: its drop must not deactivate it a second time
                self.plugin = Some(plugin);
                self.broken = Some("it did not start again after a restart");
                self.active = false;
            }
            None => self.broken = Some("its restart did not complete"),
        }
    }
}

impl PluginInstance for ClapInstance {
    fn set_param(&mut self, index: usize, value: f64) {
        let Some(&id) = self.ids.get(index) else { return };
        if id == u32::MAX {
            return;
        }
        push_param(&mut self.events.list, id, value);
    }

    fn process(&mut self, channels: &mut [&mut [f32]]) {
        self.dry = None;
        let block = self.ins.data[0].first().map_or(0, Vec::len);
        let n = channels.iter().map(|c| c.len()).min().unwrap_or(0).min(block);
        if n == 0 || channels.is_empty() {
            return;
        }
        if self.plugin.as_ref().is_some_and(|pl| pl.host.restart.swap(false, Ordering::AcqRel)) {
            self.restart();
        }
        if self.broken.is_some() {
            return;
        }
        let p = self.raw;
        if !self.processing {
            // SAFETY: an active plug-in; `start_processing` precedes the first `process` (audio thread).
            let start = unsafe { (*p).start_processing };
            // SAFETY: as above.
            self.processing = start.is_none_or(|f| unsafe { f(p) });
            if !self.processing {
                self.dry = Some("it did not start processing");
                return;
            }
        }
        let width = self.ins.data[0].len();
        for (i, buf) in self.ins.data[0].iter_mut().enumerate() {
            crate::feed(&mut buf[..n], channels, i, width);
        }
        // side-chain and other inputs are silent (a plug-in may have used them as scratch)
        for port in self.ins.data.iter_mut().skip(1) {
            port.iter_mut().for_each(|c| c[..n].fill(0.0));
        }
        let data = clap_process {
            steady_time: self.steady,
            frames_count: n as u32,
            transport: std::ptr::null(),
            audio_inputs: self.ins.buffers.as_ptr(),
            audio_outputs: self.outs.buffers.as_mut_ptr(),
            audio_inputs_count: self.ins.buffers.len() as u32,
            audio_outputs_count: self.outs.buffers.len() as u32,
            in_events: &self.in_events,
            out_events: &self.out_events,
        };
        // SAFETY: a valid plug-in.
        let Some(process) = (unsafe { (*p).process }) else {
            self.dry = Some("it has no process function");
            return;
        };
        // SAFETY: a processing plug-in; every pointer in `data` points at buffers and lists this
        // instance owns (one buffer per declared port, of its declared width), valid for `n`
        // frames, for the duration of the call.
        let status = unsafe { process(p, &data) };
        self.steady += n as i64;
        if status == CLAP_PROCESS_ERROR {
            // the values it may not have read go again with the next block (one per parameter,
            // the latest: the list never grows past the parameters)
            self.dry = Some("it could not process a block");
            return;
        }
        self.events.list.clear();
        let main = &self.outs.data[0];
        let outs = main.len();
        // a mono plug-in fills a stereo pair; channels past the plug-in's (5.1 surrounds) pass through
        let fill = if outs == 1 { 2 } else { outs };
        for (i, ch) in channels.iter_mut().enumerate().take(fill) {
            if let Some(src) = main.get(i.min(outs.saturating_sub(1))) {
                ch[..n].copy_from_slice(&src[..n]);
            }
        }
    }

    fn reset(&mut self) {
        // CLAP resets only an active plug-in (a failed restart leaves it inactive or gone)
        if !self.active || self.plugin.is_none() {
            return;
        }
        let p = self.raw;
        // SAFETY: a valid, active plug-in; `reset` clears its buffers (audio thread).
        if let Some(reset) = unsafe { (*p).reset } {
            // SAFETY: as above.
            unsafe { reset(p) };
        }
    }

    /// A restart asked for during the settling block runs now, so the latency the renderer reads
    /// next is the restarted one.
    fn refresh_latency(&mut self) {
        if self.plugin.as_ref().is_some_and(|pl| pl.host.restart.swap(false, Ordering::AcqRel)) {
            self.restart();
        }
    }

    fn output_channels(&self) -> usize {
        // a mono plug-in fills a stereo pair
        match self.outs.data.first().map_or(0, Vec::len) {
            1 => 2,
            n => n,
        }
    }

    fn latency(&self) -> usize {
        self.latency
    }

    /// Read each time: it may follow the settings, and CLAP allows the call on the audio thread.
    fn tail(&self) -> Option<usize> {
        let plugin = self.plugin.as_ref().filter(|_| self.active)?;
        let get = plugin.extension::<clap_plugin_tail>(CLAP_EXT_TAIL)?.get?;
        // SAFETY: an active plug-in and its own extension, on the thread that processes.
        let samples = unsafe { get(plugin.plugin) };
        // INT32_MAX or more: a tail that never ends
        (samples < i32::MAX as u32).then_some(samples as usize)
    }

    fn reusable(&self) -> bool {
        self.broken.is_none() && self.active && self.plugin.is_some()
    }

    fn failure(&self) -> Option<&str> {
        self.broken
    }

    fn block_failure(&self) -> Option<&str> {
        self.dry
    }

    fn values_pending(&self) -> bool {
        // values a failed (or not started) block left unread go with the next block
        !self.events.list.is_empty()
    }
}

impl Drop for ClapInstance {
    fn drop(&mut self) {
        let p = self.raw;
        if self.processing {
            // SAFETY: a processing plug-in; `stop_processing` is an audio-thread call, made by the
            // thread that processed.
            if let Some(stop) = unsafe { (*p).stop_processing } {
                // SAFETY: as above.
                unsafe { stop(p) };
            }
        }
        let Some(plugin) = self.plugin.take() else { return };
        let p = SendPtr(p);
        let active = self.active;
        // `deactivate` (when active) and then `destroy` (the plug-in's drop) on the main thread
        let _ = on_main(plugin.host.main, move || {
            let p = p;
            if active {
                // SAFETY: an active, stopped plug-in, on the main thread.
                if let Some(deactivate) = unsafe { (*p.0).deactivate } {
                    // SAFETY: as above.
                    unsafe { deactivate(p.0) };
                }
            }
            drop(plugin);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_executable_identity_does_not_wait_for_a_module_loading() {
        // whoever holds the module list, a playback thread does not wait for it
        let held = modules().lock().unwrap_or_else(|e| e.into_inner());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = executable_identity(Path::new("/nonexistent/identity-test"));
            let _ = tx.send(());
        });
        let answered = rx.recv_timeout(std::time::Duration::from_secs(5)).is_ok();
        drop(held);
        assert!(answered, "the identity is read without the module list's lock");
    }
}
