//! A CLAP plug-in's editor (the `clap.gui` extension, embedded in our X11 window). It runs an
//! instance of its own that is never activated: its parameters are read and set through
//! `params.flush` on the main thread, which is where the editor's edits come out (as gesture and
//! value events). The host extensions the editor needs (gui, params, timers, file descriptors)
//! are offered to editor instances only.

use std::ffi::{c_char, c_int, c_void};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use clap_sys::events::{
    CLAP_CORE_EVENT_SPACE_ID, CLAP_EVENT_PARAM_GESTURE_BEGIN, CLAP_EVENT_PARAM_GESTURE_END, CLAP_EVENT_PARAM_VALUE, clap_event_header,
    clap_event_param_gesture, clap_event_param_value, clap_input_events, clap_output_events,
};
use clap_sys::ext::gui::{CLAP_EXT_GUI, CLAP_WINDOW_API_X11, clap_host_gui, clap_plugin_gui, clap_window, clap_window_handle};
use clap_sys::ext::params::{CLAP_EXT_PARAMS, CLAP_PARAM_RESCAN_VALUES, clap_host_params, clap_plugin_params};
use clap_sys::ext::posix_fd_support::{
    CLAP_EXT_POSIX_FD_SUPPORT, CLAP_POSIX_FD_ERROR, CLAP_POSIX_FD_READ, CLAP_POSIX_FD_WRITE, clap_host_posix_fd_support, clap_plugin_posix_fd_support,
};
use clap_sys::ext::timer_support::{CLAP_EXT_TIMER_SUPPORT, clap_host_timer_support, clap_plugin_timer_support};
use clap_sys::host::clap_host;
use clap_sys::plugin::clap_plugin;
use filmcraft_project::plugin::PluginDescriptor;
use filmcraft_render::plugins::{EditorEvents, EditorWindow};

use super::{Events, Host, MainThread, Plugin, events_get, events_size, load, main_thread, new_host, on_main, push_param, x11};
use crate::editor::{Hosted, Post};

/// The most timers or file descriptors one plug-in may register.
const MAX_REGISTERED: usize = 64;

struct Timer {
    id: u32,
    period: Duration,
    next: Instant,
}

/// What the plug-in asked of an editor instance's host, from whatever thread.
#[derive(Default)]
pub(super) struct Shared {
    closed: AtomicBool,
    /// The plug-in asked for its values to be read again.
    rescan: AtomicBool,
    resize: Mutex<Option<(u32, u32)>>,
    timers: Mutex<Vec<Timer>>,
    fds: Mutex<Vec<(c_int, u32)>>,
    next_timer: AtomicU32,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The editor state of `host`'s instance, `None` for a processing instance.
///
/// # Safety
/// `host` is null or our own `clap_host`, whose `host_data` is its `Host`.
unsafe fn shared<'a>(host: *const clap_host) -> Option<&'a Shared> {
    // SAFETY: the caller's contract; the `Host` lives as long as its plug-in.
    let h = unsafe { host.as_ref().and_then(|host| host.host_data.cast::<Host>().as_ref()) };
    h.and_then(|h| h.gui.as_deref())
}

/// The host extension `id` for an editor instance (null for a processing one).
///
/// # Safety
/// As [`shared`], with `id` a C string.
pub(super) unsafe fn extension(host: *const clap_host, id: *const c_char) -> *const c_void {
    // SAFETY: the caller's contract.
    if unsafe { shared(host) }.is_none() || id.is_null() {
        return std::ptr::null();
    }
    // SAFETY: a C string (the caller's contract).
    let id = unsafe { std::ffi::CStr::from_ptr(id) };
    if id == CLAP_EXT_GUI {
        (&raw const HOST_GUI).cast()
    } else if id == CLAP_EXT_PARAMS {
        (&raw const HOST_PARAMS).cast()
    } else if id == CLAP_EXT_TIMER_SUPPORT {
        (&raw const HOST_TIMERS).cast()
    } else if id == CLAP_EXT_POSIX_FD_SUPPORT {
        (&raw const HOST_FDS).cast()
    } else {
        std::ptr::null()
    }
}

static HOST_GUI: clap_host_gui = clap_host_gui {
    resize_hints_changed: Some(resize_hints_changed),
    request_resize: Some(request_resize),
    request_show: Some(request_show),
    request_hide: Some(request_show),
    closed: Some(closed),
};
static HOST_PARAMS: clap_host_params = clap_host_params { rescan: Some(rescan), clear: Some(clear), request_flush: Some(request_flush) };
static HOST_TIMERS: clap_host_timer_support = clap_host_timer_support { register_timer: Some(register_timer), unregister_timer: Some(unregister_timer) };
static HOST_FDS: clap_host_posix_fd_support =
    clap_host_posix_fd_support { register_fd: Some(register_fd), modify_fd: Some(modify_fd), unregister_fd: Some(unregister_fd) };

unsafe extern "C" fn resize_hints_changed(_host: *const clap_host) {}
unsafe extern "C" fn request_resize(host: *const clap_host, width: u32, height: u32) -> bool {
    // SAFETY: the host handed to the plug-in.
    let Some(s) = (unsafe { shared(host) }) else { return false };
    *lock(&s.resize) = Some((width, height));
    true
}
/// Showing and hiding are the user's: refused.
unsafe extern "C" fn request_show(_host: *const clap_host) -> bool {
    false
}
unsafe extern "C" fn closed(host: *const clap_host, _was_destroyed: bool) {
    // SAFETY: the host handed to the plug-in.
    if let Some(s) = unsafe { shared(host) } {
        s.closed.store(true, Ordering::Release);
    }
}
unsafe extern "C" fn rescan(host: *const clap_host, flags: u32) {
    // SAFETY: the host handed to the plug-in.
    if let Some(s) = unsafe { shared(host) }
        && flags & CLAP_PARAM_RESCAN_VALUES != 0
    {
        s.rescan.store(true, Ordering::Release);
    }
}
unsafe extern "C" fn clear(_host: *const clap_host, _id: u32, _flags: u32) {}
/// The editor flushes every tick, so there is nothing to note.
unsafe extern "C" fn request_flush(_host: *const clap_host) {}

unsafe extern "C" fn register_timer(host: *const clap_host, period_ms: u32, id: *mut u32) -> bool {
    // SAFETY: the host handed to the plug-in.
    let Some(s) = (unsafe { shared(host) }) else { return false };
    let mut timers = lock(&s.timers);
    if id.is_null() || timers.len() >= MAX_REGISTERED {
        return false;
    }
    let new = s.next_timer.fetch_add(1, Ordering::Relaxed);
    let period = Duration::from_millis(u64::from(period_ms)).max(crate::editor::TICK);
    timers.push(Timer { id: new, period, next: Instant::now() + period });
    // SAFETY: a non-null pointer the plug-in gave for the new id.
    unsafe { id.write(new) };
    true
}
unsafe extern "C" fn unregister_timer(host: *const clap_host, id: u32) -> bool {
    // SAFETY: the host handed to the plug-in.
    let Some(s) = (unsafe { shared(host) }) else { return false };
    let mut timers = lock(&s.timers);
    let before = timers.len();
    timers.retain(|t| t.id != id);
    timers.len() != before
}
unsafe extern "C" fn register_fd(host: *const clap_host, fd: c_int, flags: u32) -> bool {
    // SAFETY: the host handed to the plug-in.
    let Some(s) = (unsafe { shared(host) }) else { return false };
    let mut fds = lock(&s.fds);
    if fd < 0 || fds.len() >= MAX_REGISTERED || fds.iter().any(|f| f.0 == fd) {
        return false;
    }
    fds.push((fd, flags));
    true
}
unsafe extern "C" fn modify_fd(host: *const clap_host, fd: c_int, flags: u32) -> bool {
    // SAFETY: the host handed to the plug-in.
    let Some(s) = (unsafe { shared(host) }) else { return false };
    lock(&s.fds).iter_mut().find(|f| f.0 == fd).map(|f| f.1 = flags).is_some()
}
unsafe extern "C" fn unregister_fd(host: *const clap_host, fd: c_int) -> bool {
    // SAFETY: the host handed to the plug-in.
    let Some(s) = (unsafe { shared(host) }) else { return false };
    let mut fds = lock(&s.fds);
    let before = fds.len();
    fds.retain(|f| f.0 != fd);
    fds.len() != before
}

/// The registered descriptors that are ready, with what is ready on each.
fn ready_flags(fds: &[(c_int, u32)]) -> Vec<(c_int, u32)> {
    let wanted: Vec<(c_int, bool, bool)> = fds.iter().map(|&(fd, f)| (fd, f & CLAP_POSIX_FD_READ != 0, f & CLAP_POSIX_FD_WRITE != 0)).collect();
    x11::ready(&wanted)
        .into_iter()
        .map(|r| {
            let mut flags = 0;
            if r.readable {
                flags |= CLAP_POSIX_FD_READ;
            }
            if r.writable {
                flags |= CLAP_POSIX_FD_WRITE;
            }
            if r.failed {
                flags |= CLAP_POSIX_FD_ERROR;
            }
            (r.fd, flags)
        })
        .collect()
}

/// What a flush put out, by parameter id.
enum Out {
    Begin(u32),
    Value(u32, f64),
    End(u32),
}

/// The most events one flush may put out.
const MAX_OUT: usize = 4096;

unsafe extern "C" fn push_out(list: *const clap_output_events, event: *const clap_event_header) -> bool {
    // SAFETY: our own list, whose `ctx` is the `Vec<Out>` of the running flush, and an event of
    // the size its header says.
    unsafe {
        let Some(out) = (*list).ctx.cast::<Vec<Out>>().as_mut() else { return false };
        let Some(header) = event.as_ref() else { return false };
        if header.space_id != CLAP_CORE_EVENT_SPACE_ID || out.len() >= MAX_OUT {
            return false;
        }
        match header.type_ {
            CLAP_EVENT_PARAM_VALUE if header.size as usize >= size_of::<clap_event_param_value>() => {
                let e = &*event.cast::<clap_event_param_value>();
                out.push(Out::Value(e.param_id, e.value));
            }
            CLAP_EVENT_PARAM_GESTURE_BEGIN | CLAP_EVENT_PARAM_GESTURE_END if header.size as usize >= size_of::<clap_event_param_gesture>() => {
                let id = (*event.cast::<clap_event_param_gesture>()).param_id;
                out.push(if header.type_ == CLAP_EVENT_PARAM_GESTURE_BEGIN { Out::Begin(id) } else { Out::End(id) });
            }
            _ => {}
        }
    }
    true
}

struct Editor {
    plugin: Plugin,
    window: x11::Window,
    /// The extension's struct, once `create` succeeded (so `destroy` is owed).
    created: Option<*const clap_plugin_gui>,
    ids: Vec<u32>,
    /// Values for the next flush.
    values: Box<Events>,
    /// Per parameter, the value last given or heard: a rescan reports what differs.
    known: Vec<Option<f64>>,
    events: Arc<dyn EditorEvents>,
}

impl Editor {
    fn gui(plugin: &Plugin) -> Option<&clap_plugin_gui> {
        let gui = plugin.extension::<clap_plugin_gui>(CLAP_EXT_GUI)?;
        let supported = gui.is_api_supported?;
        // SAFETY: a valid plug-in and its own extension, on the main thread.
        unsafe { supported(plugin.plugin, CLAP_WINDOW_API_X11.as_ptr(), false) }.then_some(gui)
    }

    fn flush(&mut self) {
        let raw: *const clap_plugin = self.plugin.plugin;
        let Some(flush) = self.plugin.extension::<clap_plugin_params>(CLAP_EXT_PARAMS).and_then(|p| p.flush) else { return };
        let ctx: *mut Events = &mut *self.values;
        let input = clap_input_events { ctx: ctx.cast(), size: Some(events_size), get: Some(events_get) };
        let mut out: Vec<Out> = Vec::new();
        let output = clap_output_events { ctx: (&raw mut out).cast(), try_push: Some(push_out) };
        // SAFETY: an initialised, inactive plug-in, so `flush` is a main-thread call, made on it;
        // both lists and what they point at live for the call.
        unsafe { flush(raw, &input, &output) };
        self.values.list.clear();
        let index = |id: u32| self.ids.iter().position(|x| *x == id);
        for e in out {
            match e {
                Out::Begin(id) => index(id).into_iter().for_each(|i| self.events.begin(i)),
                Out::Value(id, v) => {
                    if let Some(i) = index(id) {
                        if let Some(k) = self.known.get_mut(i) {
                            *k = Some(v);
                        }
                        self.events.value(i, v);
                    }
                }
                Out::End(id) => index(id).into_iter().for_each(|i| self.events.end(i)),
            }
        }
    }

    /// Reads every value again after a rescan and tells those that changed.
    fn read_back(&mut self) {
        if !self.plugin.host.gui.as_deref().is_some_and(|s| s.rescan.swap(false, Ordering::AcqRel)) {
            return;
        }
        let raw: *const clap_plugin = self.plugin.plugin;
        let Some(get) = self.plugin.extension::<clap_plugin_params>(CLAP_EXT_PARAMS).and_then(|p| p.get_value) else { return };
        for (index, (&id, known)) in self.ids.iter().zip(&mut self.known).enumerate() {
            let mut value = 0.0;
            // SAFETY: a valid plug-in and its own extension, on the main thread; `value` is writable.
            if unsafe { get(raw, id, &mut value) } && known.is_none_or(|k| k as f32 != value as f32) {
                *known = Some(value);
                self.events.sync(index, value);
            }
        }
    }

    fn serve(&mut self) {
        let raw: *const clap_plugin = self.plugin.plugin;
        let Some(shared) = self.plugin.host.gui.as_deref() else { return };
        let now = Instant::now();
        let due: Vec<u32> = lock(&shared.timers)
            .iter_mut()
            .filter(|t| t.next <= now)
            .map(|t| {
                t.next = now + t.period;
                t.id
            })
            .collect();
        let fds = lock(&shared.fds).clone();
        let size = lock(&shared.resize).take();
        if let Some((w, h)) = size {
            self.window.resize(w, h);
        }
        if let Some(on_timer) = self.plugin.extension::<clap_plugin_timer_support>(CLAP_EXT_TIMER_SUPPORT).and_then(|t| t.on_timer) {
            for id in due {
                // SAFETY: a valid plug-in and its own extension, on the main thread; no lock held.
                unsafe { on_timer(raw, id) };
            }
        }
        if let Some(on_fd) = self.plugin.extension::<clap_plugin_posix_fd_support>(CLAP_EXT_POSIX_FD_SUPPORT).and_then(|f| f.on_fd) {
            for (fd, flags) in ready_flags(&fds) {
                // SAFETY: as above.
                unsafe { on_fd(raw, fd, flags) };
            }
        }
    }
}

impl Hosted for Editor {
    fn tick(&mut self) -> bool {
        if !self.window.pump() {
            return false;
        }
        self.serve();
        self.flush();
        self.read_back();
        !self.plugin.host.gui.as_deref().is_some_and(|s| s.closed.load(Ordering::Acquire))
    }

    fn set_param(&mut self, index: usize, value: f64) {
        if let Some(&id) = self.ids.get(index) {
            push_param(&mut self.values.list, id, value);
            if let Some(k) = self.known.get_mut(index) {
                *k = Some(value);
            }
        }
    }

    fn raise(&mut self) {
        self.window.raise();
    }
}

impl Drop for Editor {
    fn drop(&mut self) {
        // the plug-in's editor goes before the window it is embedded in (fields drop in order)
        // SAFETY: the extension's struct, valid while the plug-in lives.
        let destroy = self.created.and_then(|g| unsafe { (*g).destroy });
        if let Some(destroy) = destroy {
            // SAFETY: a created editor, destroyed once, on the main thread.
            unsafe { destroy(self.plugin.plugin) };
        }
    }
}

/// An editor instance of `d`'s plug-in, on the main thread.
fn instance(main: &'static MainThread, d: &PluginDescriptor) -> Result<Plugin, String> {
    let module = load(Path::new(&d.path))?;
    let id = std::ffi::CString::new(d.uid.clone()).map_err(|_| "bad plug-in id")?;
    let mut host = new_host(main);
    host.gui = Some(Box::default());
    Plugin::create_with(main, &module, &id, host).ok_or_else(|| "the plug-in could not be created".into())
}

/// Whether `d`'s plug-in has an editor that embeds in an X11 window.
pub(crate) fn probe(d: &PluginDescriptor) -> bool {
    let d = d.clone();
    let Some(main) = main_thread(Path::new(&d.path)) else { return false };
    on_main(main, move || instance(main, &d).is_ok_and(|p| Editor::gui(&p).is_some())).unwrap_or(false)
}

fn post_to(main: &'static MainThread) -> Post {
    Box::new(move |job| {
        main.jobs.lock().unwrap_or_else(|e| e.into_inner()).push(job);
        main.wake();
    })
}

pub(crate) fn open(d: &PluginDescriptor, title: &str, values: &[f64], events: Arc<dyn EditorEvents>) -> Result<Box<dyn EditorWindow>, String> {
    let (d, title, values) = (d.clone(), title.to_string(), values.to_vec());
    let main = main_thread(Path::new(&d.path)).ok_or("no thread for the editor")?;
    on_main(main, move || open_here(main, &d, &title, &values, events)).unwrap_or_else(|| Err("opening the editor failed".into()))
}

fn open_here(
    main: &'static MainThread,
    d: &PluginDescriptor,
    title: &str,
    values: &[f64],
    events: Arc<dyn EditorEvents>,
) -> Result<Box<dyn EditorWindow>, String> {
    let plugin = instance(main, d)?;
    let raw = plugin.plugin;
    let ids: Vec<u32> = d.params.iter().map(|p| p.id.parse().unwrap_or(u32::MAX)).collect();
    let mut editor = Editor {
        window: x11::Window::create(title, 640, 480)?,
        created: None,
        values: Box::new(Events { list: Vec::with_capacity(ids.len()) }),
        known: vec![None; ids.len()],
        ids,
        events: Arc::clone(&events),
        plugin,
    };
    let gui = Editor::gui(&editor.plugin).ok_or("this plug-in has no X11 editor")? as *const clap_plugin_gui;
    // SAFETY: the extension's struct, valid while the plug-in (owned by `editor`) lives.
    let g = unsafe { &*gui };
    let (Some(create), Some(set_parent)) = (g.create, g.set_parent) else { return Err("an incomplete editor".into()) };
    // the calls below are made on the main thread, in the order the gui extension gives
    // SAFETY: a valid plug-in and its own extension.
    if !unsafe { create(raw, CLAP_WINDOW_API_X11.as_ptr(), false) } {
        return Err("the editor could not be created".into());
    }
    editor.created = Some(gui);
    let (mut width, mut height) = (0, 0);
    // SAFETY: as above; both are writable.
    if g.get_size.is_some_and(|f| unsafe { f(raw, &mut width, &mut height) }) && width > 0 && height > 0 {
        editor.window.resize(width, height);
    }
    let parent = clap_window { api: CLAP_WINDOW_API_X11.as_ptr(), specific: clap_window_handle { x11: editor.window.id() } };
    // SAFETY: as above; the window outlives the editor.
    if !unsafe { set_parent(raw, &parent) } {
        return Err("the editor did not embed in the window".into());
    }
    if let Some(show) = g.show {
        // SAFETY: as above.
        unsafe { show(raw) };
    }
    for (index, value) in values.iter().enumerate() {
        editor.set_param(index, *value);
    }
    Ok(Box::new(crate::editor::add(Box::new(editor), events, post_to(main))))
}
