//! FilmCraft Test Gain: a stereo gain effect, as a VST3 (`vst3_gain`, normalized gain 0..1,
//! linear), a CLAP (`clap_gain`, "Gain" -24..12 dB) and an LV2 (`lv2_gain`, a "Gain" control port
//! -24..12 dB and a "Trim" `patch:writable` parameter -24..0 dB) plug-in, for the host's tests.

mod clap_gain;
mod lv2_gain;
mod vst3_gain;

use std::ffi::c_void;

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
