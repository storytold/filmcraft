//! The LV2 side: a "Gain" control port (-24..12 dB) and a "Trim" parameter (-24..0 dB) set through
//! `patch:Set` messages on the control atom port, the way JUCE builds take their parameters. Its
//! description is `LV2_TTL` (manifest) and `LV2_DSP_TTL`, which the tests write next to the library.

use std::ffi::{CStr, c_char, c_void};

/// The latency the LV2 side reports, in frames.
pub const LATENCY: f32 = 8.0;

#[repr(C)]
struct Descriptor {
    uri: *const c_char,
    instantiate: unsafe extern "C" fn(*const Descriptor, f64, *const c_char, *const *const Feature) -> *mut c_void,
    connect_port: unsafe extern "C" fn(*mut c_void, u32, *mut c_void),
    activate: unsafe extern "C" fn(*mut c_void),
    run: unsafe extern "C" fn(*mut c_void, u32),
    deactivate: unsafe extern "C" fn(*mut c_void),
    cleanup: unsafe extern "C" fn(*mut c_void),
    extension_data: unsafe extern "C" fn(*const c_char) -> *const c_void,
}
// SAFETY: only static data.
unsafe impl Sync for Descriptor {}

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

/// Ports 8 to 12 are there only in the descriptions some tests write: 8 `lv2:freeWheeling`, 9 a
/// side-chain input (added to the left output, so that a host feeding it is heard), 10 and 11
/// further outputs (filled with 0.77), 12 the notify atom output.
const PORTS: usize = 13;

/// What the free-wheeling port last held (-1: not connected).
static FREE_WHEELING: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

/// For the host's tests: what the free-wheeling port held in the last block.
#[no_mangle]
pub extern "C" fn filmcraft_fixture_lv2_free_wheeling() -> i32 {
    FREE_WHEELING.load(std::sync::atomic::Ordering::SeqCst)
}

struct Gain {
    ports: [*mut f32; PORTS],
    trim_db: f32,
    /// Set by the instance-access UI: the next block puts the trim out.
    announce: bool,
    urids: [u32; 6],
    /// atom:Sequence and atom:URID.
    seq_urid: [u32; 2],
}

const SET: usize = 0;
const PROPERTY: usize = 1;
const VALUE: usize = 2;
const FLOAT: usize = 3;
const TRIM: usize = 4;
const OBJECT: usize = 5;

unsafe extern "C" fn instantiate(_d: *const Descriptor, _sr: f64, _path: *const c_char, features: *const *const Feature) -> *mut c_void {
    let mut map: Option<&UridMap> = None;
    let mut at = features;
    unsafe {
        while !(*at).is_null() {
            let f = &**at;
            if CStr::from_ptr(f.uri) == c"http://lv2plug.in/ns/ext/urid#map" {
                map = Some(&*(f.data as *const UridMap));
            }
            at = at.add(1);
        }
        let Some(map) = map else { return std::ptr::null_mut() };
        let m = |u: &CStr| (map.map)(map.handle, u.as_ptr());
        let urids = [
            m(c"http://lv2plug.in/ns/ext/patch#Set"),
            m(c"http://lv2plug.in/ns/ext/patch#property"),
            m(c"http://lv2plug.in/ns/ext/patch#value"),
            m(c"http://lv2plug.in/ns/ext/atom#Float"),
            m(c"urn:filmcraft:test-gain:trim"),
            m(c"http://lv2plug.in/ns/ext/atom#Object"),
        ];
        let seq_urid = [m(c"http://lv2plug.in/ns/ext/atom#Sequence"), m(c"http://lv2plug.in/ns/ext/atom#URID")];
        Box::into_raw(Box::new(Gain { seq_urid, ports: [std::ptr::null_mut(); PORTS], trim_db: 0.0, announce: false, urids })) as *mut c_void
    }
}

unsafe extern "C" fn connect_port(h: *mut c_void, port: u32, data: *mut c_void) {
    let g = unsafe { &mut *(h as *mut Gain) };
    if let Some(p) = g.ports.get_mut(port as usize) {
        *p = data as *mut f32;
    }
}

unsafe extern "C" fn nothing(_h: *mut c_void) {}

fn u32_at(b: *const u8, at: usize) -> u32 {
    unsafe { (b.add(at) as *const u32).read_unaligned() }
}

/// Reads the `patch:Set` messages in the control sequence.
unsafe fn read_messages(g: &mut Gain) {
    let seq = g.ports[5] as *const u8;
    if seq.is_null() {
        return;
    }
    let size = u32_at(seq, 0) as usize; // body size, from the unit/pad header on
    let mut at = 16; // atom header (8) + sequence body header (8)
    while at + 16 <= 8 + size {
        let ev_size = u32_at(seq, at + 8) as usize;
        let ev_type = u32_at(seq, at + 12);
        let body = at + 16;
        if ev_type == g.urids[OBJECT] && u32_at(seq, body + 4) == g.urids[SET] {
            let (mut property, mut value) = (0, None);
            let mut p = body + 8;
            while p + 16 <= body + ev_size {
                let key = u32_at(seq, p);
                let vsize = u32_at(seq, p + 8) as usize;
                let vtype = u32_at(seq, p + 12);
                if key == g.urids[PROPERTY] {
                    property = u32_at(seq, p + 16);
                } else if key == g.urids[VALUE] && vtype == g.urids[FLOAT] {
                    value = Some(f32::from_bits(u32_at(seq, p + 16)));
                }
                p += 16 + vsize.div_ceil(8) * 8;
            }
            if let (true, Some(v)) = (property == g.urids[TRIM], value) {
                g.trim_db = v.clamp(-24.0, 0.0);
            }
        }
        at += 16 + ev_size.div_ceil(8) * 8;
    }
}

unsafe extern "C" fn run(h: *mut c_void, n: u32) {
    let g = unsafe { &mut *(h as *mut Gain) };
    unsafe {
        read_messages(g);
        let gain_db = *g.ports[4];
        let enabled = *g.ports[7] > 0.5;
        // a setting that brings latency, as a look-ahead does: twice as much below -18 dB
        *g.ports[6] = if gain_db < -18.0 { 2.0 * LATENCY } else { LATENCY };
        // the notify port, in the bundles that declare one: a sequence of one patch:Set, or empty
        let notify = g.ports[12] as *mut u32;
        if !notify.is_null() {
            let [set, property, value, float, trim, object] = g.urids;
            let size: u32 = if std::mem::take(&mut g.announce) { 80 } else { 8 };
            // sequence header and body header, then: time, atom header, object, two properties
            let msg: [u32; 22] = [
                size, g.seq_urid[0], 0, 0, 0, 0, 56, object, 0, set, property, 0, 4, g.seq_urid[1], trim, 0, value, 0, 4, float, g.trim_db.to_bits(), 0,
            ];
            std::ptr::copy_nonoverlapping(msg.as_ptr(), notify, (8 + size as usize) / 4);
        }
        let k = if enabled { crate::db(gain_db + g.trim_db) } else { 1.0 };
        if !g.ports[8].is_null() {
            FREE_WHEELING.store(*g.ports[8] as i32, std::sync::atomic::Ordering::SeqCst);
        }
        let frames = n as usize;
        for ch in 0..2 {
            // (a mono description connects only the left pair)
            if g.ports[ch].is_null() || g.ports[ch + 2].is_null() {
                continue;
            }
            let src = std::slice::from_raw_parts(g.ports[ch], frames);
            let dst = std::slice::from_raw_parts_mut(g.ports[ch + 2], frames);
            for (d, s) in dst.iter_mut().zip(src) {
                *d = s * k;
            }
        }
        if !g.ports[9].is_null() {
            let side = std::slice::from_raw_parts(g.ports[9], frames);
            let dst = std::slice::from_raw_parts_mut(g.ports[2], frames);
            for (d, s) in dst.iter_mut().zip(side) {
                *d += s;
            }
        }
        for port in [10, 11] {
            if !g.ports[port].is_null() {
                std::slice::from_raw_parts_mut(g.ports[port], frames).fill(0.77);
            }
        }
    }
}

unsafe extern "C" fn cleanup(h: *mut c_void) {
    unsafe { drop(Box::from_raw(h as *mut Gain)) };
}

unsafe extern "C" fn extension_data(_uri: *const c_char) -> *const c_void {
    std::ptr::null()
}

static DESCRIPTOR: Descriptor = Descriptor {
    uri: c"urn:filmcraft:test-gain".as_ptr(),
    instantiate,
    connect_port,
    activate: nothing,
    run,
    deactivate: nothing,
    cleanup,
    extension_data,
};

pub fn descriptor(index: u32) -> *const c_void {
    if index == 0 { &DESCRIPTOR as *const Descriptor as *const c_void } else { std::ptr::null() }
}

// The X11 UI: it draws nothing. The host's tests drive it through values it is told: a gain of
// 11.5 makes it move the knob (to -6 then -3 dB), 10.5 makes its idle call send -9 dB and a trim
// of -12 dB, -23.5 makes its idle call report the window closed. Told a trim of -5.5 (a
// patch:Set), it sends -1 dB. A gain of 7.25 it writes straight back.

type WriteFunction = unsafe extern "C" fn(*mut c_void, u32, u32, u32, *const c_void);

#[repr(C)]
struct UiDescriptor {
    uri: *const c_char,
    instantiate: unsafe extern "C" fn(
        *const UiDescriptor,
        *const c_char,
        *const c_char,
        WriteFunction,
        *mut c_void,
        *mut *mut c_void,
        *const *const Feature,
    ) -> *mut c_void,
    cleanup: unsafe extern "C" fn(*mut c_void),
    port_event: unsafe extern "C" fn(*mut c_void, u32, u32, u32, *const c_void),
    extension_data: unsafe extern "C" fn(*const c_char) -> *const c_void,
}
// SAFETY: only static data.
unsafe impl Sync for UiDescriptor {}

struct Ui {
    write: WriteFunction,
    controller: *mut c_void,
    /// patch:Set, patch:property, patch:value, atom:Float, atom:Object, atom:URID,
    /// atom:eventTransfer and the trim.
    urids: [u32; 8],
    armed: bool,
    closed: bool,
}

impl Ui {
    unsafe fn gain(&self, value: f32) {
        unsafe { (self.write)(self.controller, 4, 4, 0, (&value as *const f32).cast()) };
    }
    unsafe fn trim(&self, value: f32) {
        let [set, property, patch_value, float, object, urid, transfer, trim] = self.urids;
        // an object: id, type, then (key, context, size, type, value, padding) per property
        let msg: [u32; 16] = [56, object, 0, set, property, 0, 4, urid, trim, 0, patch_value, 0, 4, float, value.to_bits(), 0];
        unsafe { (self.write)(self.controller, 5, 64, transfer, msg.as_ptr().cast()) };
    }
}

unsafe extern "C" fn ui_instantiate(
    _d: *const UiDescriptor,
    _plugin: *const c_char,
    _path: *const c_char,
    write: WriteFunction,
    controller: *mut c_void,
    _widget: *mut *mut c_void,
    features: *const *const Feature,
) -> *mut c_void {
    let (mut map, mut parent) = (None, 0usize);
    let mut at = features;
    unsafe {
        while !(*at).is_null() {
            let f = &**at;
            if CStr::from_ptr(f.uri) == c"http://lv2plug.in/ns/ext/urid#map" {
                map = Some(&*(f.data as *const UridMap));
            } else if CStr::from_ptr(f.uri) == c"http://lv2plug.in/ns/extensions/ui#parent" {
                parent = f.data as usize;
            }
            at = at.add(1);
        }
        let (Some(map), true) = (map, parent != 0) else { return std::ptr::null_mut() };
        let m = |u: &CStr| (map.map)(map.handle, u.as_ptr());
        let urids = [
            m(c"http://lv2plug.in/ns/ext/patch#Set"),
            m(c"http://lv2plug.in/ns/ext/patch#property"),
            m(c"http://lv2plug.in/ns/ext/patch#value"),
            m(c"http://lv2plug.in/ns/ext/atom#Float"),
            m(c"http://lv2plug.in/ns/ext/atom#Object"),
            m(c"http://lv2plug.in/ns/ext/atom#URID"),
            m(c"http://lv2plug.in/ns/ext/atom#eventTransfer"),
            m(c"urn:filmcraft:test-gain:trim"),
        ];
        Box::into_raw(Box::new(Ui { write, controller, urids, armed: false, closed: false })) as *mut c_void
    }
}

unsafe extern "C" fn ui_cleanup(h: *mut c_void) {
    unsafe { drop(Box::from_raw(h as *mut Ui)) };
}

unsafe extern "C" fn ui_port_event(h: *mut c_void, port: u32, size: u32, protocol: u32, buffer: *const c_void) {
    let ui = unsafe { &mut *(h as *mut Ui) };
    let bytes = buffer as *const u8;
    if protocol == 0 && port == 4 {
        let v = unsafe { (bytes as *const f32).read_unaligned() };
        if v == 7.25 {
            // as a widget's change callback does
            unsafe { ui.gain(v) };
        } else if v == 11.5 {
            unsafe {
                ui.gain(-6.0);
                ui.gain(-3.0);
            }
        } else if v == 10.5 {
            ui.armed = true;
        } else if v == -23.5 {
            ui.closed = true;
        }
    } else if protocol == ui.urids[6] && size >= 64 && u32_at(bytes, 12) == ui.urids[0] && u32_at(bytes, 32) == ui.urids[7] {
        if f32::from_bits(u32_at(bytes, 56)) == -5.5 {
            unsafe { ui.gain(-1.0) };
        }
    }
}

#[repr(C)]
struct IdleInterface {
    idle: unsafe extern "C" fn(*mut c_void) -> i32,
}

unsafe extern "C" fn ui_idle(h: *mut c_void) -> i32 {
    let ui = unsafe { &mut *(h as *mut Ui) };
    if std::mem::take(&mut ui.armed) {
        unsafe {
            ui.gain(-9.0);
            ui.trim(-12.0);
        }
    }
    i32::from(ui.closed)
}

static IDLE: IdleInterface = IdleInterface { idle: ui_idle };

unsafe extern "C" fn ui_extension_data(uri: *const c_char) -> *const c_void {
    if unsafe { CStr::from_ptr(uri) } == c"http://lv2plug.in/ns/extensions/ui#idleInterface" {
        &IDLE as *const IdleInterface as *const c_void
    } else {
        std::ptr::null()
    }
}

static UI_DESCRIPTOR: UiDescriptor = UiDescriptor {
    uri: c"urn:filmcraft:test-gain#ui".as_ptr(),
    instantiate: ui_instantiate,
    cleanup: ui_cleanup,
    port_event: ui_port_event,
    extension_data: ui_extension_data,
};

pub fn ui_descriptor(index: u32) -> *const c_void {
    match index {
        0 => &UI_DESCRIPTOR as *const UiDescriptor as *const c_void,
        1 => &INSTANCE_UI_DESCRIPTOR as *const UiDescriptor as *const c_void,
        _ => std::ptr::null(),
    }
}

// The `instance-access` UI: it edits the instance it is handed. Told a gain of 10.5 it sets the
// instance's trim to -12 dB itself, telling the host nothing; once the instance's trim is
// -5.5 dB (the host's value reached it) it writes a gain of -1 dB.

struct InstanceUi {
    write: WriteFunction,
    controller: *mut c_void,
    instance: *mut Gain,
    reported: bool,
}

unsafe extern "C" fn instance_ui_instantiate(
    _d: *const UiDescriptor,
    _plugin: *const c_char,
    _path: *const c_char,
    write: WriteFunction,
    controller: *mut c_void,
    _widget: *mut *mut c_void,
    features: *const *const Feature,
) -> *mut c_void {
    let mut instance = std::ptr::null_mut::<Gain>();
    let mut at = features;
    unsafe {
        while !(*at).is_null() {
            let f = &**at;
            if CStr::from_ptr(f.uri) == c"http://lv2plug.in/ns/ext/instance-access" {
                instance = f.data.cast();
            }
            at = at.add(1);
        }
    }
    if instance.is_null() {
        return std::ptr::null_mut();
    }
    Box::into_raw(Box::new(InstanceUi { write, controller, instance, reported: false })) as *mut c_void
}

unsafe extern "C" fn instance_ui_cleanup(h: *mut c_void) {
    unsafe { drop(Box::from_raw(h as *mut InstanceUi)) };
}

unsafe extern "C" fn instance_ui_port_event(h: *mut c_void, port: u32, _size: u32, protocol: u32, buffer: *const c_void) {
    let ui = unsafe { &mut *(h as *mut InstanceUi) };
    if protocol == 0 && port == 4 && unsafe { (buffer as *const f32).read_unaligned() } == 10.5 {
        let g = unsafe { &mut *ui.instance };
        g.trim_db = -12.0;
        g.announce = true;
    }
}

unsafe extern "C" fn instance_ui_idle(h: *mut c_void) -> i32 {
    let ui = unsafe { &mut *(h as *mut InstanceUi) };
    if !ui.reported && unsafe { (*ui.instance).trim_db } == -5.5 {
        ui.reported = true;
        let gain = -1.0f32;
        unsafe { (ui.write)(ui.controller, 4, 4, 0, (&gain as *const f32).cast()) };
    }
    0
}

static INSTANCE_IDLE: IdleInterface = IdleInterface { idle: instance_ui_idle };

unsafe extern "C" fn instance_ui_extension_data(uri: *const c_char) -> *const c_void {
    if unsafe { CStr::from_ptr(uri) } == c"http://lv2plug.in/ns/extensions/ui#idleInterface" {
        &INSTANCE_IDLE as *const IdleInterface as *const c_void
    } else {
        std::ptr::null()
    }
}

static INSTANCE_UI_DESCRIPTOR: UiDescriptor = UiDescriptor {
    uri: c"urn:filmcraft:test-gain#instance-ui".as_ptr(),
    instantiate: instance_ui_instantiate,
    cleanup: instance_ui_cleanup,
    port_event: instance_ui_port_event,
    extension_data: instance_ui_extension_data,
};
