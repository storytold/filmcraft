//! The CLAP side: one stereo in / out port, one parameter (id 0, "Gain", -24..12 dB).

use std::ffi::{CStr, c_char, c_void};
use std::sync::atomic::{AtomicU32, Ordering};

use clap_sys::entry::clap_plugin_entry;
use clap_sys::events::{CLAP_EVENT_PARAM_VALUE, clap_event_param_value};
use clap_sys::ext::audio_ports::{CLAP_AUDIO_PORT_IS_MAIN, CLAP_EXT_AUDIO_PORTS, CLAP_PORT_STEREO, clap_audio_port_info, clap_plugin_audio_ports};
use clap_sys::ext::latency::{CLAP_EXT_LATENCY, clap_plugin_latency};
use clap_sys::ext::params::{CLAP_EXT_PARAMS, CLAP_PARAM_IS_AUTOMATABLE, clap_param_info, clap_plugin_params};
use clap_sys::factory::plugin_factory::{CLAP_PLUGIN_FACTORY_ID, clap_plugin_factory};
use clap_sys::host::clap_host;
use clap_sys::plugin::{clap_plugin, clap_plugin_descriptor};
use clap_sys::process::{CLAP_PROCESS_CONTINUE, clap_process, clap_process_status};
use clap_sys::version::CLAP_VERSION;

/// The latency the CLAP side reports, in samples.
pub const LATENCY: u32 = 32;

struct Desc(clap_plugin_descriptor);
// SAFETY: only static strings.
unsafe impl Sync for Desc {}
struct Features([*const c_char; 3]);
// SAFETY: only static strings.
unsafe impl Sync for Features {}

static FEATURES: Features = Features([c"audio-effect".as_ptr(), c"stereo".as_ptr(), std::ptr::null()]);
static DESCRIPTOR: Desc = Desc(clap_plugin_descriptor {
    clap_version: CLAP_VERSION,
    id: c"org.filmcraft.test-gain".as_ptr(),
    name: c"FilmCraft Test Gain".as_ptr(),
    vendor: c"FilmCraft".as_ptr(),
    url: c"".as_ptr(),
    manual_url: c"".as_ptr(),
    support_url: c"".as_ptr(),
    version: c"1.0".as_ptr(),
    description: c"A gain for tests".as_ptr(),
    features: &FEATURES.0 as *const [*const c_char; 3] as *const *const c_char,
});

struct Gain {
    plugin: clap_plugin,
    gain_db: AtomicU32,
}

unsafe fn gain(p: *const clap_plugin) -> &'static Gain {
    unsafe { &*((*p).plugin_data as *const Gain) }
}

unsafe extern "C" fn init(_p: *const clap_plugin) -> bool {
    true
}
unsafe extern "C" fn destroy(p: *const clap_plugin) {
    unsafe { drop(Box::from_raw((*p).plugin_data as *mut Gain)) };
}
unsafe extern "C" fn activate(_p: *const clap_plugin, _sr: f64, _min: u32, _max: u32) -> bool {
    true
}
unsafe extern "C" fn nothing(_p: *const clap_plugin) {}
unsafe extern "C" fn start(_p: *const clap_plugin) -> bool {
    true
}

unsafe extern "C" fn process(p: *const clap_plugin, data: *const clap_process) -> clap_process_status {
    unsafe {
        let g = gain(p);
        let data = &*data;
        let events = &*data.in_events;
        let n = (events.size.unwrap())(events);
        for i in 0..n {
            let h = (events.get.unwrap())(events, i);
            if (*h).type_ == CLAP_EVENT_PARAM_VALUE {
                let e = &*(h as *const clap_event_param_value);
                if e.param_id == 0 {
                    g.gain_db.store((e.value as f32).to_bits(), Ordering::Relaxed);
                }
            }
        }
        let k = crate::db(f32::from_bits(g.gain_db.load(Ordering::Relaxed)));
        let frames = data.frames_count as usize;
        let input = &*data.audio_inputs;
        let output = &*data.audio_outputs;
        for ch in 0..2 {
            let src = std::slice::from_raw_parts(*input.data32.add(ch), frames);
            let dst = std::slice::from_raw_parts_mut(*output.data32.add(ch), frames);
            for (d, s) in dst.iter_mut().zip(src) {
                *d = s * k;
            }
        }
    }
    CLAP_PROCESS_CONTINUE
}

unsafe extern "C" fn ports_count(_p: *const clap_plugin, _input: bool) -> u32 {
    1
}
unsafe extern "C" fn ports_get(_p: *const clap_plugin, index: u32, _input: bool, info: *mut clap_audio_port_info) -> bool {
    if index != 0 {
        return false;
    }
    unsafe {
        let info = &mut *info;
        info.id = 0;
        info.flags = CLAP_AUDIO_PORT_IS_MAIN;
        info.channel_count = 2;
        info.port_type = CLAP_PORT_STEREO.as_ptr();
        info.in_place_pair = u32::MAX;
    }
    true
}
static PORTS: clap_plugin_audio_ports = clap_plugin_audio_ports { count: Some(ports_count), get: Some(ports_get) };

unsafe extern "C" fn params_count(_p: *const clap_plugin) -> u32 {
    1
}
unsafe extern "C" fn params_info(_p: *const clap_plugin, index: u32, info: *mut clap_param_info) -> bool {
    if index != 0 {
        return false;
    }
    unsafe {
        let info = &mut *info;
        info.id = 0;
        info.flags = CLAP_PARAM_IS_AUTOMATABLE;
        for (d, s) in info.name.iter_mut().zip(b"Gain\0") {
            *d = *s as c_char;
        }
        info.min_value = -24.0;
        info.max_value = 12.0;
        info.default_value = 0.0;
    }
    true
}
unsafe extern "C" fn params_value(p: *const clap_plugin, id: u32, out: *mut f64) -> bool {
    if id != 0 {
        return false;
    }
    unsafe { *out = f64::from(f32::from_bits(gain(p).gain_db.load(Ordering::Relaxed))) };
    true
}
static PARAMS: clap_plugin_params = clap_plugin_params {
    count: Some(params_count),
    get_info: Some(params_info),
    get_value: Some(params_value),
    value_to_text: None,
    text_to_value: None,
    flush: None,
};

unsafe extern "C" fn latency(_p: *const clap_plugin) -> u32 {
    LATENCY
}
static LATENCY_EXT: clap_plugin_latency = clap_plugin_latency { get: Some(latency) };

unsafe extern "C" fn extension(_p: *const clap_plugin, id: *const c_char) -> *const c_void {
    let id = unsafe { CStr::from_ptr(id) };
    if id == CLAP_EXT_AUDIO_PORTS {
        &PORTS as *const _ as *const c_void
    } else if id == CLAP_EXT_PARAMS {
        &PARAMS as *const _ as *const c_void
    } else if id == CLAP_EXT_LATENCY {
        &LATENCY_EXT as *const _ as *const c_void
    } else {
        std::ptr::null()
    }
}

unsafe extern "C" fn count(_f: *const clap_plugin_factory) -> u32 {
    1
}
unsafe extern "C" fn get_descriptor(_f: *const clap_plugin_factory, index: u32) -> *const clap_plugin_descriptor {
    if index == 0 { &DESCRIPTOR.0 } else { std::ptr::null() }
}
unsafe extern "C" fn create(_f: *const clap_plugin_factory, _host: *const clap_host, id: *const c_char) -> *const clap_plugin {
    if unsafe { CStr::from_ptr(id) } != c"org.filmcraft.test-gain" {
        return std::ptr::null();
    }
    let g = Box::into_raw(Box::new(Gain {
        plugin: clap_plugin {
            desc: &DESCRIPTOR.0,
            plugin_data: std::ptr::null_mut(),
            init: Some(init),
            destroy: Some(destroy),
            activate: Some(activate),
            deactivate: Some(nothing),
            start_processing: Some(start),
            stop_processing: Some(nothing),
            reset: Some(nothing),
            process: Some(process),
            get_extension: Some(extension),
            on_main_thread: Some(nothing),
        },
        gain_db: AtomicU32::new(0f32.to_bits()),
    }));
    unsafe {
        (*g).plugin.plugin_data = g as *mut c_void;
        &(*g).plugin
    }
}
static FACTORY: clap_plugin_factory = clap_plugin_factory { get_plugin_count: Some(count), get_plugin_descriptor: Some(get_descriptor), create_plugin: Some(create) };

unsafe extern "C" fn entry_init(_path: *const c_char) -> bool {
    true
}
unsafe extern "C" fn entry_deinit() {}
unsafe extern "C" fn get_factory(id: *const c_char) -> *const c_void {
    if unsafe { CStr::from_ptr(id) } == CLAP_PLUGIN_FACTORY_ID { &FACTORY as *const _ as *const c_void } else { std::ptr::null() }
}

pub const ENTRY: clap_plugin_entry = clap_plugin_entry { clap_version: CLAP_VERSION, init: Some(entry_init), deinit: Some(entry_deinit), get_factory: Some(get_factory) };
