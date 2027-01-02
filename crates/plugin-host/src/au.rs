//! Audio Units (version 2) hosting on macOS: list the effect components the system registered,
//! read their parameters and run an instance.
//!
//! Ported from SoundCraft's `soundcraft-au-host`: <https://github.com/storytold/soundcraft>, commit
//! f50dafed75c4b335c743eb783908d21df5a549da, `crates/au-host/src/ffi.rs` and
//! `crates/au-host/src/registry.rs`, Copyright (c) 2026 ArtCraft Team and the SoundCraft
//! contributors, MIT OR Apache-2.0 (see ATTRIBUTION.md). FilmCraft keeps the declarations, the
//! component scan, the parameter reading and the render path, and leaves out the editor window, the
//! state blobs, the host transport callbacks, the parameter listeners and the instruments.
//!
//! The AudioToolbox and CoreFoundation functions are declared here by hand (no SDK headers are
//! needed to build), with the struct layouts checked at compile time against the LP64 ABI that
//! both macOS targets (x86_64 and arm64) share.
//!
//! Units are found through the component registry, not in folders: a scan lists every registered
//! `aufx` (effect) and `aumf` (music effect) component. Parameter values are the unit's own
//! (`AudioUnitParameterInfo` min..max, in its units), set with `AudioUnitSetParameter`.
//!
//! Every pointer handed to the unit points into memory this module owns for as long as the unit can
//! use it: the input state the render callback reads is a leaked `Box` freed only after the unit
//! is disposed, and the output buffers are re-pointed before each render.

use std::ffi::{CStr, c_char, c_void};
use std::ptr;

use filmcraft_project::plugin::{PluginDescriptor, PluginFormat, PluginParam, PluginParamKind};
use filmcraft_render::plugins::{PluginInstance, ScanWatch};

type OSStatus = i32;
type AudioComponent = *mut c_void;
type AudioUnit = *mut c_void;
type CFTypeRef = *const c_void;
type CFIndex = isize;

/// Most channels on one bus that we set up.
const MAX_AU_CHANNELS: usize = 8;
/// Largest render slice we configure.
const MAX_SLICE: usize = 8192;
/// Most parameters read from one unit.
const MAX_PARAMS: usize = 4096;
/// Most components listed for one type.
const MAX_COMPONENTS: usize = 4096;
/// Most value strings read for one indexed parameter.
const MAX_VALUE_STRINGS: CFIndex = 256;
/// Longest CFString converted (bytes).
const MAX_STRING: CFIndex = 4096;
/// Indexed parameters with more values than this are numbers, not choices.
const MAX_CHOICES: f32 = 128.0;

const TYPE_EFFECT: u32 = u32::from_be_bytes(*b"aufx");
const TYPE_MUSIC_EFFECT: u32 = u32::from_be_bytes(*b"aumf");

const K_AUDIO_COMPONENT_FLAG_REQUIRES_ASYNC: u32 = 8;

const PROP_PARAMETER_LIST: u32 = 3;
const PROP_PARAMETER_INFO: u32 = 4;
const PROP_STREAM_FORMAT: u32 = 8;
const PROP_LATENCY: u32 = 12;
const PROP_MAX_FRAMES: u32 = 14;
const PROP_PARAMETER_VALUE_STRINGS: u32 = 16;
/// `kAudioUnitProperty_TailTime`.
const PROP_TAIL_TIME: u32 = 20;
const PROP_SET_RENDER_CALLBACK: u32 = 23;
/// `kAudioUnitProperty_OfflineRender`.
const PROP_OFFLINE_RENDER: u32 = 37;

const SCOPE_GLOBAL: u32 = 0;
const SCOPE_INPUT: u32 = 1;
const SCOPE_OUTPUT: u32 = 2;

const FORMAT_LINEAR_PCM: u32 = u32::from_be_bytes(*b"lpcm");
const FORMAT_FLAG_FLOAT: u32 = 1;
const FORMAT_FLAG_PACKED: u32 = 1 << 3;
const FORMAT_FLAG_NON_INTERLEAVED: u32 = 1 << 5;

const TIMESTAMP_SAMPLE_TIME_VALID: u32 = 1;

const CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;

const PARAM_FLAG_CF_NAME_RELEASE: u32 = 1 << 4;
const PARAM_FLAG_HAS_CF_NAME: u32 = 1 << 27;
const PARAM_FLAG_WRITABLE: u32 = 1 << 31;
const PARAM_FLAG_METER_READ_ONLY: u32 = 1 << 15;

const UNIT_INDEXED: u32 = 1;
const UNIT_BOOLEAN: u32 = 2;
const UNIT_PERCENT: u32 = 3;
const UNIT_SECONDS: u32 = 4;
const UNIT_SAMPLE_FRAMES: u32 = 5;
const UNIT_HERTZ: u32 = 8;
const UNIT_CENTS: u32 = 9;
const UNIT_SEMITONES: u32 = 10;
const UNIT_MIDI_NOTE: u32 = 11;
const UNIT_DECIBELS: u32 = 13;
const UNIT_DEGREES: u32 = 15;
const UNIT_METERS: u32 = 19;
const UNIT_ABSOLUTE_CENTS: u32 = 20;
const UNIT_OCTAVES: u32 = 21;
const UNIT_BPM: u32 = 22;
const UNIT_BEATS: u32 = 23;
const UNIT_MILLISECONDS: u32 = 24;
const UNIT_CUSTOM: u32 = 26;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct AudioComponentDescription {
    component_type: u32,
    component_sub_type: u32,
    component_manufacturer: u32,
    component_flags: u32,
    component_flags_mask: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct AudioStreamBasicDescription {
    sample_rate: f64,
    format_id: u32,
    format_flags: u32,
    bytes_per_packet: u32,
    frames_per_packet: u32,
    bytes_per_frame: u32,
    channels_per_frame: u32,
    bits_per_channel: u32,
    reserved: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SmpteTime {
    subframes: i16,
    subframe_divisor: i16,
    counter: u32,
    smpte_type: u32,
    flags: u32,
    hours: i16,
    minutes: i16,
    seconds: i16,
    frames: i16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct AudioTimeStamp {
    sample_time: f64,
    host_time: u64,
    rate_scalar: f64,
    word_clock_time: u64,
    smpte_time: SmpteTime,
    flags: u32,
    reserved: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct AudioBuffer {
    number_channels: u32,
    data_byte_size: u32,
    data: *mut c_void,
}

/// `AudioBufferList` with room for [`MAX_AU_CHANNELS`] buffers (the unit reads only
/// `number_buffers` of them).
#[repr(C)]
struct AudioBufferList {
    number_buffers: u32,
    buffers: [AudioBuffer; MAX_AU_CHANNELS],
}

/// The variable-length list the unit hands the render callback (we only see its header and index
/// into the buffers it says it has).
#[repr(C)]
struct AudioBufferListHeader {
    number_buffers: u32,
    first: AudioBuffer,
}

type AuRenderCallback = unsafe extern "C" fn(
    ref_con: *mut c_void,
    action_flags: *mut u32,
    time_stamp: *const AudioTimeStamp,
    bus: u32,
    frames: u32,
    data: *mut AudioBufferListHeader,
) -> OSStatus;

#[repr(C)]
struct AuRenderCallbackStruct {
    input_proc: Option<AuRenderCallback>,
    input_proc_ref_con: *mut c_void,
}

#[repr(C)]
struct AudioUnitParameterInfo {
    name: [c_char; 52],
    unit_name: CFTypeRef,
    clump_id: u32,
    cf_name_string: CFTypeRef,
    unit: u32,
    min_value: f32,
    max_value: f32,
    default_value: f32,
    flags: u32,
}

// The LP64 layouts of CoreAudioTypes.h, AudioComponent.h and AudioUnitProperties.h (x86_64 and
// arm64 share them): a Rust layout that differs fails every macOS build.
macro_rules! assert_ffi_layout {
    ($ty:ty, size = $size:expr, align = $align:expr, { $($field:ident = $offset:expr),+ $(,)? }) => {
        const _: () = {
            assert!(std::mem::size_of::<$ty>() == $size);
            assert!(std::mem::align_of::<$ty>() == $align);
            $(assert!(std::mem::offset_of!($ty, $field) == $offset);)+
        };
    };
}

assert_ffi_layout!(AudioComponentDescription, size = 20, align = 4, {
    component_type = 0,
    component_sub_type = 4,
    component_manufacturer = 8,
    component_flags = 12,
    component_flags_mask = 16,
});
assert_ffi_layout!(AudioStreamBasicDescription, size = 40, align = 8, {
    sample_rate = 0,
    format_id = 8,
    format_flags = 12,
    bytes_per_packet = 16,
    frames_per_packet = 20,
    bytes_per_frame = 24,
    channels_per_frame = 28,
    bits_per_channel = 32,
    reserved = 36,
});
assert_ffi_layout!(SmpteTime, size = 24, align = 4, {
    subframes = 0,
    subframe_divisor = 2,
    counter = 4,
    smpte_type = 8,
    flags = 12,
    hours = 16,
    minutes = 18,
    seconds = 20,
    frames = 22,
});
assert_ffi_layout!(AudioTimeStamp, size = 64, align = 8, {
    sample_time = 0,
    host_time = 8,
    rate_scalar = 16,
    word_clock_time = 24,
    smpte_time = 32,
    flags = 56,
    reserved = 60,
});
assert_ffi_layout!(AudioBuffer, size = 16, align = 8, {
    number_channels = 0,
    data_byte_size = 4,
    data = 8,
});
assert_ffi_layout!(AudioBufferList, size = 136, align = 8, {
    number_buffers = 0,
    buffers = 8,
});
assert_ffi_layout!(AudioBufferListHeader, size = 24, align = 8, {
    number_buffers = 0,
    first = 8,
});
assert_ffi_layout!(AuRenderCallbackStruct, size = 16, align = 8, {
    input_proc = 0,
    input_proc_ref_con = 8,
});
assert_ffi_layout!(AudioUnitParameterInfo, size = 104, align = 8, {
    name = 0,
    unit_name = 56,
    clump_id = 64,
    cf_name_string = 72,
    unit = 80,
    min_value = 84,
    max_value = 88,
    default_value = 92,
    flags = 96,
});

#[link(name = "AudioToolbox", kind = "framework")]
unsafe extern "C" {
    fn AudioComponentFindNext(component: AudioComponent, desc: *const AudioComponentDescription) -> AudioComponent;
    fn AudioComponentCopyName(component: AudioComponent, name: *mut CFTypeRef) -> OSStatus;
    fn AudioComponentGetDescription(component: AudioComponent, desc: *mut AudioComponentDescription) -> OSStatus;
    fn AudioComponentGetVersion(component: AudioComponent, version: *mut u32) -> OSStatus;
    fn AudioComponentInstanceNew(component: AudioComponent, instance: *mut AudioUnit) -> OSStatus;
    fn AudioComponentInstanceDispose(instance: AudioUnit) -> OSStatus;
    fn AudioUnitInitialize(unit: AudioUnit) -> OSStatus;
    fn AudioUnitUninitialize(unit: AudioUnit) -> OSStatus;
    fn AudioUnitGetPropertyInfo(unit: AudioUnit, id: u32, scope: u32, element: u32, size: *mut u32, writable: *mut u8) -> OSStatus;
    fn AudioUnitGetProperty(unit: AudioUnit, id: u32, scope: u32, element: u32, data: *mut c_void, size: *mut u32) -> OSStatus;
    fn AudioUnitSetProperty(unit: AudioUnit, id: u32, scope: u32, element: u32, data: *const c_void, size: u32) -> OSStatus;
    fn AudioUnitSetParameter(unit: AudioUnit, id: u32, scope: u32, element: u32, value: f32, offset: u32) -> OSStatus;
    fn AudioUnitRender(
        unit: AudioUnit,
        action_flags: *mut u32,
        time_stamp: *const AudioTimeStamp,
        bus: u32,
        frames: u32,
        data: *mut AudioBufferList,
    ) -> OSStatus;
    fn AudioUnitReset(unit: AudioUnit, scope: u32, element: u32) -> OSStatus;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: CFTypeRef);
    fn CFGetTypeID(cf: CFTypeRef) -> usize;
    fn CFStringGetTypeID() -> usize;
    fn CFStringGetLength(s: CFTypeRef) -> CFIndex;
    fn CFStringGetMaximumSizeForEncoding(length: CFIndex, encoding: u32) -> CFIndex;
    fn CFStringGetCString(s: CFTypeRef, buffer: *mut c_char, size: CFIndex, encoding: u32) -> u8;
    fn CFArrayGetCount(a: CFTypeRef) -> CFIndex;
    fn CFArrayGetValueAtIndex(a: CFTypeRef, i: CFIndex) -> CFTypeRef;
}

/// Releases a CF object we own (null is ignored).
fn release(cf: CFTypeRef) {
    if !cf.is_null() {
        // SAFETY: `cf` is a non-null CF object the caller owns a +1 reference to.
        unsafe { CFRelease(cf) }
    }
}

/// Converts a borrowed CFString to a Rust string (empty on any failure or a non-string).
fn cf_string(s: CFTypeRef) -> String {
    if s.is_null() {
        return String::new();
    }
    // SAFETY: `s` is a live, non-null CF object borrowed from the caller; the type check guards
    // the CFString calls, and the buffer is sized by CoreFoundation's own maximum.
    unsafe {
        if CFGetTypeID(s) != CFStringGetTypeID() {
            return String::new();
        }
        let len = CFStringGetLength(s).clamp(0, MAX_STRING);
        let cap = CFStringGetMaximumSizeForEncoding(len, CF_STRING_ENCODING_UTF8);
        if cap <= 0 {
            return String::new();
        }
        let cap = cap.saturating_add(1).min(MAX_STRING * 4 + 1);
        let mut buf = vec![0 as c_char; cap as usize];
        if CFStringGetCString(s, buf.as_mut_ptr(), cap, CF_STRING_ENCODING_UTF8) == 0 {
            return String::new();
        }
        CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned()
    }
}

// ------------------------------------------------------------------ ids

/// A four-char code: its 4 characters when all are printable ASCII and not `:` (`"dely"`), else
/// `#` and 8 upper-case hex digits.
fn fourcc_string(code: u32) -> String {
    let b = code.to_be_bytes();
    if b.iter().all(|c| (0x20..=0x7e).contains(c) && *c != b':' && *c != b'#') { b.iter().map(|&c| char::from(c)).collect() } else { format!("#{code:08X}") }
}

/// Parses one code written by [`fourcc_string`].
fn parse_fourcc(s: &str) -> Option<u32> {
    if let Some(hex) = s.strip_prefix('#') {
        return if hex.len() == 8 { u32::from_str_radix(hex, 16).ok() } else { None };
    }
    let b: [u8; 4] = s.as_bytes().try_into().ok()?;
    Some(u32::from_be_bytes(b))
}

/// The uid of a component: `type:subtype:manufacturer`.
fn uid_of(ty: u32, subtype: u32, manufacturer: u32) -> String {
    format!("{}:{}:{}", fourcc_string(ty), fourcc_string(subtype), fourcc_string(manufacturer))
}

fn parse_uid(uid: &str) -> Option<AudioComponentDescription> {
    let mut parts = uid.split(':');
    let (ty, sub, man) = (parse_fourcc(parts.next()?)?, parse_fourcc(parts.next()?)?, parse_fourcc(parts.next()?)?);
    if parts.next().is_some() {
        return None;
    }
    Some(AudioComponentDescription { component_type: ty, component_sub_type: sub, component_manufacturer: man, ..Default::default() })
}

// ------------------------------------------------------------------ the component registry

/// One registered component.
struct RawComponent {
    ty: u32,
    subtype: u32,
    manufacturer: u32,
    /// `"Vendor: Name"` as registered.
    name: String,
    version: u32,
}

/// Every synchronous component of type `ty`.
fn components(ty: u32) -> Vec<RawComponent> {
    let desc = AudioComponentDescription { component_type: ty, ..Default::default() };
    let mut out = Vec::new();
    let mut comp: AudioComponent = ptr::null_mut();
    for _ in 0..MAX_COMPONENTS {
        // SAFETY: `desc` is a valid description; `comp` is null or a component returned by the
        // previous call (components live for the process).
        comp = unsafe { AudioComponentFindNext(comp, &desc) };
        if comp.is_null() {
            break;
        }
        let mut d = AudioComponentDescription::default();
        let mut name: CFTypeRef = ptr::null();
        let mut version = 0u32;
        // SAFETY: `comp` is a live component; the out pointers point at locals of the right types.
        let (ds, ns) = unsafe {
            let ds = AudioComponentGetDescription(comp, &mut d);
            let ns = AudioComponentCopyName(comp, &mut name);
            let _ = AudioComponentGetVersion(comp, &mut version);
            (ds, ns)
        };
        let full = if ns == 0 { cf_string(name) } else { String::new() };
        release(name);
        if ds != 0 || d.component_type != ty || d.component_flags & K_AUDIO_COMPONENT_FLAG_REQUIRES_ASYNC != 0 {
            continue;
        }
        out.push(RawComponent { ty, subtype: d.component_sub_type, manufacturer: d.component_manufacturer, name: full, version });
    }
    out
}

/// One global-scope parameter as the unit describes it.
struct RawParam {
    id: u32,
    name: String,
    unit: u32,
    custom_unit: String,
    min: f32,
    max: f32,
    default: f32,
    flags: u32,
    /// Names of the values of an indexed parameter (when it has them).
    value_strings: Vec<String>,
}

// ------------------------------------------------------------------ one unit

/// What the input render callback reads: one buffer per channel, filled before each render.
struct InputState {
    bufs: Vec<Vec<f32>>,
    frames: usize,
}

/// Supplies the effect's input: copies (or lends) our input buffers into the unit's list.
unsafe extern "C" fn input_callback(
    ref_con: *mut c_void,
    _action_flags: *mut u32,
    _time_stamp: *const AudioTimeStamp,
    _bus: u32,
    frames: u32,
    data: *mut AudioBufferListHeader,
) -> OSStatus {
    if ref_con.is_null() || data.is_null() {
        return -50; // paramErr
    }
    let run = || {
        // SAFETY: `ref_con` is the `InputState` leaked by `Unit::new`, alive until after the unit is
        // disposed, and only used here while the host is inside `AudioUnitRender` (which holds the
        // unit's `&mut`, so nothing else touches it). `data` is the unit's buffer list with
        // `number_buffers` buffers laid out contiguously from `first`.
        unsafe {
            let input = &mut *(ref_con as *mut InputState);
            let n = (*data).number_buffers as usize;
            let first: *mut AudioBuffer = ptr::addr_of_mut!((*data).first);
            let frames = (frames as usize).min(MAX_SLICE);
            let avail = input.frames.min(frames);
            let last = input.bufs.len().saturating_sub(1);
            for i in 0..n.min(64) {
                let b = &mut *first.add(i);
                let Some(src) = input.bufs.get_mut(i.min(last)) else { continue };
                if b.data.is_null() {
                    // lend our buffer (the unit may process in place; it is ours to scribble on)
                    if src.len() >= frames {
                        b.data = src.as_mut_ptr().cast();
                        b.data_byte_size = (frames * 4) as u32;
                        b.number_channels = 1;
                    }
                    continue;
                }
                let room = (b.data_byte_size as usize / 4).min(frames);
                let dst = std::slice::from_raw_parts_mut(b.data as *mut f32, room);
                for (k, d) in dst.iter_mut().enumerate() {
                    *d = if k < avail { src.get(k).copied().unwrap_or(0.0) } else { 0.0 };
                }
            }
        }
    };
    // a panic must not unwind into AudioToolbox
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)) {
        Ok(()) => 0,
        Err(_) => -50,
    }
}

/// A created Audio Unit instance (initialized by [`Unit::configure`]).
struct Unit {
    unit: AudioUnit,
    /// Leaked `Box<InputState>` read by `input_callback`; freed in `Drop` after disposal.
    input: *mut InputState,
    outputs: Vec<Vec<f32>>,
    abl: AudioBufferList,
    initialized: bool,
    channels: usize,
    max_frames: usize,
    sample_rate: f64,
    sample_time: f64,
}

// SAFETY: an Audio Unit instance may be used from any thread as long as calls are not concurrent;
// `Unit` is only reached through `&mut` of its owner (the renderer keeps one instance on one
// thread at a time). The input state is owned exclusively by it.
unsafe impl Send for Unit {}

impl Unit {
    /// Creates (but does not initialize) the component described by `desc`.
    fn new(desc: AudioComponentDescription) -> Result<Unit, String> {
        // SAFETY: `desc` is a valid description.
        let comp = unsafe { AudioComponentFindNext(ptr::null_mut(), &desc) };
        if comp.is_null() {
            return Err("the Audio Unit is not registered on this computer".into());
        }
        let mut d = AudioComponentDescription::default();
        // SAFETY: `comp` is a live component; `d` is a local of the right type.
        if unsafe { AudioComponentGetDescription(comp, &mut d) } == 0 && d.component_flags & K_AUDIO_COMPONENT_FLAG_REQUIRES_ASYNC != 0 {
            return Err("the Audio Unit can only be opened asynchronously (not supported)".into());
        }
        let mut unit: AudioUnit = ptr::null_mut();
        // SAFETY: `comp` is a live component; `unit` receives the new instance.
        let st = unsafe { AudioComponentInstanceNew(comp, &mut unit) };
        if st != 0 || unit.is_null() {
            return Err(format!("AudioComponentInstanceNew failed ({st})"));
        }
        let input = Box::into_raw(Box::new(InputState { bufs: Vec::new(), frames: 0 }));
        let empty = AudioBuffer { number_channels: 1, data_byte_size: 0, data: ptr::null_mut() };
        Ok(Unit {
            unit,
            input,
            outputs: Vec::new(),
            abl: AudioBufferList { number_buffers: 0, buffers: [empty; MAX_AU_CHANNELS] },
            initialized: false,
            channels: 0,
            max_frames: 0,
            sample_rate: 48_000.0,
            sample_time: 0.0,
        })
    }

    fn set_property<T>(&self, id: u32, scope: u32, element: u32, value: &T) -> OSStatus {
        // SAFETY: `value` points at a live `T` of `size_of::<T>()` bytes, matching what the property
        // expects (callers pass the documented type).
        unsafe { AudioUnitSetProperty(self.unit, id, scope, element, (value as *const T).cast(), std::mem::size_of::<T>() as u32) }
    }

    fn format(&self, scope: u32, sample_rate: f64, channels: usize) -> OSStatus {
        let asbd = AudioStreamBasicDescription {
            sample_rate,
            format_id: FORMAT_LINEAR_PCM,
            format_flags: FORMAT_FLAG_FLOAT | FORMAT_FLAG_PACKED | FORMAT_FLAG_NON_INTERLEAVED,
            bytes_per_packet: 4,
            frames_per_packet: 1,
            bytes_per_frame: 4,
            channels_per_frame: channels as u32,
            bits_per_channel: 32,
            reserved: 0,
        };
        self.set_property(PROP_STREAM_FORMAT, scope, 0, &asbd)
    }

    /// Configures and initializes the unit for `sample_rate`, `max_frames`-frame slices and
    /// (preferably) `channels` channels on its main buses. Returns the channel count it accepted.
    fn configure(&mut self, sample_rate: f64, max_frames: usize, channels: usize) -> Result<usize, String> {
        let mf = max_frames.clamp(1, MAX_SLICE);
        let _ = self.set_property(PROP_MAX_FRAMES, SCOPE_GLOBAL, 0, &(mf as u32));
        let cb = AuRenderCallbackStruct { input_proc: Some(input_callback), input_proc_ref_con: self.input.cast() };
        let st = self.set_property(PROP_SET_RENDER_CALLBACK, SCOPE_INPUT, 0, &cb);
        if st != 0 {
            return Err(format!("cannot set the input callback ({st})"));
        }
        let want = channels.clamp(1, 2);
        let mut ok = None;
        let mut last = 0;
        for ch in [want, 2, 1] {
            let o = self.format(SCOPE_OUTPUT, sample_rate, ch);
            let i = self.format(SCOPE_INPUT, sample_rate, ch);
            if o != 0 || i != 0 {
                last = if o != 0 { o } else { i };
                continue;
            }
            // SAFETY: the unit is live and not initialized.
            let st = unsafe { AudioUnitInitialize(self.unit) };
            if st == 0 {
                ok = Some(ch);
                break;
            }
            last = st;
        }
        let ch = ok.ok_or_else(|| format!("the unit accepts no mono or stereo float format ({last})"))?;
        self.initialized = true;
        self.channels = ch;
        self.sample_rate = sample_rate;
        self.outputs = (0..ch).map(|_| vec![0.0; mf]).collect();
        // SAFETY: the callback only runs inside `AudioUnitRender`, which is not running now (we hold
        // `&mut self`), so this exclusive access does not alias.
        let input = unsafe { &mut *self.input };
        input.bufs = (0..ch).map(|_| vec![0.0; mf]).collect();
        input.frames = 0;
        self.max_frames = mf;
        Ok(ch)
    }

    /// Renders `frames` (at most `max_frames`) from the input buffers into the output list.
    fn render(&mut self, frames: usize) -> bool {
        if !self.initialized || frames == 0 || frames > self.max_frames {
            return false;
        }
        {
            // SAFETY: as in `configure`: no render is running while we hold `&mut self`.
            let input = unsafe { &mut *self.input };
            input.frames = frames;
        }
        let n = self.outputs.len().min(MAX_AU_CHANNELS);
        for (b, out) in self.abl.buffers.iter_mut().zip(self.outputs.iter_mut()) {
            *b = AudioBuffer { number_channels: 1, data_byte_size: (frames * 4) as u32, data: out.as_mut_ptr().cast() };
        }
        self.abl.number_buffers = n as u32;
        let ts = AudioTimeStamp { sample_time: self.sample_time, flags: TIMESTAMP_SAMPLE_TIME_VALID, ..Default::default() };
        let mut flags = 0u32;
        // SAFETY: the unit is initialized; `ts` and `flags` are locals; `abl` holds `n` buffers each
        // pointing at `frames` floats we own; the input callback's state is alive.
        let st = unsafe { AudioUnitRender(self.unit, &mut flags, &ts, 0, frames as u32, &mut self.abl) };
        self.sample_time += frames as f64;
        st == 0
    }

    /// Output channel `ch` of the last render, wherever the unit left it.
    fn output(&self, ch: usize, frames: usize) -> Option<&[f32]> {
        if ch >= self.abl.number_buffers as usize {
            return None;
        }
        let b = self.abl.buffers.get(ch)?;
        if b.data.is_null() {
            return None;
        }
        let len = (b.data_byte_size as usize / 4).min(frames);
        // SAFETY: after a successful render each buffer points at `data_byte_size` bytes of floats,
        // either ours or the unit's own (valid until its next render, and `&self` blocks one).
        Some(unsafe { std::slice::from_raw_parts(b.data as *const f32, len) })
    }

    fn reset(&mut self) {
        // SAFETY: the unit is live.
        unsafe { AudioUnitReset(self.unit, SCOPE_GLOBAL, 0) };
    }

    /// Latency in samples at the configured rate, as reported (bounded at an hour, far past what
    /// the mix compensates, so a latency it cannot compensate stays one and the plug-in is
    /// bypassed rather than run with part of its delay uncompensated).
    fn latency(&self) -> usize {
        let mut v = 0f64;
        let mut size = std::mem::size_of::<f64>() as u32;
        // SAFETY: the unit is live; the property is a `Float64`; `v` and `size` are locals of the
        // right types.
        let st = unsafe { AudioUnitGetProperty(self.unit, PROP_LATENCY, SCOPE_GLOBAL, 0, (&mut v as *mut f64).cast(), &mut size) };
        if st != 0 || !v.is_finite() {
            return 0;
        }
        (v.clamp(0.0, 3600.0) * self.sample_rate).round() as usize
    }

    /// `kAudioUnitProperty_TailTime` in samples; `None` without the property.
    fn tail(&self) -> Option<usize> {
        let mut v = 0f64;
        let mut size = std::mem::size_of::<f64>() as u32;
        // SAFETY: the unit is live; the property is a `Float64`; `v` and `size` are locals of the
        // right types.
        let st = unsafe { AudioUnitGetProperty(self.unit, PROP_TAIL_TIME, SCOPE_GLOBAL, 0, (&mut v as *mut f64).cast(), &mut size) };
        (st == 0 && v.is_finite() && v >= 0.0).then(|| (v.min(3600.0) * self.sample_rate).round() as usize)
    }

    fn set_param(&self, id: u32, value: f32) {
        // SAFETY: the unit is live; the call only takes plain values.
        unsafe { AudioUnitSetParameter(self.unit, id, SCOPE_GLOBAL, 0, value, 0) };
    }

    /// The global-scope parameters.
    fn params(&self) -> Vec<RawParam> {
        let mut size = 0u32;
        let mut writable = 0u8;
        // SAFETY: the unit is live; the out pointers are locals.
        let st = unsafe { AudioUnitGetPropertyInfo(self.unit, PROP_PARAMETER_LIST, SCOPE_GLOBAL, 0, &mut size, &mut writable) };
        if st != 0 || size == 0 {
            return Vec::new();
        }
        let n = (size as usize / 4).min(MAX_PARAMS);
        let mut ids = vec![0u32; n];
        let mut size = (n * 4) as u32;
        // SAFETY: `ids` has room for `size` bytes.
        let st = unsafe { AudioUnitGetProperty(self.unit, PROP_PARAMETER_LIST, SCOPE_GLOBAL, 0, ids.as_mut_ptr().cast(), &mut size) };
        if st != 0 {
            return Vec::new();
        }
        ids.truncate(size as usize / 4);
        let mut seen = std::collections::HashSet::new();
        ids.into_iter().filter(|id| seen.insert(*id)).filter_map(|id| self.param_info(id)).collect()
    }

    fn param_info(&self, id: u32) -> Option<RawParam> {
        // SAFETY: an all-zero `AudioUnitParameterInfo` is valid (null pointers, zero numbers).
        let mut info: AudioUnitParameterInfo = unsafe { std::mem::zeroed() };
        let mut size = std::mem::size_of::<AudioUnitParameterInfo>() as u32;
        // SAFETY: `info` is a local of the documented type and size.
        let st =
            unsafe { AudioUnitGetProperty(self.unit, PROP_PARAMETER_INFO, SCOPE_GLOBAL, id, (&mut info as *mut AudioUnitParameterInfo).cast(), &mut size) };
        if st != 0 {
            return None;
        }
        let owned = info.flags & PARAM_FLAG_CF_NAME_RELEASE != 0;
        let mut name = if info.flags & PARAM_FLAG_HAS_CF_NAME != 0 { cf_string(info.cf_name_string) } else { String::new() };
        if name.is_empty() {
            let bytes: Vec<u8> = info.name.iter().take_while(|&&c| c != 0).map(|&c| c as u8).collect();
            name = String::from_utf8_lossy(&bytes).into_owned();
        }
        let custom_unit = if info.unit == UNIT_CUSTOM { cf_string(info.unit_name) } else { String::new() };
        // the flag hands over the parameter name only (AudioUnitProperties.h, `flags`: "release the
        // parameter name"); `unitName` stays the unit's
        if owned && info.flags & PARAM_FLAG_HAS_CF_NAME != 0 {
            release(info.cf_name_string);
        }
        let value_strings = if info.unit == UNIT_INDEXED { self.value_strings(id) } else { Vec::new() };
        Some(RawParam {
            id,
            name,
            unit: info.unit,
            custom_unit,
            min: info.min_value,
            max: info.max_value,
            default: info.default_value,
            flags: info.flags,
            value_strings,
        })
    }

    fn value_strings(&self, id: u32) -> Vec<String> {
        let mut arr: CFTypeRef = ptr::null();
        let mut size = std::mem::size_of::<CFTypeRef>() as u32;
        // SAFETY: the property is a `CFArrayRef` (returned +1); `arr` is a local pointer.
        let st = unsafe { AudioUnitGetProperty(self.unit, PROP_PARAMETER_VALUE_STRINGS, SCOPE_GLOBAL, id, (&mut arr as *mut CFTypeRef).cast(), &mut size) };
        if st != 0 || arr.is_null() {
            return Vec::new();
        }
        // SAFETY: `arr` is a live CFArray we own; the indices are below its count.
        let out = unsafe {
            let n = CFArrayGetCount(arr).clamp(0, MAX_VALUE_STRINGS);
            (0..n).map(|i| cf_string(CFArrayGetValueAtIndex(arr, i))).collect()
        };
        release(arr);
        out
    }
}

impl Drop for Unit {
    fn drop(&mut self) {
        // SAFETY: the unit is live (disposed only here); after disposal nothing can call the input
        // callback, so the leaked input state can be freed.
        unsafe {
            if self.initialized {
                AudioUnitUninitialize(self.unit);
            }
            AudioComponentInstanceDispose(self.unit);
            drop(Box::from_raw(self.input));
        }
    }
}

// ------------------------------------------------------------------ FilmCraft's side

/// The unit label FilmCraft shows for an Audio Unit parameter unit.
fn unit_label(unit: u32, custom: &str) -> String {
    match unit {
        UNIT_DECIBELS => "dB",
        UNIT_HERTZ => "Hz",
        UNIT_MILLISECONDS => "ms",
        UNIT_PERCENT => "%",
        UNIT_SECONDS => "s",
        UNIT_SEMITONES => "st",
        UNIT_CENTS | UNIT_ABSOLUTE_CENTS => "ct",
        UNIT_SAMPLE_FRAMES => "samples",
        UNIT_DEGREES => "°",
        UNIT_METERS => "m",
        UNIT_OCTAVES => "oct",
        UNIT_BPM => "BPM",
        UNIT_BEATS => "beats",
        UNIT_MIDI_NOTE => "note",
        UNIT_CUSTOM => return custom.trim().to_string(),
        _ => "",
    }
    .to_string()
}

/// FilmCraft's description of one parameter (`None` for read-only, meter or broken ones).
fn param_of(p: &RawParam) -> Option<PluginParam> {
    // (kAudioUnitParameterUnit_Meters is a distance, not a level meter: such controls are kept)
    if p.flags & PARAM_FLAG_WRITABLE == 0 || p.flags & PARAM_FLAG_METER_READ_ONLY != 0 {
        return None;
    }
    if !(p.min.is_finite() && p.max.is_finite() && p.max > p.min) {
        return None;
    }
    let name = if p.name.trim().is_empty() { format!("Param {}", p.id) } else { p.name.trim().to_string() };
    let default = if p.default.is_finite() { p.default.clamp(p.min, p.max) } else { p.min };
    let (min, max, default) = (f64::from(p.min), f64::from(p.max), f64::from(default));
    let kind = if p.unit == UNIT_BOOLEAN && min == 0.0 && max == 1.0 {
        PluginParamKind::Toggle
    } else if p.unit == UNIT_INDEXED && p.min == 0.0 && p.max.fract() == 0.0 && p.max <= MAX_CHOICES {
        let options =
            (0..=p.max as usize).map(|i| (p.value_strings.get(i).filter(|s| !s.is_empty()).cloned().unwrap_or_else(|| i.to_string()), i as f64)).collect();
        PluginParamKind::Choice { options }
    } else {
        PluginParamKind::Number { unit: unit_label(p.unit, &p.custom_unit), integer: p.unit == UNIT_INDEXED }
    };
    Some(PluginParam { id: p.id.to_string(), name, min, max, default, kind, display: Vec::new() })
}

/// Splits `"Vendor: Name"` as components register it.
fn split_name(full: &str) -> (String, String) {
    match full.split_once(':') {
        Some((vendor, name)) if !name.trim().is_empty() => (vendor.trim().to_string(), name.trim().to_string()),
        _ => (String::new(), full.trim().to_string()),
    }
}

/// Every registered effect unit that opens, with its parameters.
pub(crate) fn scan(watch: &mut dyn ScanWatch) -> (Vec<PluginDescriptor>, Vec<(String, String)>) {
    let mut found = Vec::new();
    let mut failures = Vec::new();
    for ty in [TYPE_EFFECT, TYPE_MUSIC_EFFECT] {
        for c in components(ty) {
            let uid = uid_of(c.ty, c.subtype, c.manufacturer);
            let desc =
                AudioComponentDescription { component_type: c.ty, component_sub_type: c.subtype, component_manufacturer: c.manufacturer, ..Default::default() };
            let (vendor, name) = split_name(&c.name);
            // by version too: an updated unit is read again
            if let Some(why) = watch.reading(std::path::Path::new(&format!("Audio Unit {uid} version {}", c.version))) {
                failures.push((uid, why));
                continue;
            }
            let opened = std::panic::catch_unwind(|| Unit::new(desc).map(|u| u.params()));
            watch.read();
            match opened {
                Ok(Ok(raw)) => found.push(PluginDescriptor {
                    format: PluginFormat::AudioUnit,
                    uid,
                    name: if name.is_empty() { fourcc_string(c.subtype) } else { name },
                    vendor,
                    version: format!("{}.{}.{}", c.version >> 16, (c.version >> 8) & 0xff, c.version & 0xff),
                    path: String::new(),
                    params: raw.iter().filter_map(param_of).collect(),
                    inputs: 2,
                    outputs: 2,
                    native_layout: String::new(),
                }),
                Ok(Err(why)) => failures.push((uid, why)),
                Err(_) => failures.push((uid, "opening the Audio Unit failed".into())),
            }
        }
    }
    (found, failures)
}

/// A running Audio Unit effect.
struct AuInstance {
    unit: Unit,
    /// The unit's parameter id for each descriptor parameter (`None`: not a number).
    ids: Vec<Option<u32>>,
    latency: usize,
    /// A parameter changed since the latency was read: read it again after the next render.
    latency_stale: bool,
    /// The last render failed (its input was left as it was).
    dry: bool,
}

impl PluginInstance for AuInstance {
    fn set_param(&mut self, index: usize, value: f64) {
        if let Some(Some(id)) = self.ids.get(index)
            && value.is_finite()
        {
            self.unit.set_param(*id, value as f32);
            self.latency_stale = true;
        }
    }

    fn process(&mut self, channels: &mut [&mut [f32]]) {
        let n = channels.iter().map(|c| c.len()).min().unwrap_or(0).min(self.unit.max_frames);
        if n == 0 || channels.is_empty() {
            return;
        }
        {
            // SAFETY: no render is running while we hold `&mut self` (see `Unit::configure`).
            let input = unsafe { &mut *self.unit.input };
            let width = input.bufs.len();
            for (i, buf) in input.bufs.iter_mut().enumerate() {
                if let Some(dst) = buf.get_mut(..n) {
                    crate::feed(dst, channels, i, width);
                }
            }
        }
        let rendered = self.unit.render(n);
        self.dry = !rendered;
        // a setting may bring latency (a look-ahead): what the renderer reads after this block
        if std::mem::take(&mut self.latency_stale) {
            self.latency = self.unit.latency();
        }
        if !rendered {
            return;
        }
        let outs = self.unit.channels;
        // a mono unit fills a stereo pair; channels past the unit's (5.1 surrounds) pass through
        let fill = if outs == 1 { 2 } else { outs };
        for (i, ch) in channels.iter_mut().enumerate().take(fill) {
            if let (Some(src), Some(dst)) = (self.unit.output(i.min(outs.saturating_sub(1)), n), ch.get_mut(..n))
                && src.len() == n
            {
                dst.copy_from_slice(src);
            }
        }
    }

    fn reset(&mut self) {
        self.unit.reset();
    }

    fn block_failure(&self) -> Option<&str> {
        self.dry.then_some("it could not render a block")
    }

    fn output_channels(&self) -> usize {
        // a mono unit fills a stereo pair
        match self.unit.channels {
            1 => 2,
            n => n,
        }
    }

    fn latency(&self) -> usize {
        self.latency
    }

    fn tail(&self) -> Option<usize> {
        self.unit.tail()
    }
}

/// Opens and starts the unit for `d`.
pub(crate) fn instantiate(d: &PluginDescriptor, sample_rate: f32, channels: usize, max_block: usize, offline: bool) -> Result<Box<dyn PluginInstance>, String> {
    let desc = parse_uid(&d.uid).ok_or("bad Audio Unit id")?;
    let mut unit = Unit::new(desc)?;
    if offline {
        // set before the unit is initialised; a unit without the property refuses it, which is fine
        let _ = unit.set_property(PROP_OFFLINE_RENDER, SCOPE_GLOBAL, 0, &1u32);
    }
    unit.configure(f64::from(sample_rate), max_block, channels)?;
    let latency = unit.latency();
    let ids = d.params.iter().map(|p| p.id.parse::<u32>().ok()).collect();
    Ok(Box::new(AuInstance { unit, ids, latency, latency_stale: false, dry: false }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_round_trip() {
        let uid = uid_of(TYPE_EFFECT, u32::from_be_bytes(*b"dely"), 0x0102_0304);
        assert_eq!(uid, "aufx:dely:#01020304");
        let d = parse_uid(&uid).unwrap();
        assert_eq!((d.component_type, d.component_sub_type, d.component_manufacturer), (TYPE_EFFECT, u32::from_be_bytes(*b"dely"), 0x0102_0304));
        assert!(parse_uid("aufx:dely").is_none());
    }

    #[test]
    fn a_writable_distance_is_a_parameter_and_a_read_only_meter_is_not() {
        let raw = |flags| RawParam {
            id: 1,
            name: "Distance".into(),
            unit: UNIT_METERS,
            custom_unit: String::new(),
            min: 0.0,
            max: 100.0,
            default: 1.0,
            flags,
            value_strings: Vec::new(),
        };
        let distance = param_of(&raw(PARAM_FLAG_WRITABLE)).expect("a writable distance control");
        assert!(matches!(&distance.kind, PluginParamKind::Number { unit, .. } if unit == "m"));
        assert!(param_of(&raw(PARAM_FLAG_WRITABLE | PARAM_FLAG_METER_READ_ONLY)).is_none());
    }
}
