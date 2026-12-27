//! The X11 top-level window a plug-in editor is embedded in, through `libX11.so.6` loaded at run
//! time (no build dependency). Each window has its own display connection and is used by one
//! thread, its format's UI thread. It is a child of `clap` so that it shares that FFI module's
//! `unsafe` opt-in; the VST3 and LV2 editors use it too.

use std::ffi::{CString, c_char, c_int, c_long, c_uint, c_ulong, c_void};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

type Display = c_void;
type ErrorHandler = unsafe extern "C" fn(*mut Display, *mut c_void) -> c_int;

const KEY_PRESS: c_int = 2;
const KEY_RELEASE: c_int = 3;
const FOCUS_IN: c_int = 9;
const FOCUS_OUT: c_int = 10;
const CREATE_NOTIFY: c_int = 16;
const REPARENT_NOTIFY: c_int = 21;
const PROPERTY_NOTIFY: c_int = 28;
const CLIENT_MESSAGE: c_int = 33;
const KEY_MASK: c_long = 1 | (1 << 1);
const SUBSTRUCTURE_NOTIFY_MASK: c_long = 1 << 19;
const FOCUS_CHANGE_MASK: c_long = 1 << 21;
const PROPERTY_CHANGE_MASK: c_long = 1 << 22;
const DESTROY_NOTIFY: c_int = 17;
const STRUCTURE_NOTIFY_MASK: c_long = 1 << 17;
const PROP_MODE_REPLACE: c_int = 0;

/// `XEvent`: a union as large as 24 longs, starting with its type.
#[repr(C)]
union Event {
    kind: c_int,
    client: ClientMessage,
    destroy: DestroyEvent,
    key: KeyEvent,
    create: CreateEvent,
    reparent: ReparentEvent,
    property: PropertyEvent,
    pad: [c_long; 24],
}

/// `XKeyEvent`.
#[derive(Clone, Copy)]
#[repr(C)]
struct KeyEvent {
    kind: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: *mut Display,
    window: c_ulong,
    root: c_ulong,
    subwindow: c_ulong,
    time: c_ulong,
    position: [c_int; 4],
    state: c_uint,
    keycode: c_uint,
    same_screen: c_int,
}

/// The start of `XCreateWindowEvent`.
#[derive(Clone, Copy)]
#[repr(C)]
struct CreateEvent {
    kind: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: *mut Display,
    parent: c_ulong,
    window: c_ulong,
}

/// The start of `XReparentEvent`.
#[derive(Clone, Copy)]
#[repr(C)]
struct ReparentEvent {
    kind: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: *mut Display,
    event: c_ulong,
    window: c_ulong,
    parent: c_ulong,
}

/// The start of `XPropertyEvent`.
#[derive(Clone, Copy)]
#[repr(C)]
struct PropertyEvent {
    kind: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: *mut Display,
    window: c_ulong,
    atom: c_ulong,
}

/// The XEmbed messages the embedder sends, and the one flag of `_XEMBED_INFO`.
const XEMBED_EMBEDDED_NOTIFY: c_long = 0;
const XEMBED_WINDOW_ACTIVATE: c_long = 1;
const XEMBED_WINDOW_DEACTIVATE: c_long = 2;
const XEMBED_REQUEST_FOCUS: c_long = 3;
const XEMBED_FOCUS_IN: c_long = 4;
const XEMBED_FOCUS_OUT: c_long = 5;
const XEMBED_MAPPED: c_ulong = 1;

/// A key pressed or released in the window.
pub(crate) struct Key {
    pub(crate) down: bool,
    pub(crate) keysym: c_ulong,
    /// The character typed, 0 for none.
    pub(crate) character: u16,
    /// The X modifier state.
    pub(crate) state: c_uint,
}

/// `XSizeHints`, for the flags of a minimum and a maximum size.
#[derive(Default)]
#[repr(C)]
struct SizeHints {
    flags: c_long,
    /// x, y, width, height (obsolete).
    geometry: [c_int; 4],
    min: [c_int; 2],
    max: [c_int; 2],
    /// Increments, aspect ratios, base size and gravity.
    rest: [c_int; 9],
}

const P_MIN_MAX_SIZE: c_long = (1 << 4) | (1 << 5);

#[derive(Clone, Copy)]
#[repr(C)]
struct ClientMessage {
    kind: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: *mut Display,
    window: c_ulong,
    message_type: c_ulong,
    format: c_int,
    data: [c_long; 5],
}

#[derive(Clone, Copy)]
#[repr(C)]
struct DestroyEvent {
    kind: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: *mut Display,
    event: c_ulong,
    window: c_ulong,
}

struct Xlib {
    open_display: unsafe extern "C" fn(*const c_char) -> *mut Display,
    close_display: unsafe extern "C" fn(*mut Display) -> c_int,
    default_root_window: unsafe extern "C" fn(*mut Display) -> c_ulong,
    create_simple_window: unsafe extern "C" fn(*mut Display, c_ulong, c_int, c_int, c_uint, c_uint, c_uint, c_ulong, c_ulong) -> c_ulong,
    destroy_window: unsafe extern "C" fn(*mut Display, c_ulong) -> c_int,
    map_raised: unsafe extern "C" fn(*mut Display, c_ulong) -> c_int,
    resize_window: unsafe extern "C" fn(*mut Display, c_ulong, c_uint, c_uint) -> c_int,
    store_name: unsafe extern "C" fn(*mut Display, c_ulong, *const c_char) -> c_int,
    intern_atom: unsafe extern "C" fn(*mut Display, *const c_char, c_int) -> c_ulong,
    change_property: unsafe extern "C" fn(*mut Display, c_ulong, c_ulong, c_ulong, c_int, c_int, *const u8, c_int) -> c_int,
    set_wm_protocols: unsafe extern "C" fn(*mut Display, c_ulong, *mut c_ulong, c_int) -> c_int,
    select_input: unsafe extern "C" fn(*mut Display, c_ulong, c_long) -> c_int,
    get_geometry:
        unsafe extern "C" fn(*mut Display, c_ulong, *mut c_ulong, *mut c_int, *mut c_int, *mut c_uint, *mut c_uint, *mut c_uint, *mut c_uint) -> c_int,
    pending: unsafe extern "C" fn(*mut Display) -> c_int,
    next_event: unsafe extern "C" fn(*mut Display, *mut Event) -> c_int,
    flush: unsafe extern "C" fn(*mut Display) -> c_int,
    sync: unsafe extern "C" fn(*mut Display, c_int) -> c_int,
    set_normal_hints: unsafe extern "C" fn(*mut Display, c_ulong, *mut SizeHints),
    unmap_window: unsafe extern "C" fn(*mut Display, c_ulong) -> c_int,
    get_window_property: unsafe extern "C" fn(
        *mut Display,
        c_ulong,
        c_ulong,
        c_long,
        c_long,
        c_int,
        c_ulong,
        *mut c_ulong,
        *mut c_int,
        *mut c_ulong,
        *mut c_ulong,
        *mut *mut u8,
    ) -> c_int,
    free: unsafe extern "C" fn(*mut c_void) -> c_int,
    send_event: unsafe extern "C" fn(*mut Display, c_ulong, c_int, c_long, *mut Event) -> c_int,
    lookup_string: unsafe extern "C" fn(*mut KeyEvent, *mut u8, c_int, *mut c_ulong, *mut c_void) -> c_int,
    set_error_handler: unsafe extern "C" fn(Option<ErrorHandler>) -> Option<ErrorHandler>,
    _lib: libloading::Library,
}

fn xlib() -> Option<&'static Xlib> {
    static X: OnceLock<Option<Xlib>> = OnceLock::new();
    X.get_or_init(load).as_ref()
}

fn load() -> Option<Xlib> {
    // SAFETY: the system's Xlib, whose initialisers are safe to run.
    let lib = unsafe { libloading::Library::new("libX11.so.6") }.ok()?;
    macro_rules! symbol {
        ($name:literal) => {
            // SAFETY: the Xlib function of this name, with the signature its field declares.
            *unsafe { lib.get($name) }.ok()?
        };
    }
    Some(Xlib {
        open_display: symbol!(b"XOpenDisplay\0"),
        close_display: symbol!(b"XCloseDisplay\0"),
        default_root_window: symbol!(b"XDefaultRootWindow\0"),
        create_simple_window: symbol!(b"XCreateSimpleWindow\0"),
        destroy_window: symbol!(b"XDestroyWindow\0"),
        map_raised: symbol!(b"XMapRaised\0"),
        resize_window: symbol!(b"XResizeWindow\0"),
        store_name: symbol!(b"XStoreName\0"),
        intern_atom: symbol!(b"XInternAtom\0"),
        change_property: symbol!(b"XChangeProperty\0"),
        set_wm_protocols: symbol!(b"XSetWMProtocols\0"),
        select_input: symbol!(b"XSelectInput\0"),
        get_geometry: symbol!(b"XGetGeometry\0"),
        pending: symbol!(b"XPending\0"),
        next_event: symbol!(b"XNextEvent\0"),
        flush: symbol!(b"XFlush\0"),
        sync: symbol!(b"XSync\0"),
        set_normal_hints: symbol!(b"XSetWMNormalHints\0"),
        unmap_window: symbol!(b"XUnmapWindow\0"),
        get_window_property: symbol!(b"XGetWindowProperty\0"),
        free: symbol!(b"XFree\0"),
        send_event: symbol!(b"XSendEvent\0"),
        lookup_string: symbol!(b"XLookupString\0"),
        set_error_handler: symbol!(b"XSetErrorHandler\0"),
        _lib: lib,
    })
}

/// The display connections of our windows, and the error handler that was set before ours.
static OURS: Mutex<Vec<usize>> = Mutex::new(Vec::new());
static PREVIOUS: OnceLock<Option<ErrorHandler>> = OnceLock::new();

/// Xlib's handler exits the process: an error on one of our connections (a plug-in destroyed a
/// window under us) is only logged, and any other goes to the handler there was before.
unsafe extern "C" fn on_error(display: *mut Display, event: *mut c_void) -> c_int {
    let ours = OURS.lock().unwrap_or_else(|e| e.into_inner()).contains(&(display as usize));
    if ours {
        log::warn!("plug-in editor window: an X11 request failed");
        return 0;
    }
    match PREVIOUS.get().copied().flatten() {
        // SAFETY: the handler Xlib itself would have called with these arguments.
        Some(previous) => unsafe { previous(display, event) },
        None => 0,
    }
}

/// Whether editor windows are shown (tests keep theirs off the screen).
static SHOWN: AtomicBool = AtomicBool::new(true);

pub(crate) fn set_shown(shown: bool) {
    SHOWN.store(shown, Ordering::Relaxed);
}

/// Whether an X11 display can be opened.
pub(crate) fn available() -> bool {
    static A: OnceLock<bool> = OnceLock::new();
    *A.get_or_init(|| {
        if std::env::var_os("DISPLAY").is_none_or(|d| d.is_empty()) {
            return false;
        }
        let Some(x) = xlib() else { return false };
        // SAFETY: a null name is the DISPLAY variable's; a returned display is closed once.
        let display = unsafe { (x.open_display)(std::ptr::null()) };
        if display.is_null() {
            return false;
        }
        // SAFETY: as above.
        unsafe { (x.close_display)(display) };
        true
    })
}

/// A top-level window on its own display connection.
pub(crate) struct Window {
    x: &'static Xlib,
    display: *mut Display,
    window: c_ulong,
    protocols: c_ulong,
    delete: c_ulong,
    gone: bool,
    /// The user cannot resize it (its plug-in asked so).
    fixed: bool,
    /// `_XEMBED` and `_XEMBED_INFO`.
    xembed: c_ulong,
    xembed_info: c_ulong,
    /// Child windows, and for each one told it is embedded its last `_XEMBED_INFO` flags.
    children: Vec<(c_ulong, Option<c_ulong>)>,
}

impl Window {
    pub(crate) fn create(title: &str, width: u32, height: u32) -> Result<Window, String> {
        let x = xlib().ok_or("libX11 is not available")?;
        // SAFETY: a null name is the DISPLAY variable's.
        let display = unsafe { (x.open_display)(std::ptr::null()) };
        if display.is_null() {
            return Err("no X11 display".into());
        }
        OURS.lock().unwrap_or_else(|e| e.into_inner()).push(display as usize);
        // SAFETY: installs a handler of the right signature; the previous one is kept to chain to.
        PREVIOUS.get_or_init(|| unsafe { (x.set_error_handler)(Some(on_error)) });
        let (w, h) = (width.clamp(1, 16_384), height.clamp(1, 16_384));
        // SAFETY: an open display and its root window.
        let window = unsafe { (x.create_simple_window)(display, (x.default_root_window)(display), 0, 0, w, h, 0, 0, 0) };
        let title = CString::new(title.replace('\0', " ")).unwrap_or_default();
        let atom = |name: &std::ffi::CStr| {
            // SAFETY: an open display and a NUL-terminated name.
            unsafe { (x.intern_atom)(display, name.as_ptr(), 0) }
        };
        let (protocols, delete, net_name, utf8) = (atom(c"WM_PROTOCOLS"), atom(c"WM_DELETE_WINDOW"), atom(c"_NET_WM_NAME"), atom(c"UTF8_STRING"));
        // SAFETY: as above.
        unsafe { (x.store_name)(display, window, title.as_ptr()) };
        let bytes = title.as_bytes();
        // SAFETY: as above.
        unsafe { (x.change_property)(display, window, net_name, utf8, 8, PROP_MODE_REPLACE, bytes.as_ptr(), bytes.len() as c_int) };
        let (xembed, xembed_info) = (atom(c"_XEMBED"), atom(c"_XEMBED_INFO"));
        let mut wanted = [delete];
        // SAFETY: as above; one atom.
        unsafe { (x.set_wm_protocols)(display, window, wanted.as_mut_ptr(), 1) };
        // SAFETY: as above.
        unsafe { (x.select_input)(display, window, STRUCTURE_NOTIFY_MASK | SUBSTRUCTURE_NOTIFY_MASK | FOCUS_CHANGE_MASK | KEY_MASK) };
        if SHOWN.load(Ordering::Relaxed) {
            // SAFETY: as above.
            unsafe { (x.map_raised)(display, window) };
        }
        // SAFETY: as above. Synced, so that a plug-in's own connection finds the window.
        unsafe { (x.sync)(display, 0) };
        Ok(Window { x, display, window, protocols, delete, gone: false, fixed: false, xembed, xembed_info, children: Vec::new() })
    }

    /// The window's id: the parent a plug-in embeds its editor in.
    pub(crate) fn id(&self) -> c_ulong {
        self.window
    }

    /// Holds the window at `width` × `height`, and at what later resizes give it.
    pub(crate) fn fix_size(&mut self, width: u32, height: u32) {
        self.fixed = true;
        self.resize(width, height);
    }

    pub(crate) fn resize(&mut self, width: u32, height: u32) {
        if self.fixed {
            let size = [width.clamp(1, 16_384) as c_int, height.clamp(1, 16_384) as c_int];
            let mut hints = SizeHints { flags: P_MIN_MAX_SIZE, min: size, max: size, ..SizeHints::default() };
            // SAFETY: our open display and window; `hints` is laid out as `XSizeHints`.
            unsafe { (self.x.set_normal_hints)(self.display, self.window, &mut hints) };
        }
        // SAFETY: our open display and window.
        unsafe {
            (self.x.resize_window)(self.display, self.window, width.clamp(1, 16_384), height.clamp(1, 16_384));
            (self.x.flush)(self.display);
        }
    }

    /// The size of another window: a plug-in's editor that did not ask for one.
    pub(crate) fn size_of(&self, window: c_ulong) -> Option<(u32, u32)> {
        let (mut root, mut x, mut y, mut width, mut height, mut border, mut depth) = (0, 0, 0, 0, 0, 0, 0);
        // SAFETY: our open display; every out-pointer is writable. A window that does not exist is
        // an X error, which our handler logs, and a zero status.
        let ok = unsafe { (self.x.get_geometry)(self.display, window, &mut root, &mut x, &mut y, &mut width, &mut height, &mut border, &mut depth) };
        (ok != 0 && width > 0 && height > 0).then_some((width, height))
    }

    pub(crate) fn raise(&mut self) {
        if !SHOWN.load(Ordering::Relaxed) {
            return;
        }
        // SAFETY: our open display and window.
        unsafe {
            (self.x.map_raised)(self.display, self.window);
            (self.x.flush)(self.display);
        }
    }

    /// The flags of `child`'s `_XEMBED_INFO`, when it is an XEmbed client.
    fn embed_flags(&self, child: c_ulong) -> Option<c_ulong> {
        let (mut kind, mut format, mut items, mut after, mut data) = (0, 0, 0, 0, std::ptr::null_mut::<u8>());
        // SAFETY: our open display; every out-pointer is writable. A window that is gone is an X
        // error, which our handler logs, and a non-zero status.
        let status = unsafe {
            (self.x.get_window_property)(self.display, child, self.xembed_info, 0, 2, 0, 0, &mut kind, &mut format, &mut items, &mut after, &mut data)
        };
        if status != 0 || data.is_null() {
            return None;
        }
        // SAFETY: a format-32 property is returned as `items` longs.
        let flags = (format == 32 && items >= 2).then(|| unsafe { *data.cast::<c_ulong>().add(1) });
        // SAFETY: Xlib's allocation, freed once.
        unsafe { (self.x.free)(data.cast()) };
        flags
    }

    fn send(&self, to: c_ulong, mut event: Event) {
        // SAFETY: our open display; `event` is a whole `XEvent`.
        unsafe { (self.x.send_event)(self.display, to, 0, 0, &mut event) };
    }

    fn tell_child(&self, child: c_ulong, message: c_long, data1: c_long) {
        let mut event = Event { pad: [0; 24] };
        event.client = ClientMessage {
            kind: CLIENT_MESSAGE,
            serial: 0,
            send_event: 1,
            display: self.display,
            window: child,
            message_type: self.xembed,
            format: 32,
            data: [0, message, 0, data1, 0],
        };
        self.send(child, event);
    }

    /// Follows the XEmbed protocol for `child`: tells it once that it is embedded, and maps it as
    /// its `_XEMBED_INFO` says. A child without one maps itself.
    fn embed(&mut self, child: c_ulong) {
        let Some(flags) = self.embed_flags(child) else { return };
        let Some(entry) = self.children.iter_mut().find(|c| c.0 == child) else { return };
        let before = entry.1.replace(flags);
        if before.is_none() {
            self.tell_child(child, XEMBED_EMBEDDED_NOTIFY, self.window as c_long);
            self.tell_child(child, XEMBED_WINDOW_ACTIVATE, 0);
        }
        // SAFETY: our open display; a child that is gone is a logged X error.
        unsafe {
            if flags & XEMBED_MAPPED != 0 {
                (self.x.map_raised)(self.display, child);
            // one that never asked to be mapped maps itself: only a withdrawn request unmaps
            } else if before.is_some_and(|b| b & XEMBED_MAPPED != 0) {
                (self.x.unmap_window)(self.display, child);
            }
        }
    }

    fn adopt(&mut self, child: c_ulong) {
        if self.children.iter().any(|c| c.0 == child) || self.children.len() >= 64 {
            return;
        }
        self.children.push((child, None));
        // SAFETY: our open display; asks for the child's property changes.
        unsafe { (self.x.select_input)(self.display, child, PROPERTY_CHANGE_MASK) };
        self.embed(child);
    }

    fn tell_embedded(&self, message: c_long) {
        for &(child, embedded) in &self.children {
            if embedded.is_some() {
                self.tell_child(child, message, 0);
            }
        }
    }

    /// Passes a key on to the XEmbed children, as the embedder holds the X focus.
    fn forward(&self, mut key: KeyEvent) {
        for &(child, embedded) in &self.children {
            if embedded.is_some() {
                key.window = child;
                let mut event = Event { pad: [0; 24] };
                event.key = key;
                self.send(child, event);
            }
        }
    }

    /// Reads the window's events; false once the user asked to close it (or it was destroyed).
    pub(crate) fn pump(&mut self) -> bool {
        self.pump_keys(&mut |_| false)
    }

    /// [`Self::pump`], offering each key to `taken` first: one it does not take goes on to an
    /// XEmbed child.
    pub(crate) fn pump_keys(&mut self, taken: &mut dyn FnMut(&Key) -> bool) -> bool {
        // SAFETY: our open display.
        while !self.gone && unsafe { (self.x.pending)(self.display) } > 0 {
            let mut event = Event { pad: [0; 24] };
            // SAFETY: an event is waiting; `event` is as large as `XEvent`.
            unsafe { (self.x.next_event)(self.display, &mut event) };
            // SAFETY: every event starts with its type.
            match unsafe { event.kind } {
                CLIENT_MESSAGE => {
                    // SAFETY: the type says which member it is.
                    let m = unsafe { event.client };
                    self.gone |= m.message_type == self.protocols && m.data[0] as c_ulong == self.delete;
                    if m.message_type == self.xembed && m.data[1] == XEMBED_REQUEST_FOCUS {
                        self.tell_embedded(XEMBED_FOCUS_IN);
                    }
                }
                DESTROY_NOTIFY => {
                    // SAFETY: as above.
                    let destroyed = unsafe { event.destroy };
                    self.gone |= destroyed.window == self.window;
                    self.children.retain(|c| c.0 != destroyed.window);
                }
                CREATE_NOTIFY => {
                    // SAFETY: as above.
                    let created = unsafe { event.create };
                    if created.parent == self.window {
                        self.adopt(created.window);
                    }
                }
                REPARENT_NOTIFY => {
                    // SAFETY: as above.
                    let moved = unsafe { event.reparent };
                    if moved.parent == self.window {
                        self.adopt(moved.window);
                    } else {
                        self.children.retain(|c| c.0 != moved.window);
                    }
                }
                PROPERTY_NOTIFY => {
                    // SAFETY: as above.
                    let changed = unsafe { event.property };
                    if changed.atom == self.xembed_info {
                        self.embed(changed.window);
                    }
                }
                FOCUS_IN => {
                    self.tell_embedded(XEMBED_WINDOW_ACTIVATE);
                    self.tell_embedded(XEMBED_FOCUS_IN);
                }
                FOCUS_OUT => {
                    self.tell_embedded(XEMBED_FOCUS_OUT);
                    self.tell_embedded(XEMBED_WINDOW_DEACTIVATE);
                }
                kind @ (KEY_PRESS | KEY_RELEASE) => {
                    // SAFETY: as above.
                    let mut raw = unsafe { event.key };
                    let (mut text, mut keysym) = ([0u8; 8], 0);
                    // SAFETY: a key event of this display; the buffer has the length passed.
                    let n = unsafe { (self.x.lookup_string)(&mut raw, text.as_mut_ptr(), text.len() as c_int, &mut keysym, std::ptr::null_mut()) };
                    // one Latin-1 byte is its own code point; control characters are no text
                    let character = if n == 1 && !text[0].is_ascii_control() { u16::from(text[0]) } else { 0 };
                    if !taken(&Key { down: kind == KEY_PRESS, keysym, character, state: raw.state }) {
                        self.forward(raw);
                    }
                }
                _ => {}
            }
        }
        // SAFETY: our open display.
        unsafe { (self.x.flush)(self.display) };
        !self.gone
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: our open display and window, closed once. Synced first, so that an error of the
        // destroy (already destroyed) is read while the display is still listed as ours.
        unsafe {
            (self.x.destroy_window)(self.display, self.window);
            (self.x.sync)(self.display, 0);
            (self.x.close_display)(self.display);
        }
        let mut ours = OURS.lock().unwrap_or_else(|e| e.into_inner());
        ours.retain(|d| *d != self.display as usize);
    }
}

/// A descriptor with something to do.
pub(crate) struct Ready {
    pub(crate) fd: c_int,
    pub(crate) readable: bool,
    pub(crate) writable: bool,
    pub(crate) failed: bool,
}

/// Which of the descriptors an editor registered (`fd`, wants to read, wants to write) are ready
/// now; nothing is waited for.
pub(crate) fn ready(fds: &[(c_int, bool, bool)]) -> Vec<Ready> {
    const IN: i16 = 0x1;
    const OUT: i16 = 0x4;
    const ERR: i16 = 0x8 | 0x10;
    #[repr(C)]
    struct PollFd {
        fd: c_int,
        events: i16,
        revents: i16,
    }
    unsafe extern "C" {
        fn poll(fds: *mut PollFd, n: c_ulong, timeout: c_int) -> c_int;
    }
    let mut list: Vec<PollFd> =
        fds.iter().map(|&(fd, read, write)| PollFd { fd, events: if read { IN } else { 0 } | if write { OUT } else { 0 }, revents: 0 }).collect();
    // SAFETY: `list` holds `len` entries, and a zero timeout returns at once.
    if list.is_empty() || unsafe { poll(list.as_mut_ptr(), list.len() as c_ulong, 0) } <= 0 {
        return Vec::new();
    }
    list.iter()
        .filter(|p| p.revents != 0)
        .map(|p| Ready { fd: p.fd, readable: p.revents & IN != 0, writable: p.revents & OUT != 0, failed: p.revents & ERR != 0 })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_xembed_child_is_told_it_is_embedded_mapped_and_given_the_keys() {
        if !available() {
            eprintln!("skipped: no X11 display");
            return;
        }
        set_shown(false);
        let mut host = Window::create("host", 100, 100).unwrap();
        // a plug-in's own connection, making a child that waits for the embedder to map it
        let client = Window::create("client", 10, 10).unwrap();
        let x = client.x;
        // SAFETY: the client's open display; the property is two longs.
        let child = unsafe {
            let child = (x.create_simple_window)(client.display, host.id(), 0, 0, 10, 10, 0, 0, 0);
            (x.select_input)(client.display, child, STRUCTURE_NOTIFY_MASK | KEY_MASK);
            let info: [c_ulong; 2] = [0, XEMBED_MAPPED];
            (x.change_property)(client.display, child, client.xembed_info, client.xembed_info, 32, PROP_MODE_REPLACE, info.as_ptr().cast(), 2);
            (x.sync)(client.display, 0);
            child
        };
        let mut press = Event { pad: [0; 24] };
        press.key = KeyEvent {
            kind: KEY_PRESS,
            serial: 0,
            send_event: 1,
            display: client.display,
            window: host.id(),
            root: 0,
            subwindow: 0,
            time: 0,
            position: [0; 4],
            state: 0,
            keycode: 38,
            same_screen: 1,
        };
        let (mut told, mut mapped, mut keyed, mut heard) = (false, false, false, 0);
        for round in 0..200 {
            if round == 10 {
                // SAFETY: the client's open display and a whole event.
                unsafe {
                    (x.send_event)(client.display, host.id(), 0, KEY_MASK, &mut press);
                    (x.sync)(client.display, 0);
                }
            }
            host.pump_keys(&mut |_| {
                heard += 1;
                false
            });
            // SAFETY: the client's open display; `event` is as large as `XEvent`.
            unsafe {
                while (x.pending)(client.display) > 0 {
                    let mut event = Event { pad: [0; 24] };
                    (x.next_event)(client.display, &mut event);
                    match event.kind {
                        CLIENT_MESSAGE => told |= event.client.window == child && event.client.data[1] == XEMBED_EMBEDDED_NOTIFY,
                        19 => mapped = true,
                        KEY_PRESS => keyed |= event.key.window == child,
                        _ => {}
                    }
                }
            }
            if told && mapped && keyed {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(told && mapped, "told {told}, mapped {mapped}");
        assert!(heard > 0 && keyed, "the host hears the key ({heard}) and passes it on ({keyed})");
    }

    #[test]
    fn a_window_reports_the_users_close_and_only_that() {
        if !available() {
            eprintln!("skipped: no X11 display");
            return;
        }
        set_shown(false);
        let mut w = Window::create("FilmCraft test é", 200, 100).unwrap();
        assert!(w.pump(), "open");
        // another connection's window, as a plug-in's editor is, gives its size
        let other = Window::create("child", 321, 123).unwrap();
        assert_eq!(w.size_of(other.id()), Some((321, 123)));
        // what a window manager sends when the close button is pressed
        type Send = unsafe extern "C" fn(*mut Display, c_ulong, c_int, c_long, *mut Event) -> c_int;
        // SAFETY: Xlib's function, with its signature.
        let send: Send = *unsafe { w.x._lib.get(b"XSendEvent\0") }.unwrap();
        let mut event = Event { pad: [0; 24] };
        event.client = ClientMessage {
            kind: CLIENT_MESSAGE,
            serial: 0,
            send_event: 1,
            display: w.display,
            window: w.window,
            message_type: w.protocols,
            format: 32,
            data: [w.delete as c_long, 0, 0, 0, 0],
        };
        // SAFETY: our display and window; the event is a whole `XEvent`.
        unsafe {
            send(w.display, w.window, 0, 0, &mut event);
            (w.x.sync)(w.display, 0);
        }
        assert!(!w.pump(), "closed");
    }
}
