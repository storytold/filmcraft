//! Screen capture from the displays (macOS).
//!
//! A frame is grabbed on demand with CoreGraphics and handed back as straight RGBA8, cropped to an
//! optional normalized region and scaled to fit the requested box with its aspect kept. The OS asks
//! for Screen Recording permission the first time; without it `CGDisplayCreateImage` gives no
//! picture and the error says what to allow. Other systems have no implementation yet and say so.

/// What a screen source is, for the Capture panel's source list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScreenInfo {
    pub display_id: u32,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub main: bool,
}

/// One captureable window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowInfo {
    pub id: u32,
    pub title: String,
    pub application: String,
    pub width: u32,
    pub height: u32,
}

/// One captured picture, RGBA8, rows top to bottom.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScreenFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// A retained CoreVideo pixel buffer, usually backed by an IOSurface, for the zero-copy capture
/// path. The buffer is immutable once ScreenCaptureKit's callback hands it over, and CoreVideo
/// buffers may be retained and used from any thread.
#[cfg(target_os = "macos")]
pub(crate) struct PixelBufferRef(pub(crate) objc2_core_foundation::CFRetained<objc2_core_video::CVImageBuffer>);

// SAFETY: CoreVideo documents CVPixelBuffer as thread-safe for retain/release and read-only
// access from multiple threads; the reference count is managed by CFRetained.
#[cfg(target_os = "macos")]
unsafe impl Send for PixelBufferRef {}
// SAFETY: see above; sharing the immutable reference across threads is sound.
#[cfg(target_os = "macos")]
unsafe impl Sync for PixelBufferRef {}

/// One retained ScreenCaptureKit frame, BGRA8, without an RGBA copy.
#[cfg(target_os = "macos")]
#[derive(Clone)]
pub(crate) struct CapturedBuffer {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) buffer: std::sync::Arc<PixelBufferRef>,
}

/// The latest ScreenCaptureKit pixel buffer for a `screen:<id>`, `window:<id>` or synthetic source.
#[cfg(target_os = "macos")]
pub(crate) fn latest_buffer(source: &str, max_width: u32, max_height: u32, region: Option<[f32; 4]>) -> Result<CapturedBuffer, String> {
    imp::latest_buffer(source, max_width, max_height, region)
}

/// One left-button click observed by the system event tap, in global display coordinates.
#[derive(Clone, Copy, Debug)]
pub struct ClickSample {
    /// When the click happened, on the `std::time::Instant` clock.
    pub at: std::time::Instant,
    pub x: f64,
    pub y: f64,
    /// `true` for button down, `false` for button up.
    pub down: bool,
}

/// One key press observed by the system keyboard event tap, as a display label (`A`, `Return`,
/// `Cmd+C`, …).
#[derive(Clone, Debug)]
pub struct KeySample {
    /// When the key went down, on the `std::time::Instant` clock.
    pub at: std::time::Instant,
    pub text: String,
}

/// The key presses recorded by the event tap since the previous call, oldest first.
pub fn take_keys() -> Vec<KeySample> {
    imp::take_keys()
}

/// Every active display, the main display first.
pub fn screens() -> Vec<ScreenInfo> {
    imp::screens()
}

/// The main display, if there is one.
pub fn main_screen_info() -> Option<ScreenInfo> {
    screens().into_iter().find(|s| s.main)
}

/// Grabs the main display now, scaled to fit `max_width` × `max_height` with its aspect kept.
pub fn capture_main_screen(max_width: u32, max_height: u32) -> Result<ScreenFrame, String> {
    let info = main_screen_info().ok_or("no display to capture")?;
    capture_screen(info.display_id, max_width, max_height, None)
}

/// Grabs `display_id` now. `region` is `[x, y, width, height]` normalized to the display.
pub fn capture_screen(display_id: u32, max_width: u32, max_height: u32, region: Option<[f32; 4]>) -> Result<ScreenFrame, String> {
    imp::capture_screen(display_id, max_width, max_height, region)
}

/// The on-screen windows that can be captured, titled ones only.
pub fn windows() -> Vec<WindowInfo> {
    imp::windows()
}

/// Grabs `window_id` now. `region` is `[x, y, width, height]` normalized to the window.
pub fn capture_window(window_id: u32, max_width: u32, max_height: u32, region: Option<[f32; 4]>) -> Result<ScreenFrame, String> {
    imp::capture_window(window_id, max_width, max_height, region)
}

/// Sets the frame rate the continuous macOS stream paces itself at (1–60), so it does not copy
/// and convert frames the recorder will not ask for.
pub fn set_stream_fps(fps: u32) {
    imp::set_stream_fps(fps);
}

/// The cursor on `display_id` now as `(x, y, left_button_down)` in normalized display
/// coordinates, or `None` when the cursor is on another display or cannot be read.
pub fn cursor_on_display(display_id: u32) -> Option<(f32, f32, bool)> {
    imp::cursor_on_display(display_id)
}

/// The cursor inside `window_id` now as `(x, y, left_button_down)` in normalized window
/// coordinates, or `None` when the cursor is outside the window or cannot be read.
pub fn cursor_on_window(window_id: u32) -> Option<(f32, f32, bool)> {
    imp::cursor_on_window(window_id)
}

/// Starts the system-wide mouse event tap that records left-button down/up events reliably,
/// between video frames. Returns whether the tap is active; macOS may refuse it without input
/// monitoring/accessibility permission, in which case callers fall back to sampling the cursor.
pub fn start_click_tap() -> bool {
    imp::start_click_tap()
}

/// Whether the click event tap is running.
pub fn click_tap_active() -> bool {
    imp::click_tap_active()
}

/// The clicks recorded by the event tap since the previous call, oldest first.
pub fn take_clicks() -> Vec<ClickSample> {
    imp::take_clicks()
}

/// `(x, y)` in `display_id` as `(x, y)` normalized to that display, if the point is inside it.
pub fn display_point(display_id: u32, x: f64, y: f64) -> Option<(f32, f32)> {
    imp::display_point(display_id, x, y)
}

/// `(x, y)` in `window_id` as `(x, y)` normalized to that window's cached frame, if inside it.
pub fn window_point(window_id: u32, x: f64, y: f64) -> Option<(f32, f32)> {
    imp::window_point(window_id, x, y)
}

#[cfg(target_os = "macos")]
mod imp {
    use super::{CapturedBuffer, ClickSample, KeySample, ScreenFrame, ScreenInfo};
    use std::collections::VecDeque;
    use std::ffi::c_void;
    use std::sync::{Mutex, OnceLock, PoisonError};

    type CGFloat = f64;
    type CGDirectDisplayID = u32;
    type CGError = i32;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGPoint {
        x: CGFloat,
        y: CGFloat,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGSize {
        width: CGFloat,
        height: CGFloat,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGRect {
        origin: CGPoint,
        size: CGSize,
    }
    #[repr(C)]
    struct CGImage {
        _private: [u8; 0],
    }
    #[repr(C)]
    struct CGContext {
        _private: [u8; 0],
    }
    #[repr(C)]
    struct CGColorSpace {
        _private: [u8; 0],
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGMainDisplayID() -> CGDirectDisplayID;
        fn CGGetActiveDisplayList(max_displays: u32, active_displays: *mut CGDirectDisplayID, display_count: *mut u32) -> CGError;
        fn CGDisplayIsMain(display: CGDirectDisplayID) -> u32;
        fn CGDisplayPixelsWide(display: CGDirectDisplayID) -> usize;
        fn CGDisplayPixelsHigh(display: CGDirectDisplayID) -> usize;
        fn CGDisplayBounds(display: CGDirectDisplayID) -> CGRect;
        fn CGEventCreate(source: *mut c_void) -> *mut c_void;
        fn CGEventGetLocation(event: *mut c_void) -> CGPoint;
        fn CGEventGetIntegerValueField(event: *mut c_void, field: u32) -> i64;
        fn CGEventGetFlags(event: *mut c_void) -> u64;
        fn CGEventSourceButtonState(state_id: u32, button: u32) -> bool;
        fn CGEventTapCreate(
            tap: u32,
            place: u32,
            options: u32,
            events_of_interest: u64,
            callback: extern "C" fn(*mut c_void, u32, *mut c_void, *mut c_void) -> *mut c_void,
            user_info: *mut c_void,
        ) -> *mut c_void;
        fn CGEventTapEnable(tap: *mut c_void, enable: bool);
        fn CGDisplayCreateImage(display: CGDirectDisplayID) -> *mut CGImage;
        fn CGImageCreateWithImageInRect(image: *mut CGImage, rect: CGRect) -> *mut CGImage;
        fn CGImageGetWidth(image: *mut CGImage) -> usize;
        fn CGImageGetHeight(image: *mut CGImage) -> usize;
        fn CGImageGetBytesPerRow(image: *mut CGImage) -> usize;
        fn CGImageGetAlphaInfo(image: *mut CGImage) -> u32;
        fn CGImageGetBitmapInfo(image: *mut CGImage) -> u32;
        fn CGImageGetDataProvider(image: *mut CGImage) -> *mut c_void;
        fn CGDataProviderCopyData(provider: *mut c_void) -> *mut c_void;
        fn CGImageRelease(image: *mut CGImage);
        fn CGColorSpaceCreateDeviceRGB() -> *mut CGColorSpace;
        fn CGColorSpaceRelease(space: *mut CGColorSpace);
        fn CGBitmapContextCreate(
            data: *mut c_void,
            width: usize,
            height: usize,
            bits_per_component: usize,
            bytes_per_row: usize,
            space: *mut CGColorSpace,
            bitmap_info: u32,
        ) -> *mut CGContext;
        fn CGContextRelease(context: *mut CGContext);
        fn CGContextSetInterpolationQuality(context: *mut CGContext, quality: i32);
        fn CGContextDrawImage(context: *mut CGContext, rect: CGRect, image: *mut CGImage);
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFDataGetBytePtr(data: *const c_void) -> *const u8;
        fn CFDataGetLength(data: *const c_void) -> isize;
        fn CFRelease(value: *const c_void);
        fn CFMachPortCreateRunLoopSource(allocator: *const c_void, port: *mut c_void, order: isize) -> *mut c_void;
        fn CFRunLoopGetCurrent() -> *mut c_void;
        fn CFRunLoopAddSource(run_loop: *mut c_void, source: *mut c_void, mode: *const c_void);
        fn CFRunLoopRun();
        static kCFRunLoopCommonModes: *const c_void;
    }

    static CLICKS: Mutex<VecDeque<ClickSample>> = Mutex::new(VecDeque::new());
    static KEYS: Mutex<VecDeque<KeySample>> = Mutex::new(VecDeque::new());
    static TAP_RESULT: OnceLock<bool> = OnceLock::new();

    /// Maps a US-layout key code and modifier flags to a callout label; modifier-only keys and
    /// unknown codes return `None`.
    pub(super) fn key_label(code: i64, flags: u64) -> Option<String> {
        let base = match code {
            0 => "A",
            1 => "S",
            2 => "D",
            3 => "F",
            4 => "H",
            5 => "G",
            6 => "Z",
            7 => "X",
            8 => "C",
            9 => "V",
            11 => "B",
            12 => "Q",
            13 => "W",
            14 => "E",
            15 => "R",
            16 => "Y",
            17 => "T",
            18 => "1",
            19 => "2",
            20 => "3",
            21 => "4",
            22 => "6",
            23 => "5",
            24 => "=",
            25 => "9",
            26 => "7",
            27 => "-",
            28 => "8",
            29 => "0",
            30 => "]",
            31 => "O",
            32 => "U",
            33 => "[",
            34 => "I",
            35 => "P",
            36 => "Return",
            37 => "L",
            38 => "J",
            39 => "'",
            40 => "K",
            41 => ";",
            42 => "\\",
            43 => ",",
            44 => "/",
            45 => "N",
            46 => "M",
            47 => ".",
            48 => "Tab",
            49 => "Space",
            50 => "`",
            51 => "Delete",
            53 => "Escape",
            96 => "F5",
            97 => "F6",
            98 => "F7",
            99 => "F3",
            100 => "F8",
            101 => "F9",
            103 => "F11",
            105 => "F13",
            107 => "F14",
            109 => "F10",
            111 => "F12",
            113 => "F15",
            115 => "Home",
            116 => "Page Up",
            117 => "Forward Delete",
            118 => "F4",
            119 => "End",
            120 => "F2",
            121 => "Page Down",
            122 => "F1",
            123 => "Left",
            124 => "Right",
            125 => "Down",
            126 => "Up",
            _ => return None,
        };
        let mut label = String::new();
        if flags & (1 << 20) != 0 {
            label.push_str("Cmd+");
        }
        if flags & (1 << 19) != 0 {
            label.push_str("Alt+");
        }
        if flags & (1 << 18) != 0 {
            label.push_str("Ctrl+");
        }
        if flags & (1 << 17) != 0 {
            label.push_str("Shift+");
        }
        label.push_str(base);
        Some(label)
    }

    fn push_key(sample: KeySample) {
        let mut queue = KEYS.lock().unwrap_or_else(PoisonError::into_inner);
        if queue.len() >= 4096 {
            let drop = queue.len() - 4095;
            queue.drain(..drop);
        }
        queue.push_back(sample);
    }

    /// Event-tap callback: records left-button down/up and key-down presses with clock times, and
    /// re-enables the tap if the system disabled it after a timeout or user input.
    extern "C" fn click_callback(proxy: *mut c_void, event_type: u32, event: *mut c_void, _user: *mut c_void) -> *mut c_void {
        match event_type {
            // kCGEventLeftMouseDown / kCGEventLeftMouseUp
            1 | 2 => {
                if !event.is_null() {
                    // SAFETY: `event` is the live CGEvent the system passed to this callback.
                    let point = unsafe { CGEventGetLocation(event) };
                    let sample = ClickSample { at: std::time::Instant::now(), x: point.x, y: point.y, down: event_type == 1 };
                    let mut queue = CLICKS.lock().unwrap_or_else(PoisonError::into_inner);
                    if queue.len() >= 4096 {
                        let drop = queue.len() - 4095;
                        queue.drain(..drop);
                    }
                    queue.push_back(sample);
                }
            }
            // kCGEventKeyDown: skip auto-repeats, read key code (field 9) and modifier flags.
            10 => {
                if !event.is_null() {
                    // SAFETY: `event` is the live CGEvent the system passed to this callback.
                    let repeat = unsafe { CGEventGetIntegerValueField(event, 8) };
                    if repeat == 0 {
                        // SAFETY: same live event; field 9 is kCGKeyboardEventKeycode.
                        let code = unsafe { CGEventGetIntegerValueField(event, 9) };
                        // SAFETY: same live event; the flags are the modifier bit mask.
                        let flags = unsafe { CGEventGetFlags(event) };
                        if let Some(text) = key_label(code, flags) {
                            push_key(KeySample { at: std::time::Instant::now(), text });
                        }
                    }
                }
            }
            // kCGEventTapDisabledByTimeout / kCGEventTapDisabledByUserInput
            0xFFFF_FFFE | 0xFFFF_FFFF => {
                // SAFETY: `proxy` is the event tap the system handed this callback; enabling it
                // again resumes delivery of mouse and keyboard events.
                unsafe { CGEventTapEnable(proxy, true) };
            }
            _ => {}
        }
        event
    }

    pub(super) fn start_click_tap() -> bool {
        *TAP_RESULT.get_or_init(|| {
            let (tx, rx) = std::sync::mpsc::channel::<bool>();
            let spawned = std::thread::Builder::new().name("filmcraft-click-tap".into()).spawn(move || {
                // Left mouse down/up and key down; the mask is the event-type bits.
                let mask: u64 = (1 << 1) | (1 << 2) | (1 << 10);
                // SAFETY: the callback is a valid C function pointer and user_info is null.
                let tap = unsafe { CGEventTapCreate(0, 0, 1, mask, click_callback, std::ptr::null_mut()) };
                if tap.is_null() {
                    let _ = tx.send(false);
                    return;
                }
                // SAFETY: `tap` is live; the run loop source is added to this thread's run loop,
                // which stays alive in `CFRunLoopRun` below for the life of the process.
                let added = unsafe {
                    let source = CFMachPortCreateRunLoopSource(std::ptr::null(), tap, 0);
                    if source.is_null() {
                        false
                    } else {
                        let run_loop = CFRunLoopGetCurrent();
                        CFRunLoopAddSource(run_loop, source, kCFRunLoopCommonModes);
                        CGEventTapEnable(tap, true);
                        true
                    }
                };
                if !added {
                    let _ = tx.send(false);
                    return;
                }
                let _ = tx.send(true);
                // SAFETY: runs this thread's run loop until the process exits.
                unsafe { CFRunLoopRun() };
            });
            if spawned.is_err() {
                return false;
            }
            rx.recv_timeout(std::time::Duration::from_millis(500)).unwrap_or(false)
        })
    }

    pub(super) fn click_tap_active() -> bool {
        *TAP_RESULT.get().unwrap_or(&false)
    }

    pub(super) fn take_clicks() -> Vec<ClickSample> {
        let mut queue = CLICKS.lock().unwrap_or_else(PoisonError::into_inner);
        queue.drain(..).collect()
    }

    pub(super) fn take_keys() -> Vec<KeySample> {
        let mut queue = KEYS.lock().unwrap_or_else(PoisonError::into_inner);
        queue.drain(..).collect()
    }

    pub(super) fn display_point(display_id: u32, x: f64, y: f64) -> Option<(f32, f32)> {
        // SAFETY: the display id comes from the display list; bounds only reads it.
        let bounds = unsafe { CGDisplayBounds(display_id) };
        if bounds.size.width <= 0.0 || bounds.size.height <= 0.0 {
            return None;
        }
        let nx = (x - bounds.origin.x) / bounds.size.width;
        let ny = (y - bounds.origin.y) / bounds.size.height;
        if !(0.0..=1.0).contains(&nx) || !(0.0..=1.0).contains(&ny) {
            return None;
        }
        Some((nx as f32, ny as f32))
    }

    pub(super) fn window_point(window_id: u32, x: f64, y: f64) -> Option<(f32, f32)> {
        super::sckit::window_point(window_id, x, y)
    }

    /// `kCGImageAlphaPremultipliedLast | kCGBitmapByteOrder32Big`: RGBA8 in memory.
    const RGBA8_BITMAP_INFO: u32 = 1 | (4 << 12);
    /// `kCGInterpolationLow`: fast scaling of the display grab, which runs every captured frame.
    const INTERPOLATION_LOW: i32 = 1;

    pub(super) fn set_stream_fps(fps: u32) {
        super::sckit::set_fps(fps);
    }

    pub(super) fn windows() -> Vec<super::WindowInfo> {
        super::sckit::windows()
    }

    pub(super) fn capture_window(window_id: u32, max_width: u32, max_height: u32, region: Option<[f32; 4]>) -> Result<ScreenFrame, String> {
        super::sckit::latest_window_frame(window_id, max_width, max_height, region)
    }

    /// The pointer in global display coordinates and whether the left button is down.
    pub(super) fn global_cursor() -> Option<(f64, f64, bool)> {
        // SAFETY: CGEventCreate(NULL) returns a new event describing the current pointer, or null.
        let event = unsafe { CGEventCreate(std::ptr::null_mut()) };
        if event.is_null() {
            return None;
        }
        // SAFETY: `event` is a live CGEvent checked above; the getter reads its location only.
        let point = unsafe { CGEventGetLocation(event) };
        // SAFETY: `event` was created by CGEventCreate and is released exactly once here.
        unsafe { CFRelease(event) };
        // SAFETY: reading the combined-session left button state has no pointer arguments.
        let down = unsafe { CGEventSourceButtonState(0, 0) };
        Some((point.x, point.y, down))
    }

    pub(super) fn cursor_on_display(display_id: u32) -> Option<(f32, f32, bool)> {
        let (px, py, down) = global_cursor()?;
        // SAFETY: the display id comes from the display list; bounds only reads it.
        let bounds = unsafe { CGDisplayBounds(display_id) };
        if bounds.size.width <= 0.0 || bounds.size.height <= 0.0 {
            return None;
        }
        let x = (px - bounds.origin.x) / bounds.size.width;
        let y = (py - bounds.origin.y) / bounds.size.height;
        if !(-0.02..=1.02).contains(&x) || !(-0.02..=1.02).contains(&y) {
            return None;
        }
        Some((x.clamp(0.0, 1.0) as f32, y.clamp(0.0, 1.0) as f32, down))
    }

    pub(super) fn cursor_on_window(window_id: u32) -> Option<(f32, f32, bool)> {
        super::sckit::cursor_on_window(window_id)
    }

    /// Scales `(w, h)` to fit inside `(max_w, max_h)` with its aspect kept, both sides even and
    /// at least 2 so every codec takes the picture.
    pub(super) fn fitted(w: u32, h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
        if w == 0 || h == 0 {
            return (2, 2);
        }
        let scale = (f64::from(max_w.max(2)) / f64::from(w)).min(f64::from(max_h.max(2)) / f64::from(h)).min(1.0);
        let even = |v: f64| -> u32 {
            let n = (v * scale).round() as i64;
            let n = n.clamp(2, i64::from(u32::MAX) / 2);
            ((n + 1) & !1) as u32
        };
        (even(f64::from(w)), even(f64::from(h)))
    }

    pub(super) fn screens() -> Vec<ScreenInfo> {
        let mut ids = [0u32; 16];
        let mut count = 0u32;
        // SAFETY: `ids` holds 16 entries and `count` is a valid out pointer; CoreGraphics writes
        // at most 16 display ids.
        let err = unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) };
        if err != 0 {
            return Vec::new();
        }
        let n = (count as usize).min(ids.len());
        let mut out = Vec::with_capacity(n);
        for &display in &ids[..n] {
            // SAFETY: `display` came from CGGetActiveDisplayList; the queries read its properties.
            let (w, h, main) = unsafe { (CGDisplayPixelsWide(display), CGDisplayPixelsHigh(display), CGDisplayIsMain(display) != 0) };
            if w == 0 || h == 0 {
                continue;
            }
            out.push(ScreenInfo {
                display_id: display,
                name: format!("Screen {display}"),
                width: u32::try_from(w).unwrap_or(u32::MAX),
                height: u32::try_from(h).unwrap_or(u32::MAX),
                main,
            });
        }
        out.sort_by_key(|s| !s.main);
        out
    }

    pub(super) fn capture_screen(display_id: u32, max_width: u32, max_height: u32, region: Option<[f32; 4]>) -> Result<ScreenFrame, String> {
        if let Ok(frame) = super::sckit::latest_frame(display_id, max_width, max_height, region) {
            return Ok(frame);
        }
        // SAFETY: CGDisplayCreateImage returns either null or an owned CGImage; it is released
        // below after it has been drawn or cropped.
        let full = unsafe { CGDisplayCreateImage(display_id) };
        if full.is_null() {
            return Err("no screen picture: allow FilmCraft in System Settings › Privacy & Security › Screen & System Audio Recording, then try again".into());
        }
        // SAFETY: `full` is a live CGImage checked above; the size getters only read it.
        let (fw, fh) = unsafe { (CGImageGetWidth(full), CGImageGetHeight(full)) };
        let (fw_u, fh_u) = (fw as u32, fh as u32);
        if fw_u == 0 || fh_u == 0 {
            // SAFETY: `full` is live and owned here.
            unsafe { CGImageRelease(full) };
            return Err("the display returned an empty picture".into());
        }
        // Fast path: read the display image's own pixels (BGRA, 8-bit, premultiplied first) and
        // crop/scale them directly. CoreGraphics' CPU bitmap context takes ~75 ms per 4K frame on
        // Retina displays; this loop takes a few milliseconds and keeps capture closer to real time.
        // SAFETY: all getters below only read the live CGImage.
        let (alpha, info, row_bytes) = unsafe { (CGImageGetAlphaInfo(full), CGImageGetBitmapInfo(full), CGImageGetBytesPerRow(full)) };
        let little = info & 0x7000 == 0x2000;
        if alpha == 2 && little {
            let (mut x, mut y, mut rw, mut rh) = (0.0f64, 0.0f64, 1.0f64, 1.0f64);
            if let Some([rx, ry, rrw, rrh]) = region {
                x = f64::from(rx).clamp(0.0, 1.0);
                y = f64::from(ry).clamp(0.0, 1.0);
                rw = f64::from(rrw).clamp(0.01, 1.0 - x.min(0.99));
                rh = f64::from(rrh).clamp(0.01, 1.0 - y.min(0.99));
            }
            let cx0 = (x * f64::from(fw_u)).floor().clamp(0.0, f64::from(fw_u.saturating_sub(1))) as usize;
            let cy0 = (y * f64::from(fh_u)).floor().clamp(0.0, f64::from(fh_u.saturating_sub(1))) as usize;
            let cw = ((rw * f64::from(fw_u)).round() as usize).max(1).min(fw.saturating_sub(cx0));
            let ch = ((rh * f64::from(fh_u)).round() as usize).max(1).min(fh.saturating_sub(cy0));
            let (ow, oh) = fitted(cw as u32, ch as u32, max_width, max_height);
            let (owu, ohu) = (ow as usize, oh as usize);
            // SAFETY: `full` is live; its data provider's copied CFData stays owned here until after
            // the copy below and is released before returning.
            let data = unsafe {
                let provider = CGImageGetDataProvider(full);
                if provider.is_null() { std::ptr::null_mut() } else { CGDataProviderCopyData(provider) }
            };
            if !data.is_null() {
                // SAFETY: `data` is a live CFData; the pointer stays valid until CFRelease below and
                // the copy loop reads only inside the image's rows and columns.
                let frame = unsafe {
                    let ptr = CFDataGetBytePtr(data);
                    let len = CFDataGetLength(data).max(0) as usize;
                    if ptr.is_null() || row_bytes == 0 || len < fh.saturating_sub(1).saturating_mul(row_bytes).saturating_add(fw.saturating_mul(4)) {
                        None
                    } else {
                        let mut out = vec![0u8; owu.saturating_mul(ohu).saturating_mul(4)];
                        let data = std::slice::from_raw_parts(ptr, len);
                        let box2 = cw == owu * 2 && ch == ohu * 2;
                        for oy in 0..ohu {
                            let drow = oy * owu * 4;
                            if box2 {
                                let sy = cy0 + oy * 2;
                                let (r0, r1) = (sy * row_bytes, (sy + 1) * row_bytes);
                                for ox in 0..owu {
                                    let s0 = cx0 + ox * 2;
                                    let (a, b, c, d) = ((r0 + s0 * 4), (r0 + (s0 + 1) * 4), (r1 + s0 * 4), (r1 + (s0 + 1) * 4));
                                    let di = drow + ox * 4;
                                    out[di] = ((u16::from(data[a]) + u16::from(data[b]) + u16::from(data[c]) + u16::from(data[d])) / 4) as u8;
                                    out[di + 1] =
                                        ((u16::from(data[a + 1]) + u16::from(data[b + 1]) + u16::from(data[c + 1]) + u16::from(data[d + 1])) / 4) as u8;
                                    out[di + 2] =
                                        ((u16::from(data[a + 2]) + u16::from(data[b + 2]) + u16::from(data[c + 2]) + u16::from(data[d + 2])) / 4) as u8;
                                    out[di + 3] = 255;
                                }
                            } else {
                                let sy = cy0 + (oy * ch / ohu).min(ch - 1);
                                let srow = sy * row_bytes;
                                for ox in 0..owu {
                                    let sx = cx0 + (ox * cw / owu).min(cw - 1);
                                    let si = srow + sx * 4;
                                    let di = drow + ox * 4;
                                    out[di] = data[si + 2];
                                    out[di + 1] = data[si + 1];
                                    out[di + 2] = data[si];
                                    out[di + 3] = 255;
                                }
                            }
                        }
                        Some(ScreenFrame { width: ow, height: oh, rgba: out })
                    }
                };
                // SAFETY: `data` came from CGDataProviderCopyData and is released exactly once.
                unsafe { CFRelease(data) };
                // SAFETY: `full` is live and owned here.
                unsafe { CGImageRelease(full) };
                if let Some(frame) = frame {
                    return Ok(frame);
                }
                return Err("the display picture had an unexpected layout".into());
            }
        }
        let mut image = full;
        if let Some([x, y, rw, rh]) = region {
            let x = f64::from(x).clamp(0.0, 1.0);
            let y = f64::from(y).clamp(0.0, 1.0);
            let rw = f64::from(rw).clamp(0.01, 1.0 - x.min(0.99));
            let rh = f64::from(rh).clamp(0.01, 1.0 - y.min(0.99));
            let rect = CGRect {
                origin: CGPoint { x: x * f64::from(fw_u), y: y * f64::from(fh_u) },
                size: CGSize { width: (rw * f64::from(fw_u)).max(1.0), height: (rh * f64::from(fh_u)).max(1.0) },
            };
            // SAFETY: `full` is a live CGImage and `rect` lies within its pixel bounds; the result
            // is a new owned CGImage or null.
            let cropped = unsafe { CGImageCreateWithImageInRect(full, rect) };
            if cropped.is_null() {
                // SAFETY: `full` is live and owned here.
                unsafe { CGImageRelease(full) };
                return Err("could not crop the screen picture to the chosen region".into());
            }
            // SAFETY: `full` is live and owned; `image` now owns the cropped image instead.
            unsafe { CGImageRelease(full) };
            image = cropped;
        }
        // SAFETY: `image` is a live CGImage checked above; the size getters only read it.
        let (src_w, src_h) = unsafe { (CGImageGetWidth(image), CGImageGetHeight(image)) };
        let (w, h) = fitted(u32::try_from(src_w).unwrap_or(0), u32::try_from(src_h).unwrap_or(0), max_width, max_height);
        let (wu, hu) = (w as usize, h as usize);
        let row_bytes = wu.checked_mul(4).ok_or("bad screen size")?;
        let len = row_bytes.checked_mul(hu).ok_or("bad screen size")?;
        let mut pixels = vec![0u8; len];
        // SAFETY: a device RGB colour space is created and released locally.
        let space = unsafe { CGColorSpaceCreateDeviceRGB() };
        if space.is_null() {
            // SAFETY: `image` is live and owned here.
            unsafe { CGImageRelease(image) };
            return Err("no RGB colour space for screen capture".into());
        }
        // SAFETY: the buffer is a fresh `w * h * 4` allocation and stays alive through the draw;
        // RGBA8_BITMAP_INFO maps a pixel to four bytes in R, G, B, A order.
        let context = unsafe { CGBitmapContextCreate(pixels.as_mut_ptr().cast::<c_void>(), wu, hu, 8, row_bytes, space, RGBA8_BITMAP_INFO) };
        if context.is_null() {
            // SAFETY: both objects are live and owned here.
            unsafe {
                CGColorSpaceRelease(space);
                CGImageRelease(image);
            }
            return Err("no bitmap context for screen capture".into());
        }
        // SAFETY: `context` is a live bitmap context over `pixels`, `image` a live CGImage; the
        // target rect is in its pixel grid.
        unsafe {
            CGContextSetInterpolationQuality(context, INTERPOLATION_LOW);
            CGContextDrawImage(context, CGRect { origin: CGPoint { x: 0.0, y: 0.0 }, size: CGSize { width: f64::from(w), height: f64::from(h) } }, image);
            CGContextRelease(context);
            CGColorSpaceRelease(space);
            CGImageRelease(image);
        }
        Ok(ScreenFrame { width: w, height: h, rgba: pixels })
    }

    /// The main display id, used by callers that want it before calling [`capture_screen`].
    #[allow(dead_code)]
    pub(super) fn main_display_id() -> u32 {
        // SAFETY: no arguments; CoreGraphics returns the main display's id.
        unsafe { CGMainDisplayID() }
    }

    fn display_id_of(source: &str) -> Option<u32> {
        match source.strip_prefix("screen:") {
            Some("main") | None => screens().into_iter().find(|s| s.main).map(|s| s.display_id),
            Some(text) => text.parse::<u32>().ok(),
        }
    }

    /// The latest retained ScreenCaptureKit frame of `source` (a display or window), scaled to
    /// fit the requested box and cropped to `region`, without copying its pixels into an RGBA Vec.
    pub(super) fn latest_buffer(source: &str, max_width: u32, max_height: u32, region: Option<[f32; 4]>) -> Result<CapturedBuffer, String> {
        if let Some(window_id) = source.strip_prefix("window:").and_then(|id| id.parse::<u32>().ok()) {
            return super::sckit::latest_window_buffer(window_id, max_width, max_height, region);
        }
        if let Some(display_id) = display_id_of(source) {
            return super::sckit::latest_display_buffer(display_id, max_width, max_height, region);
        }
        Err(format!("unknown screen capture source `{source}`"))
    }
}

/// ScreenCaptureKit continuous display stream: the OS sends frames as they change at the
/// configured interval instead of us calling the slow display-grab API once per frame. The
/// backend keeps one stream per source/size/region and hands the recorder or preview its latest
/// frame; when the system or permission refuses it, the caller falls back to CoreGraphics.
#[cfg(target_os = "macos")]
mod sckit {
    use super::{CapturedBuffer, PixelBufferRef, ScreenFrame, WindowInfo};

    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
    use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
    use std::time::{Duration, Instant};

    use block2::RcBlock;
    use dispatch2::{DispatchQueue, DispatchRetained};
    use objc2::rc::{Allocated, Retained};
    use objc2::runtime::{NSObjectProtocol, ProtocolObject};
    use objc2::{ClassType, DefinedClass, define_class, msg_send};
    use objc2_core_foundation::{CGPoint, CGRect, CGSize};
    use objc2_core_media::CMTime;
    use objc2_core_video::{
        CVImageBuffer, CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow, CVPixelBufferGetHeight, CVPixelBufferGetPixelFormatType,
        CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress, kCVPixelFormatType_32BGRA,
    };
    use objc2_foundation::{NSArray, NSError, NSObject};
    use objc2_screen_capture_kit::{SCContentFilter, SCShareableContent, SCStream, SCStreamConfiguration, SCStreamOutput, SCStreamOutputType, SCWindow};

    struct StreamShared {
        latest: Mutex<(u64, Option<CapturedBuffer>)>,
    }

    static STREAM_FPS: AtomicU32 = AtomicU32::new(30);
    /// Window frames in global display coordinates, refreshed when the stream or source list
    /// enumerates windows; the capture thread reads them every frame without calling
    /// ScreenCaptureKit again.
    static WINDOW_BOUNDS: Mutex<Vec<(u32, [f64; 4])>> = Mutex::new(Vec::new());

    fn remember_window(id: u32, frame: CGRect) {
        let bounds = [frame.origin.x, frame.origin.y, frame.size.width, frame.size.height];
        let mut list = lock(&WINDOW_BOUNDS);
        if let Some(slot) = list.iter_mut().find(|(wid, _)| *wid == id) {
            slot.1 = bounds;
        } else {
            list.push((id, bounds));
        }
    }

    pub(super) fn set_fps(fps: u32) {
        STREAM_FPS.store(fps.clamp(1, 60), Ordering::Relaxed);
    }

    define_class!(
        // SAFETY: NSObject has no subclassing requirements, and the class implements no `Drop`.
        #[unsafe(super(NSObject))]
        #[ivars = Arc<StreamShared>]
        #[name = "FilmCraftScreenCaptureOutput"]
        struct Output;

        // SAFETY: NSObjectProtocol has no additional requirements.
        unsafe impl NSObjectProtocol for Output {}

        // SAFETY: the callback runs on the stream's serial dispatch queue and only copies the
        // pixel buffer into the shared slot; it never panics or unwinds.
        unsafe impl SCStreamOutput for Output {
            #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
            fn stream_did_output_sample_buffer_of_type(
                &self,
                _stream: &SCStream,
                sample_buffer: &objc2_core_media::CMSampleBuffer,
                r#type: SCStreamOutputType,
            ) {
                if r#type != SCStreamOutputType::Screen {
                    return;
                }
                // SAFETY: `sample_buffer` is a live sample buffer borrowed for this callback.
                let Some(image) = (unsafe { sample_buffer.image_buffer() }) else {
                    return;
                };
                if CVPixelBufferGetPixelFormatType(&image) != kCVPixelFormatType_32BGRA {
                    return;
                }
                let w = CVPixelBufferGetWidth(&image);
                let h = CVPixelBufferGetHeight(&image);
                if w == 0 || h == 0 {
                    return;
                }
                let frame = CapturedBuffer {
                    width: w as u32,
                    height: h as u32,
                    buffer: Arc::new(PixelBufferRef(image)),
                };
                let shared = self.ivars();
                let mut slot = lock(&shared.latest);
                slot.0 = slot.0.wrapping_add(1);
                slot.1 = Some(frame);
            }
        }
    );

    fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
        m.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Converts a retained BGRA pixel buffer to the engine's RGBA order; only the CPU composition
    /// path and the preview call this, never the GPU capture path.
    fn buffer_to_rgba(captured: &CapturedBuffer) -> Option<ScreenFrame> {
        let buffer: &CVImageBuffer = &captured.buffer.0;
        let w = CVPixelBufferGetWidth(buffer);
        let h = CVPixelBufferGetHeight(buffer);
        let row = CVPixelBufferGetBytesPerRow(buffer);
        if w == 0 || h == 0 || row < w.checked_mul(4)? {
            return None;
        }
        // SAFETY: `buffer` is a live pixel buffer; a read-only lock makes its base address valid.
        if unsafe { CVPixelBufferLockBaseAddress(buffer, CVPixelBufferLockFlags::ReadOnly) } != 0 {
            return None;
        }
        let base = CVPixelBufferGetBaseAddress(buffer);
        let pixels = if base.is_null() {
            None
        } else {
            let len = row.checked_mul(h)?;
            // SAFETY: the locked pixel buffer owns `row * h` readable bytes at `base`.
            let src = unsafe { std::slice::from_raw_parts(base as *const u8, len) };
            let mut rgba = vec![0u8; w.checked_mul(h)?.checked_mul(4)?];
            for y in 0..h {
                let srow = &src[y * row..y * row + w * 4];
                let drow = &mut rgba[y * w * 4..(y + 1) * w * 4];
                for (s, d) in srow.as_chunks::<4>().0.iter().zip(drow.as_chunks_mut::<4>().0.iter_mut()) {
                    d[0] = s[2];
                    d[1] = s[1];
                    d[2] = s[0];
                    d[3] = 255;
                }
            }
            Some(ScreenFrame { width: w as u32, height: h as u32, rgba })
        };
        // SAFETY: the pixel buffer was locked read-only just above.
        unsafe {
            let _ = CVPixelBufferUnlockBaseAddress(buffer, CVPixelBufferLockFlags::ReadOnly);
        }
        pixels
    }

    /// Fits `(w, h)` into the requested box keeping the aspect, allowing upscaling: a Retina
    /// display reports 1920×1080 points but ScreenCaptureKit can deliver its native 4K pixels when
    /// asked for a 3840×2160 output.
    fn fit_capture(w: u32, h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
        if w == 0 || h == 0 {
            return (2, 2);
        }
        let scale = (f64::from(max_w.max(2)) / f64::from(w)).min(f64::from(max_h.max(2)) / f64::from(h));
        let even = |v: f64| -> u32 {
            let n = (v * scale).round() as i64;
            ((n.clamp(2, i64::from(u32::MAX) / 2) + 1) & !1) as u32
        };
        (even(f64::from(w)), even(f64::from(h)))
    }

    #[derive(Clone, Copy, PartialEq, Eq, Hash)]
    enum Target {
        Display(u32),
        Window(u32),
    }

    #[derive(Clone, Copy, PartialEq, Eq, Hash)]
    struct StreamKey {
        target: Target,
        width: u32,
        height: u32,
        fps: u32,
        /// The requested max box, so a 640×360 preview session is not reused for a 1080p take.
        max_box: (u32, u32),
        region: Option<[u32; 4]>,
    }

    struct Session {
        stream: Retained<SCStream>,
        _output: Retained<Output>,
        _queue: DispatchRetained<DispatchQueue>,
        shared: Arc<StreamShared>,
        consumed: AtomicU64,
        converted: Option<(u64, ScreenFrame)>,
        last_used: Instant,
    }

    // SAFETY: the Objective-C handles are only touched while holding the global session mutex
    // (or by ScreenCaptureKit's own dispatch queue through the shared state); the class is not
    // tied to a thread.
    unsafe impl Send for Session {}

    impl Drop for Session {
        fn drop(&mut self) {
            // SAFETY: `stream` is a live SCStream; stopping it asynchronously is safe on drop.
            unsafe {
                self.stream.stopCaptureWithCompletionHandler(None);
            }
        }
    }

    static SESSIONS: LazyLock<Mutex<HashMap<StreamKey, Session>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

    fn error_text(err: *mut NSError) -> String {
        if err.is_null() {
            return "ScreenCaptureKit returned an error".into();
        }
        // SAFETY: the callback hands us either null or a live NSError for its duration.
        let err: &NSError = unsafe { &*err };
        err.localizedDescription().to_string()
    }

    fn shareable_content() -> Result<Retained<SCShareableContent>, String> {
        let (tx, rx) = std::sync::mpsc::channel::<Result<usize, String>>();
        let block = RcBlock::new(move |content: *mut SCShareableContent, err: *mut NSError| {
            let result = if !err.is_null() {
                Err(error_text(err))
            } else if content.is_null() {
                Err("ScreenCaptureKit returned no shareable content".into())
            } else {
                // SAFETY: `content` is a live callback argument; retain it before sending the
                // pointer to the waiting thread.
                let retained = unsafe { Retained::retain(content) };
                retained.map(|r| Retained::into_raw(r) as usize).ok_or_else(|| "ScreenCaptureKit content was null".into())
            };
            let _ = tx.send(result);
        });
        // SAFETY: the block is a valid completion handler kept alive by ScreenCaptureKit for the
        // duration of the call.
        unsafe {
            SCShareableContent::getShareableContentWithCompletionHandler(&block);
        }
        let ptr = rx.recv_timeout(Duration::from_secs(5)).map_err(|_| "ScreenCaptureKit did not answer in time".to_string())??;
        // SAFETY: the pointer came from Retained::into_raw above with +1 retain count.
        unsafe { Retained::from_raw(ptr as *mut SCShareableContent) }.ok_or_else(|| "ScreenCaptureKit content was null".into())
    }

    fn open_window(content: &SCShareableContent, window_id: u32) -> Result<Retained<SCWindow>, String> {
        // SAFETY: `content` is live; the array holds SCWindow objects.
        let windows = unsafe { content.windows() };
        let mut found = None;
        for w in windows.iter() {
            // SAFETY: `w` is a live SCWindow.
            if unsafe { w.windowID() } == window_id {
                found = Some(w);
                break;
            }
        }
        found.ok_or_else(|| format!("no window {window_id}"))
    }

    fn open_display(content: &SCShareableContent, display_id: u32) -> Result<(Retained<objc2_screen_capture_kit::SCDisplay>, (f64, f64)), String> {
        // SAFETY: `content` is live; the array holds SCDisplay objects.
        let displays = unsafe { content.displays() };
        let mut found = None;
        for d in displays.iter() {
            // SAFETY: `d` is a live SCDisplay.
            if unsafe { d.displayID() } == display_id {
                found = Some(d);
                break;
            }
        }
        let display = found.ok_or_else(|| format!("no display {display_id}"))?;
        // SAFETY: `display` is live; its point dimensions define the source rect.
        let (dw, dh) = unsafe { (display.width().max(1) as f64, display.height().max(1) as f64) };
        Ok((display, (dw, dh)))
    }

    fn open_session(key: StreamKey) -> Result<Session, String> {
        let content = shareable_content()?;
        let (filter, source_size): (Retained<SCContentFilter>, (f64, f64)) = match key.target {
            Target::Display(display_id) => {
                let (display, size) = open_display(&content, display_id)?;
                // SAFETY: `display` is live and the empty array excludes no windows.
                let filter: Retained<SCContentFilter> = unsafe {
                    let alloc: Allocated<SCContentFilter> = msg_send![SCContentFilter::class(), alloc];
                    let windows = NSArray::<SCWindow>::new();
                    SCContentFilter::initWithDisplay_excludingWindows(alloc, &display, &windows)
                };
                (filter, size)
            }
            Target::Window(window_id) => {
                let window = open_window(&content, window_id)?;
                // SAFETY: `window` is a live SCWindow.
                let frame = unsafe { window.frame() };
                remember_window(window_id, frame);
                let size = (frame.size.width.max(1.0), frame.size.height.max(1.0));
                // SAFETY: `window` is live; a desktop-independent filter follows the window.
                let filter: Retained<SCContentFilter> = unsafe {
                    let alloc: Allocated<SCContentFilter> = msg_send![SCContentFilter::class(), alloc];
                    SCContentFilter::initWithDesktopIndependentWindow(alloc, &window)
                };
                (filter, size)
            }
        };
        let (dw, dh) = source_size;
        let (sx, sy, sw, sh) = match key.region {
            Some([x, y, w, h]) => {
                (f64::from(f32::from_bits(x)) * dw, f64::from(f32::from_bits(y)) * dh, f64::from(f32::from_bits(w)) * dw, f64::from(f32::from_bits(h)) * dh)
            }
            None => (0.0, 0.0, dw, dh),
        };
        // SAFETY: configuration is a fresh SCStreamConfiguration.
        let config = unsafe { SCStreamConfiguration::new() };
        // SAFETY: all setters only configure the fresh object.
        unsafe {
            config.setWidth(key.width as usize);
            config.setHeight(key.height as usize);
            config.setPixelFormat(kCVPixelFormatType_32BGRA);
            config.setMinimumFrameInterval(CMTime::new(1, key.fps.max(1) as i32));
            config.setShowsCursor(false);
            config.setCapturesAudio(false);
            config.setScalesToFit(true);
            config.setQueueDepth(5);
            if key.region.is_some() {
                config.setSourceRect(CGRect { origin: CGPoint { x: sx, y: sy }, size: CGSize { width: sw, height: sh } });
            }
        }
        let shared = Arc::new(StreamShared { latest: Mutex::new((0, None)) });
        // SAFETY: Output is a defined NSObject subclass with `Arc<StreamShared>` ivars.
        let output: Retained<Output> = unsafe {
            let alloc: Allocated<Output> = msg_send![Output::class(), alloc];
            let this = alloc.set_ivars(Arc::clone(&shared));
            msg_send![super(this), init]
        };
        // SAFETY: `filter` and `config` are live; no delegate is needed.
        let stream: Retained<SCStream> = unsafe {
            let alloc: Allocated<SCStream> = msg_send![SCStream::class(), alloc];
            SCStream::initWithFilter_configuration_delegate(alloc, &filter, &config, None)
        };
        let queue = DispatchQueue::new("filmcraft.screen-capture", None);
        let output_proto: &ProtocolObject<dyn SCStreamOutput> = ProtocolObject::from_ref(&*output);
        // SAFETY: `output` implements SCStreamOutput and stays retained in the session; `queue`
        // is a live serial dispatch queue.
        unsafe { stream.addStreamOutput_type_sampleHandlerQueue_error(output_proto, SCStreamOutputType::Screen, Some(&queue)) }
            .map_err(|e| e.localizedDescription().to_string())?;
        let (tx, rx) = std::sync::mpsc::channel::<Option<String>>();
        let block = RcBlock::new(move |err: *mut NSError| {
            let msg = if err.is_null() { None } else { Some(error_text(err)) };
            let _ = tx.send(msg);
        });
        // SAFETY: the block is a valid completion handler for the live stream.
        unsafe {
            stream.startCaptureWithCompletionHandler(Some(&block));
        }
        let started = rx.recv_timeout(Duration::from_secs(5)).map_err(|_| "ScreenCaptureKit did not start in time".to_string())?;
        if let Some(e) = started {
            return Err(e);
        }
        Ok(Session { stream, _output: output, _queue: queue, shared, consumed: AtomicU64::new(0), converted: None, last_used: Instant::now() })
    }

    /// Runs `f` with the latest retained frame of a continuous ScreenCaptureKit stream for this
    /// target/size/region, waiting briefly for a fresh frame when the screen is changing.
    fn with_latest<T>(
        target: Target,
        max_w: u32,
        max_h: u32,
        region: Option<[f32; 4]>,
        wait_fresh: bool,
        f: impl FnOnce(&mut Session, u64, CapturedBuffer) -> Result<T, String>,
    ) -> Result<T, String> {
        let region_key = region.map(|[x, y, w, h]| [x.to_bits(), y.to_bits(), w.to_bits(), h.to_bits()]);
        let fps = STREAM_FPS.load(Ordering::Relaxed).clamp(1, 60);
        let mut sessions = SESSIONS.lock().unwrap_or_else(PoisonError::into_inner);
        // Reuse the size of a matching session without enumerating content for every frame.
        let cached_size =
            sessions.iter().find(|(k, _)| k.target == target && k.region == region_key && k.max_box == (max_w, max_h)).map(|(k, _)| (k.width, k.height));
        let (width, height) = match cached_size {
            Some(sz) => sz,
            None => {
                let (sw, sh) = match target {
                    Target::Display(display_id) => {
                        let info = super::imp::screens().into_iter().find(|s| s.display_id == display_id).ok_or_else(|| "no such display".to_string())?;
                        if let Some([_x, _y, w, h]) = region {
                            (((f64::from(w) * f64::from(info.width)).round() as u32).max(2), ((f64::from(h) * f64::from(info.height)).round() as u32).max(2))
                        } else {
                            (info.width.max(2), info.height.max(2))
                        }
                    }
                    Target::Window(window_id) => {
                        let content = shareable_content()?;
                        let window = open_window(&content, window_id)?;
                        // SAFETY: `window` is a live SCWindow.
                        let frame = unsafe { window.frame() };
                        let (ww, wh) = (frame.size.width.max(1.0), frame.size.height.max(1.0));
                        if let Some([_x, _y, w, h]) = region {
                            (((ww * f64::from(w)).round() as u32).max(2), ((wh * f64::from(h)).round() as u32).max(2))
                        } else {
                            (ww.round().max(2.0) as u32, wh.round().max(2.0) as u32)
                        }
                    }
                };
                fit_capture(sw, sh, max_w, max_h)
            }
        };
        let key = StreamKey { target, width, height, fps, max_box: (max_w, max_h), region: region_key };
        if !sessions.contains_key(&key) {
            // A new fps replaces the streams for this target/box; other targets (layers of a scene)
            // keep their own live streams.
            sessions.retain(|k, _| !(k.target == target && k.region == region_key && k.max_box == (max_w, max_h)));
            let session = open_session(key)?;
            sessions.insert(key, session);
        }
        let now = Instant::now();
        sessions.retain(|k, s| *k == key || now.duration_since(s.last_used) < Duration::from_secs(60));
        while sessions.len() > 16 {
            let Some(oldest) = sessions.iter().filter(|(k, _)| **k != key).min_by_key(|(_, s)| s.last_used).map(|(k, _)| *k) else {
                break;
            };
            sessions.remove(&oldest);
        }
        let Some(session) = sessions.get_mut(&key) else {
            return Err("the screen stream did not start".into());
        };
        session.last_used = now;
        let start = Instant::now();
        loop {
            let (seq, captured) = {
                let slot = lock(&session.shared.latest);
                (slot.0, slot.1.clone())
            };
            let last = session.consumed.load(Ordering::Relaxed);
            let fresh = seq > last;
            let wait = if captured.is_some() { Duration::from_millis(50) } else { Duration::from_millis(1500) };
            if fresh || (!wait_fresh && captured.is_some()) || start.elapsed() >= wait {
                if let Some(captured) = captured {
                    if fresh {
                        session.consumed.store(seq, Ordering::Relaxed);
                    }
                    return f(session, seq, captured);
                }
                if start.elapsed() >= wait {
                    return Err("ScreenCaptureKit produced no frame in time".into());
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// The latest CPU RGBA frame of a continuous ScreenCaptureKit stream.
    fn latest_target(target: Target, max_w: u32, max_h: u32, region: Option<[f32; 4]>) -> Result<ScreenFrame, String> {
        with_latest(target, max_w, max_h, region, true, |session, seq, captured| {
            if let Some((cseq, frame)) = &session.converted
                && *cseq == seq
            {
                return Ok(frame.clone());
            }
            let frame = buffer_to_rgba(&captured).ok_or_else(|| "ScreenCaptureKit returned an unreadable frame".to_string())?;
            session.converted = Some((seq, frame.clone()));
            Ok(frame)
        })
    }

    /// The latest retained pixel buffer of a continuous ScreenCaptureKit stream, without copying.
    fn latest_target_buffer(target: Target, max_w: u32, max_h: u32, region: Option<[f32; 4]>) -> Result<CapturedBuffer, String> {
        with_latest(target, max_w, max_h, region, false, |_session, _seq, captured| Ok(captured))
    }

    pub(super) fn latest_frame(display_id: u32, max_w: u32, max_h: u32, region: Option<[f32; 4]>) -> Result<ScreenFrame, String> {
        latest_target(Target::Display(display_id), max_w, max_h, region)
    }

    pub(super) fn latest_window_frame(window_id: u32, max_w: u32, max_h: u32, region: Option<[f32; 4]>) -> Result<ScreenFrame, String> {
        latest_target(Target::Window(window_id), max_w, max_h, region)
    }

    pub(super) fn latest_display_buffer(display_id: u32, max_w: u32, max_h: u32, region: Option<[f32; 4]>) -> Result<CapturedBuffer, String> {
        latest_target_buffer(Target::Display(display_id), max_w, max_h, region)
    }

    pub(super) fn latest_window_buffer(window_id: u32, max_w: u32, max_h: u32, region: Option<[f32; 4]>) -> Result<CapturedBuffer, String> {
        latest_target_buffer(Target::Window(window_id), max_w, max_h, region)
    }

    /// The on-screen titled windows that can be captured.
    pub(super) fn windows() -> Vec<WindowInfo> {
        let Ok(content) = shareable_content() else {
            return Vec::new();
        };
        // SAFETY: `content` is live; the array holds SCWindow objects.
        let list = unsafe { content.windows() };
        let mut out = Vec::new();
        for w in list.iter() {
            // SAFETY: `w` is a live SCWindow; the getters only read it.
            let (on_screen, layer, id, frame) = unsafe { (w.isOnScreen(), w.windowLayer(), w.windowID(), w.frame()) };
            if !on_screen || layer != 0 {
                continue;
            }
            // SAFETY: `w` is a live SCWindow; title may be nil.
            let title = unsafe { w.title() }.map(|t| t.to_string()).unwrap_or_default();
            if title.trim().is_empty() || frame.size.width < 32.0 || frame.size.height < 32.0 {
                continue;
            }
            remember_window(id, frame);
            // SAFETY: `w` is a live SCWindow and the application object is borrowed for the call.
            let application = unsafe { w.owningApplication().map(|app| app.applicationName().to_string()).unwrap_or_else(|| "Application".into()) };
            out.push(WindowInfo { id, title, application, width: frame.size.width.round().max(1.0) as u32, height: frame.size.height.round().max(1.0) as u32 });
            if out.len() >= 64 {
                break;
            }
        }
        out.sort_by(|a, b| a.application.to_lowercase().cmp(&b.application.to_lowercase()).then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase())));
        out
    }

    /// A global display point normalized to `window_id`'s cached frame, if inside it.
    pub(super) fn window_point(window_id: u32, px: f64, py: f64) -> Option<(f32, f32)> {
        let bounds = {
            let list = lock(&WINDOW_BOUNDS);
            list.iter().find(|(id, _)| *id == window_id).map(|(_, b)| *b)
        }?;
        let [x0, y0, w, h] = bounds;
        if w <= 0.0 || h <= 0.0 {
            return None;
        }
        let x = (px - x0) / w;
        let y = (py - y0) / h;
        if !(0.0..=1.0).contains(&x) || !(0.0..=1.0).contains(&y) {
            return None;
        }
        Some((x as f32, y as f32))
    }

    /// The cursor in normalized `window_id` coordinates, using the cached window frame.
    pub(super) fn cursor_on_window(window_id: u32) -> Option<(f32, f32, bool)> {
        let (px, py, down) = super::imp::global_cursor()?;
        let (x, y) = window_point(window_id, px, py)?;
        Some((x, y, down))
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use super::{ClickSample, ScreenFrame, ScreenInfo, WindowInfo};

    pub(super) fn screens() -> Vec<ScreenInfo> {
        Vec::new()
    }

    pub(super) fn set_stream_fps(_fps: u32) {}

    pub(super) fn windows() -> Vec<WindowInfo> {
        Vec::new()
    }

    pub(super) fn capture_screen(_display_id: u32, _max_width: u32, _max_height: u32, _region: Option<[f32; 4]>) -> Result<ScreenFrame, String> {
        Err("screen capture is not available on this system yet".into())
    }

    pub(super) fn capture_window(_window_id: u32, _max_width: u32, _max_height: u32, _region: Option<[f32; 4]>) -> Result<ScreenFrame, String> {
        Err("window capture is not available on this system yet".into())
    }

    pub(super) fn cursor_on_display(_display_id: u32) -> Option<(f32, f32, bool)> {
        None
    }

    pub(super) fn cursor_on_window(_window_id: u32) -> Option<(f32, f32, bool)> {
        None
    }

    pub(super) fn start_click_tap() -> bool {
        false
    }

    pub(super) fn click_tap_active() -> bool {
        false
    }

    pub(super) fn take_clicks() -> Vec<ClickSample> {
        Vec::new()
    }

    pub(super) fn take_keys() -> Vec<KeySample> {
        Vec::new()
    }

    pub(super) fn display_point(_display_id: u32, _x: f64, _y: f64) -> Option<(f32, f32)> {
        None
    }

    pub(super) fn window_point(_window_id: u32, _x: f64, _y: f64) -> Option<(f32, f32)> {
        None
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    #[test]
    fn key_labels_include_modifiers_and_skip_modifier_keys() {
        assert_eq!(super::imp::key_label(8, 0).as_deref(), Some("C"));
        assert_eq!(super::imp::key_label(8, (1 << 20) | (1 << 17)).as_deref(), Some("Cmd+Shift+C"));
        assert_eq!(super::imp::key_label(36, 0).as_deref(), Some("Return"));
        assert_eq!(super::imp::key_label(55, 0), None, "modifier-only presses are not callouts");
        assert_eq!(super::imp::key_label(999, 0), None, "unknown key codes are skipped");
    }

    #[test]
    fn fitted_keeps_the_aspect_and_even_sides() {
        let (w, h) = super::imp::fitted(1728, 1117, 1920, 1080);
        assert!(w <= 1920 && h <= 1080, "{w}x{h} fits the box");
        assert!((w as f64 / h as f64 - 1728.0 / 1117.0).abs() < 0.02, "{w}x{h} keeps the aspect");
        assert_eq!((w % 2, h % 2), (0, 0), "{w}x{h} is even");
    }
}
