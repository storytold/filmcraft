//! FilmCraft Test Gain: a stereo gain effect, as a VST3 (`vst3_gain`, normalized gain 0..1,
//! linear), a CLAP (`clap_gain`, "Gain" -24..12 dB) and an LV2 (`lv2_gain`, a "Gain" control port
//! -24..12 dB and a "Trim" `patch:writable` parameter -24..0 dB) plug-in, for the host's tests.

mod clap_gain;
mod lv2_gain;
mod vst3_gain;

use std::ffi::c_void;

/// Where each copy of this library that was loaded writes its own path when it loads, for the
/// tests that a library is never loaded (a copy loaded and unloaded again leaves no mapping, but
/// this line stays).
pub fn load_log() -> std::path::PathBuf {
    std::env::temp_dir().join(format!("filmcraft-fixture-loads-{}", std::process::id()))
}

#[cfg(target_os = "linux")]
#[used]
#[link_section = ".init_array"]
static RECORD_LOAD: extern "C" fn() = record_load;

/// The path this library was loaded from.
#[cfg(target_os = "linux")]
fn own_path() -> Option<String> {
    #[repr(C)]
    struct DlInfo {
        fname: *const std::ffi::c_char,
        fbase: *mut c_void,
        sname: *const std::ffi::c_char,
        saddr: *mut c_void,
    }
    extern "C" {
        fn dladdr(addr: *const c_void, info: *mut DlInfo) -> i32;
    }
    let mut info = DlInfo { fname: std::ptr::null(), fbase: std::ptr::null_mut(), sname: std::ptr::null(), saddr: std::ptr::null_mut() };
    // SAFETY: an address inside this library and an out-structure of the right layout.
    if unsafe { dladdr(record_load as *const c_void, &mut info) } == 0 || info.fname.is_null() {
        return None;
    }
    // SAFETY: dladdr gives a NUL-terminated path that lives as long as the mapping.
    Some(unsafe { std::ffi::CStr::from_ptr(info.fname) }.to_string_lossy().into_owned())
}

/// Runs when the library is loaded: appends the path it was loaded from to [`load_log`].
#[cfg(target_os = "linux")]
extern "C" fn record_load() {
    use std::io::Write;
    let Some(path) = own_path() else { return };
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(load_log()) {
        let _ = writeln!(f, "{path}");
    }
}

/// The tail the VST3 and CLAP sides report, in samples: what a file `<library>.tail` says, else 0.
pub(crate) fn tail_setting() -> u32 {
    #[cfg(target_os = "linux")]
    if let Some(text) = own_path().and_then(|p| std::fs::read_to_string(format!("{p}.tail")).ok()) {
        return text.trim().parse().unwrap_or(0);
    }
    0
}

/// A slow module start, for the host's tests: while a file `<library>.hold` exists, the VST3 and
/// CLAP entries
/// wait (20 s at most), after saying so with a file `<library>.held`.
#[cfg(target_os = "linux")]
pub(crate) fn hold_entry() {
    let Some(path) = own_path() else { return };
    let hold = format!("{path}.hold");
    if !std::path::Path::new(&hold).exists() {
        return;
    }
    let _ = std::fs::write(format!("{path}.held"), "");
    let start = std::time::Instant::now();
    while std::path::Path::new(&hold).exists() && start.elapsed().as_secs() < 20 {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// dB to a linear factor.
pub(crate) fn db(v: f32) -> f32 {
    10f32.powf(v / 20.0)
}

#[cfg(target_os = "windows")]
#[unsafe(no_mangle)]
extern "system" fn InitDll() -> bool {
    true
}

#[cfg(target_os = "windows")]
#[unsafe(no_mangle)]
extern "system" fn ExitDll() -> bool {
    true
}

#[cfg(target_os = "macos")]
#[unsafe(no_mangle)]
extern "system" fn BundleEntry(_bundle_ref: *mut c_void) -> bool {
    true
}

#[cfg(target_os = "macos")]
#[unsafe(no_mangle)]
extern "system" fn BundleExit() -> bool {
    true
}

#[cfg(target_os = "linux")]
#[unsafe(no_mangle)]
extern "system" fn ModuleEntry(_library_handle: *mut c_void) -> bool {
    hold_entry();
    true
}

#[cfg(target_os = "linux")]
#[unsafe(no_mangle)]
extern "system" fn ModuleExit() -> bool {
    true
}

#[unsafe(no_mangle)]
extern "system" fn GetPluginFactory() -> *mut vst3::Steinberg::IPluginFactory {
    vst3_gain::factory()
}

#[unsafe(no_mangle)]
pub static clap_entry: clap_sys::entry::clap_plugin_entry = clap_gain::ENTRY;

#[unsafe(no_mangle)]
pub extern "C" fn lv2_descriptor(index: u32) -> *const c_void {
    lv2_gain::descriptor(index)
}

#[unsafe(no_mangle)]
pub extern "C" fn lv2ui_descriptor(index: u32) -> *const c_void {
    lv2_gain::ui_descriptor(index)
}
