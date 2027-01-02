//! VST3 hosting: load a `.vst3` module, list its audio effect classes and their parameters, and
//! run an instance.
//!
//! Parts of this module are ported from SoundCraft's `soundcraft-vst3-host` (module loading and
//! entry, class enumeration, instance creation): <https://github.com/storytold/soundcraft>, commit
//! f50dafed75c4b335c743eb783908d21df5a549da, `crates/vst3-host/src/ffi/module.rs`,
//! Copyright the SoundCraft contributors, MIT OR Apache-2.0 (changed: no editor, no connection
//! proxies, no module thread; see ATTRIBUTION.md). The bindings are the `vst3` crate's, generated
//! from Steinberg's MIT-licensed VST 3 SDK headers.
//!
//! Only the processing half of a plug-in runs while rendering: the component (`IComponent` and
//! `IAudioProcessor`) gets parameter changes through `IParameterChanges`, as VST3 hosts send
//! automation. The edit controller is created only while scanning, to read the parameter list.
//! Parameter values sent to the plug-in are VST3's normalized 0–1 values; stepped parameters are
//! toggles or choices labelled with the plug-in's own text. For a continuous parameter the scan
//! reads the plug-in's text (`getParamStringByValue`) at [`DISPLAY_POINTS`] evenly spaced values;
//! when every text starts with a number and the numbers run one way, FilmCraft shows and stores
//! those numbers with the text's unit (`−24.0 dB`), else the controller's plain values
//! (`normalizedParamToPlain`) when they differ from 0–1, else 0–1 itself
//! ([`filmcraft_project::plugin::PluginParam::display`]).

use std::collections::HashMap;
use std::ffi::{c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use filmcraft_project::plugin::{PluginDescriptor, PluginFormat, PluginParam, PluginParamKind};
use filmcraft_render::plugins::PluginInstance;
use vst3::Steinberg::Vst::{
    AudioBusBuffers, AudioBusBuffers__type0, BusDirections_, BusInfo, IAttributeList, IAttributeListTrait, IAudioProcessor, IAudioProcessorTrait, IComponent,
    IComponentTrait, IConnectionPoint, IConnectionPointTrait, IEditController, IEditControllerTrait, IHostApplication, IHostApplicationTrait, IMessage,
    IMessageTrait, IParamValueQueue, IParamValueQueueTrait, IParameterChanges, IParameterChangesTrait, MediaTypes_, ParameterInfo,
    ParameterInfo_::ParameterFlags_, ProcessContext, ProcessData, ProcessModes_, ProcessSetup, SpeakerArr, SpeakerArrangement, String128, SymbolicSampleSizes_,
    TChar,
};
use vst3::Steinberg::{
    FUnknown, IPluginBaseTrait, IPluginFactory, IPluginFactory2, IPluginFactory2Trait, IPluginFactoryTrait, PClassInfo, PClassInfo2, TUID, int32,
    kInvalidArgument, kResultFalse, kResultOk, tresult,
};
use vst3::{Class, ComPtr, ComWrapper, Interface};

/// The factory class category of audio processors.
const AUDIO_MODULE_CLASS: &str = "Audio Module Class";
/// Classes read from one module, at most.
const MAX_CLASSES: i32 = 256;
/// Parameters listed per plug-in, at most.
const MAX_PARAMS: i32 = 2048;
/// Stepped parameters with more steps than this are numbers, not choices.
const MAX_CHOICES: i32 = 128;

fn ok(r: tresult) -> bool {
    r == kResultOk
}

fn read_c8(s: &[c_char]) -> String {
    let bytes: Vec<u8> = s.iter().take_while(|c| **c != 0).map(|c| *c as u8).collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

fn read_c16(s: &String128) -> String {
    let units: Vec<u16> = s.iter().take_while(|c| **c != 0).copied().collect();
    String::from_utf16_lossy(&units)
}

/// How many plug-in values a continuous parameter's text is read at.
const DISPLAY_POINTS: usize = 33;

/// The number a parameter text starts with and the unit after it (`"-24.0 dB"` → −24, `"dB"`;
/// `"1.2 kHz"` → 1200, `"Hz"`).
fn text_number(text: &str) -> Option<(f64, String)> {
    let t = text.trim().replace('\u{2212}', "-");
    let end = t.char_indices().find(|&(i, c)| !(c.is_ascii_digit() || c == '.' || ((c == '-' || c == '+') && i == 0))).map_or(t.len(), |(i, _)| i);
    let value: f64 = t.get(..end)?.parse().ok()?;
    let unit = t.get(end..)?.trim();
    let (scale, unit) = match unit.strip_prefix('k') {
        Some(rest) if rest.chars().next().is_some_and(char::is_alphabetic) => (1000.0, rest),
        _ => (1.0, unit),
    };
    (value.is_finite()).then(|| (value * scale, unit.to_string()))
}

/// Whether `v` runs one way from its first value to a different last one.
fn monotonic(v: &[f64]) -> bool {
    let (Some(first), Some(last)) = (v.first(), v.last()) else { return false };
    first != last && (v.windows(2).all(|w| w[1] >= w[0]) || v.windows(2).all(|w| w[1] <= w[0]))
}

/// Words a two-state parameter shows for off and on (lower case).
const OFF_ON: [(&str, &str); 6] = [("off", "on"), ("0", "1"), ("false", "true"), ("no", "yes"), ("disabled", "enabled"), ("bypassed", "active")];

/// A stepped parameter from its texts at each step (`texts[s]` at `s / steps`): a switch when it
/// has two steps that read as off and on (or no text), else a choice listing the plug-in's words,
/// as LV2 enumerations are (a "1 band" / "4 bands" parameter is a list, not a check box).
fn stepped_kind(texts: &[String]) -> PluginParamKind {
    let steps = texts.len().saturating_sub(1).max(1);
    if let [off, on] = texts {
        let (off, on) = (off.trim().to_lowercase(), on.trim().to_lowercase());
        if (off.is_empty() && on.is_empty()) || OFF_ON.iter().any(|(a, b)| off == *a && on == *b) {
            return PluginParamKind::Toggle;
        }
    }
    let options = texts
        .iter()
        .enumerate()
        .map(|(s, t)| {
            let t = t.trim();
            (if t.is_empty() { s.to_string() } else { t.to_string() }, s as f64 / steps as f64)
        })
        .collect();
    PluginParamKind::Choice { options }
}

/// Points of a logarithmic scale's table.
const LOG_POINTS: usize = 257;

/// Text is rounded (`"28"` for 28.125): numbers that follow a straight line, or a logarithmic
/// one, to within the rounding become that exact line, so a value shows as the plug-in means it.
fn tidy(numbers: Vec<f64>) -> Vec<f64> {
    let (Some(&a), Some(&b)) = (numbers.first(), numbers.last()) else { return numbers };
    let n = (numbers.len() - 1).max(1) as f64;
    let t = |i: usize| i as f64 / n;
    let tolerance = 0.01 * (b - a).abs();
    if numbers.iter().enumerate().all(|(i, v)| (v - (a + (b - a) * t(i))).abs() <= tolerance) {
        return vec![a, b];
    }
    if a > 0.0 && b > 0.0 {
        let (la, lb) = (a.ln(), b.ln());
        if numbers.iter().enumerate().all(|(i, v)| *v > 0.0 && (v.ln() - (la + (lb - la) * t(i))).abs() <= 0.01) {
            // dense enough that reading between two points misses the curve by well under the text's
            // last digit (33 points put a 120 Hz default at 120.06)
            let n = (LOG_POINTS - 1) as f64;
            return (0..LOG_POINTS).map(|i| (la + (lb - la) * i as f64 / n).exp()).collect();
        }
    }
    numbers
}

/// Whether `v` has two or more values, each above (or each below) the one before.
fn strictly_monotonic(v: &[f64]) -> bool {
    v.len() >= 2 && (v.windows(2).all(|w| w[1] > w[0]) || v.windows(2).all(|w| w[1] < w[0]))
}

/// The shown numbers and unit of a continuous parameter, from its texts at evenly spaced values
/// (see the module docs); `None` keeps 0–1.
fn display_table(texts: &[String], plain: &[f64], units: &str) -> Option<(Vec<f64>, String)> {
    let read: Option<Vec<(f64, String)>> = texts.iter().map(|t| text_number(t)).collect();
    if let Some(read) = read {
        let numbers: Vec<f64> = read.iter().map(|r| r.0).collect();
        let unit = read.iter().map(|r| r.1.as_str()).find(|u| !u.is_empty()).unwrap_or(units);
        let one_unit = read.iter().all(|r| r.1.is_empty() || r.1 == unit);
        let table = if one_unit && monotonic(&numbers) { tidy(numbers) } else { Vec::new() };
        // read back exactly: a flat step left after tidying (rounded text that is no line) would map two
        // plug-in values to one shown number
        if strictly_monotonic(&table) {
            return Some((table, if unit.is_empty() { units.to_string() } else { unit.to_string() }));
        }
    }
    let n = plain.len().saturating_sub(1).max(1) as f64;
    let identity = plain.iter().enumerate().all(|(i, p)| (p - i as f64 / n).abs() < 1e-9);
    (plain.len() >= 2 && !identity && plain.iter().all(|p| p.is_finite()) && strictly_monotonic(plain)).then(|| (plain.to_vec(), units.to_string()))
}

fn tuid_bytes(t: &TUID) -> [u8; 16] {
    let mut out = [0u8; 16];
    for (o, b) in out.iter_mut().zip(t.iter()) {
        *o = *b as u8;
    }
    out
}

/// A VST3 enum constant as the `int32` the interfaces take (the bindings type the constants `u32`
/// on Linux and macOS and `i32` on Windows, as the C compilers do).
fn int(v: impl Into<i64>) -> i32 {
    v.into() as i32
}

/// The GUID byte swap: the first 4-byte group reversed, the next two 2-byte groups swapped (it
/// undoes itself).
fn guid_swap(cid: &[u8; 16]) -> [u8; 16] {
    let mut out = *cid;
    out[..4].reverse();
    out.swap(4, 5);
    out.swap(6, 7);
    out
}

/// A class id in the order of its four 32-bit words, most significant byte first, whatever the
/// platform: Windows VST3 (COM-compatible) keeps the first words in memory little-endian, the
/// others in that order, so a project names the same plug-in on every system.
fn canonical_cid(native: &[u8; 16]) -> [u8; 16] {
    if cfg!(windows) { guid_swap(native) } else { *native }
}

/// The class id of `canonical` as this platform's modules lay it out (the inverse of
/// [`canonical_cid`]).
fn native_cid(canonical: &[u8; 16]) -> [u8; 16] {
    canonical_cid(canonical)
}

/// A class id as it is saved (canonical order, upper-case hex).
fn hex(native: &[u8; 16]) -> String {
    canonical_cid(native).iter().map(|b| format!("{b:02X}")).collect()
}

/// The class id saved as `s`, in this platform's order.
fn parse_hex(s: &str) -> Option<[u8; 16]> {
    if s.len() != 32 || !s.is_ascii() {
        return None;
    }
    let mut out = [0u8; 16];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(s.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(native_cid(&out))
}

// ------------------------------------------------------------------ modules

/// A loaded module and its factory. Modules stay loaded for the life of the process: plug-in code
/// must not be unmapped while an instance may run, and VST3 modules need not survive being
/// entered again after their exit.
struct Module {
    factory: ComPtr<IPluginFactory>,
    _lib: libloading::Library,
}

// SAFETY: a VST3 factory may be called from any thread (hosts create instances on worker threads),
// and the library handle is only kept alive, never used.
unsafe impl Send for Module {}
// SAFETY: as above; `ComPtr` calls go through the plug-in's own thread-safe factory.
unsafe impl Sync for Module {}

/// With the identity of each binary as it was loaded ([`crate::folders::identity`]).
fn modules() -> &'static Mutex<Vec<(PathBuf, Option<(u64, std::time::SystemTime)>, Arc<Module>)>> {
    static M: OnceLock<Mutex<Vec<(PathBuf, Option<(u64, std::time::SystemTime)>, Arc<Module>)>>> = OnceLock::new();
    M.get_or_init(Default::default)
}

/// The identity each loaded module's binary had when it was loaded, by path: what
/// [`executable_identity`] reads, under a lock of its own (the module list's lock is held while a
/// library loads and runs its entry code, which a playback thread must not wait for).
fn loaded_identities() -> &'static Mutex<Vec<(PathBuf, Option<(u64, std::time::SystemTime)>)>> {
    static L: OnceLock<Mutex<Vec<(PathBuf, Option<(u64, std::time::SystemTime)>)>>> = OnceLock::new();
    L.get_or_init(Default::default)
}

#[cfg(target_os = "macos")]
mod cf {
    use std::ffi::c_void;
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        pub fn CFURLCreateFromFileSystemRepresentation(alloc: *const c_void, buf: *const u8, len: isize, is_dir: u8) -> *const c_void;
        pub fn CFBundleCreate(alloc: *const c_void, url: *const c_void) -> *mut c_void;
        pub fn CFRelease(cf: *const c_void);
    }
}

fn with_reason(e: &libloading::Error) -> String {
    match std::error::Error::source(e) {
        Some(why) => format!("{e}: {why}"),
        None => e.to_string(),
    }
}

/// The binary inside a `.vst3` bundle (or the file itself, for a single-file module).
pub(crate) fn binary_of(bundle: &Path) -> PathBuf {
    if !bundle.is_dir() {
        return bundle.to_path_buf();
    }
    if cfg!(target_os = "macos") {
        return crate::bundle::macos_executable(bundle);
    }
    let stem = bundle.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let contents = bundle.join("Contents");
    if cfg!(windows) {
        contents.join(if cfg!(target_arch = "aarch64") { "arm64-win" } else { "x86_64-win" }).join(format!("{stem}.vst3"))
    } else {
        contents.join(format!("{}-linux", std::env::consts::ARCH)).join(format!("{stem}.so"))
    }
}

/// Opens the library and runs the module entry (`ModuleEntry` with the `dlopen` handle on Linux,
/// `InitDll` on Windows, `bundleEntry` with a `CFBundleRef` on macOS).
fn open_library(bundle: &Path, exe: &Path) -> Result<libloading::Library, String> {
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        use libloading::os::unix::{Library as UnixLib, RTLD_LOCAL, RTLD_NOW};
        // SAFETY: loading a shared library runs its static initialisers. That is inherent to
        // hosting plug-ins; we only load files the scan found in the plug-in folders (`Host::instantiate`).
        let lib = unsafe { UnixLib::open(Some(exe), RTLD_NOW | RTLD_LOCAL) }.map_err(|e| with_reason(&e))?;
        type ModuleEntry = unsafe extern "C" fn(*mut c_void) -> bool;
        // SAFETY: `ModuleEntry` is the VST3-mandated Linux entry with this signature.
        let entry = unsafe { lib.get::<ModuleEntry>(b"ModuleEntry\0") }.ok().map(|s| *s);
        let raw = lib.into_raw();
        // SAFETY: `raw` is the handle just taken out of `lib`; it is rewrapped right away.
        let lib = unsafe { UnixLib::from_raw(raw) };
        if let Some(f) = entry {
            // SAFETY: called once, with the module's own `dlopen` handle, as the spec requires.
            if !unsafe { f(raw) } {
                return Err("ModuleEntry failed".into());
            }
        }
        let _ = bundle;
        Ok(lib.into())
    }
    #[cfg(not(all(unix, not(target_os = "macos"))))]
    {
        // SAFETY: loading a shared library runs its static initialisers. That is inherent to
        // hosting plug-ins; we only load files the scan found in the plug-in folders (`Host::instantiate`).
        let lib = unsafe { libloading::Library::new(exe) }.map_err(|e| with_reason(&e))?;
        #[cfg(windows)]
        {
            let _ = bundle;
            type InitDll = unsafe extern "system" fn() -> bool;
            // SAFETY: `InitDll` is the VST3-mandated Windows entry with this signature.
            if let Ok(f) = unsafe { lib.get::<InitDll>(b"InitDll\0") } {
                // SAFETY: called once after loading, as the spec requires.
                if !unsafe { f() } {
                    return Err("InitDll failed".into());
                }
            }
        }
        #[cfg(target_os = "macos")]
        {
            type BundleEntry = unsafe extern "C" fn(*mut c_void) -> bool;
            // SAFETY: `bundleEntry` / `BundleEntry` is the VST3-mandated macOS entry with this signature.
            let entry = unsafe { lib.get::<BundleEntry>(b"bundleEntry\0") }
                .or_else(|_| {
                    // SAFETY: as above (older SDKs export the capitalised name).
                    unsafe { lib.get::<BundleEntry>(b"BundleEntry\0") }
                })
                .ok()
                .map(|s| *s);
            if let Some(f) = entry
                && bundle.is_dir()
            {
                use std::os::unix::ffi::OsStrExt;
                let bytes = bundle.as_os_str().as_bytes();
                let len = isize::try_from(bytes.len()).map_err(|_| "path too long".to_string())?;
                // SAFETY: `bytes` is a valid buffer of `len` bytes for the call; a null allocator
                // means the default one.
                let url = unsafe { cf::CFURLCreateFromFileSystemRepresentation(std::ptr::null(), bytes.as_ptr(), len, 1) };
                if url.is_null() {
                    return Err("cannot make a CFURL for the bundle".into());
                }
                // SAFETY: `url` is the valid CFURL created above.
                let cfbundle = unsafe { cf::CFBundleCreate(std::ptr::null(), url) };
                // SAFETY: we own `url` (Create rule) and no longer need it.
                unsafe { cf::CFRelease(url) };
                if cfbundle.is_null() {
                    return Err("not a loadable bundle".into());
                }
                // SAFETY: called once with a valid CFBundleRef, which is kept (never released):
                // the module may hold on to it, and loaded modules are never unloaded.
                if !unsafe { f(cfbundle) } {
                    return Err("bundleEntry failed".into());
                }
            }
        }
        Ok(lib)
    }
}

/// The module's plug-in factory.
fn factory_of(lib: &libloading::Library) -> Result<ComPtr<IPluginFactory>, String> {
    type GetFactory = unsafe extern "system" fn() -> *mut IPluginFactory;
    // SAFETY: `GetPluginFactory` is the VST3 module export with this signature.
    let get = unsafe { lib.get::<GetFactory>(b"GetPluginFactory\0") }.map_err(|e| with_reason(&e))?;
    // SAFETY: the module entry has run; the call returns a factory with one reference for us.
    let raw = unsafe { get() };
    // SAFETY: `raw` is null or a valid factory whose reference we now own.
    unsafe { ComPtr::from_raw(raw) }.ok_or_else(|| "the module has no plug-in factory".to_string())
}

/// The module exit that pairs with the entry `open_library` called (`ModuleExit`, `ExitDll`,
/// `bundleExit`), for a module that is unloaded again.
fn module_exit(lib: &libloading::Library) {
    type Exit = unsafe extern "C" fn() -> bool;
    let names: &[&[u8]] = if cfg!(windows) {
        &[b"ExitDll\0"]
    } else if cfg!(target_os = "macos") {
        &[b"bundleExit\0", b"BundleExit\0"]
    } else {
        &[b"ModuleExit\0"]
    };
    for name in names {
        // SAFETY: the VST3-mandated exit of this platform, which takes no argument and returns a bool.
        if let Ok(f) = unsafe { lib.get::<Exit>(name) } {
            // SAFETY: called once, after the entry and before the library is unloaded.
            unsafe { f() };
            return;
        }
    }
}

/// The identity of the module's binary as loaded, or as on disk while it is not loaded.
pub(crate) fn executable_identity(bundle: &Path) -> Option<(String, u64, u128)> {
    let exe = binary_of(bundle);
    let list = loaded_identities().lock().unwrap_or_else(|e| e.into_inner());
    let loaded = list.iter().find(|(p, _)| p == bundle).map(|(_, id)| *id);
    drop(list);
    crate::folders::identity_for_key(&exe, loaded.unwrap_or_else(|| crate::folders::identity(&exe)))
}

/// The module of `bundle`, loaded on first use. Call on the bundle's [`ui_of`] thread: that makes
/// loads of one bundle take turns, so the module list is not locked while a library loads and runs
/// its entry code (which may be slow, and another plug-in must not wait for).
fn load(bundle: &Path) -> Result<Arc<Module>, String> {
    let list = modules().lock().unwrap_or_else(|e| e.into_inner());
    let exe = binary_of(bundle);
    if let Some((_, loaded, m)) = list.iter().find(|(p, _, _)| p == bundle) {
        // the module loaded is the one on disk now: never an old binary read as the new version
        if *loaded != crate::folders::identity(&exe) {
            return Err(crate::folders::changed_since_loaded(&exe));
        }
        return Ok(Arc::clone(m));
    }
    drop(list);
    let loaded = crate::folders::identity(&exe);
    if !exe.exists() {
        return Err(format!("no module binary at {}", exe.display()));
    }
    let lib = open_library(bundle, &exe)?;
    let factory = match factory_of(&lib) {
        Ok(f) => f,
        Err(e) => {
            // the module entry ran: its exit runs before the library is unloaded
            module_exit(&lib);
            return Err(e);
        }
    };
    let module = Arc::new(Module { factory, _lib: lib });
    modules().lock().unwrap_or_else(|e| e.into_inner()).push((bundle.to_path_buf(), loaded, Arc::clone(&module)));
    loaded_identities().lock().unwrap_or_else(|e| e.into_inner()).push((bundle.to_path_buf(), loaded));
    Ok(module)
}

struct RawClass {
    cid: [u8; 16],
    category: String,
    name: String,
    vendor: String,
    version: String,
    sub_categories: String,
}

impl Module {
    fn classes(&self) -> Vec<RawClass> {
        // SAFETY: valid factory.
        let n = unsafe { self.factory.countClasses() }.clamp(0, MAX_CLASSES);
        let f2 = self.factory.cast::<IPluginFactory2>();
        let mut out = Vec::new();
        for i in 0..n {
            if let Some(f2) = &f2 {
                // SAFETY: plain data (char arrays and ints); all-zero is valid.
                let mut c: PClassInfo2 = unsafe { std::mem::zeroed() };
                // SAFETY: index below the count; `c` is writable.
                if ok(unsafe { f2.getClassInfo2(i, &mut c) }) {
                    out.push(RawClass {
                        cid: tuid_bytes(&c.cid),
                        category: read_c8(&c.category),
                        name: read_c8(&c.name),
                        vendor: read_c8(&c.vendor),
                        version: read_c8(&c.version),
                        sub_categories: read_c8(&c.subCategories),
                    });
                    continue;
                }
            }
            // SAFETY: plain data; all-zero is valid.
            let mut c: PClassInfo = unsafe { std::mem::zeroed() };
            // SAFETY: index below the count; `c` is writable.
            if ok(unsafe { self.factory.getClassInfo(i, &mut c) }) {
                out.push(RawClass {
                    cid: tuid_bytes(&c.cid),
                    category: read_c8(&c.category),
                    name: read_c8(&c.name),
                    vendor: String::new(),
                    version: String::new(),
                    sub_categories: String::new(),
                });
            }
        }
        out
    }

    /// Creates an object of class `cid` and queries interface `I` on it.
    fn create<I: Interface>(&self, cid: &[u8; 16]) -> Option<ComPtr<I>> {
        let mut obj: *mut c_void = std::ptr::null_mut();
        let iid = I::IID;
        // SAFETY: valid factory; `cid` and `iid` are 16 readable bytes each (VST3 passes TUIDs as
        // `FIDString`); `obj` is writable.
        let r = unsafe { self.factory.createInstance(cid.as_ptr().cast::<c_char>(), iid.as_ptr().cast::<c_char>(), &mut obj) };
        if !ok(r) {
            return None;
        }
        // SAFETY: on success `obj` holds an `I` pointer with one reference owned by us.
        unsafe { ComPtr::from_raw(obj.cast::<I>()) }
    }
}

// ------------------------------------------------------------------ host objects

/// The host context given to `initialize`: says who we are, and makes the messages
/// (`IMessage`, `IAttributeList`) a plug-in's halves send each other while they connect.
struct HostContext;

impl Class for HostContext {
    type Interfaces = (IHostApplication,);
}

impl IHostApplicationTrait for HostContext {
    unsafe fn getName(&self, name: *mut String128) -> tresult {
        // SAFETY: an out-pointer from the plug-in, or null (handled).
        let Some(out) = (unsafe { name.as_mut() }) else { return kInvalidArgument };
        let mut n = 0;
        for (d, s) in out.iter_mut().zip("FilmCraft".encode_utf16()) {
            *d = s as TChar;
            n += 1;
        }
        if let Some(z) = out.get_mut(n) {
            *z = 0;
        }
        kResultOk
    }
    unsafe fn createInstance(&self, cid: *mut TUID, iid: *mut TUID, obj: *mut *mut c_void) -> tresult {
        // SAFETY: an out-pointer from the plug-in, or null (handled).
        let Some(out) = (unsafe { obj.as_mut() }) else { return kInvalidArgument };
        *out = std::ptr::null_mut();
        // SAFETY: `cid` and `iid` point to 16-byte TUIDs, or are null (handled).
        let (Some(cid), Some(iid)) = (unsafe { cid.as_ref() }, unsafe { iid.as_ref() }) else { return kInvalidArgument };
        let (cid, iid) = (tuid_bytes(cid), tuid_bytes(iid));
        let wants = |class: [u8; 16]| cid == class && (iid == class || iid == FUnknown::IID);
        let made = if wants(IMessage::IID) {
            ComWrapper::new(HostMessage::default()).to_com_ptr::<IMessage>().map(|p| p.into_raw().cast::<c_void>())
        } else if wants(IAttributeList::IID) {
            ComWrapper::new(Attributes::default()).to_com_ptr::<IAttributeList>().map(|p| p.into_raw().cast::<c_void>())
        } else {
            None
        };
        match made {
            Some(p) => {
                *out = p;
                kResultOk
            }
            None => kResultFalse,
        }
    }
}

/// Longest string attribute kept, in UTF-16 units.
const ATTR_STRING_MAX: usize = 1 << 16;
/// Largest binary attribute kept.
const ATTR_BINARY_MAX: usize = 64 << 20;

/// One attribute. Binary data and strings are immutable shared storage, so a pointer handed out
/// stays valid while the attribute keeps it (see [`Attributes::lent`]).
enum Attr {
    Int(i64),
    Float(f64),
    Str(Arc<[u16]>),
    Bin(Arc<[u8]>),
}

/// The host's `IAttributeList` (what a plug-in puts in an `IMessage`).
#[derive(Default)]
struct Attributes {
    values: Mutex<HashMap<Vec<u8>, Attr>>,
    /// Binary values handed out by `getBinary`, kept until the list is released.
    lent: Mutex<Vec<Arc<[u8]>>>,
}

impl Class for Attributes {
    type Interfaces = (IAttributeList,);
}

fn attr_key(id: *const c_char) -> Option<Vec<u8>> {
    // SAFETY: a non-null AttrID is a NUL-terminated C string owned by the caller.
    (!id.is_null()).then(|| unsafe { std::ffi::CStr::from_ptr(id) }.to_bytes().to_vec())
}

impl Attributes {
    fn set(&self, id: *const c_char, v: Attr) -> tresult {
        let Some(k) = attr_key(id) else { return kInvalidArgument };
        self.values.lock().unwrap_or_else(|e| e.into_inner()).insert(k, v);
        kResultOk
    }
    fn with<R>(&self, id: *const c_char, f: impl FnOnce(&Attr) -> Option<R>) -> Option<R> {
        let k = attr_key(id)?;
        self.values.lock().unwrap_or_else(|e| e.into_inner()).get(&k).and_then(f)
    }
}

impl IAttributeListTrait for Attributes {
    unsafe fn setInt(&self, id: *const c_char, value: i64) -> tresult {
        self.set(id, Attr::Int(value))
    }
    unsafe fn getInt(&self, id: *const c_char, value: *mut i64) -> tresult {
        let v = self.with(id, |a| if let Attr::Int(v) = a { Some(*v) } else { None });
        // SAFETY: the caller's out-pointer, or null (handled).
        match (v, unsafe { value.as_mut() }) {
            (Some(v), Some(out)) => {
                *out = v;
                kResultOk
            }
            _ => kResultFalse,
        }
    }
    unsafe fn setFloat(&self, id: *const c_char, value: f64) -> tresult {
        self.set(id, Attr::Float(value))
    }
    unsafe fn getFloat(&self, id: *const c_char, value: *mut f64) -> tresult {
        let v = self.with(id, |a| if let Attr::Float(v) = a { Some(*v) } else { None });
        // SAFETY: the caller's out-pointer, or null (handled).
        match (v, unsafe { value.as_mut() }) {
            (Some(v), Some(out)) => {
                *out = v;
                kResultOk
            }
            _ => kResultFalse,
        }
    }
    unsafe fn setString(&self, id: *const c_char, string: *const TChar) -> tresult {
        if string.is_null() {
            return kInvalidArgument;
        }
        let mut s: Vec<u16> = Vec::new();
        while s.len() < ATTR_STRING_MAX {
            // SAFETY: a NUL-terminated UTF-16 string owned by the caller; reading stops at the NUL.
            let c = unsafe { *string.add(s.len()) };
            if c == 0 {
                break;
            }
            s.push(c);
        }
        self.set(id, Attr::Str(Arc::from(s)))
    }
    unsafe fn getString(&self, id: *const c_char, string: *mut TChar, size_in_bytes: u32) -> tresult {
        let units = size_in_bytes as usize / 2;
        if string.is_null() || units == 0 {
            return kInvalidArgument;
        }
        let Some(s) = self.with(id, |a| if let Attr::Str(s) = a { Some(Arc::clone(s)) } else { None }) else { return kResultFalse };
        let n = s.len().min(units - 1);
        for (i, c) in s.iter().take(n).enumerate() {
            // SAFETY: the caller's buffer holds `units` UTF-16 units and `i < n < units`.
            unsafe { *string.add(i) = *c as TChar };
        }
        // SAFETY: `n < units`.
        unsafe { *string.add(n) = 0 };
        kResultOk
    }
    unsafe fn setBinary(&self, id: *const c_char, data: *const c_void, size_in_bytes: u32) -> tresult {
        let n = size_in_bytes as usize;
        if n > ATTR_BINARY_MAX {
            return kResultFalse;
        }
        let bytes: Arc<[u8]> = if n == 0 || data.is_null() {
            Arc::from(&[][..])
        } else {
            // SAFETY: the caller's `data` holds `n` readable bytes.
            Arc::from(unsafe { std::slice::from_raw_parts(data.cast::<u8>(), n) })
        };
        self.set(id, Attr::Bin(bytes))
    }
    unsafe fn getBinary(&self, id: *const c_char, data: *mut *const c_void, size_in_bytes: *mut u32) -> tresult {
        let Some(b) = self.with(id, |a| if let Attr::Bin(b) = a { Some(Arc::clone(b)) } else { None }) else { return kResultFalse };
        let (ptr, len) = (b.as_ptr(), b.len());
        self.lent.lock().unwrap_or_else(|e| e.into_inner()).push(b);
        // SAFETY: the caller's out-pointers, or null (handled); the data stays alive in `lent`.
        match (unsafe { data.as_mut() }, unsafe { size_in_bytes.as_mut() }) {
            (Some(d), Some(sz)) => {
                *d = ptr.cast::<c_void>();
                *sz = u32::try_from(len).unwrap_or(u32::MAX);
                kResultOk
            }
            _ => kInvalidArgument,
        }
    }
}

/// The host's `IMessage`: an id and an attribute list.
struct HostMessage {
    id: Mutex<Vec<Arc<[u8]>>>,
    attributes: ComWrapper<Attributes>,
}

impl Default for HostMessage {
    fn default() -> Self {
        HostMessage { id: Mutex::new(vec![Arc::from(&[0u8][..])]), attributes: ComWrapper::new(Attributes::default()) }
    }
}

impl Class for HostMessage {
    type Interfaces = (IMessage,);
}

impl IMessageTrait for HostMessage {
    unsafe fn getMessageID(&self) -> *const c_char {
        // every id set is kept until the message is released, so a pointer handed out stays valid
        self.id.lock().unwrap_or_else(|e| e.into_inner()).last().map_or(std::ptr::null(), |b| b.as_ptr().cast())
    }
    unsafe fn setMessageID(&self, id: *const c_char) {
        // SAFETY: a non-null id is a NUL-terminated C string owned by the caller.
        let bytes: &[u8] = if id.is_null() { &[0] } else { unsafe { std::ffi::CStr::from_ptr(id) }.to_bytes_with_nul() };
        self.id.lock().unwrap_or_else(|e| e.into_inner()).push(Arc::from(bytes));
    }
    unsafe fn getAttributes(&self) -> *mut IAttributeList {
        // not add-ref'ed: the list belongs to the message (VST3 contract)
        self.attributes.as_com_ref::<IAttributeList>().map_or(std::ptr::null_mut(), |r| r.as_ptr())
    }
}

/// One parameter's changes for one block: a single point at the block's start.
struct Queue {
    id: AtomicU32,
    value: AtomicU64,
    points: AtomicI32,
}

impl Class for Queue {
    type Interfaces = (IParamValueQueue,);
}

impl IParamValueQueueTrait for Queue {
    unsafe fn getParameterId(&self) -> u32 {
        self.id.load(Ordering::Relaxed)
    }
    unsafe fn getPointCount(&self) -> int32 {
        self.points.load(Ordering::Relaxed)
    }
    unsafe fn getPoint(&self, index: int32, offset: *mut int32, value: *mut f64) -> tresult {
        if index != 0 || self.points.load(Ordering::Relaxed) == 0 {
            return kInvalidArgument;
        }
        // SAFETY: out-pointers from the plug-in, or null (handled).
        match (unsafe { offset.as_mut() }, unsafe { value.as_mut() }) {
            (Some(o), Some(v)) => {
                *o = 0;
                *v = f64::from_bits(self.value.load(Ordering::Relaxed));
                kResultOk
            }
            _ => kInvalidArgument,
        }
    }
    unsafe fn addPoint(&self, _offset: int32, value: f64, index: *mut int32) -> tresult {
        self.value.store(value.to_bits(), Ordering::Relaxed);
        self.points.store(1, Ordering::Relaxed);
        // SAFETY: an out-pointer from the plug-in, or null (handled).
        if let Some(i) = unsafe { index.as_mut() } {
            *i = 0;
        }
        kResultOk
    }
}

/// A fixed set of queues (`IParameterChanges`), reused every block; nothing allocates while processing.
struct Changes {
    queues: Vec<ComWrapper<Queue>>,
    count: AtomicI32,
}

impl Class for Changes {
    type Interfaces = (IParameterChanges,);
}

impl Changes {
    fn new(cap: usize) -> Changes {
        let queues = (0..cap.max(1)).map(|_| ComWrapper::new(Queue { id: AtomicU32::new(0), value: AtomicU64::new(0), points: AtomicI32::new(0) })).collect();
        Changes { queues, count: AtomicI32::new(0) }
    }
    fn clear(&self) {
        self.count.store(0, Ordering::Relaxed);
    }
    fn queue_for(&self, id: u32) -> Option<(i32, &Queue)> {
        let n = self.count.load(Ordering::Relaxed).max(0) as usize;
        if let Some(i) = self.queues.iter().take(n).position(|q| q.id.load(Ordering::Relaxed) == id) {
            return Some((i as i32, &self.queues[i]));
        }
        let q = self.queues.get(n)?;
        q.id.store(id, Ordering::Relaxed);
        q.points.store(0, Ordering::Relaxed);
        self.count.store(n as i32 + 1, Ordering::Relaxed);
        Some((n as i32, q))
    }
    fn set(&self, id: u32, value: f64) {
        if let Some((_, q)) = self.queue_for(id) {
            q.value.store(value.to_bits(), Ordering::Relaxed);
            q.points.store(1, Ordering::Relaxed);
        }
    }
    fn queue_ptr(&self, index: usize) -> *mut IParamValueQueue {
        self.queues.get(index).and_then(|q| q.as_com_ref::<IParamValueQueue>()).map_or(std::ptr::null_mut(), |r| r.as_ptr())
    }
}

impl IParameterChangesTrait for Changes {
    unsafe fn getParameterCount(&self) -> int32 {
        self.count.load(Ordering::Relaxed)
    }
    unsafe fn getParameterData(&self, index: int32) -> *mut IParamValueQueue {
        if index < 0 || index >= self.count.load(Ordering::Relaxed) {
            return std::ptr::null_mut();
        }
        self.queue_ptr(index as usize)
    }
    unsafe fn addParameterData(&self, id: *const u32, index: *mut int32) -> *mut IParamValueQueue {
        // SAFETY: an in-pointer from the plug-in, or null (handled).
        let Some(&id) = (unsafe { id.as_ref() }) else { return std::ptr::null_mut() };
        let Some((i, _)) = self.queue_for(id) else { return std::ptr::null_mut() };
        // SAFETY: an out-pointer from the plug-in, or null (handled).
        if let Some(out) = unsafe { index.as_mut() } {
            *out = i;
        }
        self.queue_ptr(i as usize)
    }
}

// ------------------------------------------------------------------ scanning

fn host_unknown(host: &ComWrapper<HostContext>) -> *mut FUnknown {
    host.as_com_ref::<IHostApplication>().map_or(std::ptr::null_mut(), |r| r.upcast::<FUnknown>().as_ptr())
}

/// The plug-in's parameters, read from its edit controller.
fn read_params(module: &Module, component: &ComPtr<IComponent>, host: &ComWrapper<HostContext>) -> Vec<PluginParam> {
    // a single-component plug-in is its own controller; otherwise it names its controller class
    let (controller, separate) = match component.cast::<IEditController>() {
        Some(c) => (Some(c), false),
        None => {
            // SAFETY: plain bytes; all-zero is valid.
            let mut cid: TUID = unsafe { std::mem::zeroed() };
            // SAFETY: valid, initialised component; `cid` is writable.
            let named = ok(unsafe { component.getControllerClassId(&mut cid) });
            (named.then(|| module.create::<IEditController>(&tuid_bytes(&cid))).flatten(), true)
        }
    };
    let Some(controller) = controller else { return Vec::new() };
    // SAFETY: a fresh controller; the host context outlives this call.
    if separate && !ok(unsafe { controller.initialize(host_unknown(host)) }) {
        return Vec::new();
    }
    // the halves talk while they connect: some controllers learn their parameters that way
    let points = if separate { component.cast::<IConnectionPoint>().zip(controller.cast::<IConnectionPoint>()) } else { None };
    if let Some((a, b)) = &points {
        // SAFETY: two live connection points of one plug-in, connected both ways as hosts do.
        unsafe {
            a.connect(b.as_ptr());
            b.connect(a.as_ptr());
        }
    }
    // SAFETY: valid controller.
    let n = unsafe { controller.getParameterCount() }.clamp(0, MAX_PARAMS);
    let mut out = Vec::new();
    for i in 0..n {
        // SAFETY: plain data; all-zero is valid.
        let mut info: ParameterInfo = unsafe { std::mem::zeroed() };
        // SAFETY: index below the count; `info` is writable.
        if !ok(unsafe { controller.getParameterInfo(i, &mut info) }) {
            continue;
        }
        let hidden = ParameterFlags_::kIsReadOnly | ParameterFlags_::kIsHidden | ParameterFlags_::kIsBypass | ParameterFlags_::kIsProgramChange;
        let name = read_c16(&info.title);
        if info.flags & hidden != 0 || name.is_empty() || name.starts_with("MIDI CC ") {
            continue;
        }
        let default = info.defaultNormalizedValue.clamp(0.0, 1.0);
        let mut display = Vec::new();
        let kind = match info.stepCount {
            steps if (1..=MAX_CHOICES).contains(&steps) => {
                let texts: Vec<String> = (0..=steps)
                    .map(|s| {
                        let v = f64::from(s) / f64::from(steps);
                        // SAFETY: plain data; all-zero is valid.
                        let mut text: String128 = unsafe { std::mem::zeroed() };
                        // SAFETY: valid controller; `text` is a writable String128.
                        if ok(unsafe { controller.getParamStringByValue(info.id, v, &mut text) }) { read_c16(&text) } else { String::new() }
                    })
                    .collect();
                stepped_kind(&texts)
            }
            _ => {
                let points: Vec<f64> = (0..DISPLAY_POINTS).map(|k| k as f64 / (DISPLAY_POINTS - 1) as f64).collect();
                let texts: Vec<String> = points
                    .iter()
                    .map(|&v| {
                        // SAFETY: plain data; all-zero is valid.
                        let mut text: String128 = unsafe { std::mem::zeroed() };
                        // SAFETY: valid controller; `text` is a writable String128.
                        if ok(unsafe { controller.getParamStringByValue(info.id, v, &mut text) }) { read_c16(&text) } else { String::new() }
                    })
                    .collect();
                // SAFETY: valid controller; plain values in and out.
                let plain: Vec<f64> = points.iter().map(|&v| unsafe { controller.normalizedParamToPlain(info.id, v) }).collect();
                match display_table(&texts, &plain, read_c16(&info.units).trim()) {
                    Some((table, unit)) => {
                        display = table;
                        PluginParamKind::Number { unit, integer: false }
                    }
                    None => PluginParamKind::Number { unit: String::new(), integer: false },
                }
            }
        };
        out.push(PluginParam { id: info.id.to_string(), name, min: 0.0, max: 1.0, default, kind, display });
    }
    if let Some((a, b)) = &points {
        // SAFETY: connected above.
        unsafe {
            a.disconnect(b.as_ptr());
            b.disconnect(a.as_ptr());
        }
    }
    if separate {
        // SAFETY: the controller was initialised above and is not used again.
        unsafe { controller.terminate() };
    }
    out
}

/// The main audio bus channel counts (input, output).
fn main_buses(component: &ComPtr<IComponent>) -> (u32, u32) {
    let count = |dir| {
        // SAFETY: valid component.
        let n = unsafe { component.getBusCount(int(MediaTypes_::kAudio), dir) };
        if n <= 0 {
            return 0;
        }
        // SAFETY: plain data; all-zero is valid.
        let mut info: BusInfo = unsafe { std::mem::zeroed() };
        // SAFETY: bus 0 exists; `info` is writable.
        if ok(unsafe { component.getBusInfo(int(MediaTypes_::kAudio), dir, 0, &mut info) }) { info.channelCount.max(0) as u32 } else { 0 }
    };
    (count(int(BusDirections_::kInput)), count(int(BusDirections_::kOutput)))
}

/// The thread a module's VST3 UI-thread calls are made on: loading it, creating, initialising,
/// configuring, activating and terminating its components (the SDK's "UI-thread" calls).
/// Processing, and `setProcessing`, stay on the renderer's threads.
///
/// One per module, and always the same one for a module: a scan that waits in one plug-in's entry
/// code holds up that plug-in only, never the latency read or the start of another. (Modules stay
/// loaded for the life of the process, so their threads do too.)
fn ui_of(bundle: &Path) -> &'static crate::ui_thread::UiThread {
    static UI: OnceLock<Mutex<Vec<(PathBuf, &'static crate::ui_thread::UiThread)>>> = OnceLock::new();
    let mut list = UI.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, ui)) = list.iter().find(|(p, _)| p == bundle) {
        return ui;
    }
    let ui: &'static crate::ui_thread::UiThread = Box::leak(Box::new(crate::ui_thread::UiThread::new("vst3-main")));
    list.push((bundle.to_path_buf(), ui));
    ui
}

/// The audio effects in one `.vst3` bundle or file.
pub(crate) fn scan(bundle: &Path) -> Result<Vec<PluginDescriptor>, String> {
    let bundle = bundle.to_path_buf();
    ui_of(&bundle.clone()).run(move || scan_here(&bundle)).unwrap_or_else(|| Err("the scan failed".into()))
}

fn scan_here(bundle: &Path) -> Result<Vec<PluginDescriptor>, String> {
    let module = load(bundle)?;
    let mut out = Vec::new();
    for class in module.classes() {
        if class.category != AUDIO_MODULE_CLASS {
            continue;
        }
        let subs: Vec<&str> = class.sub_categories.split('|').collect();
        if subs.iter().any(|s| s.eq_ignore_ascii_case("Instrument")) {
            continue;
        }
        let host = ComWrapper::new(HostContext);
        let Some(component) = module.create::<IComponent>(&class.cid) else { continue };
        // SAFETY: a fresh component; the host context outlives it.
        if !ok(unsafe { component.initialize(host_unknown(&host)) }) {
            continue;
        }
        let (inputs, outputs) = main_buses(&component);
        let params = read_params(&module, &component, &host);
        // SAFETY: initialised above and not used again.
        unsafe { component.terminate() };
        if inputs == 0 || outputs == 0 {
            continue; // not an effect
        }
        out.push(PluginDescriptor {
            format: PluginFormat::Vst3,
            uid: hex(&class.cid),
            name: class.name,
            vendor: class.vendor,
            version: class.version,
            path: bundle.to_string_lossy().into_owned(),
            params,
            inputs,
            outputs,
            native_layout: String::new(),
        });
    }
    Ok(out)
}

// ------------------------------------------------------------------ processing

fn arrangement(channels: u32) -> SpeakerArrangement {
    match channels {
        1 => SpeakerArr::kMono,
        _ => SpeakerArr::kStereo,
    }
}

/// A component and what it was given; moved to the UI thread for the calls made there.
struct Parts {
    component: ComPtr<IComponent>,
    processor: ComPtr<IAudioProcessor>,
    _host: ComWrapper<HostContext>,
}

// SAFETY: moved between threads, never shared; each call is made on the thread VST3 allows it on.
unsafe impl Send for Parts {}

/// A running component.
struct Vst3Instance {
    /// `kRealtime` or `kOffline`, as set up.
    process_mode: i32,
    /// `None` only while dropping.
    parts: Option<Parts>,
    /// `setProcessing(true)` was sent (by the thread that processes).
    processing: bool,
    /// Its module's [`ui_of`] thread.
    ui: &'static crate::ui_thread::UiThread,
    changes: ComWrapper<Changes>,
    out_changes: ComWrapper<Changes>,
    /// Parameter ids by descriptor index.
    ids: Vec<u32>,
    ins: Vec<Vec<f32>>,
    outs: Vec<Vec<f32>>,
    in_ptrs: Vec<*mut f32>,
    out_ptrs: Vec<*mut f32>,
    /// One entry per declared audio bus (the SDK wants every bus, inactive ones too): the main
    /// bus first, the others with their declared channel count and a pointer array of that
    /// length (null pointers: FilmCraft feeds and reads only the main bus).
    in_buses: Vec<AudioBusBuffers>,
    out_buses: Vec<AudioBusBuffers>,
    /// The channel-pointer arrays of the auxiliary buses, per direction, by bus (index 0 unused).
    aux_ptrs: [Vec<Vec<*mut f32>>; 2],
    context: ProcessContext,
    sample_rate: f64,
    position: i64,
    latency: usize,
    /// Its tail in samples, read with the latency (`None`: it never ends).
    tail: Option<usize>,
    /// Parameter changes reached the plug-in since its latency was read: read it again.
    latency_stale: bool,
    /// Blocks in a row that delivered parameter changes since the latency was last read.
    changed_blocks: u32,
    /// Activated again after a reset failed: never processed or reused. Why, for
    /// [`PluginInstance::failure`].
    broken: Option<&'static str>,
    /// The component is active (false once activating it again failed: not deactivated twice).
    active: bool,
}

// SAFETY: the instance is used by one thread at a time (the renderer moves it between threads but
// never shares it), which is how hosts drive a VST3 processor; the raw buffer pointers point into
// the instance's own vectors.
unsafe impl Send for Vst3Instance {}

pub(crate) fn instantiate(d: &PluginDescriptor, sample_rate: f32, channels: usize, max_block: usize, offline: bool) -> Result<Box<dyn PluginInstance>, String> {
    let d = d.clone();
    ui_of(Path::new(&d.path))
        .run(move || instantiate_here(&d, sample_rate, channels, max_block, offline))
        .unwrap_or_else(|| Err("starting the plug-in failed".into()))
}

/// Creates, configures and activates the component (on the UI thread).
fn instantiate_here(d: &PluginDescriptor, sample_rate: f32, channels: usize, max_block: usize, offline: bool) -> Result<Box<dyn PluginInstance>, String> {
    let cid = parse_hex(&d.uid).ok_or("bad class id")?;
    let module = load(Path::new(&d.path))?;
    let host = ComWrapper::new(HostContext);
    let component = module.create::<IComponent>(&cid).ok_or("the factory cannot create the component")?;
    // SAFETY: a fresh component; the host context lives as long as the instance.
    if !ok(unsafe { component.initialize(host_unknown(&host)) }) {
        return Err("the component did not initialise".into());
    }
    let Some(processor) = component.cast::<IAudioProcessor>() else {
        // SAFETY: initialised above and not used again (terminated before it is released).
        unsafe { component.terminate() };
        return Err("the component is not an audio processor".into());
    };
    let wanted = if channels == 1 { 1 } else { 2 };
    let mut ain = arrangement(wanted);
    let mut aout = arrangement(wanted);
    // SAFETY: one input and one output arrangement, valid for the call. A refusal keeps the
    // plug-in's own layout, read below.
    unsafe { processor.setBusArrangements(&mut ain, 1, &mut aout, 1) };
    // the layout after negotiation: FilmCraft runs mono and stereo main buses, nothing wider
    let (bus_in, bus_out) = main_buses(&component);
    if !(1..=2).contains(&bus_in) || !(1..=2).contains(&bus_out) {
        // SAFETY: initialised above and not used again.
        unsafe { component.terminate() };
        return Err(format!("its main buses have {bus_in} in and {bus_out} out channels (FilmCraft runs mono and stereo effects)"));
    }
    let (c_in, c_out) = (bus_in as usize, bus_out as usize);
    let mut bus_count = [0usize; 2];
    let mut aux_ptrs: [Vec<Vec<*mut f32>>; 2] = [Vec::new(), Vec::new()];
    for (k, (dir, n)) in [(int(BusDirections_::kInput), bus_in), (int(BusDirections_::kOutput), bus_out)].into_iter().enumerate() {
        // SAFETY: valid component; activating bus 0 when it exists.
        let buses = unsafe { component.getBusCount(int(MediaTypes_::kAudio), dir) };
        if buses > MAX_BUSES {
            // SAFETY: initialised above and not used again.
            unsafe { component.terminate() };
            return Err(format!("it declares {buses} audio buses (FilmCraft supplies up to {MAX_BUSES})"));
        }
        bus_count[k] = buses.max(1) as usize;
        aux_ptrs[k] = vec![Vec::new(); bus_count[k]];
        for b in 0..buses {
            // SAFETY: an index below the bus count.
            unsafe { component.activateBus(int(MediaTypes_::kAudio), dir, b, u8::from(b == 0 && n > 0)) };
            if b == 0 {
                continue;
            }
            // SAFETY: plain data; all-zero is a valid `BusInfo` for the call to fill.
            let mut info: BusInfo = unsafe { std::mem::zeroed() };
            // SAFETY: valid component; an index below the bus count; `info` lives for the call.
            let width = if ok(unsafe { component.getBusInfo(int(MediaTypes_::kAudio), dir, b, &mut info) }) { info.channelCount } else { 0 };
            if !(0..=MAX_AUX_CHANNELS).contains(&width) {
                // SAFETY: initialised above and not used again.
                unsafe { component.terminate() };
                return Err(format!("its audio bus {b} has {width} channels (FilmCraft supplies up to {MAX_AUX_CHANNELS})"));
            }
            aux_ptrs[k][b as usize] = vec![std::ptr::null_mut(); width as usize];
        }
    }
    // the same in the set-up and in every block, as the SDK requires
    let mode = int(if offline { ProcessModes_::kOffline } else { ProcessModes_::kRealtime });
    let mut setup = ProcessSetup {
        processMode: mode,
        symbolicSampleSize: int(SymbolicSampleSizes_::kSample32),
        maxSamplesPerBlock: max_block as i32,
        sampleRate: f64::from(sample_rate),
    };
    // SAFETY: `setup` is valid for the call; the component is initialised and inactive.
    if !ok(unsafe { processor.setupProcessing(&mut setup) }) {
        // SAFETY: initialised above.
        unsafe { component.terminate() };
        return Err("the plug-in refused the sample rate or block size".into());
    }
    // SAFETY: set up above.
    if !ok(unsafe { component.setActive(1) }) {
        // SAFETY: initialised above.
        unsafe { component.terminate() };
        return Err("the plug-in did not start".into());
    }
    // (`setProcessing` comes from the thread that processes, before its first block)
    // SAFETY: active processor.
    let latency = unsafe { processor.getLatencySamples() } as usize;
    // SAFETY: as above.
    let tail = tail_of(unsafe { processor.getTailSamples() });
    let n = d.params.len();
    let ids = d.params.iter().map(|p| p.id.parse::<u32>().unwrap_or(u32::MAX)).collect();
    let ins: Vec<Vec<f32>> = (0..c_in).map(|_| vec![0.0; max_block]).collect();
    let outs: Vec<Vec<f32>> = (0..c_out).map(|_| vec![0.0; max_block]).collect();
    // SAFETY: plain data; all-zero is a valid (stopped) context.
    let mut context: ProcessContext = unsafe { std::mem::zeroed() };
    context.sampleRate = f64::from(sample_rate);
    context.tempo = 120.0;
    context.timeSigNumerator = 4;
    context.timeSigDenominator = 4;
    let mut inst = Vst3Instance {
        parts: Some(Parts { component, processor, _host: host }),
        processing: false,
        ui: ui_of(Path::new(&d.path)),
        changes: ComWrapper::new(Changes::new(n)),
        out_changes: ComWrapper::new(Changes::new(n.max(64))),
        ids,
        ins,
        outs,
        in_ptrs: Vec::new(),
        out_ptrs: Vec::new(),
        in_buses: (0..bus_count[0]).map(|_| no_bus()).collect(),
        out_buses: (0..bus_count[1]).map(|_| no_bus()).collect(),
        aux_ptrs,
        context,
        sample_rate: f64::from(sample_rate),
        process_mode: mode,
        position: 0,
        latency,
        tail,
        latency_stale: false,
        changed_blocks: 0,
        broken: None,
        active: true,
    };
    inst.in_ptrs = inst.ins.iter_mut().map(|c| c.as_mut_ptr()).collect();
    inst.out_ptrs = inst.outs.iter_mut().map(|c| c.as_mut_ptr()).collect();
    Ok(Box::new(inst))
}

/// `getTailSamples`' answer: `kInfiniteTail` is no length.
fn tail_of(samples: u32) -> Option<usize> {
    // (`kInfiniteTail`)
    (samples != u32::MAX).then_some(samples as usize)
}

/// While every block delivers parameter changes, the latency is read again every this many blocks
/// (the renderer's drift check then sees a change automation made within that many blocks).
const LATENCY_READ_BLOCKS: u32 = 8;

/// Most audio buses a component may declare per direction.
const MAX_BUSES: i32 = 64;

/// The entry of a bus FilmCraft does not feed, before it is set up: no channels.
fn no_bus() -> AudioBusBuffers {
    AudioBusBuffers { numChannels: 0, silenceFlags: 0, __field0: AudioBusBuffers__type0 { channelBuffers32: std::ptr::null_mut() } }
}

/// Most channels an auxiliary (inactive) bus may declare.
const MAX_AUX_CHANNELS: i32 = 64;

/// The entry of an auxiliary bus: its declared width, its (null) channel pointers.
fn aux_bus(ptrs: &mut [*mut f32]) -> AudioBusBuffers {
    AudioBusBuffers { numChannels: ptrs.len() as i32, silenceFlags: 0, __field0: AudioBusBuffers__type0 { channelBuffers32: ptrs.as_mut_ptr() } }
}

impl Vst3Instance {
    /// Processes one block; true when it delivered parameter changes.
    fn process_block(&mut self, channels: &mut [&mut [f32]]) -> bool {
        let n = channels.iter().map(|c| c.len()).min().unwrap_or(0).min(self.ins.first().map_or(0, Vec::len));
        if n == 0 || channels.is_empty() {
            return false;
        }
        if self.broken.is_some() {
            return false;
        }
        let Some(parts) = &self.parts else { return false };
        if !self.processing {
            // SAFETY: an active component; `setProcessing` may answer kNotImplemented, which is fine.
            unsafe { parts.processor.setProcessing(1) };
            self.processing = true;
        }
        let width = self.ins.len();
        for (i, buf) in self.ins.iter_mut().enumerate() {
            crate::feed(&mut buf[..n], channels, i, width);
        }
        // (set again each block: a plug-in may write to these entries)
        for (k, b) in self.in_buses.iter_mut().enumerate() {
            *b = if k == 0 {
                AudioBusBuffers {
                    numChannels: self.ins.len() as i32,
                    silenceFlags: 0,
                    __field0: AudioBusBuffers__type0 { channelBuffers32: self.in_ptrs.as_mut_ptr() },
                }
            } else {
                aux_bus(&mut self.aux_ptrs[0][k])
            };
        }
        for (k, b) in self.out_buses.iter_mut().enumerate() {
            *b = if k == 0 {
                AudioBusBuffers {
                    numChannels: self.outs.len() as i32,
                    silenceFlags: 0,
                    __field0: AudioBusBuffers__type0 { channelBuffers32: self.out_ptrs.as_mut_ptr() },
                }
            } else {
                aux_bus(&mut self.aux_ptrs[1][k])
            };
        }
        self.out_changes.clear();
        self.context.projectTimeSamples = self.position;
        self.context.continousTimeSamples = self.position;
        self.context.projectTimeMusic = self.position as f64 / self.sample_rate * 2.0;
        let changes = self.changes.as_com_ref::<IParameterChanges>().map_or(std::ptr::null_mut(), |r| r.as_ptr());
        let out_changes = self.out_changes.as_com_ref::<IParameterChanges>().map_or(std::ptr::null_mut(), |r| r.as_ptr());
        let mut data = ProcessData {
            processMode: self.process_mode,
            symbolicSampleSize: int(SymbolicSampleSizes_::kSample32),
            numSamples: n as i32,
            numInputs: self.in_buses.len() as i32,
            numOutputs: self.out_buses.len() as i32,
            inputs: self.in_buses.as_mut_ptr(),
            outputs: self.out_buses.as_mut_ptr(),
            inputParameterChanges: changes,
            outputParameterChanges: out_changes,
            inputEvents: std::ptr::null_mut(),
            outputEvents: std::ptr::null_mut(),
            processContext: &mut self.context,
        };
        // SAFETY: an active processor; every pointer in `data` points at buffers and objects this
        // instance owns, valid for `n` frames, for the duration of the call.
        let r = unsafe { parts.processor.process(&mut data) };
        // a value the plug-in has now taken may change its latency (a look-ahead setting)
        let delivered = self.changes.count.load(Ordering::Relaxed) > 0;
        self.latency_stale |= delivered;
        self.changes.clear();
        self.position += n as i64;
        if r != kResultOk {
            // the plug-in failed this block (kResultFalse included: the SDK does not say the
            // output was written): the input is left as it was, and from now on (its state after
            // a failed block is unknown), so the render reports it and it is not pooled
            self.broken = Some(if r == kResultFalse { "it could not process a block (kResultFalse)" } else { "it could not process a block" });
            return delivered;
        }
        let outs = self.outs.len();
        // a mono plug-in fills a stereo pair; channels past the plug-in's (5.1 surrounds) pass through
        let fill = if outs == 1 { 2 } else { outs };
        for (i, ch) in channels.iter_mut().enumerate().take(fill) {
            if let Some(src) = self.outs.get(i.min(outs.saturating_sub(1))) {
                ch[..n].copy_from_slice(&src[..n]);
            }
        }
        delivered
    }

    /// Reads the latency again (on the UI thread) when parameter changes reached the plug-in.
    fn read_latency_again(&mut self) {
        if !std::mem::take(&mut self.latency_stale) || self.broken.is_some() {
            return;
        }
        let Some(parts) = self.parts.take() else { return };
        // `getLatencySamples` and `getTailSamples` are UI-thread calls
        let read = self.ui.run(move || {
            // SAFETY: an active processor.
            let latency = unsafe { parts.processor.getLatencySamples() } as usize;
            // SAFETY: as above.
            let tail = tail_of(unsafe { parts.processor.getTailSamples() });
            (parts, latency, tail)
        });
        match read {
            Some((parts, latency, tail)) => {
                self.tail = tail;
                self.parts = Some(parts);
                self.latency = latency;
            }
            None => self.broken = Some("its latency could not be read"),
        }
    }
}

impl PluginInstance for Vst3Instance {
    fn set_param(&mut self, index: usize, value: f64) {
        if let Some(&id) = self.ids.get(index)
            && id != u32::MAX
        {
            self.changes.set(id, value.clamp(0.0, 1.0));
        }
    }

    fn process(&mut self, channels: &mut [&mut [f32]]) {
        // read again on the first block after the changes stop (one UI-thread round trip per
        // change, not one per automated block), every `LATENCY_READ_BLOCKS` blocks while they go
        // on (continuous automation), and when the renderer settles new values
        if self.process_block(channels) {
            self.changed_blocks += 1;
            if self.changed_blocks < LATENCY_READ_BLOCKS {
                return;
            }
        }
        self.changed_blocks = 0;
        self.read_latency_again();
    }

    fn refresh_latency(&mut self) {
        self.read_latency_again();
    }

    fn reset(&mut self) {
        if self.broken.is_some() {
            return; // not active: kept only to be shut down
        }
        let Some(parts) = self.parts.take() else { return };
        if self.processing {
            // SAFETY: a processing instance, stopped by the thread that processed.
            unsafe { parts.processor.setProcessing(0) };
            self.processing = false;
        }
        // deactivating and activating again drops what it holds (on the UI thread)
        let again = self.ui.run(move || {
            // SAFETY: an active, stopped component.
            let active = unsafe {
                parts.component.setActive(0);
                ok(parts.component.setActive(1))
            };
            (parts, active)
        });
        // one that did not start again is kept only to be shut down (it stays initialised)
        self.active = again.as_ref().is_some_and(|(_, active)| *active);
        if !self.active {
            self.broken = self.broken.or(Some("it did not start again after a reset"));
        }
        self.parts = again.map(|(parts, _)| parts);
        self.position = 0;
        // values sent before stay in effect: the plug-in keeps its parameters across activation
    }

    fn output_channels(&self) -> usize {
        // a mono plug-in fills a stereo pair
        match self.outs.len() {
            1 => 2,
            n => n,
        }
    }

    fn latency(&self) -> usize {
        self.latency
    }

    fn tail(&self) -> Option<usize> {
        self.tail
    }

    fn reusable(&self) -> bool {
        self.broken.is_none() && self.parts.is_some()
    }

    fn failure(&self) -> Option<&str> {
        self.broken
    }
}

impl Drop for Vst3Instance {
    fn drop(&mut self) {
        let Some(parts) = self.parts.take() else { return };
        if self.processing {
            // SAFETY: a processing instance, stopped by the thread that processed.
            unsafe { parts.processor.setProcessing(0) };
        }
        // deactivated (when active), terminated and released on the UI thread, in the order the
        // spec requires
        let active = self.active;
        let _ = self.ui.run(move || {
            // SAFETY: an initialised, stopped component, deactivated only when active, shut down once.
            unsafe {
                if active {
                    parts.component.setActive(0);
                }
                parts.component.terminate();
            }
            drop(parts);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_executable_identity_does_not_wait_for_a_module_loading() {
        // a scan holds the module list while a library loads (its entry code may be slow)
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

    #[test]
    fn class_ids_round_trip_through_hex() {
        let cid = [0x5C, 0x0A, 0x1D, 0, 0x11, 0x11, 0x22, 0x22, 0x33, 0x33, 0x44, 0x44, 0x55, 0x55, 0x66, 0x66];
        assert_eq!(parse_hex(&hex(&cid)), Some(cid));
        assert_eq!(parse_hex("xyz"), None);
    }

    #[test]
    fn class_ids_are_saved_in_the_same_order_on_every_platform() {
        // the bindings lay a class id out per platform (Windows: COM order)
        let native = tuid_bytes(&vst3::uid(0x4643_5447, 0x1122_3344, 0x5566_7788, 0x99AA_BBCC));
        assert_eq!(hex(&native), "464354471122334455667788".to_string() + "99AABBCC");
        assert_eq!(parse_hex(&hex(&native)), Some(native));
        let swapped = guid_swap(&native);
        assert_eq!(guid_swap(&swapped), native, "the swap undoes itself");
        assert_eq!(&swapped[..8], &[native[3], native[2], native[1], native[0], native[5], native[4], native[7], native[6]]);
    }

    #[test]
    fn stepped_parameters_are_switches_only_when_they_read_off_and_on() {
        let texts = |t: &[&str]| t.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(stepped_kind(&texts(&["Off", "On"])), PluginParamKind::Toggle);
        assert_eq!(stepped_kind(&texts(&["", ""])), PluginParamKind::Toggle);
        assert_eq!(stepped_kind(&texts(&["1 band", "4 bands"])), PluginParamKind::Choice { options: vec![("1 band".into(), 0.0), ("4 bands".into(), 1.0)] });
        assert_eq!(
            stepped_kind(&texts(&["Tube", "", "Fuzz"])),
            PluginParamKind::Choice { options: vec![("Tube".into(), 0.0), ("1".into(), 0.5), ("Fuzz".into(), 1.0)] }
        );
    }

    #[test]
    fn a_parameters_own_text_becomes_its_shown_numbers() {
        assert_eq!(text_number(" -24.0 dB"), Some((-24.0, "dB".into())));
        assert_eq!(text_number("\u{2212}3"), Some((-3.0, String::new())));
        assert_eq!(text_number("1.5 kHz"), Some((1500.0, "Hz".into())));
        assert_eq!(text_number("-inf dB"), None);
        let texts: Vec<String> = ["-24.0 dB", "0.0 dB", "+12.0 dB"].iter().map(|s| s.to_string()).collect();
        let identity = [0.0, 0.5, 1.0];
        assert_eq!(display_table(&texts, &identity, ""), Some((vec![-24.0, 0.0, 12.0], "dB".into())));
        // rounded text on a straight line is that line; on a logarithmic one, that curve
        let rounded: Vec<String> = ["0 %", "33 %", "67 %", "100 %"].iter().map(|s| s.to_string()).collect();
        assert_eq!(display_table(&rounded, &[0.0, 1.0 / 3.0, 2.0 / 3.0, 1.0], ""), Some((vec![0.0, 100.0], "%".into())));
        let hz: Vec<String> = ["20 Hz", "632 Hz", "20.0 kHz"].iter().map(|s| s.to_string()).collect();
        let (table, unit) = display_table(&hz, &identity, "").unwrap();
        assert_eq!((table.len(), unit.as_str()), (LOG_POINTS, "Hz"));
        assert!((table[LOG_POINTS / 2] - 632.456).abs() < 0.01 && (table[LOG_POINTS - 1] - 20000.0).abs() < 1e-6);
        // a value between two points reads as the curve does, to the text's precision
        let p = PluginParam {
            id: "0".into(),
            name: "Crossover".into(),
            min: 0.0,
            max: 1.0,
            default: 0.0,
            kind: PluginParamKind::Number { unit: unit.clone(), integer: false },
            display: table,
        };
        let at = 0.4771;
        let exact = 20.0 * 1000f64.powf(at);
        assert!((p.shown(at) - exact).abs() < 0.1, "{} vs {exact}", p.shown(at));
        // words, or numbers that do not run one way: the controller's plain values, else 0–1
        let words: Vec<String> = ["Off", "Half", "Full"].iter().map(|s| s.to_string()).collect();
        assert_eq!(display_table(&words, &identity, "%"), None);
        // rounded text with flat steps that is no straight or log line: not read as numbers
        let steps: Vec<String> = ["0", "0", "0", "5", "10"].iter().map(|s| s.to_string()).collect();
        assert_eq!(display_table(&steps, &[0.0, 0.25, 0.5, 0.75, 1.0], ""), None);
        assert_eq!(display_table(&words, &[0.0, 50.0, 100.0], "%"), Some((vec![0.0, 50.0, 100.0], "%".into())));
    }
}
