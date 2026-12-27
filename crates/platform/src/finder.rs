//! Finder requests that reach AppKit's document dispatch instead of the raw Apple-event handler.
//! FilmCraft has no NSDocument subclass. Let winit keep its delegate and supply only the missing
//! document callback, before AppKit delivers the launch document.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::ptr::NonNull;
use std::sync::Arc;

use block2::RcBlock;
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{MainThreadMarker, ffi, sel};
use objc2_app_kit::{NSApplication, NSApplicationWillFinishLaunchingNotification};
use objc2_foundation::{NSArray, NSNotification, NSNotificationCenter, NSURL};

// Both blocks return to AppKit. Abandon the failed invocation without retrying a
// potentially partial delivery. Even the logger or a custom panic payload can panic.
fn appkit_callback(operation: &'static str, callback: impl FnOnce()) {
    if let Err(payload) = catch_unwind(AssertUnwindSafe(callback)) {
        let report = catch_unwind(AssertUnwindSafe(|| {
            log::error!("Finder callback panicked during {operation}");
            drop(payload);
        }));
        if let Err(secondary) = report {
            // Dropping another unknown payload could unwind across the FFI boundary.
            std::mem::forget(secondary);
        }
    }
}

/// Call once before winit starts. The delegate class and its callback live for the process.
pub fn install(open: impl Fn(Vec<PathBuf>) + Send + Sync + 'static) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let app = NSApplication::sharedApplication(mtm);
    let open = Arc::new(open);
    let observer = RcBlock::new(move |_: NonNull<NSNotification>| {
        appkit_callback("launch registration", || {
            let Some(mtm) = MainThreadMarker::new() else { return };
            let Some(delegate) = NSApplication::sharedApplication(mtm).delegate() else { return };
            let object: &AnyObject = (*delegate).as_ref();
            let class = object.class();
            if class.name() == c"WinitApplicationDelegate" {
                add_open_urls(class, open.clone());
            }
        });
    });
    // SAFETY: observe only this application's launch on the posting thread. The center retains
    // the block, which captures only the thread-safe callback, for the application's lifetime.
    unsafe {
        let _ = NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
            Some(NSApplicationWillFinishLaunchingNotification),
            Some(&app),
            None,
            &observer,
        );
    }
}

fn add_open_urls(class: &'static AnyClass, open: Arc<dyn Fn(Vec<PathBuf>) + Send + Sync>) {
    let selector = sel!(application:openURLs:);
    if class.instance_method(selector).is_some()
        || class.instance_method(sel!(application:openFiles:)).is_some()
        || class.instance_method(sel!(application:openFile:)).is_some()
    {
        return;
    }
    let callback = RcBlock::new(move |_: &AnyObject, _: &AnyObject, urls: &NSArray<NSURL>| {
        appkit_callback("document opening", || {
            let paths: Vec<_> =
                urls.to_vec().into_iter().filter(|url| url.isFileURL()).filter_map(|url| url.path()).map(|path| PathBuf::from(path.to_string())).collect();
            if !paths.is_empty() {
                open(paths);
            }
        });
    });
    // SAFETY: imp_implementationWithBlock copies the block and supplies self, omitting _cmd.
    // application:openURLs: returns void and takes the application and an NSArray of NSURLs.
    // class_addMethod never replaces a method. Only release an IMP that wasn't installed.
    unsafe {
        let imp = ffi::imp_implementationWithBlock(RcBlock::as_ptr(&callback).cast());
        if !ffi::class_addMethod(std::ptr::from_ref(class).cast_mut(), selector, imp, c"v@:@@".as_ptr()).as_bool() {
            ffi::imp_removeBlock(imp);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2::rc::Retained;
    use objc2::runtime::ClassBuilder;
    use objc2::{ClassType, msg_send};
    use objc2_foundation::{NSObject, ns_string};

    fn send_open_urls(class: &'static AnyClass) -> impl Fn(&NSArray<NSURL>) {
        // SAFETY: the test delegate is an NSObject subclass with no extra state.
        let delegate: Retained<AnyObject> = unsafe { msg_send![class, new] };
        let sender = NSObject::new();
        move |urls| {
            // SAFETY: the registered method ignores the sender and takes an NSArray of NSURLs.
            unsafe {
                let _: () = msg_send![&*delegate, application: &*sender, openURLs: urls];
            }
        }
    }

    #[test]
    fn panicking_intake_returns_to_appkit_and_accepts_the_next_request() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let class = ClassBuilder::new(c"FilmCraftTestPanickingDelegate", NSObject::class()).unwrap().register();
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        add_open_urls(
            class,
            Arc::new(move |_| {
                if count.fetch_add(1, Ordering::Relaxed) == 0 {
                    panic!("first intake failed");
                }
            }),
        );
        let send = send_open_urls(class);
        let local = NSURL::fileURLWithPath(ns_string!("/tmp/test.fcproj"));
        let urls = NSArray::from_slice(&[&*local]);
        for expected in 1..=2 {
            send(&urls);
            assert_eq!(calls.load(Ordering::Relaxed), expected);
        }
    }

    #[test]
    fn appkit_open_urls_forwards_local_paths_once_per_request() {
        let class = ClassBuilder::new(c"FilmCraftTestDocumentDelegate", NSObject::class()).unwrap().register();
        let (tx, rx) = std::sync::mpsc::channel();
        add_open_urls(
            class,
            Arc::new(move |paths| {
                let _ = tx.send(paths);
            }),
        );
        let send = send_open_urls(class);
        let local = NSURL::URLWithString(ns_string!("file:///tmp/%C3%96rnek%20Proje.fcproj")).unwrap();
        let remote = NSURL::URLWithString(ns_string!("https://example.org/other.fcproj")).unwrap();
        let urls = NSArray::from_slice(&[&*remote, &*local]);
        for _ in 0..2 {
            send(&urls);
            assert_eq!(rx.try_recv().unwrap(), [PathBuf::from("/tmp/Örnek Proje.fcproj")]);
            assert!(rx.try_recv().is_err());
        }
    }
}
