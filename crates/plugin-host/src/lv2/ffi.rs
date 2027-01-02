//! The LV2 C ABI and a running LV2 instance (declared from the LV2 specification, ISC).

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use filmcraft_project::plugin::PluginDescriptor;
use filmcraft_render::plugins::PluginInstance;

use super::{Bundle, Designation, PortKind, ValueType};

#[cfg(target_os = "linux")]
pub(crate) mod ui;

// ------------------------------------------------------------------ the C ABI

type Handle = *mut c_void;

#[repr(C)]
struct Descriptor {
    uri: *const c_char,
    instantiate: Option<unsafe extern "C" fn(*const Descriptor, f64, *const c_char, *const *const Feature) -> Handle>,
    connect_port: Option<unsafe extern "C" fn(Handle, u32, *mut c_void)>,
    activate: Option<unsafe extern "C" fn(Handle)>,
    run: Option<unsafe extern "C" fn(Handle, u32)>,
    deactivate: Option<unsafe extern "C" fn(Handle)>,
    cleanup: Option<unsafe extern "C" fn(Handle)>,
    extension_data: Option<unsafe extern "C" fn(*const c_char) -> *const c_void>,
}

#[repr(C)]
struct Feature {
    uri: *const c_char,
    data: *mut c_void,
}

#[repr(C)]
struct UridMap {
    handle: *mut c_void,
    map: unsafe extern "C" fn(*mut c_void, *const c_char) -> u32,
}

#[repr(C)]
struct UridUnmap {
    handle: *mut c_void,
    unmap: unsafe extern "C" fn(*mut c_void, u32) -> *const c_char,
}

#[repr(C)]
struct OptionsOption {
    context: u32,
    subject: u32,
    key: u32,
    size: u32,
    kind: u32,
    value: *const c_void,
}

/// `LV2_OPTIONS_INSTANCE`.
const OPTIONS_INSTANCE: u32 = 0;

// ------------------------------------------------------------------ URIDs

/// The process-wide URI ↔ URID table (URIDs start at 1; the strings are never freed, so a pointer
/// `unmap` returns stays valid).
fn urids() -> &'static Mutex<(HashMap<String, u32>, Vec<&'static CStr>)> {
    static T: OnceLock<Mutex<(HashMap<String, u32>, Vec<&'static CStr>)>> = OnceLock::new();
    T.get_or_init(Default::default)
}

pub(crate) fn map(uri: &str) -> u32 {
    let mut t = urids().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&id) = t.0.get(uri) {
        return id;
    }
    let Ok(c) = CString::new(uri) else { return 0 };
    let leaked: &'static CStr = Box::leak(c.into_boxed_c_str());
    t.1.push(leaked);
    let id = t.1.len() as u32;
    t.0.insert(uri.to_string(), id);
    id
}

unsafe extern "C" fn map_cb(_handle: *mut c_void, uri: *const c_char) -> u32 {
    if uri.is_null() {
        return 0;
    }
    // SAFETY: the plug-in passes a NUL-terminated URI (null handled above).
    let s = unsafe { CStr::from_ptr(uri) }.to_string_lossy();
    std::panic::catch_unwind(|| map(&s)).unwrap_or(0)
}

unsafe extern "C" fn unmap_cb(_handle: *mut c_void, urid: u32) -> *const c_char {
    let t = urids().lock().unwrap_or_else(|e| e.into_inner());
    urid.checked_sub(1).and_then(|i| t.1.get(i as usize)).map_or(std::ptr::null(), |c| c.as_ptr())
}

const ATOM: &str = "http://lv2plug.in/ns/ext/atom#";
const PATCH: &str = "http://lv2plug.in/ns/ext/patch#";
const BUFSZ: &str = "http://lv2plug.in/ns/ext/buf-size#";

fn atom(t: &str) -> u32 {
    map(&format!("{ATOM}{t}"))
}

// ------------------------------------------------------------------ libraries

struct Library {
    _lib: libloading::Library,
    /// Every descriptor the library has, by URI, read once while it was loaded (discovery may not
    /// run alongside any other call into the library, so it is never called again).
    descriptors: Vec<(Vec<u8>, *const Descriptor)>,
    /// The binary file as it was loaded (size, modification time).
    identity: Option<(u64, std::time::SystemTime)>,
}

use crate::folders::identity;

// SAFETY: the descriptors are read once, under the libraries lock, before any instance exists;
// they are plain data that lives as long as the library, which is only kept loaded.
unsafe impl Send for Library {}
// SAFETY: as above.
unsafe impl Sync for Library {}

/// Loaded binaries, kept for the life of the process (plug-in code is never unmapped).
fn libraries() -> &'static Mutex<Vec<(PathBuf, Arc<Library>)>> {
    static L: OnceLock<Mutex<Vec<(PathBuf, Arc<Library>)>>> = OnceLock::new();
    L.get_or_init(Default::default)
}

/// The identity each loaded binary had when it was loaded, by path: what [`executable_identity`]
/// reads, under a lock of its own (the library list's lock is held while a library loads and
/// runs its static initialisers, which a playback thread must not wait for).
fn loaded_identities() -> &'static Mutex<Vec<(PathBuf, Option<(u64, std::time::SystemTime)>)>> {
    static L: OnceLock<Mutex<Vec<(PathBuf, Option<(u64, std::time::SystemTime)>)>>> = OnceLock::new();
    L.get_or_init(Default::default)
}

/// The identity of an LV2 binary as loaded, or as on disk while it is not loaded.
pub(crate) fn executable_identity(binary: &Path) -> Option<(String, u64, u128)> {
    let list = loaded_identities().lock().unwrap_or_else(|e| e.into_inner());
    let loaded = list.iter().find(|(p, _)| p == binary).map(|(_, id)| *id);
    drop(list);
    crate::folders::identity_for_key(binary, loaded.unwrap_or_else(|| identity(binary)))
}

fn open(binary: &Path) -> Result<Arc<Library>, String> {
    let mut list = libraries().lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, l)) = list.iter().find(|(p, _)| p == binary) {
        // the binary loaded is the one the bundle has now: never an old binary with a new manifest
        if l.identity != identity(binary) {
            return Err(crate::folders::changed_since_loaded(binary));
        }
        return Ok(Arc::clone(l));
    }
    let loaded_identity = identity(binary);
    // SAFETY: loading a shared library runs its static initialisers. That is inherent to hosting
    // plug-ins; we only load the binary an LV2 bundle in a plug-in folder (or a project) names.
    let lib = unsafe { libloading::Library::new(binary) }.map_err(|e| format!("{e}"))?;
    type DescriptorFn = unsafe extern "C" fn(u32) -> *const Descriptor;
    // SAFETY: `lv2_descriptor` is the LV2 entry point with this signature.
    let descriptor_fn = *unsafe { lib.get::<DescriptorFn>(b"lv2_descriptor\0") }.map_err(|e| format!("{e}"))?;
    // discovery, once, while no instance of the library exists (the lock is held)
    let mut descriptors = Vec::new();
    for i in 0..4096 {
        // SAFETY: the LV2 entry point; it returns null past the last plug-in.
        let d = unsafe { descriptor_fn(i) };
        if d.is_null() {
            break;
        }
        // SAFETY: a non-null descriptor is valid while the library is loaded; its URI is a C string.
        let du = unsafe { (*d).uri };
        if !du.is_null() {
            // SAFETY: as above (null checked).
            descriptors.push((unsafe { CStr::from_ptr(du) }.to_bytes().to_vec(), d));
        }
    }
    let l = Arc::new(Library { _lib: lib, descriptors, identity: loaded_identity });
    list.push((binary.to_path_buf(), Arc::clone(&l)));
    loaded_identities().lock().unwrap_or_else(|e| e.into_inner()).push((binary.to_path_buf(), loaded_identity));
    Ok(l)
}

/// The descriptor of `uri` in the library (descriptors live as long as the library).
fn find_descriptor(lib: &Library, uri: &str) -> Option<*const Descriptor> {
    lib.descriptors.iter().find(|(u, _)| u == uri.as_bytes()).map(|(_, d)| *d)
}

// ------------------------------------------------------------------ the instance

/// The features handed to `instantiate`; boxed so their addresses stay put for the instance's life.
struct Features {
    _map: Box<UridMap>,
    _unmap: Box<UridUnmap>,
    _options: Box<[OptionsOption]>,
    _values: Box<[i32; 4]>,
    _rate: Box<f32>,
    _uris: Vec<CString>,
    list: Vec<Feature>,
    ptrs: Vec<*const Feature>,
}

fn features(max_block: usize, sample_rate: f32, sequence: usize) -> Features {
    let map_feature = Box::new(UridMap { handle: std::ptr::null_mut(), map: map_cb });
    let unmap = Box::new(UridUnmap { handle: std::ptr::null_mut(), unmap: unmap_cb });
    let values = Box::new([1i32, max_block as i32, max_block.min(256) as i32, sequence as i32]);
    let rate = Box::new(sample_rate);
    let int = atom("Int");
    let opt = |key: &str, value: *const c_void, kind: u32| OptionsOption { context: OPTIONS_INSTANCE, subject: 0, key: map(key), size: 4, kind, value };
    let options: Box<[OptionsOption]> = Box::new([
        opt(&format!("{BUFSZ}minBlockLength"), (&values[0] as *const i32).cast(), int),
        opt(&format!("{BUFSZ}maxBlockLength"), (&values[1] as *const i32).cast(), int),
        opt(&format!("{BUFSZ}nominalBlockLength"), (&values[2] as *const i32).cast(), int),
        opt(&format!("{BUFSZ}sequenceSize"), (&values[3] as *const i32).cast(), int),
        opt("http://lv2plug.in/ns/ext/parameters#sampleRate", (&*rate as *const f32).cast(), atom("Float")),
        OptionsOption { context: 0, subject: 0, key: 0, size: 0, kind: 0, value: std::ptr::null() },
    ]);
    // every feature the scan accepts as required is passed (those without data: null): the first
    // three carry the URID maps and the options, the others are promises the host keeps (bounded
    // blocks, real-time use, separate input and output buffers)
    let uris: Vec<CString> = super::SUPPORTED_FEATURES.iter().filter_map(|u| CString::new(*u).ok()).collect();
    let data_of = |uri: &str| -> *mut c_void {
        match uri {
            "http://lv2plug.in/ns/ext/urid#map" => (&*map_feature as *const UridMap).cast_mut().cast(),
            "http://lv2plug.in/ns/ext/urid#unmap" => (&*unmap as *const UridUnmap).cast_mut().cast(),
            "http://lv2plug.in/ns/ext/options#options" => options.as_ptr().cast_mut().cast(),
            _ => std::ptr::null_mut(),
        }
    };
    let list: Vec<Feature> = uris.iter().map(|u| Feature { uri: u.as_ptr(), data: data_of(&u.to_string_lossy()) }).collect();
    let mut f = Features { _map: map_feature, _unmap: unmap, _options: options, _values: values, _rate: rate, _uris: uris, list, ptrs: Vec::new() };
    f.ptrs = f.list.iter().map(|x| x as *const Feature).chain(std::iter::once(std::ptr::null())).collect();
    f
}

#[cfg(target_os = "linux")]
impl Features {
    /// Adds a feature (the list stays null-terminated).
    fn add(&mut self, uri: &str, data: *mut c_void) {
        let Ok(uri) = CString::new(uri) else { return };
        self.list.push(Feature { uri: uri.as_ptr(), data });
        self._uris.push(uri);
        self.ptrs = self.list.iter().map(|x| x as *const Feature).chain(std::iter::once(std::ptr::null())).collect();
    }
}

/// Where a descriptor parameter goes.
enum Target {
    /// The control port at this index into `controls`, and the factor its values take (the sample
    /// rate for an `lv2:sampleRate` port, else 1).
    Port(usize, f32),
    /// A `patch:Set` of this URID, its value sent as the parameter's own atom type.
    Patch {
        urid: u32,
        ty: ValueType,
    },
    None,
}

/// The largest latency (samples) read from a latency port: far past what the mix compensates at
/// any rate, so a latency it cannot compensate stays one (and the plug-in is bypassed) instead of
/// becoming one it accepts with part of the delay uncompensated.
const MAX_LATENCY: f32 = 1e9;

pub(crate) struct Lv2Instance {
    _lib: Arc<Library>,
    _features: Features,
    descriptor: *const Descriptor,
    handle: Handle,
    audio_in: Vec<Vec<f32>>,
    /// Per audio input, the channel of the main signal it takes (`None`: silence).
    feeds: Vec<Option<usize>>,
    /// The main signal's width (1: a mono plug-in).
    width: usize,
    audio_out: Vec<Vec<f32>>,
    /// Every control port's value (input and output); sized once, so addresses stay put.
    controls: Box<[f32]>,
    latency_port: Option<usize>,
    /// Atom buffers (u64 for alignment), with whether each is an input and the control port.
    atoms: Vec<(Vec<u64>, bool)>,
    control_atom: Option<usize>,
    /// Scratch buffers for CV and other ports.
    _other: Vec<Vec<f32>>,
    targets: Vec<Target>,
    /// Parameter messages waiting for the next block: (URID, value, atom type). Those that do
    /// not fit one block's control buffer wait for the next.
    pending: Vec<(u32, f64, ValueType)>,
    message: Vec<u8>,
    latency: usize,
    urids: [u32; 12],
}

// SAFETY: one thread at a time drives the instance (LV2's "audio" threading class); the
// renderer moves it between threads but never shares it. The pointers point into its own buffers.
unsafe impl Send for Lv2Instance {}

const U_SEQUENCE: usize = 0;
const U_CHUNK: usize = 1;
const U_OBJECT: usize = 2;
const U_URID: usize = 3;
const U_FLOAT: usize = 4;
const U_DOUBLE: usize = 5;
const U_SET: usize = 6;
const U_PROPERTY: usize = 7;
const U_VALUE: usize = 8;
const U_INT: usize = 9;
const U_LONG: usize = 10;
const U_BOOL: usize = 11;

/// Default atom buffer size, when the plug-in asks for none.
const ATOM_BUFFER: usize = 16 * 1024;

/// What a CV port's buffer starts as: an input signal at the port's declared default (with
/// `lv2:sampleRate`, a fraction of the processing rate, as for a control port); an output is
/// scratch, zero.
fn cv_start(p: &super::Port, sample_rate: f32) -> f32 {
    match (p.input, p.sample_rate) {
        (false, _) => 0.0,
        (true, true) => p.default * sample_rate,
        (true, false) => p.default,
    }
}

/// The URIDs the parameter messages use, in the order of the `U_*` indexes.
fn patch_urids() -> [u32; 12] {
    [
        atom("Sequence"),
        atom("Chunk"),
        atom("Object"),
        atom("URID"),
        atom("Float"),
        atom("Double"),
        map(&format!("{PATCH}Set")),
        map(&format!("{PATCH}property")),
        map(&format!("{PATCH}value")),
        atom("Int"),
        atom("Long"),
        atom("Bool"),
    ]
}

/// Which atom port (counted among them) parameter messages go to: an input that takes them, the
/// `lv2:control` one first.
fn control_atom(ports: &[super::Port]) -> Option<usize> {
    let atoms = || ports.iter().filter(|p| p.kind == PortKind::Atom).enumerate().filter(|(_, p)| p.input && p.patch);
    atoms().find(|(_, p)| p.designation == Designation::Control).or_else(|| atoms().next()).map(|(i, _)| i)
}

/// The atom ports' buffers in port order, with whether each is an input. Each is sized by its own
/// port, so one port's large `rsz:minimumSize` does not grow the others.
fn atom_buffers(ports: &[super::Port]) -> Vec<(Vec<u64>, bool)> {
    let atoms = ports.iter().filter(|p| p.kind == PortKind::Atom);
    // whole words, never less than the size the plug-in asked for
    atoms.map(|p| (vec![0u64; p.min_size.max(ATOM_BUFFER).div_ceil(8)], p.input)).collect()
}

pub(crate) fn start(
    b: &Bundle,
    d: &PluginDescriptor,
    sample_rate: f32,
    channels: usize,
    max_block: usize,
    offline: bool,
) -> Result<Box<dyn PluginInstance>, String> {
    start_instance(b, d, sample_rate, channels, max_block, offline).map(|i| Box::new(i) as Box<dyn PluginInstance>)
}

fn start_instance(b: &Bundle, d: &PluginDescriptor, sample_rate: f32, channels: usize, max_block: usize, offline: bool) -> Result<Lv2Instance, String> {
    let lib = open(&b.binary)?;
    let descriptor = find_descriptor(&lib, &b.uri).ok_or_else(|| format!("{} does not provide {}", b.binary.display(), b.uri))?;
    let atom_size = b.ports.iter().filter(|p| p.kind == PortKind::Atom).map(|p| p.min_size).max().unwrap_or(0).max(ATOM_BUFFER);
    let features = features(max_block, sample_rate, atom_size);
    let mut bundle_path = b.bundle.to_string_lossy().into_owned();
    if !bundle_path.ends_with(std::path::MAIN_SEPARATOR) {
        bundle_path.push(std::path::MAIN_SEPARATOR);
    }
    let bundle_c = CString::new(bundle_path).map_err(|_| "bad bundle path")?;
    // SAFETY: a valid descriptor of a loaded library.
    let inst_fn = unsafe { (*descriptor).instantiate }.ok_or("no instantiate")?;
    // SAFETY: the descriptor's own instantiate, with a valid bundle path and a null-terminated
    // feature list that lives as long as the instance (`features` is kept in it).
    let handle = unsafe { inst_fn(descriptor, f64::from(sample_rate), bundle_c.as_ptr(), features.ptrs.as_ptr()) };
    if handle.is_null() {
        return Err("the plug-in did not start (instantiate failed)".into());
    }
    let audio_in: Vec<Vec<f32>> = b.ports.iter().filter(|p| p.kind == PortKind::Audio && p.input).map(|_| vec![0.0; max_block]).collect();
    let audio_out: Vec<Vec<f32>> = b.ports.iter().filter(|p| p.kind == PortKind::Audio && !p.input).map(|_| vec![0.0; max_block]).collect();
    // the main signal is the first two audio inputs that are no side-chain; any other is silent,
    // as in the other formats
    let mut mains = 0;
    let feeds = b
        .ports
        .iter()
        .filter(|p| p.kind == PortKind::Audio && p.input)
        .map(|p| {
            (!p.side_chain && mains < 2).then(|| {
                mains += 1;
                mains - 1
            })
        })
        .collect();
    let _ = channels;
    let mut inst = Lv2Instance {
        _lib: lib,
        _features: features,
        descriptor,
        handle,
        audio_in,
        feeds,
        width: mains,
        audio_out,
        controls: vec![0.0; b.ports.iter().filter(|p| p.kind == PortKind::Control).count()].into_boxed_slice(),
        latency_port: None,
        atoms: atom_buffers(&b.ports),
        control_atom: control_atom(&b.ports),
        _other: Vec::new(),
        targets: Vec::new(),
        pending: Vec::with_capacity(d.params.len()),
        // sized once: a block's messages never outgrow the control buffer
        message: Vec::with_capacity(atom_size),
        latency: 0,
        urids: patch_urids(),
    };
    // connect every port
    let (mut ai, mut ao, mut at) = (0, 0, 0);
    let mut control_index: HashMap<String, usize> = HashMap::new();
    let mut next_control = 0;
    for p in &b.ports {
        let ptr: *mut c_void = match p.kind {
            PortKind::Audio if p.input => {
                ai += 1;
                inst.audio_in[ai - 1].as_mut_ptr().cast()
            }
            PortKind::Audio => {
                ao += 1;
                inst.audio_out[ao - 1].as_mut_ptr().cast()
            }
            PortKind::Control => {
                let v = match p.designation {
                    Designation::Enabled => 1.0,
                    Designation::FreeWheeling => {
                        if offline {
                            1.0
                        } else {
                            0.0
                        }
                    }
                    // a fraction of the sample rate
                    _ if p.sample_rate => p.default * sample_rate,
                    _ => p.default,
                };
                let i = next_control;
                next_control += 1;
                inst.controls[i] = v;
                if p.designation == Designation::Latency && !p.input {
                    inst.latency_port = Some(i);
                }
                if p.input && p.designation == Designation::None {
                    control_index.insert(p.symbol.clone(), i);
                }
                (&mut inst.controls[i] as *mut f32).cast()
            }
            PortKind::Atom => {
                let i = at;
                at += 1;
                inst.atoms[i].0.as_mut_ptr().cast()
            }
            PortKind::Cv => {
                inst._other.push(vec![cv_start(p, sample_rate); max_block]);
                let n = inst._other.len() - 1;
                inst._other[n].as_mut_ptr().cast()
            }
            // an optional port of an unknown type (the scan refuses mandatory ones): unconnected
            PortKind::Other => std::ptr::null_mut(),
        };
        // SAFETY: a valid descriptor of a loaded library.
        let connect = unsafe { (*descriptor).connect_port };
        if let Some(connect) = connect {
            // SAFETY: connecting a port of this instance to a buffer it owns, sized for
            // `max_block` frames (audio, CV), one float (control) or at least the port's own
            // minimum size and `ATOM_BUFFER` bytes (atom); the buffers are never reallocated while the instance lives.
            unsafe { connect(handle, p.index, ptr) };
        }
    }
    inst.targets = d
        .params
        .iter()
        .map(|prm| match control_index.get(&prm.id) {
            Some(&i) => Target::Port(i, if b.ports.iter().any(|p| p.symbol == prm.id && p.sample_rate) { sample_rate } else { 1.0 }),
            None if prm.id.contains(':') => {
                Target::Patch { urid: map(&prm.id), ty: b.value_types.iter().find(|(id, _)| *id == prm.id).map_or(ValueType::Float, |(_, t)| *t) }
            }
            None => Target::None,
        })
        .collect();
    inst.activate();
    // run one silent block: plug-ins report their latency once they have run
    let n = 256.min(max_block);
    let mut silence = vec![0.0f32; n];
    let mut silence2 = vec![0.0f32; n];
    inst.process(&mut [&mut silence, &mut silence2]);
    inst.latency = inst.latency_port.map_or(0, |i| inst.controls[i].clamp(0.0, MAX_LATENCY) as usize);
    Ok(inst)
}

impl Lv2Instance {
    fn activate(&mut self) {
        // SAFETY: a valid descriptor of a loaded library.
        let f = unsafe { (*self.descriptor).activate };
        if let Some(f) = f {
            // SAFETY: a valid instance, all ports connected.
            unsafe { f(self.handle) };
        }
    }

    fn deactivate(&mut self) {
        // SAFETY: a valid descriptor of a loaded library.
        let f = unsafe { (*self.descriptor).deactivate };
        if let Some(f) = f {
            // SAFETY: a valid, active instance.
            unsafe { f(self.handle) };
        }
    }

    /// Writes the input atom sequences (the parameter messages into the control one, as many as
    /// fit; the rest wait for the next block) and resets the output ones to their full capacity.
    /// No allocation: `message` was sized for the buffer.
    fn prepare_atoms(&mut self) {
        let u = self.urids;
        let control_capacity = self.control_atom.and_then(|i| self.atoms.get(i)).map_or(0, |(b, _)| b.len() * 8);
        let msg = &mut self.message;
        let mut sent = encode_messages(&self.pending, &u, control_capacity, msg);
        if control_capacity == 0 {
            sent = self.pending.len(); // nowhere to send them
        }
        for (i, (buf, input)) in self.atoms.iter_mut().enumerate() {
            let capacity = buf.len() * 8;
            if *input {
                let events: &[u8] = if Some(i) == self.control_atom { msg } else { &[] };
                // atom:Sequence header: size (body bytes), type; body: unit (0 = frames), pad
                let header = [(8 + events.len() as u32).to_ne_bytes(), u[U_SEQUENCE].to_ne_bytes()];
                if let Some(w) = buf.first_mut() {
                    *w = u64::from_ne_bytes(join(header[0], header[1]));
                }
                if let Some(w) = buf.get_mut(1) {
                    *w = 0;
                }
                for (w, chunk) in buf.iter_mut().skip(2).zip(events.chunks(8)) {
                    *w = u64::from_ne_bytes(pad8(chunk));
                }
            } else {
                // an empty atom:Chunk of the whole buffer: room for the plug-in's output
                if let Some(w) = buf.first_mut() {
                    *w = u64::from_ne_bytes(join(((capacity - 8) as u32).to_ne_bytes(), u[U_CHUNK].to_ne_bytes()));
                }
            }
        }
        self.pending.drain(..sent);
    }
}

/// Encodes the `patch:Set` events for `pending` into `msg` (cleared first), as many as fit a
/// control buffer of `capacity` bytes after the sequence header; returns how many.
fn encode_messages(pending: &[(u32, f64, ValueType)], u: &[u32; 12], capacity: usize, msg: &mut Vec<u8>) -> usize {
    msg.clear();
    let push32 = |m: &mut Vec<u8>, v: u32| m.extend_from_slice(&v.to_ne_bytes());
    let mut sent = 0;
    for &(urid, value, ty) in pending {
        // event: frames (i64), then an atom:Object (patch:Set) with patch:property and patch:value
        let (type_urid, payload): (u32, [u8; 8]) = match ty {
            ValueType::Float => (u[U_FLOAT], pad8(&(value as f32).to_ne_bytes())),
            ValueType::Double => (u[U_DOUBLE], value.to_ne_bytes()),
            ValueType::Int => (u[U_INT], pad8(&(value.round() as i32).to_ne_bytes())),
            ValueType::Long => (u[U_LONG], (value.round() as i64).to_ne_bytes()),
            ValueType::Bool => (u[U_BOOL], pad8(&i32::from(value >= 0.5).to_ne_bytes())),
        };
        let value_size: u32 = if matches!(ty, ValueType::Double | ValueType::Long) { 8 } else { 4 };
        let prop_size = 8 + 8 + 4 + 4; // key, context, atom header, URID (padded to 8)
        let val_size = 8 + 8 + 8; // key, context, atom header, value (padded to 8)
        let body = 8 + prop_size + val_size;
        let event = 8 + 8 + body;
        // the sequence header (16 bytes) and these events must fit the control buffer
        if 16 + msg.len() + event > capacity {
            break;
        }
        msg.extend_from_slice(&0i64.to_ne_bytes());
        push32(msg, body as u32);
        push32(msg, u[U_OBJECT]);
        push32(msg, 0); // object id
        push32(msg, u[U_SET]);
        // patch:property → URID
        push32(msg, u[U_PROPERTY]);
        push32(msg, 0);
        push32(msg, 4);
        push32(msg, u[U_URID]);
        push32(msg, urid);
        push32(msg, 0); // pad
        // patch:value → the parameter's own type
        push32(msg, u[U_VALUE]);
        push32(msg, 0);
        push32(msg, value_size);
        push32(msg, type_urid);
        msg.extend_from_slice(&payload);
        sent += 1;
    }
    sent
}

/// `b` (at most 8 bytes) followed by zeros.
fn pad8(b: &[u8]) -> [u8; 8] {
    let mut out = [0u8; 8];
    let n = b.len().min(8);
    out[..n].copy_from_slice(&b[..n]);
    out
}

fn join(a: [u8; 4], b: [u8; 4]) -> [u8; 8] {
    let mut out = [0u8; 8];
    out[..4].copy_from_slice(&a);
    out[4..].copy_from_slice(&b);
    out
}

impl PluginInstance for Lv2Instance {
    /// `patch:Set` messages a block's atom buffer could not hold wait for the next ones.
    fn values_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    fn set_param(&mut self, index: usize, value: f64) {
        match self.targets.get(index) {
            Some(Target::Port(i, scale)) => {
                if let Some(c) = self.controls.get_mut(*i) {
                    *c = value as f32 * *scale;
                }
            }
            Some(Target::Patch { urid, ty }) => {
                let (urid, ty) = (*urid, *ty);
                if let Some(p) = self.pending.iter_mut().find(|p| p.0 == urid) {
                    p.1 = value;
                } else {
                    // one entry per parameter (reserved at start): no allocation here
                    self.pending.push((urid, value, ty));
                }
            }
            _ => {}
        }
    }

    fn process(&mut self, channels: &mut [&mut [f32]]) {
        let cap = self.audio_in.first().or(self.audio_out.first()).map_or(0, Vec::len);
        let n = channels.iter().map(|c| c.len()).min().unwrap_or(0).min(cap);
        if n == 0 || channels.is_empty() {
            return;
        }
        for (buf, feed) in self.audio_in.iter_mut().zip(&self.feeds) {
            match feed {
                Some(i) => crate::feed(&mut buf[..n], channels, *i, self.width),
                None => buf[..n].fill(0.0),
            }
        }
        self.prepare_atoms();
        // SAFETY: a valid descriptor of a loaded library.
        let run = unsafe { (*self.descriptor).run };
        if let Some(run) = run {
            // SAFETY: an active instance with every port connected to buffers of at least `n` frames.
            unsafe { run(self.handle, n as u32) };
        }
        if let Some(i) = self.latency_port {
            self.latency = self.controls[i].clamp(0.0, MAX_LATENCY) as usize;
        }
        let outs = self.audio_out.len();
        // the first two outputs are the signal (a mono plug-in's one fills the pair); the other
        // channels (5.1 surrounds) pass through
        for (i, ch) in channels.iter_mut().enumerate().take(2) {
            if let Some(src) = self.audio_out.get(i.min(outs.saturating_sub(1))) {
                ch[..n].copy_from_slice(&src[..n]);
            }
        }
    }

    fn reset(&mut self) {
        self.deactivate();
        self.activate();
    }

    fn output_channels(&self) -> usize {
        // a mono plug-in fills a stereo pair; outputs past the second are not used
        2
    }

    fn latency(&self) -> usize {
        self.latency
    }
}

impl Drop for Lv2Instance {
    fn drop(&mut self) {
        self.deactivate();
        // SAFETY: a valid descriptor of a loaded library.
        let f = unsafe { (*self.descriptor).cleanup };
        if let Some(f) = f {
            // SAFETY: the instance is deactivated and not used again.
            unsafe { f(self.handle) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parameter_messages_go_to_the_input_that_takes_them() {
        let port = |input: bool, patch: bool| super::super::Port {
            index: 0,
            kind: super::super::PortKind::Atom,
            input,
            symbol: "a".into(),
            name: "A".into(),
            default: 0.0,
            min: 0.0,
            max: 1.0,
            designation: super::super::Designation::None,
            min_size: 0,
            side_chain: false,
            patch,
            as_large_as: Vec::new(),
            toggled: false,
            integer: false,
            enumeration: Vec::new(),
            unit: String::new(),
            optional: false,
            sample_rate: false,
        };
        // a MIDI-only input before the one that takes patch messages
        assert_eq!(control_atom(&[port(true, false), port(false, true), port(true, true)]), Some(2));
        assert_eq!(control_atom(&[port(true, false)]), None);
    }

    #[test]
    fn an_executable_identity_does_not_wait_for_a_library_loading() {
        // a scan holds the library list while a library loads (its initialisers may be slow)
        let held = libraries().lock().unwrap_or_else(|e| e.into_inner());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = executable_identity(Path::new("/nonexistent/identity-test.so"));
            let _ = tx.send(());
        });
        let answered = rx.recv_timeout(std::time::Duration::from_secs(5)).is_ok();
        drop(held);
        assert!(answered, "the identity is read without the library list's lock");
    }

    #[test]
    fn a_cv_input_starts_at_its_default_scaled_by_the_sample_rate_when_it_says_so() {
        let port = |input: bool, sample_rate: bool| super::super::Port {
            index: 0,
            kind: super::super::PortKind::Cv,
            input,
            symbol: "cv".into(),
            name: "CV".into(),
            default: 0.01,
            min: 0.0,
            max: 1.0,
            designation: super::super::Designation::None,
            min_size: 0,
            patch: true,
            as_large_as: Vec::new(),
            toggled: false,
            integer: false,
            enumeration: Vec::new(),
            unit: String::new(),
            optional: false,
            sample_rate,
            side_chain: false,
        };
        assert!((cv_start(&port(true, true), 48_000.0) - 480.0).abs() < 1e-3);
        assert!((cv_start(&port(true, false), 48_000.0) - 0.01).abs() < 1e-6);
        assert_eq!(cv_start(&port(false, true), 48_000.0), 0.0, "an output is scratch");
    }

    #[test]
    fn each_atom_buffer_is_sized_by_its_own_ports_requirement() {
        let port = |kind: PortKind, input: bool, min_size: usize| super::super::Port {
            index: 0,
            kind,
            input,
            symbol: "p".into(),
            name: "P".into(),
            default: 0.0,
            min: 0.0,
            max: 1.0,
            designation: Designation::None,
            min_size,
            side_chain: false,
            toggled: false,
            integer: false,
            enumeration: Vec::new(),
            unit: String::new(),
            patch: true,
            as_large_as: Vec::new(),
            optional: false,
            sample_rate: false,
        };
        let ports = [
            port(PortKind::Atom, true, 0),
            port(PortKind::Audio, true, 0),
            port(PortKind::Atom, false, 4 * ATOM_BUFFER),
            port(PortKind::Atom, false, ATOM_BUFFER + 1),
        ];
        let got: Vec<(usize, bool)> = atom_buffers(&ports).iter().map(|(b, input)| (b.len() * 8, *input)).collect();
        assert_eq!(got, [(ATOM_BUFFER, true), (4 * ATOM_BUFFER, false), (ATOM_BUFFER + 8, false)]);
    }

    #[test]
    fn every_feature_the_scan_accepts_is_passed_to_the_plugin() {
        let f = features(1024, 48_000.0, 16 * 1024);
        assert!(f.ptrs.last().is_some_and(|p| p.is_null()), "the list ends with null");
        // SAFETY: the URIs are the C strings `f` keeps.
        let uri = |x: &Feature| unsafe { CStr::from_ptr(x.uri) }.to_string_lossy().into_owned();
        for wanted in super::super::SUPPORTED_FEATURES {
            assert!(f.list.iter().any(|x| uri(x) == *wanted), "{wanted} is accepted but not passed");
        }
        assert!(f.list.iter().find(|x| uri(x).ends_with("urid#map")).is_some_and(|x| !x.data.is_null()), "the URID map has its data");
    }

    const U: [u32; 12] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];

    /// Bytes per event: frames, the object's atom header and its 56-byte body.
    const EVENT: usize = 72;

    /// The value atom of the event at `i`: its type URID and its (padded) 8 bytes.
    fn value_of(msg: &[u8], i: usize) -> (u32, [u8; 8]) {
        let e = &msg[i * EVENT..(i + 1) * EVENT];
        let ty = u32::from_ne_bytes(e[60..64].try_into().unwrap());
        (ty, e[64..72].try_into().unwrap())
    }

    #[test]
    fn each_patch_value_is_sent_as_its_own_atom_type() {
        let pending = [
            (100, 2.6, ValueType::Int),
            (101, -3.0, ValueType::Long),
            (102, 1.0, ValueType::Bool),
            (103, 0.25, ValueType::Double),
            (104, 0.5, ValueType::Float),
        ];
        let mut msg = Vec::new();
        assert_eq!(encode_messages(&pending, &U, 4096, &mut msg), 5);
        assert_eq!(value_of(&msg, 0), (U[U_INT], pad8(&3i32.to_ne_bytes())));
        assert_eq!(value_of(&msg, 1), (U[U_LONG], (-3i64).to_ne_bytes()));
        assert_eq!(value_of(&msg, 2), (U[U_BOOL], pad8(&1i32.to_ne_bytes())));
        assert_eq!(value_of(&msg, 3), (U[U_DOUBLE], 0.25f64.to_ne_bytes()));
        assert_eq!(value_of(&msg, 4), (U[U_FLOAT], pad8(&0.5f32.to_ne_bytes())));
    }

    #[test]
    fn messages_that_do_not_fit_wait_instead_of_being_dropped() {
        let pending: Vec<(u32, f64, ValueType)> = (0..10).map(|i| (i, f64::from(i), ValueType::Float)).collect();
        let mut msg = Vec::new();
        // room for the sequence header and three events
        let sent = encode_messages(&pending, &U, 16 + 3 * EVENT + 10, &mut msg);
        assert_eq!((sent, msg.len()), (3, 3 * EVENT), "whole events only");
        let sent_next = encode_messages(&pending[sent..], &U, 16 + 3 * EVENT + 10, &mut msg);
        assert_eq!(sent_next, 3, "the rest go in the next blocks");
    }
}
