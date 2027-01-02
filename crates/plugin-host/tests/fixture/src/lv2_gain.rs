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

/// Ports 8 to 11 are there only in the descriptions some tests write: 8 `lv2:freeWheeling`, 9 a
/// side-chain input (added to the left output, so that a host feeding it is heard), 10 and 11
/// further outputs (filled with 0.77).
const PORTS: usize = 12;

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
    urids: [u32; 6],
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
        Box::into_raw(Box::new(Gain { ports: [std::ptr::null_mut(); PORTS], trim_db: 0.0, urids })) as *mut c_void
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
