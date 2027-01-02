//! The CLAP side: one stereo in / out port, one parameter (id 0, "Gain", -24..12 dB).

use std::ffi::{CStr, c_char, c_void};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

use clap_sys::entry::clap_plugin_entry;
use clap_sys::events::{
    CLAP_EVENT_PARAM_GESTURE_BEGIN, CLAP_EVENT_PARAM_GESTURE_END, CLAP_EVENT_PARAM_VALUE, clap_event_header, clap_event_param_gesture,
    clap_event_param_value, clap_input_events, clap_output_events,
};
use clap_sys::ext::gui::{CLAP_EXT_GUI, CLAP_WINDOW_API_X11, clap_host_gui, clap_plugin_gui, clap_window};
use clap_sys::ext::timer_support::{CLAP_EXT_TIMER_SUPPORT, clap_host_timer_support, clap_plugin_timer_support};
use clap_sys::ext::audio_ports::{CLAP_AUDIO_PORT_IS_MAIN, CLAP_EXT_AUDIO_PORTS, CLAP_PORT_STEREO, clap_audio_port_info, clap_plugin_audio_ports};
use clap_sys::ext::latency::{CLAP_EXT_LATENCY, clap_plugin_latency};
use clap_sys::ext::tail::{CLAP_EXT_TAIL, clap_plugin_tail};
use clap_sys::ext::render::{CLAP_EXT_RENDER, clap_plugin_render, clap_plugin_render_mode};
use clap_sys::ext::params::{CLAP_EXT_PARAMS, CLAP_PARAM_IS_AUTOMATABLE, CLAP_PARAM_RESCAN_VALUES, clap_host_params, clap_param_info, clap_plugin_params};
use clap_sys::factory::plugin_factory::{CLAP_PLUGIN_FACTORY_ID, clap_plugin_factory};
use clap_sys::host::clap_host;
use clap_sys::plugin::{clap_plugin, clap_plugin_descriptor};
use clap_sys::process::{CLAP_PROCESS_CONTINUE, CLAP_PROCESS_ERROR, clap_process, clap_process_status};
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
    host: *const clap_host,
    gain_db: AtomicU32,
    /// The editor: whether it has a parent window, and whether its timer asked for a value.
    parented: std::sync::atomic::AtomicBool,
    timer_fired: std::sync::atomic::AtomicBool,
}

unsafe fn gain(p: *const clap_plugin) -> &'static Gain {
    unsafe { &*((*p).plugin_data as *const Gain) }
}

extern "C" {
    fn pthread_self() -> usize;
}

/// The main ports' width and the number of input ports (the first main, the others a mono
/// side-chain), which the tests can change.
static MAIN_CHANNELS: AtomicU32 = AtomicU32::new(2);
static INPUT_PORTS: AtomicU32 = AtomicU32::new(1);

/// For the host's tests: sets the main ports' width and the number of input ports.
#[no_mangle]
pub extern "C" fn filmcraft_fixture_clap_ports(main_channels: u32, input_ports: u32) {
    MAIN_CHANNELS.store(main_channels, Ordering::SeqCst);
    INPUT_PORTS.store(input_ports, Ordering::SeqCst);
}

/// The thread of the last init, activate, on_main_thread, deactivate and destroy call (0: none).
static CALLED_ON: [AtomicUsize; 5] = [const { AtomicUsize::new(0) }; 5];

fn record(call: usize) {
    // SAFETY: always callable.
    CALLED_ON[call].store(unsafe { pthread_self() }, Ordering::SeqCst);
}

/// For the host's tests: forgets the recorded threads.
#[no_mangle]
pub extern "C" fn filmcraft_fixture_clap_clear_threads() {
    CALLED_ON.iter().for_each(|c| c.store(0, Ordering::SeqCst));
}

/// For the host's tests: the thread (`pthread_self`) of the last call of kind `call` (0 init,
/// 1 activate, 2 on_main_thread, 3 deactivate, 4 destroy), 0 when there was none.
#[no_mangle]
pub extern "C" fn filmcraft_fixture_clap_thread(call: u32) -> usize {
    CALLED_ON.get(call as usize).map_or(0, |c| c.load(Ordering::SeqCst))
}

unsafe extern "C" fn init(p: *const clap_plugin) -> bool {
    record(0);
    // asks for `on_main_thread`, as plug-ins do to finish work off the audio thread
    unsafe {
        let host = &*gain(p).host;
        (host.request_callback.unwrap())(host);
    }
    true
}
unsafe extern "C" fn destroy(p: *const clap_plugin) {
    record(4);
    unsafe { drop(Box::from_raw((*p).plugin_data as *mut Gain)) };
}
/// Activations refuse while set; `reset` calls made while not active are counted.
static REFUSE_ACTIVATION: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static RESETS_WHILE_INACTIVE: AtomicU32 = AtomicU32::new(0);

/// For the host's tests: makes activation fail (or work again); returns how many times `reset`
/// was called on an inactive plug-in so far.
#[no_mangle]
pub extern "C" fn filmcraft_fixture_clap_refuse_activation(refuse: bool) -> u32 {
    REFUSE_ACTIVATION.store(refuse, Ordering::SeqCst);
    RESETS_WHILE_INACTIVE.load(Ordering::SeqCst)
}

unsafe extern "C" fn reset(_p: *const clap_plugin) {
    if !ACTIVE.load(Ordering::SeqCst) {
        RESETS_WHILE_INACTIVE.fetch_add(1, Ordering::SeqCst);
    }
}

unsafe extern "C" fn activate(_p: *const clap_plugin, _sr: f64, _min: u32, _max: u32) -> bool {
    record(1);
    if REFUSE_ACTIVATION.load(Ordering::SeqCst) {
        return false;
    }
    ACTIVE.store(true, Ordering::SeqCst);
    ACTIVATIONS.fetch_add(1, Ordering::SeqCst);
    ACTIVE_LATENCY.store(NEXT_LATENCY.load(Ordering::SeqCst), Ordering::SeqCst);
    true
}
unsafe extern "C" fn on_main_thread(_p: *const clap_plugin) {
    record(2);
}
unsafe extern "C" fn deactivate(_p: *const clap_plugin) {
    record(3);
    ACTIVE.store(false, Ordering::SeqCst);
}
unsafe extern "C" fn nothing(_p: *const clap_plugin) {}
/// `start_processing` fails while set.
static FAIL_START: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// For the host's tests: makes `start_processing` fail (or work again).
#[no_mangle]
pub extern "C" fn filmcraft_fixture_clap_fail_start(fail: bool) {
    FAIL_START.store(fail, Ordering::SeqCst);
}

unsafe extern "C" fn start(_p: *const clap_plugin) -> bool {
    !FAIL_START.load(Ordering::SeqCst)
}

/// Blocks fail (`CLAP_PROCESS_ERROR`) while set.
static FAIL_PROCESS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// For the host's tests: makes `process` fail (or work again).
#[no_mangle]
pub extern "C" fn filmcraft_fixture_clap_fail_process(fail: bool) {
    FAIL_PROCESS.store(fail, Ordering::SeqCst);
}

/// The next blocks that fail (`CLAP_PROCESS_ERROR`), counted down.
static FAIL_BLOCKS: AtomicU32 = AtomicU32::new(0);

/// For the host's tests: makes the next `n` blocks fail.
#[no_mangle]
pub extern "C" fn filmcraft_fixture_clap_fail_blocks(n: u32) {
    FAIL_BLOCKS.store(n, Ordering::SeqCst);
}

unsafe extern "C" fn process(p: *const clap_plugin, data: *const clap_process) -> clap_process_status {
    if FAIL_PROCESS.load(Ordering::SeqCst) || FAIL_BLOCKS.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok() {
        return CLAP_PROCESS_ERROR;
    }
    unsafe {
        let g = gain(p);
        let to = RESTART_TO.swap(0, Ordering::SeqCst);
        if to > 0 {
            NEXT_LATENCY.store(to, Ordering::SeqCst);
            let host = &*g.host;
            (host.request_restart.unwrap())(host);
        }
        let data = &*data;
        // a host must hand over every declared port
        if data.audio_inputs_count != INPUT_PORTS.load(Ordering::SeqCst) || data.audio_outputs_count != 1 {
            return CLAP_PROCESS_ERROR;
        }
        // ... each with its declared width and a buffer for every channel, which is read (a
        // side-chain's too)
        let frames = data.frames_count as usize;
        let main = MAIN_CHANNELS.load(Ordering::SeqCst);
        let ports = std::slice::from_raw_parts(data.audio_inputs, data.audio_inputs_count as usize).iter().chain([&*data.audio_outputs]);
        for (i, port) in ports.enumerate() {
            let width = if i == 0 || i == data.audio_inputs_count as usize { main } else { 1 };
            if port.channel_count != width || port.data32.is_null() {
                return CLAP_PROCESS_ERROR;
            }
            for ch in 0..width as usize {
                let buf = *port.data32.add(ch);
                if buf.is_null() || !std::slice::from_raw_parts(buf, frames).iter().all(|x| x.is_finite()) {
                    return CLAP_PROCESS_ERROR;
                }
            }
        }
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
        let input = &*data.audio_inputs;
        let output = &*data.audio_outputs;
        for ch in 0..main as usize {
            let src = std::slice::from_raw_parts(*input.data32.add(ch), frames);
            let dst = std::slice::from_raw_parts_mut(*output.data32.add(ch), frames);
            for (d, s) in dst.iter_mut().zip(src) {
                *d = s * k;
            }
        }
    }
    CLAP_PROCESS_CONTINUE
}

unsafe extern "C" fn ports_count(_p: *const clap_plugin, input: bool) -> u32 {
    if input { INPUT_PORTS.load(Ordering::SeqCst) } else { 1 }
}
unsafe extern "C" fn ports_get(p: *const clap_plugin, index: u32, input: bool, info: *mut clap_audio_port_info) -> bool {
    if index >= unsafe { ports_count(p, input) } {
        return false;
    }
    unsafe {
        let info = &mut *info;
        info.id = index;
        info.flags = if index == 0 { CLAP_AUDIO_PORT_IS_MAIN } else { 0 };
        info.channel_count = if index == 0 { MAIN_CHANNELS.load(Ordering::SeqCst) } else { 1 };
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
    flush: Some(flush),
};

// The editor: it draws nothing. The host's tests drive it through gain values it is given:
// 11.5 makes it move the knob (a gesture to -6 then -3 dB), 10.5 starts a timer that sends -9 dB
// with no gesture, -23.5 makes it close itself.

unsafe fn push_value(out: *const clap_output_events, value: f64) {
    let e = clap_event_param_value {
        header: header(std::mem::size_of::<clap_event_param_value>(), CLAP_EVENT_PARAM_VALUE),
        param_id: 0,
        cookie: std::ptr::null_mut(),
        note_id: -1,
        port_index: -1,
        channel: -1,
        key: -1,
        value,
    };
    unsafe { ((*out).try_push.unwrap())(out, &e.header) };
}

fn header(size: usize, type_: u16) -> clap_event_header {
    clap_event_header { size: size as u32, time: 0, space_id: clap_sys::events::CLAP_CORE_EVENT_SPACE_ID, type_, flags: 0 }
}

unsafe fn push_gesture(out: *const clap_output_events, type_: u16) {
    let e = clap_event_param_gesture { header: header(std::mem::size_of::<clap_event_param_gesture>(), type_), param_id: 0 };
    unsafe { ((*out).try_push.unwrap())(out, &e.header) };
}

unsafe fn host_extension<T>(host: *const clap_host, id: &CStr) -> Option<&'static T> {
    unsafe { ((*host).get_extension.unwrap())(host, id.as_ptr()).cast::<T>().as_ref() }
}

unsafe extern "C" fn flush(p: *const clap_plugin, input: *const clap_input_events, output: *const clap_output_events) {
    let g = unsafe { gain(p) };
    let n = unsafe { ((*input).size.unwrap())(input) };
    for i in 0..n {
        let h = unsafe { ((*input).get.unwrap())(input, i) };
        if unsafe { (*h).type_ } != CLAP_EVENT_PARAM_VALUE {
            continue;
        }
        let e = unsafe { &*h.cast::<clap_event_param_value>() };
        if !g.parented.load(Ordering::SeqCst) {
            continue;
        }
        if e.value == 11.5 {
            unsafe {
                push_gesture(output, CLAP_EVENT_PARAM_GESTURE_BEGIN);
                push_value(output, -6.0);
                push_value(output, -3.0);
                push_gesture(output, CLAP_EVENT_PARAM_GESTURE_END);
            }
        } else if e.value == 10.5 {
            if let Some(t) = unsafe { host_extension::<clap_host_timer_support>(g.host, CLAP_EXT_TIMER_SUPPORT) } {
                let mut id = 0;
                unsafe { (t.register_timer.unwrap())(g.host, 20, &mut id) };
            }
        } else if e.value == -22.5 {
            // as a preset loaded in the editor: the value changes with no event, only a rescan
            g.gain_db.store((-7.0f32).to_bits(), Ordering::Relaxed);
            if let Some(params) = unsafe { host_extension::<clap_host_params>(g.host, CLAP_EXT_PARAMS) } {
                unsafe { (params.rescan.unwrap())(g.host, CLAP_PARAM_RESCAN_VALUES) };
            }
        } else if e.value == -23.5 {
            if let Some(gui) = unsafe { host_extension::<clap_host_gui>(g.host, CLAP_EXT_GUI) } {
                unsafe { (gui.closed.unwrap())(g.host, false) };
            }
        }
    }
    if g.timer_fired.swap(false, Ordering::SeqCst) {
        unsafe { push_value(output, -9.0) };
    }
}

unsafe extern "C" fn on_timer(p: *const clap_plugin, id: u32) {
    let g = unsafe { gain(p) };
    g.timer_fired.store(true, Ordering::SeqCst);
    if let Some(t) = unsafe { host_extension::<clap_host_timer_support>(g.host, CLAP_EXT_TIMER_SUPPORT) } {
        unsafe { (t.unregister_timer.unwrap())(g.host, id) };
    }
}
static TIMERS: clap_plugin_timer_support = clap_plugin_timer_support { on_timer: Some(on_timer) };

unsafe extern "C" fn gui_supported(_p: *const clap_plugin, api: *const c_char, floating: bool) -> bool {
    !floating && unsafe { CStr::from_ptr(api) } == CLAP_WINDOW_API_X11
}
unsafe extern "C" fn gui_create(p: *const clap_plugin, api: *const c_char, floating: bool) -> bool {
    unsafe { gui_supported(p, api, floating) }
}
unsafe extern "C" fn gui_destroy(p: *const clap_plugin) {
    unsafe { gain(p) }.parented.store(false, Ordering::SeqCst);
}
unsafe extern "C" fn gui_size(_p: *const clap_plugin, width: *mut u32, height: *mut u32) -> bool {
    unsafe {
        *width = 320;
        *height = 200;
    }
    true
}
unsafe extern "C" fn gui_parent(p: *const clap_plugin, window: *const clap_window) -> bool {
    let parented = unsafe { (*window).specific.x11 } != 0;
    unsafe { gain(p) }.parented.store(parented, Ordering::SeqCst);
    parented
}
unsafe extern "C" fn gui_show(_p: *const clap_plugin) -> bool {
    true
}
static GUI: clap_plugin_gui = clap_plugin_gui {
    is_api_supported: Some(gui_supported),
    get_preferred_api: None,
    create: Some(gui_create),
    destroy: Some(gui_destroy),
    set_scale: None,
    get_size: Some(gui_size),
    can_resize: None,
    get_resize_hints: None,
    adjust_size: None,
    set_size: None,
    set_parent: Some(gui_parent),
    set_transient: None,
    suggest_title: None,
    show: Some(gui_show),
    hide: None,
};

/// The latency reported from the next activation on (set by a test's restart request).
static NEXT_LATENCY: AtomicU32 = AtomicU32::new(LATENCY);
static ACTIVE_LATENCY: AtomicU32 = AtomicU32::new(LATENCY);
/// A restart to ask for from the next `process`, with the latency it brings (0: none).
static RESTART_TO: AtomicU32 = AtomicU32::new(0);
static ACTIVATIONS: AtomicU32 = AtomicU32::new(0);

/// For the host's tests: from the next block the plug-in asks to be restarted, and reports
/// `latency` once active again. Returns the number of activations so far.
#[no_mangle]
pub extern "C" fn filmcraft_fixture_clap_restart(latency: u32) -> u32 {
    if latency > 0 {
        RESTART_TO.store(latency, Ordering::SeqCst);
    }
    ACTIVATIONS.load(Ordering::SeqCst)
}

unsafe extern "C" fn latency(_p: *const clap_plugin) -> u32 {
    ACTIVE_LATENCY.load(Ordering::SeqCst)
}
static LATENCY_EXT: clap_plugin_latency = clap_plugin_latency { get: Some(latency) };

/// The render mode the host last set on an instance (-1: none).
static RENDER_MODE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

/// For the host's tests: the render mode set since the last call (-1: none).
#[no_mangle]
pub extern "C" fn filmcraft_fixture_clap_render_mode() -> i32 {
    RENDER_MODE.swap(-1, Ordering::SeqCst)
}

unsafe extern "C" fn real_time_only(_p: *const clap_plugin) -> bool {
    false
}
unsafe extern "C" fn set_render_mode(_p: *const clap_plugin, mode: clap_plugin_render_mode) -> bool {
    RENDER_MODE.store(mode, Ordering::SeqCst);
    true
}
unsafe extern "C" fn tail(_p: *const clap_plugin) -> u32 {
    crate::tail_setting()
}
static TAIL_EXT: clap_plugin_tail = clap_plugin_tail { get: Some(tail) };

static RENDER_EXT: clap_plugin_render = clap_plugin_render { has_hard_realtime_requirement: Some(real_time_only), set: Some(set_render_mode) };

unsafe extern "C" fn extension(_p: *const clap_plugin, id: *const c_char) -> *const c_void {
    let id = unsafe { CStr::from_ptr(id) };
    if id == CLAP_EXT_AUDIO_PORTS {
        &PORTS as *const _ as *const c_void
    } else if id == CLAP_EXT_PARAMS {
        &PARAMS as *const _ as *const c_void
    } else if id == CLAP_EXT_LATENCY {
        &LATENCY_EXT as *const _ as *const c_void
    } else if id == CLAP_EXT_GUI {
        &GUI as *const _ as *const c_void
    } else if id == CLAP_EXT_TIMER_SUPPORT {
        &TIMERS as *const _ as *const c_void
    } else if id == CLAP_EXT_TAIL {
        &TAIL_EXT as *const _ as *const c_void
    } else if id == CLAP_EXT_RENDER {
        &RENDER_EXT as *const _ as *const c_void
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
unsafe extern "C" fn create(_f: *const clap_plugin_factory, host: *const clap_host, id: *const c_char) -> *const clap_plugin {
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
            deactivate: Some(deactivate),
            start_processing: Some(start),
            stop_processing: Some(nothing),
            reset: Some(reset),
            process: Some(process),
            get_extension: Some(extension),
            on_main_thread: Some(on_main_thread),
        },
        host,
        gain_db: AtomicU32::new(0f32.to_bits()),
        parented: std::sync::atomic::AtomicBool::new(false),
        timer_fired: std::sync::atomic::AtomicBool::new(false),
    }));
    unsafe {
        (*g).plugin.plugin_data = g as *mut c_void;
        &(*g).plugin
    }
}
static FACTORY: clap_plugin_factory = clap_plugin_factory { get_plugin_count: Some(count), get_plugin_descriptor: Some(get_descriptor), create_plugin: Some(create) };

unsafe extern "C" fn entry_init(_path: *const c_char) -> bool {
    #[cfg(target_os = "linux")]
    crate::hold_entry();
    true
}
unsafe extern "C" fn entry_deinit() {}
unsafe extern "C" fn get_factory(id: *const c_char) -> *const c_void {
    if unsafe { CStr::from_ptr(id) } == CLAP_PLUGIN_FACTORY_ID { &FACTORY as *const _ as *const c_void } else { std::ptr::null() }
}

pub const ENTRY: clap_plugin_entry = clap_plugin_entry { clap_version: CLAP_VERSION, init: Some(entry_init), deinit: Some(entry_deinit), get_factory: Some(get_factory) };
