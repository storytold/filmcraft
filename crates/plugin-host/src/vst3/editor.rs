//! A VST3 plug-in's editor (`IEditController::createView`, embedded in our X11 window). It runs a
//! component and controller of its own that never process audio, on the VST3 UI thread. Edits
//! reach the host through `IComponentHandler`, in VST3's normalized values (the descriptor's plain
//! values); the frame the view is given resizes the window and offers `Linux::IRunLoop`, whose
//! event handlers and timers the thread's ticks serve.

use std::cell::RefCell;
use std::ffi::{c_int, c_void};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use filmcraft_project::plugin::PluginDescriptor;
use filmcraft_render::plugins::{EditorEvents, EditorWindow};
use vst3::Steinberg::Linux::{FileDescriptor, IEventHandler, IEventHandlerTrait, IRunLoop, IRunLoopTrait, ITimerHandler, ITimerHandlerTrait, TimerInterval};
use vst3::Steinberg::Vst::{
    IComponent, IComponentHandler, IComponentHandlerTrait, IConnectionPoint, IConnectionPointTrait, IEditController, IEditControllerTrait, ParamID, ParamValue,
    RestartFlags_, ViewType,
};
use vst3::Steinberg::{
    IPlugFrame, IPlugFrameTrait, IPlugView, IPlugViewTrait, IPluginBaseTrait,
    KeyModifier_::{kAlternateKey, kCommandKey, kControlKey, kShiftKey},
    TUID, ViewRect,
    VirtualKeyCodes_::{
        KEY_BACK, KEY_DELETE, KEY_DOWN, KEY_END, KEY_ENTER, KEY_ESCAPE, KEY_F1, KEY_HOME, KEY_INSERT, KEY_LEFT, KEY_PAGEDOWN, KEY_PAGEUP, KEY_RETURN,
        KEY_RIGHT, KEY_SPACE, KEY_TAB, KEY_UP,
    },
    char16, int16, int32, kInvalidArgument, kPlatformTypeX11EmbedWindowID, kResultOk, kResultTrue, tresult,
};
use vst3::{Class, ComPtr, ComRef, ComWrapper};

use super::{HostContext, IComponentTrait, Module, host_unknown, load, ok, parse_hex, tuid_bytes, ui_of};
use crate::clap::x11;
use crate::editor::Hosted;
use crate::ui_thread::UiThread;

/// The most event handlers or timers one view may register.
const MAX_REGISTERED: usize = 64;

enum Edit {
    Begin(ParamID),
    Value(ParamID, ParamValue),
    End(ParamID),
}

/// What the view and controller ask of the host, gathered for the next tick.
#[derive(Default)]
struct Asked {
    edits: Vec<Edit>,
    /// The controller said its values changed with no edit (`kParamValuesChanged`).
    values_changed: bool,
    resize: Option<ViewRect>,
    handlers: Vec<(ComPtr<IEventHandler>, FileDescriptor)>,
    timers: Vec<(ComPtr<ITimerHandler>, Duration, Instant)>,
}

/// The `IComponentHandler`, `IPlugFrame` and `IRunLoop` given to one editor. All calls are made on
/// the UI thread, and none holds the borrow while calling the plug-in.
struct Frame {
    asked: RefCell<Asked>,
}

impl Class for Frame {
    type Interfaces = (IComponentHandler, IPlugFrame, IRunLoop);
}

impl Frame {
    fn edit(&self, edit: Edit) -> tresult {
        // a flood between two ticks is not kept
        let mut asked = self.asked.borrow_mut();
        if asked.edits.len() < 4096 {
            asked.edits.push(edit);
        }
        kResultOk
    }
}

impl IComponentHandlerTrait for Frame {
    unsafe fn beginEdit(&self, id: ParamID) -> tresult {
        self.edit(Edit::Begin(id))
    }
    unsafe fn performEdit(&self, id: ParamID, value: ParamValue) -> tresult {
        self.edit(Edit::Value(id, value))
    }
    unsafe fn endEdit(&self, id: ParamID) -> tresult {
        self.edit(Edit::End(id))
    }
    unsafe fn restartComponent(&self, flags: int32) -> tresult {
        if flags & RestartFlags_::kParamValuesChanged as int32 != 0 {
            self.asked.borrow_mut().values_changed = true;
        }
        kResultOk
    }
}

impl IPlugFrameTrait for Frame {
    unsafe fn resizeView(&self, _view: *mut IPlugView, size: *mut ViewRect) -> tresult {
        // SAFETY: the view's rectangle, or null (handled).
        let Some(size) = (unsafe { size.as_ref() }) else { return kInvalidArgument };
        self.asked.borrow_mut().resize = Some(ViewRect { left: size.left, top: size.top, right: size.right, bottom: size.bottom });
        kResultOk
    }
}

impl IRunLoopTrait for Frame {
    unsafe fn registerEventHandler(&self, handler: *mut IEventHandler, fd: FileDescriptor) -> tresult {
        // SAFETY: a handler of the plug-in's, or null (handled); we keep our own reference.
        let Some(handler) = (unsafe { ComRef::from_raw(handler) }) else { return kInvalidArgument };
        let mut asked = self.asked.borrow_mut();
        if fd < 0 || asked.handlers.len() >= MAX_REGISTERED {
            return kInvalidArgument;
        }
        asked.handlers.push((handler.to_com_ptr(), fd));
        kResultOk
    }
    unsafe fn unregisterEventHandler(&self, handler: *mut IEventHandler) -> tresult {
        let gone: Vec<_> = {
            let mut asked = self.asked.borrow_mut();
            let (gone, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut asked.handlers).into_iter().partition(|h| h.0.as_ptr() == handler);
            asked.handlers = kept;
            gone
        };
        // released outside the borrow: a release runs plug-in code
        if gone.is_empty() { kInvalidArgument } else { kResultOk }
    }
    unsafe fn registerTimer(&self, handler: *mut ITimerHandler, milliseconds: TimerInterval) -> tresult {
        // SAFETY: as in `registerEventHandler`.
        let Some(handler) = (unsafe { ComRef::from_raw(handler) }) else { return kInvalidArgument };
        let mut asked = self.asked.borrow_mut();
        if asked.timers.len() >= MAX_REGISTERED {
            return kInvalidArgument;
        }
        let period = Duration::from_millis(milliseconds).max(crate::editor::TICK);
        asked.timers.push((handler.to_com_ptr(), period, Instant::now() + period));
        kResultOk
    }
    unsafe fn unregisterTimer(&self, handler: *mut ITimerHandler) -> tresult {
        let gone: Vec<_> = {
            let mut asked = self.asked.borrow_mut();
            let (gone, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut asked.timers).into_iter().partition(|t| t.0.as_ptr() == handler);
            asked.timers = kept;
            gone
        };
        if gone.is_empty() { kInvalidArgument } else { kResultOk }
    }
}

/// A component with its edit controller, initialised and connected as hosts do; taken down on drop.
struct Halves {
    component: ComPtr<IComponent>,
    controller: ComPtr<IEditController>,
    separate: bool,
    points: Option<(ComPtr<IConnectionPoint>, ComPtr<IConnectionPoint>)>,
    _host: ComWrapper<HostContext>,
    _module: Arc<Module>,
}

impl Halves {
    fn new(d: &PluginDescriptor) -> Result<Halves, String> {
        let cid = parse_hex(&d.uid).ok_or("bad class id")?;
        let module = load(Path::new(&d.path))?;
        let host = ComWrapper::new(HostContext);
        let component = module.create::<IComponent>(&cid).ok_or("the factory cannot create the component")?;
        // SAFETY: a fresh component; the host context lives as long as it does.
        if !ok(unsafe { component.initialize(host_unknown(&host)) }) {
            return Err("the component did not initialise".into());
        }
        // a single-component plug-in is its own controller; otherwise it names its controller class
        let (controller, separate) = match component.cast::<IEditController>() {
            Some(c) => (Some(c), false),
            None => {
                // SAFETY: plain bytes; all-zero is valid.
                let mut cid: TUID = unsafe { std::mem::zeroed() };
                // SAFETY: valid, initialised component; `cid` is writable.
                let named = ok(unsafe { component.getControllerClassId(&mut cid) });
                (named.then(|| module.create::<IEditController>(&tuid_bytes(&cid))).flatten(), true)
            }
        };
        let controller = controller.filter(|c| {
            // SAFETY: a fresh controller; the host context outlives it.
            !separate || ok(unsafe { c.initialize(host_unknown(&host)) })
        });
        let Some(controller) = controller else {
            // SAFETY: initialised above and not used again.
            unsafe { component.terminate() };
            return Err("it has no edit controller".into());
        };
        let points = if separate { component.cast::<IConnectionPoint>().zip(controller.cast::<IConnectionPoint>()) } else { None };
        if let Some((a, b)) = &points {
            // SAFETY: two live connection points of one plug-in, connected both ways as hosts do.
            unsafe {
                a.connect(b.as_ptr());
                b.connect(a.as_ptr());
            }
        }
        Ok(Halves { component, controller, separate, points, _host: host, _module: module })
    }

    /// The plug-in's editor view, when it has one for an X11 window.
    fn view(&self) -> Option<ComPtr<IPlugView>> {
        // SAFETY: a valid controller and a view name; the result carries a reference of ours.
        let view = unsafe { ComPtr::from_raw(self.controller.createView(ViewType::kEditor)) }?;
        // SAFETY: a valid view.
        ok(unsafe { view.isPlatformTypeSupported(kPlatformTypeX11EmbedWindowID) }).then_some(view)
    }
}

impl Drop for Halves {
    fn drop(&mut self) {
        // SAFETY: initialised and connected in `new`, taken apart once, on the UI thread.
        unsafe {
            if let Some((a, b)) = &self.points {
                a.disconnect(b.as_ptr());
                b.disconnect(a.as_ptr());
            }
            if self.separate {
                self.controller.terminate();
            }
            self.component.terminate();
        }
    }
}

struct Editor {
    /// Fields drop in order: the view goes before what it was made from, the window last.
    view: Option<ComPtr<IPlugView>>,
    attached: bool,
    frame: ComWrapper<Frame>,
    halves: Halves,
    window: x11::Window,
    ids: Vec<ParamID>,
    /// Per parameter, the value last given or heard: a restart reports what differs.
    known: Vec<f64>,
    events: Arc<dyn EditorEvents>,
}

impl Editor {
    fn serve(&mut self) {
        let now = Instant::now();
        let (handlers, timers, resize) = {
            let mut asked = self.frame.asked.borrow_mut();
            let due: Vec<ComPtr<ITimerHandler>> = asked
                .timers
                .iter_mut()
                .filter(|t| t.2 <= now)
                .map(|t| {
                    t.2 = now + t.1;
                    t.0.clone()
                })
                .collect();
            (asked.handlers.clone(), due, asked.resize.take())
        };
        if let Some(mut size) = resize {
            self.window.resize(size.right.saturating_sub(size.left).max(1) as u32, size.bottom.saturating_sub(size.top).max(1) as u32);
            if let Some(view) = &self.view {
                // SAFETY: a valid view and a rectangle for the call.
                unsafe { view.onSize(&mut size) };
            }
        }
        let fds: Vec<(c_int, bool, bool)> = handlers.iter().map(|h| (h.1, true, false)).collect();
        for ready in x11::ready(&fds) {
            for (handler, _) in handlers.iter().filter(|h| h.1 == ready.fd) {
                // SAFETY: a handler the plug-in registered, kept alive by our reference.
                unsafe { handler.onFDIsSet(ready.fd) };
            }
        }
        for timer in timers {
            // SAFETY: as above.
            unsafe { timer.onTimer() };
        }
    }

    fn tell(&mut self) {
        let (edits, changed) = {
            let mut asked = self.frame.asked.borrow_mut();
            (std::mem::take(&mut asked.edits), std::mem::take(&mut asked.values_changed))
        };
        let index = |ids: &[ParamID], id: ParamID| ids.iter().position(|x| *x == id);
        for edit in edits {
            match edit {
                Edit::Begin(id) => index(&self.ids, id).into_iter().for_each(|i| self.events.begin(i)),
                Edit::Value(id, v) => {
                    if let Some(i) = index(&self.ids, id) {
                        if let Some(k) = self.known.get_mut(i) {
                            *k = v;
                        }
                        self.events.value(i, v);
                    }
                }
                Edit::End(id) => index(&self.ids, id).into_iter().for_each(|i| self.events.end(i)),
            }
        }
        if !changed {
            return;
        }
        for (i, (&id, known)) in self.ids.iter().zip(&mut self.known).enumerate() {
            // SAFETY: a valid controller.
            let value = unsafe { self.halves.controller.getParamNormalized(id) };
            if *known as f32 != value as f32 {
                *known = value;
                self.events.sync(i, value);
            }
        }
    }
}

/// VST3's character, virtual key code and modifiers for `key`.
fn vst_key(key: &x11::Key) -> (char16, int16, int16) {
    // X keysyms
    let code = match key.keysym {
        0xff08 => KEY_BACK,
        0xff09 | 0xfe20 => KEY_TAB,
        0xff0d => KEY_RETURN,
        0xff1b => KEY_ESCAPE,
        0x20 => KEY_SPACE,
        0xff50 => KEY_HOME,
        0xff51 => KEY_LEFT,
        0xff52 => KEY_UP,
        0xff53 => KEY_RIGHT,
        0xff54 => KEY_DOWN,
        0xff55 => KEY_PAGEUP,
        0xff56 => KEY_PAGEDOWN,
        0xff57 => KEY_END,
        0xff63 => KEY_INSERT,
        0xff8d => KEY_ENTER,
        0xffff => KEY_DELETE,
        sym @ 0xffbe..=0xffc9 => KEY_F1 + (sym - 0xffbe) as u32,
        _ => 0,
    };
    let held = |x_mask: u32, flag: u32| if key.state & x_mask != 0 { flag } else { 0 };
    // Shift, Control (VST3's "command" outside macOS), Alt and Super
    let modifiers = held(1, kShiftKey) | held(4, kCommandKey) | held(8, kAlternateKey) | held(64, kControlKey);
    // with Control held X gives a control byte as text: the letter is still the keysym
    let character = match key.keysym {
        sym @ (0x20..=0x7e | 0xa0..=0xff) if key.character == 0 => sym as u16,
        _ => key.character,
    };
    (character, code as int16, modifiers as int16)
}

impl Hosted for Editor {
    fn tick(&mut self) -> bool {
        let view = self.view.as_ref();
        let open = self.window.pump_keys(&mut |key| {
            let Some(view) = view else { return false };
            let (character, code, modifiers) = vst_key(key);
            if character == 0 && code == 0 {
                return false;
            }
            // SAFETY: an attached view, on the UI thread.
            let answer = unsafe { if key.down { view.onKeyDown(character, code, modifiers) } else { view.onKeyUp(character, code, modifiers) } };
            answer == kResultTrue
        });
        if !open {
            return false;
        }
        self.serve();
        self.tell();
        true
    }

    fn set_param(&mut self, index: usize, value: f64) {
        if let Some(&id) = self.ids.get(index) {
            // SAFETY: a valid controller; a normalized value.
            unsafe { self.halves.controller.setParamNormalized(id, value.clamp(0.0, 1.0)) };
            if let Some(k) = self.known.get_mut(index) {
                *k = value.clamp(0.0, 1.0);
            }
        }
    }

    fn raise(&mut self) {
        self.window.raise();
    }
}

impl Drop for Editor {
    fn drop(&mut self) {
        if let Some(view) = self.view.take() {
            // SAFETY: the frame is taken away and the view removed (when attached) before its
            // release, on the UI thread.
            unsafe {
                view.setFrame(std::ptr::null_mut());
                if self.attached {
                    view.removed();
                }
            }
        }
        // SAFETY: a valid controller; our handler goes before it does.
        unsafe { self.halves.controller.setComponentHandler(std::ptr::null_mut()) };
        // what the plug-in registered and did not take back is released while it still lives
        let left = std::mem::take(&mut *self.frame.asked.borrow_mut());
        drop(left);
    }
}

/// Whether `d`'s plug-in has an editor that embeds in an X11 window.
pub(crate) fn probe(d: &PluginDescriptor) -> bool {
    let d = d.clone();
    ui_of(Path::new(&d.path)).run(move || Halves::new(&d).is_ok_and(|h| h.view().is_some())).unwrap_or(false)
}

pub(crate) fn open(d: &PluginDescriptor, title: &str, values: &[f64], events: Arc<dyn EditorEvents>) -> Result<Box<dyn EditorWindow>, String> {
    let (d, title, values) = (d.clone(), title.to_string(), values.to_vec());
    let ui = ui_of(Path::new(&d.path));
    ui.run(move || open_here(ui, &d, &title, &values, events)).unwrap_or_else(|| Err("opening the editor failed".into()))
}

fn open_here(ui: &'static UiThread, d: &PluginDescriptor, title: &str, values: &[f64], events: Arc<dyn EditorEvents>) -> Result<Box<dyn EditorWindow>, String> {
    let halves = Halves::new(d)?;
    let frame = ComWrapper::new(Frame { asked: RefCell::default() });
    let handler = frame.to_com_ptr::<IComponentHandler>().ok_or("no component handler")?;
    // SAFETY: a valid controller and our handler, which lives as long as the editor.
    unsafe { halves.controller.setComponentHandler(handler.as_ptr()) };
    let ids: Vec<ParamID> = d.params.iter().map(|p| p.id.parse().unwrap_or(ParamID::MAX)).collect();
    for (id, value) in ids.iter().zip(values) {
        // SAFETY: a valid controller; normalized values.
        unsafe { halves.controller.setParamNormalized(*id, value.clamp(0.0, 1.0)) };
    }
    let mut editor = Editor {
        view: None,
        attached: false,
        frame,
        window: x11::Window::create(title, 640, 480)?,
        halves,
        known: values.iter().map(|v| v.clamp(0.0, 1.0)).collect(),
        ids,
        events: Arc::clone(&events),
    };
    let view = editor.halves.view().ok_or("this plug-in has no X11 editor")?;
    let plug_frame = editor.frame.to_com_ptr::<IPlugFrame>().ok_or("no plug frame")?;
    // SAFETY: a valid view and our frame, which outlives it.
    unsafe { view.setFrame(plug_frame.as_ptr()) };
    editor.view = Some(view.clone());
    let mut size = ViewRect { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: a valid view; `size` is writable.
    if ok(unsafe { view.getSize(&mut size) }) && size.right > size.left && size.bottom > size.top {
        editor.window.resize((size.right - size.left) as u32, (size.bottom - size.top) as u32);
    }
    let parent = editor.window.id() as usize as *mut c_void;
    // SAFETY: an X11 window id passed as VST3 passes it, a window that outlives the view.
    if !ok(unsafe { view.attached(parent, kPlatformTypeX11EmbedWindowID) }) {
        return Err("the editor did not embed in the window".into());
    }
    editor.attached = true;
    Ok(Box::new(crate::editor::add(Box::new(editor), events, Box::new(move |job| ui.post(job)))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_becomes_its_vst3_code_and_modifiers() {
        let key = |keysym, character, state| x11::Key { down: true, keysym, character, state };
        let typed = vst_key(&key(0x61, 97, 1));
        assert_eq!((typed.0, typed.1), (97, 0), "a letter is its character");
        assert_ne!(typed.2, 0, "with shift");
        let chord = vst_key(&key(0x61, 0, 4));
        assert_eq!(chord.0, 97, "Ctrl+A keeps its letter");
        let left = vst_key(&key(0xff51, 0, 0));
        assert_eq!((left.0, left.1 as u32, left.2), (0, KEY_LEFT, 0));
    }
}
