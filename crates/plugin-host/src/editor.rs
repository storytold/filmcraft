//! The editor windows a plug-in format's UI thread runs: a registry per thread, ticked by that
//! thread's loop every [`TICK`] while one is open. The app holds a [`Handle`] per window, whose
//! calls are posted to the thread and never wait for it.

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use filmcraft_render::plugins::{EditorEvents, EditorWindow};

/// How often an open editor's window and plug-in are served.
pub(crate) const TICK: Duration = Duration::from_millis(15);

/// An editor on its own thread.
pub(crate) trait Hosted {
    /// Serves the window and the plug-in; false once the window closed.
    fn tick(&mut self) -> bool;
    fn set_param(&mut self, index: usize, value: f64);
    fn raise(&mut self);
}

struct Entry {
    id: u64,
    open: Arc<AtomicBool>,
    events: Arc<dyn EditorEvents>,
    editor: Box<dyn Hosted>,
}

thread_local! {
    static EDITORS: RefCell<Vec<Entry>> = const { RefCell::new(Vec::new()) };
}

pub(crate) type Job = Box<dyn FnOnce() + Send>;
/// Queues a job on a format's UI thread.
pub(crate) type Post = Box<dyn Fn(Job) + Send>;

/// The app's end of an editor window. Dropping it closes the window.
pub(crate) struct Handle {
    id: u64,
    open: Arc<AtomicBool>,
    post: Post,
}

/// Keeps `editor` on the calling thread, which `post` queues jobs on.
pub(crate) fn add(editor: Box<dyn Hosted>, events: Arc<dyn EditorEvents>, post: Post) -> Handle {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let open = Arc::new(AtomicBool::new(true));
    EDITORS.with(|e| e.borrow_mut().push(Entry { id, open: Arc::clone(&open), events, editor }));
    Handle { id, open, post }
}

/// Whether the calling thread has an editor to tick.
pub(crate) fn any() -> bool {
    EDITORS.with(|e| !e.borrow().is_empty())
}

/// Ticks the calling thread's editors; a closed one tells its events and goes.
pub(crate) fn tick_all() {
    // taken out while ticking: plug-in code runs, and must not find the registry borrowed
    let mut list = EDITORS.with(|e| std::mem::take(&mut *e.borrow_mut()));
    list.retain_mut(|entry| {
        let alive = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| entry.editor.tick())).unwrap_or(false);
        if !alive {
            entry.open.store(false, Ordering::Release);
            entry.events.closed();
        }
        alive
    });
    EDITORS.with(|e| {
        let added = std::mem::replace(&mut *e.borrow_mut(), list);
        e.borrow_mut().extend(added);
    });
}

fn with(id: u64, f: impl FnOnce(&mut dyn Hosted)) {
    EDITORS.with(|e| {
        if let Some(entry) = e.borrow_mut().iter_mut().find(|x| x.id == id) {
            f(entry.editor.as_mut());
        }
    });
}

impl EditorWindow for Handle {
    fn set_param(&mut self, index: usize, value: f64) {
        let id = self.id;
        (self.post)(Box::new(move || with(id, |e| e.set_param(index, value))));
    }
    fn is_open(&self) -> bool {
        self.open.load(Ordering::Acquire)
    }
    fn raise(&mut self) {
        let id = self.id;
        (self.post)(Box::new(move || with(id, |e| e.raise())));
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        let id = self.id;
        (self.post)(Box::new(move || {
            // out of the registry before it is dropped: its teardown runs plug-in code
            let gone = EDITORS.with(|e| {
                let mut list = e.borrow_mut();
                list.iter().position(|x| x.id == id).map(|at| list.remove(at))
            });
            drop(gone);
        }));
    }
}
