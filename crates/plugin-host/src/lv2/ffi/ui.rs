//! An LV2 plug-in's X11 UI (the `ui` extension, LV2UI), embedded in our window. LV2 keeps a UI
//! apart from the DSP instance, so no processing instance is involved: the UI is told the port values (`port_event`), and what it writes back
//! (`write_function`, a control port or a `patch:Set`) becomes editor values. There are no
//! gestures in that protocol, so the app groups the values that come together.
//!
//! A UI that requires `instance-access` is given an instance of its own, never one that processes
//! audio. It may change that instance without telling the host, so the instance is run on silence
//! each tick and the `patch:Set` messages it puts out are read too.

use std::cell::RefCell;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use filmcraft_project::plugin::PluginDescriptor;
use filmcraft_render::plugins::{EditorEvents, EditorWindow, PluginInstance};

use super::{ATOM_BUFFER, Feature, Lv2Instance, PATCH, ValueType, atom, encode_messages, features, identity, map, start_instance};
use crate::clap::x11;
use crate::editor::{Hosted, Job};
use crate::lv2::{Bundle, INSTANCE_ACCESS, PortKind, UiInfo};
use crate::ui_thread::UiThread;

static UI_THREAD: UiThread = UiThread::new("lv2-ui");

/// The sample rate a UI is told (it runs apart from any audio), and so the factor of
/// `lv2:sampleRate` ports.
const SAMPLE_RATE: f32 = 48_000.0;

/// The block the editor's own instance runs each tick.
const EDITOR_BLOCK: usize = 256;

/// The `patch:Set`s (URID, value) in an output sequence as the plug-in left it.
fn sequence_sets(buffer: &[u64]) -> Vec<(u32, f64)> {
    let bytes: Vec<u8> = buffer.iter().flat_map(|w| w.to_ne_bytes()).collect();
    let mut sets = Vec::new();
    // left as the host wrote it (a `Chunk`) by a plug-in that put nothing out
    if read_u32(&bytes, 4) != Some(atom("Sequence")) {
        return sets;
    }
    let end = read_u32(&bytes, 0).map_or(0, |s| (s as usize).saturating_add(8).min(bytes.len()));
    // after the sequence's header: each event is its time, then an atom padded to 8
    let mut at = 16;
    while at + 16 <= end {
        let Some(size) = read_u32(&bytes, at + 8).map(|s| s as usize) else { break };
        sets.extend(bytes.get(at + 8..end).and_then(patch_set));
        let Some(next) = size.div_ceil(8).checked_mul(8).and_then(|s| s.checked_add(at + 16)) else { break };
        at = next;
    }
    sets
}

/// Equal within the `f32` precision a plug-in keeps a parameter spanning `range` in (normalised,
/// as some do, so the error does not shrink near zero).
fn same(a: f64, b: f64, range: f64) -> bool {
    (a - b).abs() <= 1e-6 * range.abs().max(a.abs())
}

impl Lv2Instance {
    /// Runs one silent block and returns what the plug-in put out about its parameters.
    fn run_silent(&mut self) -> Vec<(u32, f64)> {
        let (mut left, mut right) = ([0.0f32; EDITOR_BLOCK], [0.0f32; EDITOR_BLOCK]);
        self.process(&mut [&mut left, &mut right]);
        self.atoms.iter().filter(|a| !a.1).flat_map(|a| sequence_sets(&a.0)).collect()
    }
}

/// What a UI wrote may wait for one tick.
const MAX_WRITTEN: usize = 4096;

#[repr(C)]
struct UiDescriptor {
    uri: *const c_char,
    instantiate: Option<
        unsafe extern "C" fn(
            *const UiDescriptor,
            *const c_char,
            *const c_char,
            Option<WriteFunction>,
            *mut c_void,
            *mut *mut c_void,
            *const *const Feature,
        ) -> *mut c_void,
    >,
    cleanup: Option<unsafe extern "C" fn(*mut c_void)>,
    port_event: Option<unsafe extern "C" fn(*mut c_void, u32, u32, u32, *const c_void)>,
    extension_data: Option<unsafe extern "C" fn(*const c_char) -> *const c_void>,
}

type WriteFunction = unsafe extern "C" fn(*mut c_void, u32, u32, u32, *const c_void);

#[repr(C)]
struct IdleInterface {
    idle: Option<unsafe extern "C" fn(*mut c_void) -> c_int>,
}

#[repr(C)]
struct Resize {
    handle: *mut c_void,
    ui_resize: unsafe extern "C" fn(*mut c_void, c_int, c_int) -> c_int,
}

struct Library {
    _lib: libloading::Library,
    /// Each UI's descriptor, by URI, read once.
    descriptors: Vec<(Vec<u8>, *const UiDescriptor)>,
    identity: Option<(u64, std::time::SystemTime)>,
}

// SAFETY: the descriptors are plain data living as long as the library, which stays loaded.
unsafe impl Send for Library {}
// SAFETY: as above.
unsafe impl Sync for Library {}

fn open_library(binary: &Path) -> Result<Arc<Library>, String> {
    static L: OnceLock<Mutex<Vec<(PathBuf, Arc<Library>)>>> = OnceLock::new();
    let mut list = L.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, l)) = list.iter().find(|(p, _)| p == binary) {
        if l.identity != identity(binary) {
            return Err(crate::folders::changed_since_loaded(binary));
        }
        return Ok(Arc::clone(l));
    }
    let loaded = identity(binary);
    // SAFETY: loading a shared library runs its static initialisers, inherent to hosting plug-ins;
    // only a UI binary inside a scanned bundle is loaded.
    let lib = unsafe { libloading::Library::new(binary) }.map_err(|e| e.to_string())?;
    type DescriptorFn = unsafe extern "C" fn(u32) -> *const UiDescriptor;
    // SAFETY: `lv2ui_descriptor` is the LV2 UI entry point with this signature.
    let entry = *unsafe { lib.get::<DescriptorFn>(b"lv2ui_descriptor\0") }.map_err(|e| e.to_string())?;
    let mut descriptors = Vec::new();
    for i in 0..256 {
        // SAFETY: the entry point; null past the last UI.
        let d = unsafe { entry(i) };
        // SAFETY: a non-null descriptor is valid while the library is loaded.
        let Some(uri) = (unsafe { d.as_ref() }).map(|d| d.uri).filter(|u| !u.is_null()) else { break };
        // SAFETY: a C string of the descriptor's.
        descriptors.push((unsafe { CStr::from_ptr(uri) }.to_bytes().to_vec(), d));
    }
    let l = Arc::new(Library { _lib: lib, descriptors, identity: loaded });
    list.push((binary.to_path_buf(), Arc::clone(&l)));
    Ok(l)
}

/// What the UI asked of its host: the controller of `write_function` and the handle of `ui:resize`.
#[derive(Default)]
struct Asked {
    /// (port, protocol, bytes).
    written: Vec<(u32, u32, Vec<u8>)>,
    resize: Option<(u32, u32)>,
}

type Controller = RefCell<Asked>;

unsafe extern "C" fn write_cb(controller: *mut c_void, port: u32, size: u32, protocol: u32, buffer: *const c_void) {
    // SAFETY: the controller we gave the UI, alive until its cleanup; called on the UI thread.
    let Some(asked) = (unsafe { controller.cast::<Controller>().as_ref() }) else { return };
    if buffer.is_null() || size as usize > ATOM_BUFFER {
        return;
    }
    // SAFETY: `size` readable bytes, the UI's contract.
    let bytes = unsafe { std::slice::from_raw_parts(buffer.cast::<u8>(), size as usize) }.to_vec();
    let Ok(mut asked) = asked.try_borrow_mut() else { return };
    if asked.written.len() < MAX_WRITTEN {
        asked.written.push((port, protocol, bytes));
    }
}

unsafe extern "C" fn resize_cb(handle: *mut c_void, width: c_int, height: c_int) -> c_int {
    // SAFETY: the handle of our resize feature, the controller cell.
    let Some(asked) = (unsafe { handle.cast::<Controller>().as_ref() }) else { return 1 };
    let Ok(mut asked) = asked.try_borrow_mut() else { return 1 };
    asked.resize = Some((width.max(1) as u32, height.max(1) as u32));
    0
}

/// Where a descriptor parameter goes: a control port (with its scale) or a `patch:writable` one.
enum Target {
    Port(u32, f32),
    Patch(u32, ValueType),
}

fn read_u32(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at.checked_add(4)?)?.try_into().ok().map(u32::from_ne_bytes)
}

/// The number in an atom of type `ty` with body `body`.
fn number(ty: u32, body: &[u8]) -> Option<f64> {
    let four = || body.get(..4)?.try_into().ok();
    let eight = || body.get(..8)?.try_into().ok();
    if ty == atom("Float") {
        four().map(|b| f64::from(f32::from_ne_bytes(b)))
    } else if ty == atom("Double") {
        eight().map(f64::from_ne_bytes)
    } else if ty == atom("Int") || ty == atom("Bool") {
        four().map(|b| f64::from(i32::from_ne_bytes(b)))
    } else if ty == atom("Long") {
        eight().map(|b| i64::from_ne_bytes(b) as f64)
    } else {
        None
    }
}

/// The property and value of a `patch:Set` atom (header and body).
fn patch_set(bytes: &[u8]) -> Option<(u32, f64)> {
    let size = read_u32(bytes, 0)? as usize;
    if read_u32(bytes, 4)? != atom("Object") || read_u32(bytes, 12)? != map(&format!("{PATCH}Set")) {
        return None;
    }
    let end = size.checked_add(8)?.min(bytes.len());
    let (mut property, mut value) = (None, None);
    // after the atom header and the object's id and type: key, context, value atom, padded to 8
    let mut at = 16;
    while at + 16 <= end {
        let key = read_u32(bytes, at)?;
        let size = read_u32(bytes, at + 8)? as usize;
        let ty = read_u32(bytes, at + 12)?;
        let body = bytes.get(at + 16..(at + 16).checked_add(size)?.min(end))?;
        if key == map(&format!("{PATCH}property")) && ty == atom("URID") {
            property = read_u32(body, 0);
        } else if key == map(&format!("{PATCH}value")) {
            value = number(ty, body);
        }
        at = at.checked_add(16)?.checked_add(size.div_ceil(8).checked_mul(8)?)?;
    }
    property.zip(value)
}

struct Editor {
    /// Fields drop in order; `Drop` cleans the UI up first.
    handle: *mut c_void,
    descriptor: *const UiDescriptor,
    idle: *const IdleInterface,
    /// The controller and resize handle; boxed so its address stays put.
    asked: Box<Controller>,
    window: x11::Window,
    targets: Vec<Target>,
    /// The instance an `instance-access` UI edits, and each parameter's value as last heard.
    /// Declared after the UI's handle: `Drop` cleans the UI up before the instance goes.
    instance: Option<Box<Lv2Instance>>,
    known: Vec<f64>,
    /// Each parameter's maximum less its minimum.
    ranges: Vec<f64>,
    /// The port a `patch:Set` reaches the UI on: the plug-in's output atom port when it has one.
    notify: Option<u32>,
    events: Arc<dyn EditorEvents>,
    _features: super::Features,
    _resize: Box<Resize>,
    _lib: Arc<Library>,
}

impl Editor {
    fn tell(&mut self) {
        let written = std::mem::take(&mut self.asked.borrow_mut().written);
        for (port, protocol, bytes) in written {
            if protocol == 0 {
                let Some(v) = bytes.get(..4).and_then(|b| b.try_into().ok()).map(f32::from_ne_bytes) else { continue };
                for i in 0..self.targets.len() {
                    if let Some(&Target::Port(p, scale)) = self.targets.get(i)
                        && p == port
                    {
                        self.wrote(i, f64::from(v / scale));
                    }
                }
            } else if protocol == atom("eventTransfer")
                && let Some((urid, v)) = patch_set(&bytes)
                && let Some(i) = self.patch_index(urid)
            {
                self.wrote(i, v);
            }
        }
    }

    fn patch_index(&self, urid: u32) -> Option<usize> {
        self.targets.iter().position(|t| matches!(t, Target::Patch(u, _) if *u == urid))
    }

    /// The UI wrote `value`: its instance takes it, and the app is told.
    fn wrote(&mut self, index: usize, value: f64) {
        if let Some(instance) = &mut self.instance {
            instance.set_param(index, value);
        }
        if let Some(k) = self.known.get_mut(index) {
            *k = value;
        }
        self.events.value(index, value);
    }

    /// Runs the UI's instance: values it changed on its own are told. `sent` is the parameter the
    /// app just gave it, whose answer (rounded as the plug-in likes) is not an edit.
    fn run_instance(&mut self, sent: Option<usize>) {
        let Some(instance) = &mut self.instance else { return };
        for (urid, value) in instance.run_silent() {
            let Some(index) = self.patch_index(urid) else { continue };
            let Some(known) = self.known.get_mut(index) else { continue };
            if !same(*known, value, self.ranges.get(index).copied().unwrap_or(0.0)) {
                *known = value;
                if sent != Some(index) {
                    self.events.value(index, value);
                }
            }
        }
    }

    fn port_event(&mut self, port: u32, protocol: u32, bytes: &[u8]) {
        // SAFETY: the descriptor of a loaded library.
        let Some(f) = (unsafe { (*self.descriptor).port_event }) else { return };
        let before = self.asked.borrow().written.len();
        // SAFETY: a live UI and `bytes.len()` readable bytes, on the UI thread.
        unsafe { f(self.handle, port, bytes.len() as u32, protocol, bytes.as_ptr().cast()) };
        // a widget that writes back what it was just told changed nothing
        let mut at = 0;
        self.asked.borrow_mut().written.retain(|(p, pr, b)| {
            at += 1;
            at <= before || (*p, *pr, b.as_slice()) != (port, protocol, bytes)
        });
    }
}

impl Hosted for Editor {
    fn tick(&mut self) -> bool {
        if !self.window.pump() {
            return false;
        }
        // SAFETY: the interface the UI gave, valid while its library is loaded.
        let idle = unsafe { self.idle.as_ref() }.and_then(|i| i.idle);
        // SAFETY: a live UI, on the UI thread.
        let gone = idle.is_some_and(|f| unsafe { f(self.handle) } != 0);
        let resize = self.asked.borrow_mut().resize.take();
        if let Some((w, h)) = resize {
            self.window.resize(w, h);
        }
        self.tell();
        self.run_instance(None);
        !gone
    }

    fn set_param(&mut self, index: usize, value: f64) {
        if let Some(instance) = &mut self.instance {
            instance.set_param(index, value);
            if let Some(k) = self.known.get_mut(index) {
                *k = value;
            }
            self.run_instance(Some(index));
        }
        match self.targets.get(index) {
            Some(&Target::Port(port, scale)) => self.port_event(port, 0, &(value as f32 * scale).to_ne_bytes()),
            Some(&Target::Patch(urid, ty)) => {
                let Some(port) = self.notify else { return };
                let u = super::patch_urids();
                let mut msg = Vec::new();
                // one event: its time, then the atom
                if encode_messages(&[(urid, value, ty)], &u, ATOM_BUFFER, &mut msg) == 1
                    && let Some(body) = msg.get(8..)
                {
                    let body = body.to_vec();
                    self.port_event(port, atom("eventTransfer"), &body);
                }
            }
            None => {}
        }
    }

    fn raise(&mut self) {
        self.window.raise();
    }
}

impl Drop for Editor {
    fn drop(&mut self) {
        // SAFETY: the descriptor of a loaded library.
        if let Some(cleanup) = unsafe { (*self.descriptor).cleanup } {
            // SAFETY: a live UI, cleaned up once, before the window it lives in goes.
            unsafe { cleanup(self.handle) };
        }
    }
}

fn post(job: Job) {
    UI_THREAD.post(job);
}

/// The features a UI is instantiated with: every one of `UI_FEATURES`, `instance-access` only
/// with an instance to give.
fn ui_features(parent: std::ffi::c_ulong, resize: &Resize, instance: Option<*mut c_void>) -> super::Features {
    let mut features = features(1024, SAMPLE_RATE, ATOM_BUFFER);
    let ui = "http://lv2plug.in/ns/extensions/ui#";
    features.add(&format!("{ui}parent"), parent as usize as *mut c_void);
    features.add(&format!("{ui}resize"), (resize as *const Resize).cast_mut().cast());
    for name in ["idleInterface", "noUserResize", "fixedSize"] {
        features.add(&format!("{ui}{name}"), std::ptr::null_mut());
    }
    if let Some(handle) = instance {
        features.add(INSTANCE_ACCESS, handle);
    }
    features
}

pub(crate) fn open(
    bundle: Bundle,
    ui: UiInfo,
    d: &PluginDescriptor,
    title: &str,
    values: &[f64],
    events: Arc<dyn EditorEvents>,
) -> Result<Box<dyn EditorWindow>, String> {
    let (d, title, values) = (d.clone(), title.to_string(), values.to_vec());
    UI_THREAD.run(move || open_here(&bundle, &ui, &d, &title, &values, events)).unwrap_or_else(|| Err("opening the editor failed".into()))
}

fn open_here(
    bundle: &Bundle,
    ui: &UiInfo,
    d: &PluginDescriptor,
    title: &str,
    values: &[f64],
    events: Arc<dyn EditorEvents>,
) -> Result<Box<dyn EditorWindow>, String> {
    let lib = open_library(&ui.binary)?;
    let descriptor = lib
        .descriptors
        .iter()
        .find(|(u, _)| u == ui.uri.as_bytes())
        .map(|(_, d)| *d)
        .ok_or_else(|| format!("{} does not provide {}", ui.binary.display(), ui.uri))?;
    let mut window = x11::Window::create(title, 640, 480)?;
    if ui.fixed_size {
        window.fix_size(640, 480);
    }
    // the instance shows the project's values before the UI reads it
    let instance = if ui.instance_access {
        let mut instance = Box::new(start_instance(bundle, d, SAMPLE_RATE, 2, EDITOR_BLOCK, false)?);
        for (index, value) in values.iter().enumerate() {
            instance.set_param(index, *value);
        }
        // what it puts out for these is its own reading of them, not an edit
        instance.run_silent();
        Some(instance)
    } else {
        None
    };
    let asked: Box<Controller> = Box::default();
    let controller = (&*asked as *const Controller).cast_mut().cast::<c_void>();
    let resize = Box::new(Resize { handle: controller, ui_resize: resize_cb });
    let features = ui_features(window.id(), &resize, instance.as_ref().map(|i| i.handle));
    let mut bundle_path = bundle.bundle.to_string_lossy().into_owned();
    if !bundle_path.ends_with(std::path::MAIN_SEPARATOR) {
        bundle_path.push(std::path::MAIN_SEPARATOR);
    }
    let bundle_c = CString::new(bundle_path).map_err(|_| "bad bundle path")?;
    let plugin_c = CString::new(bundle.uri.clone()).map_err(|_| "bad plug-in URI")?;
    // SAFETY: the descriptor of a loaded library.
    let instantiate = unsafe { (*descriptor).instantiate }.ok_or("the UI has no instantiate")?;
    let mut widget = std::ptr::null_mut();
    // SAFETY: valid strings; the write function, its controller and the features live as long as
    // the UI (all kept in `Editor`); `widget` is writable.
    let handle = unsafe { instantiate(descriptor, plugin_c.as_ptr(), bundle_c.as_ptr(), Some(write_cb), controller, &mut widget, features.ptrs.as_ptr()) };
    if handle.is_null() {
        return Err("the editor did not start".into());
    }
    // SAFETY: the descriptor of a loaded library.
    let idle = unsafe { (*descriptor).extension_data }.map_or(std::ptr::null(), |f| {
        // SAFETY: the UI's own function with a C string.
        unsafe { f(c"http://lv2plug.in/ns/extensions/ui#idleInterface".as_ptr()) }
    });
    let targets: Vec<Target> = d
        .params
        .iter()
        .map(|prm| match bundle.param_ports().find(|p| p.symbol == prm.id) {
            Some(p) => Target::Port(p.index, if p.sample_rate { SAMPLE_RATE } else { 1.0 }),
            None => Target::Patch(map(&prm.id), bundle.value_types.iter().find(|(id, _)| *id == prm.id).map_or(ValueType::Float, |(_, t)| *t)),
        })
        .collect();
    let atom_port = |input: bool| bundle.ports.iter().find(|p| p.kind == PortKind::Atom && p.input == input && p.patch).map(|p| p.index);
    let mut editor = Editor {
        handle,
        descriptor,
        idle: idle.cast(),
        asked,
        window,
        targets,
        instance,
        known: values.to_vec(),
        ranges: d.params.iter().map(|p| p.max - p.min).collect(),
        notify: atom_port(false).or_else(|| atom_port(true)),
        events: Arc::clone(&events),
        _features: features,
        _resize: resize,
        _lib: lib,
    };
    // a UI that asked for no size keeps the one its own window was made with
    if editor.asked.borrow().resize.is_none()
        && !widget.is_null()
        && let Some((w, h)) = editor.window.size_of(widget as usize as std::ffi::c_ulong)
    {
        editor.window.resize(w, h);
    }
    for (index, value) in values.iter().enumerate() {
        editor.set_param(index, *value);
    }
    Ok(Box::new(crate::editor::add(Box::new(editor), events, Box::new(post))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_feature_discovery_accepts_is_passed_to_the_ui() {
        let resize = Resize { handle: std::ptr::null_mut(), ui_resize: resize_cb };
        let f = ui_features(1, &resize, Some(std::ptr::dangling_mut::<u8>().cast()));
        // SAFETY: the URI strings the list owns.
        let passed: Vec<&str> = f.list.iter().filter_map(|x| unsafe { CStr::from_ptr(x.uri) }.to_str().ok()).collect();
        for wanted in crate::lv2::UI_FEATURES {
            assert!(passed.contains(wanted), "{wanted} is accepted but not passed");
        }
    }
}
