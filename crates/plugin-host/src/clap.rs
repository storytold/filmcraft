//! CLAP hosting: load a `.clap` module, list its audio effects and their parameters, and run an
//! instance. Written for FilmCraft from the CLAP headers (MIT) through the `clap-sys` bindings.
//!
//! Parameter values are the plug-in's own (`clap_param_info` min..max); changes go to the plug-in
//! as `CLAP_EVENT_PARAM_VALUE` events at the start of the next block.

use std::ffi::{CStr, CString, c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use clap_sys::audio_buffer::clap_audio_buffer;
use clap_sys::entry::clap_plugin_entry;
use clap_sys::events::{CLAP_CORE_EVENT_SPACE_ID, CLAP_EVENT_PARAM_VALUE, clap_event_header, clap_event_param_value, clap_input_events, clap_output_events};
use clap_sys::ext::audio_ports::{CLAP_AUDIO_PORT_IS_MAIN, CLAP_EXT_AUDIO_PORTS, clap_audio_port_info, clap_plugin_audio_ports};
use clap_sys::ext::latency::{CLAP_EXT_LATENCY, clap_plugin_latency};
use clap_sys::ext::params::{
    CLAP_EXT_PARAMS, CLAP_PARAM_IS_BYPASS, CLAP_PARAM_IS_ENUM, CLAP_PARAM_IS_HIDDEN, CLAP_PARAM_IS_READONLY, CLAP_PARAM_IS_STEPPED, clap_param_info,
    clap_plugin_params,
};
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
fn modules() -> &'static Mutex<Vec<(PathBuf, Arc<Module>)>> {
    static M: OnceLock<Mutex<Vec<(PathBuf, Arc<Module>)>>> = OnceLock::new();
    M.get_or_init(Default::default)
}

/// The binary of a `.clap` bundle (macOS) or the file itself.
fn binary_of(path: &Path) -> PathBuf {
    if cfg!(target_os = "macos") && path.is_dir() {
        let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        return path.join("Contents").join("MacOS").join(stem);
    }
    path.to_path_buf()
}

fn load(path: &Path) -> Result<Arc<Module>, String> {
    let mut list = modules().lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, m)) = list.iter().find(|(p, _)| p == path) {
        return Ok(Arc::clone(m));
    }
    let exe = binary_of(path);
    // SAFETY: loading a shared library runs its static initialisers. That is inherent to
    // hosting plug-ins; we only load files found in plug-in folders or saved in a project.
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
        return Err("the module has no plug-in factory".into());
    }
    let module = Arc::new(Module { factory, _lib: lib });
    list.push((path.to_path_buf(), Arc::clone(&module)));
    Ok(module)
}

// ------------------------------------------------------------------ the host

/// The `clap_host` given to plug-ins; it offers no extensions.
struct Host {
    host: clap_host,
    _strings: [CString; 4],
}

unsafe extern "C" fn get_extension(_host: *const clap_host, _id: *const c_char) -> *const c_void {
    std::ptr::null()
}
unsafe extern "C" fn request_nothing(_host: *const clap_host) {}

fn new_host() -> Box<Host> {
    let strings = [c"FilmCraft".to_owned(), c"FilmCraft".to_owned(), c"https://github.com/storytold/filmcraft".to_owned(), c"1".to_owned()];
    let host = clap_host {
        clap_version: CLAP_VERSION,
        host_data: std::ptr::null_mut(),
        name: strings[0].as_ptr(),
        vendor: strings[1].as_ptr(),
        url: strings[2].as_ptr(),
        version: strings[3].as_ptr(),
        get_extension: Some(get_extension),
        request_restart: Some(request_nothing),
        request_process: Some(request_nothing),
        request_callback: Some(request_nothing),
    };
    Box::new(Host { host, _strings: strings })
}

/// A created plug-in, destroyed on drop.
struct Plugin {
    plugin: *const clap_plugin,
    _host: Box<Host>,
    _module: Arc<Module>,
}

impl Plugin {
    fn create(module: &Arc<Module>, id: &CStr) -> Option<Plugin> {
        let host = new_host();
        // SAFETY: a valid factory (thread-safe).
        let create = unsafe { (*module.factory).create_plugin }?;
        // SAFETY: a valid factory, host and plug-in id; the host lives as long as the plug-in.
        let plugin = unsafe { create(module.factory, &host.host, id.as_ptr()) };
        if plugin.is_null() {
            return None;
        }
        let p = Plugin { plugin, _host: host, _module: Arc::clone(module) };
        // SAFETY: a fresh plug-in; `init` is its first call.
        let init = unsafe { (*plugin).init }?;
        // SAFETY: as above.
        unsafe { init(plugin) }.then_some(p)
    }

    fn extension<T>(&self, id: &CStr) -> Option<&T> {
        // SAFETY: a valid plug-in.
        let get = unsafe { (*self.plugin).get_extension }?;
        // SAFETY: a valid, initialised plug-in; the result is the extension's struct of type `T`
        // (by the id) or null, valid while the plug-in lives.
        unsafe { get(self.plugin, id.as_ptr()).cast::<T>().as_ref() }
    }

    fn main_channels(&self, input: bool) -> u32 {
        let Some(ports) = self.extension::<clap_plugin_audio_ports>(CLAP_EXT_AUDIO_PORTS) else { return 2 };
        let (Some(count), Some(get)) = (ports.count, ports.get) else { return 0 };
        // SAFETY: a valid plug-in and its own extension.
        let n = unsafe { count(self.plugin, input) };
        let mut first = 0;
        for i in 0..n.min(64) {
            // SAFETY: plain data; all-zero is valid.
            let mut info: clap_audio_port_info = unsafe { std::mem::zeroed() };
            // SAFETY: an index below the count; `info` is writable.
            if unsafe { get(self.plugin, i, input, &mut info) } {
                if info.flags & CLAP_AUDIO_PORT_IS_MAIN != 0 {
                    return info.channel_count;
                }
                if i == 0 {
                    first = info.channel_count;
                }
            }
        }
        first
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
        // SAFETY: a valid plug-in, deactivated by its owner; `destroy` is its last call.
        if let Some(destroy) = unsafe { (*self.plugin).destroy } {
            // SAFETY: as above.
            unsafe { destroy(self.plugin) };
        }
    }
}

// ------------------------------------------------------------------ scanning

/// The audio effects in one `.clap` module.
pub(crate) fn scan(path: &Path) -> Result<Vec<PluginDescriptor>, String> {
    let module = load(path)?;
    let f = module.factory;
    // SAFETY: a valid factory (thread-safe calls).
    let (Some(count), Some(get_desc)) = (unsafe { (*f).get_plugin_count }, unsafe { (*f).get_plugin_descriptor }) else {
        return Err("an incomplete plug-in factory".into());
    };
    // SAFETY: as above.
    let n = unsafe { count(f) }.min(MAX_PLUGINS);
    let mut out = Vec::new();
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
        let Some(plugin) = Plugin::create(&module, &id_c) else { continue };
        let (inputs, outputs) = (plugin.main_channels(true), plugin.main_channels(false));
        if inputs == 0 || outputs == 0 {
            continue;
        }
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
        });
    }
    Ok(out)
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
    true // the plug-in's own parameter changes are not taken back (no editor)
}

struct ClapInstance {
    plugin: Plugin,
    ids: Vec<u32>,
    events: Box<Events>,
    in_events: clap_input_events,
    out_events: clap_output_events,
    ins: Vec<Vec<f32>>,
    outs: Vec<Vec<f32>>,
    in_ptrs: Vec<*mut f32>,
    out_ptrs: Vec<*mut f32>,
    steady: i64,
    latency: usize,
    processing: bool,
}

// SAFETY: one thread at a time drives the instance (the renderer moves it but never shares it);
// the pointers point into the instance's own buffers.
unsafe impl Send for ClapInstance {}

pub(crate) fn instantiate(d: &PluginDescriptor, sample_rate: f32, channels: usize, max_block: usize) -> Result<Box<dyn PluginInstance>, String> {
    let module = load(Path::new(&d.path))?;
    let id = CString::new(d.uid.clone()).map_err(|_| "bad plug-in id")?;
    let plugin = Plugin::create(&module, &id).ok_or("the plug-in could not be created")?;
    let (c_in, c_out) = (plugin.main_channels(true).clamp(1, 2) as usize, plugin.main_channels(false).clamp(1, 2) as usize);
    let _ = channels;
    // SAFETY: a valid plug-in.
    let activate = unsafe { (*plugin.plugin).activate }.ok_or("no activate")?;
    // SAFETY: an initialised, inactive plug-in.
    if !unsafe { activate(plugin.plugin, f64::from(sample_rate), 1, max_block as u32) } {
        return Err("the plug-in did not start".into());
    }
    let latency = plugin.extension::<clap_plugin_latency>(CLAP_EXT_LATENCY).and_then(|l| l.get).map_or(0, |get| {
        // SAFETY: an active plug-in and its own extension.
        unsafe { get(plugin.plugin) as usize }
    });
    let ids = d.params.iter().map(|p| p.id.parse::<u32>().unwrap_or(u32::MAX)).collect();
    let mut events = Box::new(Events { list: Vec::with_capacity(d.params.len()) });
    let ctx: *mut Events = &mut *events;
    let mut inst = ClapInstance {
        plugin,
        ids,
        events,
        in_events: clap_input_events { ctx: ctx.cast(), size: Some(events_size), get: Some(events_get) },
        out_events: clap_output_events { ctx: std::ptr::null_mut(), try_push: Some(events_push) },
        ins: (0..c_in).map(|_| vec![0.0; max_block]).collect(),
        outs: (0..c_out).map(|_| vec![0.0; max_block]).collect(),
        in_ptrs: Vec::new(),
        out_ptrs: Vec::new(),
        steady: 0,
        latency,
        processing: false,
    };
    inst.in_ptrs = inst.ins.iter_mut().map(|c| c.as_mut_ptr()).collect();
    inst.out_ptrs = inst.outs.iter_mut().map(|c| c.as_mut_ptr()).collect();
    Ok(Box::new(inst))
}

impl PluginInstance for ClapInstance {
    fn set_param(&mut self, index: usize, value: f64) {
        let Some(&id) = self.ids.get(index) else { return };
        if id == u32::MAX {
            return;
        }
        if let Some(e) = self.events.list.iter_mut().find(|e| e.param_id == id) {
            e.value = value;
            return;
        }
        self.events.list.push(clap_event_param_value {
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

    fn process(&mut self, channels: &mut [&mut [f32]]) {
        let n = channels.iter().map(|c| c.len()).min().unwrap_or(0).min(self.ins.first().map_or(0, Vec::len));
        if n == 0 || channels.is_empty() {
            return;
        }
        let p = self.plugin.plugin;
        if !self.processing {
            // SAFETY: an active plug-in; `start_processing` precedes the first `process`.
            let start = unsafe { (*p).start_processing };
            // SAFETY: as above.
            self.processing = start.is_none_or(|f| unsafe { f(p) });
            if !self.processing {
                return;
            }
        }
        let last = channels.len() - 1;
        for (i, buf) in self.ins.iter_mut().enumerate() {
            buf[..n].copy_from_slice(&channels[i.min(last)][..n]);
        }
        let input = clap_audio_buffer {
            data32: self.in_ptrs.as_mut_ptr(),
            data64: std::ptr::null_mut(),
            channel_count: self.ins.len() as u32,
            latency: 0,
            constant_mask: 0,
        };
        let mut output = clap_audio_buffer {
            data32: self.out_ptrs.as_mut_ptr(),
            data64: std::ptr::null_mut(),
            channel_count: self.outs.len() as u32,
            latency: 0,
            constant_mask: 0,
        };
        let data = clap_process {
            steady_time: self.steady,
            frames_count: n as u32,
            transport: std::ptr::null(),
            audio_inputs: &input,
            audio_outputs: &mut output,
            audio_inputs_count: 1,
            audio_outputs_count: 1,
            in_events: &self.in_events,
            out_events: &self.out_events,
        };
        // SAFETY: a valid plug-in.
        let Some(process) = (unsafe { (*p).process }) else { return };
        // SAFETY: a processing plug-in; every pointer in `data` points at buffers and lists this
        // instance owns, valid for `n` frames, for the duration of the call.
        let status = unsafe { process(p, &data) };
        self.events.list.clear();
        self.steady += n as i64;
        if status == CLAP_PROCESS_ERROR {
            return;
        }
        let outs = self.outs.len();
        // a mono plug-in fills a stereo pair; channels past the plug-in's (5.1 surrounds) pass through
        let fill = if outs == 1 { 2 } else { outs };
        for (i, ch) in channels.iter_mut().enumerate().take(fill) {
            if let Some(src) = self.outs.get(i.min(outs.saturating_sub(1))) {
                ch[..n].copy_from_slice(&src[..n]);
            }
        }
    }

    fn reset(&mut self) {
        let p = self.plugin.plugin;
        // SAFETY: a valid, active plug-in; `reset` clears its buffers.
        if let Some(reset) = unsafe { (*p).reset } {
            // SAFETY: as above.
            unsafe { reset(p) };
        }
    }

    fn latency(&self) -> usize {
        self.latency
    }
}

impl Drop for ClapInstance {
    fn drop(&mut self) {
        let p = self.plugin.plugin;
        if self.processing {
            // SAFETY: a processing plug-in.
            if let Some(stop) = unsafe { (*p).stop_processing } {
                // SAFETY: as above.
                unsafe { stop(p) };
            }
        }
        // SAFETY: an active plug-in.
        if let Some(deactivate) = unsafe { (*p).deactivate } {
            // SAFETY: as above.
            unsafe { deactivate(p) };
        }
    }
}
