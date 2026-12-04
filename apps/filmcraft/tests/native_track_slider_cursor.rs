#![cfg(windows)]

use std::{
    io::{BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde_json::{Value, json};
use winsafe::{self as w, co, guard::DestroyCursorGuard, prelude::*};

static PHYSICAL_INPUT_TARGET: Mutex<Option<(i32, i32)>> = Mutex::new(None);

struct PhysicalInputLock {
    running: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl PhysicalInputLock {
    fn acquire() -> Self {
        let mut message = w::MSG::default();
        let _ = w::PeekMessage(&mut message, None, 0, 0, co::PM::NOREMOVE);
        confine_pointer_to(w::GetCursorPos().expect("read pointer before confining it"));
        let running = Arc::new(AtomicBool::new(true));
        let worker_running = Arc::clone(&running);
        let worker = thread::spawn(move || {
            while worker_running.load(Ordering::Acquire) {
                let target = *PHYSICAL_INPUT_TARGET.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some((x, y)) = target {
                    let clip = w::RECT { left: x, top: y, right: x + 1, bottom: y + 1 };
                    let _ = w::ClipCursor(Some(&clip));
                }
                thread::sleep(Duration::from_millis(1));
            }
        });
        Self { running, worker: Some(worker) }
    }
}

impl Drop for PhysicalInputLock {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        *PHYSICAL_INPUT_TARGET.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
}

struct DesktopApp {
    child: Child,
    port: u16,
    token: String,
    data_dir: std::path::PathBuf,
}

impl DesktopApp {
    fn launch() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("reserve a local control port");
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let unique = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let token = format!("{unique:032x}{:032x}", u128::from(std::process::id()));
        let data_dir = std::env::temp_dir().join(format!("filmcraft-native-cursor-{}-{unique:x}", std::process::id()));
        std::fs::create_dir_all(&data_dir).expect("create isolated app data directory");
        let child = Command::new(env!("CARGO_BIN_EXE_filmcraft"))
            .args(["--control", &port.to_string(), "--empty", "--no-recover", "--data-dir"])
            .arg(&data_dir)
            .env("FILMCRAFT_CONTROL_TOKEN", &token)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start FilmCraft with a native window and control listener");
        let mut app = Self { child, port, token, data_dir };
        app.wait_for_control();
        app.request("engine.execute", json!({"command": "file.newSequence", "params": {"name": "Cursor probe", "video": 3, "audio": 3}}));
        app.request("ui.set", json!({"timeline": {"videoTrackHeight": 24.0, "audioTrackHeight": 24.0}}));
        app.request("ui.focus", json!({}));
        app
    }

    fn wait_for_control(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Ok(reply) = self.try_request("ui.inspect", json!({}))
                && reply["ok"] == true
            {
                return;
            }
            if let Some(status) = self.child.try_wait().expect("check app startup") {
                panic!("FilmCraft exited before exposing its control channel: {status}");
            }
            assert!(Instant::now() < deadline, "FilmCraft did not expose its control channel within 30 seconds");
            thread::sleep(Duration::from_millis(50));
        }
    }

    fn request(&self, method: &str, params: Value) -> Value {
        let reply = self.try_request(method, params).unwrap_or_else(|error| panic!("{method} request failed: {error}"));
        assert_eq!(reply["ok"], true, "{method} request rejected: {reply}");
        reply["result"].clone()
    }

    fn try_request(&self, method: &str, params: Value) -> Result<Value, String> {
        let mut stream = TcpStream::connect_timeout(
            &format!("127.0.0.1:{}", self.port).parse().map_err(|error| format!("bad control address: {error}"))?,
            Duration::from_millis(300),
        )
        .map_err(|error| error.to_string())?;
        stream.set_read_timeout(Some(Duration::from_secs(10))).map_err(|error| error.to_string())?;
        writeln!(stream, "{}", json!({"id": 1, "token": self.token, "method": method, "params": params})).map_err(|error| error.to_string())?;
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).map_err(|error| error.to_string())?;
        serde_json::from_str(&line).map_err(|error| format!("invalid control reply {line:?}: {error}"))
    }

    fn circle(&self, id: &str) -> [f32; 4] {
        let elements = self.request("ui.elements", json!({"prefix": id}));
        let element = elements
            .as_array()
            .and_then(|items| items.iter().find(|item| item["id"] == id))
            .unwrap_or_else(|| panic!("no visible native UI element {id}: {elements}"));
        let rect = element["rect"].as_array().unwrap_or_else(|| panic!("element {id} has no rectangle: {element}"));
        assert_eq!(rect.len(), 4, "element {id} rectangle shape");
        std::array::from_fn(|index| rect[index].as_f64().expect("rectangle coordinate is numeric") as f32)
    }
}

impl Drop for DesktopApp {
    fn drop(&mut self) {
        let _ = self.try_request("app.quit", json!({}));
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.data_dir);
    }
}

fn main_window(process_id: u32) -> w::HWND {
    let mut result = None;
    w::EnumWindows(|hwnd| {
        let (_, owner) = hwnd.GetWindowThreadProcessId();
        if owner == process_id && hwnd.IsWindowVisible() && hwnd.GetWindowText().is_ok_and(|title| title.starts_with("FilmCraft")) {
            result = Some(hwnd);
        }
        true
    })
    .expect("enumerate native windows");
    result.expect("find FilmCraft's visible native window")
}

struct CursorCatalog {
    arrow: DestroyCursorGuard,
    hand: DestroyCursorGuard,
    resize: Vec<DestroyCursorGuard>,
}

impl CursorCatalog {
    fn load() -> Self {
        let app_instance = w::HINSTANCE::NULL;
        let arrow = app_instance.LoadCursor(w::IdIdcStr::Idc(co::IDC::ARROW)).expect("load the system arrow cursor");
        let hand = app_instance.LoadCursor(w::IdIdcStr::Idc(co::IDC::HAND)).expect("load the system hand cursor");
        let resize = [co::IDC::SIZENS, co::IDC::SIZEWE, co::IDC::SIZENWSE, co::IDC::SIZENESW, co::IDC::SIZEALL]
            .into_iter()
            .map(|id| app_instance.LoadCursor(w::IdIdcStr::Idc(id)).expect("load a system resize cursor"))
            .collect();
        Self { arrow, hand, resize }
    }
}

struct PointerRestore {
    position: w::POINT,
    clip: w::RECT,
    button_down: bool,
}

impl PointerRestore {
    fn button(&mut self, pressed: bool) {
        native_click(pressed);
        self.button_down = pressed;
    }
}

impl Drop for PointerRestore {
    fn drop(&mut self) {
        if self.button_down {
            native_click(false);
        }
        let _ = w::ClipCursor(Some(&self.clip));
        let _ = w::SetCursorPos(self.position.x, self.position.y);
    }
}

fn read_cursor() -> w::CURSORINFO {
    let mut info = w::CURSORINFO::default();
    w::GetCursorInfo(&mut info).expect("read current Windows cursor");
    info
}

fn assert_windows_hand(app: &DesktopApp, hwnd: &w::HWND, cursors: &CursorCatalog, pixels_per_point: f64, point: egui::Pos2, label: &str) {
    let inspected = app.request("ui.inspect", json!({}));
    let coordinate_scale = native_coordinate_scale(hwnd, &inspected);
    let origin = hwnd.ClientToScreen(w::POINT::default()).expect("map client origin to desktop pixels");
    let target =
        w::POINT { x: origin.x + (f64::from(point.x) * coordinate_scale).round() as i32, y: origin.y + (f64::from(point.y) * coordinate_scale).round() as i32 };
    native_move(target.x, target.y);
    let moved = w::GetCursorPos().expect("confirm native pointer movement");
    assert!((moved.x - target.x).abs() <= 1, "Windows missed the edge sample x coordinate at {label}: expected {}, got {}", target.x, moved.x);
    assert!((moved.y - target.y).abs() <= 1, "Windows missed the edge sample y coordinate at {label}: expected {}, got {}", target.y, moved.y);
    let hit_window = w::HWND::WindowFromPoint(target).expect("find native window under the sampled edge");
    let (_, hit_process) = hit_window.GetWindowThreadProcessId();
    assert_eq!(
        hit_process,
        app.child.id(),
        "native pointer missed FilmCraft at {label}: target ({}, {}), hit process {hit_process}, hit title {:?}",
        target.x,
        target.y,
        hit_window.GetWindowText()
    );
    // This confirms the Timeline hit test claims the native edge location in the real app frame.
    let mut inspected = app.request("ui.inspect", json!({}));
    let input_deadline = Instant::now() + Duration::from_millis(500);
    loop {
        let hover = inspected["pointerHoverPos"].as_array();
        let is_at_target = hover.is_some_and(|position| {
            position[0].as_f64().is_some_and(|x| (x - f64::from(point.x)).abs() <= 3.0)
                && position[1].as_f64().is_some_and(|y| (y - f64::from(point.y)).abs() <= 3.0)
        });
        if is_at_target || Instant::now() >= input_deadline {
            break;
        }
        thread::sleep(Duration::from_millis(8));
        inspected = app.request("ui.inspect", json!({}));
    }
    let hover = inspected["pointerHoverPos"].as_array().unwrap_or_else(|| panic!("FilmCraft did not report a native pointer position at {label}: {inspected}"));
    let hover_x = hover[0].as_f64().expect("hover x is numeric");
    let hover_y = hover[1].as_f64().expect("hover y is numeric");
    assert!(
        (hover_x - f64::from(point.x)).abs() <= 3.0 && (hover_y - f64::from(point.y)).abs() <= 3.0,
        "native-to-egui pointer mapping missed {label}: expected ({}, {}), app reports ({hover_x}, {hover_y}), screen ({}, {}), pixelsPerPoint {pixels_per_point}",
        point.x,
        point.y,
        target.x,
        target.y
    );
    assert_eq!(inspected["input"]["nativeWindowFocused"], true, "FilmCraft's native window lost focus while sampling {label}: {inspected}");
    assert_eq!(inspected["input"]["effectiveWindowFocused"], true, "egui lost focus while sampling {label}: {inspected}");
    let deadline = Instant::now() + Duration::from_millis(500);
    let mut current = read_cursor();
    let mut position = w::GetCursorPos().expect("read desktop pointer position");
    while Instant::now() < deadline {
        if (position.x - target.x).abs() <= 1 && (position.y - target.y).abs() <= 1 && current.hCursor == *cursors.hand {
            break;
        }
        thread::sleep(Duration::from_millis(8));
        current = read_cursor();
        position = w::GetCursorPos().expect("read desktop pointer position");
    }
    assert!(current.flags.has(co::CURSOR::SHOWING), "Windows reports a visible cursor at {label}");
    assert!((position.x - target.x).abs() <= 1, "Windows pointer missed requested x coordinate at {label}: expected {}, got {}", target.x, position.x);
    assert!((position.y - target.y).abs() <= 1, "Windows pointer missed requested y coordinate at {label}: expected {}, got {}", target.y, position.y);
    assert_ne!(current.hCursor, *cursors.arrow, "Windows is still displaying IDC_ARROW at {label}; native cursor handle {:?}", current.hCursor);
    assert!(cursors.resize.iter().all(|candidate| current.hCursor != **candidate), "Windows is displaying a resize cursor at {label}: {:?}", current.hCursor);
    assert_eq!(current.hCursor, *cursors.hand, "Windows must display IDC_HAND at {label}; got {:?} at ({}, {})", current.hCursor, position.x, position.y);
}

fn assert_circle_in_maximized_window(app: &DesktopApp, hwnd: &w::HWND, center: egui::Pos2, pixels_per_point: f64, label: &str) {
    let inspected = app.request("ui.inspect", json!({}));
    let coordinate_scale = native_coordinate_scale(hwnd, &inspected);
    let current_origin = hwnd.ClientToScreen(w::POINT::default()).expect("read native client origin");
    let current_target = w::POINT::with(
        current_origin.x + (f64::from(center.x) * coordinate_scale).round() as i32,
        current_origin.y + (f64::from(center.y) * coordinate_scale).round() as i32,
    );
    let client = hwnd.GetClientRect().expect("read maximized native client dimensions");
    let screen_width = w::GetSystemMetrics(co::SM::CXSCREEN);
    let screen_height = w::GetSystemMetrics(co::SM::CYSCREEN);
    assert!(hwnd.IsZoomed(), "FilmCraft's native test window must stay maximized while sampling {label}");
    assert!(
        (0..screen_width).contains(&current_target.x) && (0..screen_height).contains(&current_target.y),
        "{label} must be physically visible in the maximized test window: target ({}, {}), client bounds ({}, {}), display {screen_width}x{screen_height}, client origin ({}, {}), pixelsPerPoint {pixels_per_point}, client coordinate scale {coordinate_scale}",
        current_target.x,
        current_target.y,
        current_origin.x + client.right,
        current_origin.y + client.bottom,
        current_origin.x,
        current_origin.y
    );
}

fn native_coordinate_scale(hwnd: &w::HWND, ui_state: &Value) -> f64 {
    let client = hwnd.GetClientRect().expect("read native client dimensions");
    let ui_width = ui_state["window"][0].as_f64().expect("UI reports a logical window width");
    let ui_height = ui_state["window"][1].as_f64().expect("UI reports a logical window height");
    let scale_x = f64::from(client.right - client.left) / ui_width;
    let scale_y = f64::from(client.bottom - client.top) / ui_height;
    assert!(scale_x.is_finite() && scale_y.is_finite() && scale_x > 0.0 && scale_y > 0.0, "native client-to-UI scale is positive: {scale_x}x{scale_y}");
    assert!((scale_x - scale_y).abs() < 0.02, "native client-to-UI scale is consistent: {scale_x}x{scale_y}");
    (scale_x + scale_y) * 0.5
}

fn native_click(pressed: bool) {
    let flags = if pressed { co::MOUSEEVENTF::LEFTDOWN } else { co::MOUSEEVENTF::LEFTUP };
    let sent = w::SendInput(&[w::HwKbMouse::Mouse(w::MOUSEINPUT { dwFlags: flags, ..Default::default() })]).expect("send native mouse button input");
    assert_eq!(sent, 1, "Windows accepted native mouse button input");
}

fn native_move(x: i32, y: i32) {
    confine_pointer_to(w::POINT::with(x, y));
    let width = w::GetSystemMetrics(co::SM::CXSCREEN).saturating_sub(1).max(1);
    let height = w::GetSystemMetrics(co::SM::CYSCREEN).saturating_sub(1).max(1);
    let dx = (i64::from(x.clamp(0, width)) * 65_535 / i64::from(width)) as i32;
    let dy = (i64::from(y.clamp(0, height)) * 65_535 / i64::from(height)) as i32;
    let sent = w::SendInput(&[w::HwKbMouse::Mouse(w::MOUSEINPUT { dx, dy, dwFlags: co::MOUSEEVENTF::MOVE | co::MOUSEEVENTF::ABSOLUTE, ..Default::default() })])
        .expect("send native mouse movement");
    assert_eq!(sent, 1, "Windows accepted native mouse movement");
}

fn confine_pointer_to(point: w::POINT) {
    let clip = w::RECT { left: point.x, top: point.y, right: point.x + 1, bottom: point.y + 1 };
    *PHYSICAL_INPUT_TARGET.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some((point.x, point.y));
    let _ = w::ClipCursor(Some(&clip));
}

#[test]
fn windows_displays_the_hand_cursor_on_track_slider_edges_during_hover_click_and_drag() {
    let mut pointer = PointerRestore {
        position: w::GetCursorPos().expect("remember the desktop pointer position"),
        clip: w::GetClipCursor().expect("remember the current Windows pointer clip region"),
        button_down: false,
    };
    let app = DesktopApp::launch();
    let hwnd = main_window(app.child.id());
    // The app's control mode intentionally starts inactive. Maximize the actual native window,
    // matching the fullscreen layout where users operate the timeline.
    hwnd.ShowWindow(co::SW::SHOWMAXIMIZED);
    assert!(hwnd.IsZoomed(), "FilmCraft's native test window must open maximized before cursor sampling");
    hwnd.SetWindowPos(
        w::HwndPlace::Place(co::HWND_PLACE::TOPMOST),
        w::POINT::default(),
        w::SIZE::default(),
        co::SWP::SHOWWINDOW | co::SWP::NOACTIVATE | co::SWP::NOSIZE | co::SWP::NOMOVE,
    )
    .expect("show the maximized native window above other windows");
    let initial_inspect = app.request("ui.inspect", json!({}));
    let pixels_per_point = initial_inspect["pixelsPerPoint"].as_f64().expect("native UI reports pixels per point");
    let client = hwnd.GetClientRect().expect("read maximized native client dimensions");
    let native_width = f64::from(client.right - client.left) / pixels_per_point;
    let native_height = f64::from(client.bottom - client.top) / pixels_per_point;
    app.request("ui.resize", json!({"width": native_width, "height": native_height}));
    let resize_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let resized = app.request("ui.inspect", json!({}));
        let size = resized["window"].as_array().expect("native UI reports its client-sized layout");
        let width = size[0].as_f64().expect("native UI width is numeric");
        let height = size[1].as_f64().expect("native UI height is numeric");
        if (width - native_width).abs() <= 2.0 && (height - native_height).abs() <= 2.0 {
            break;
        }
        assert!(
            Instant::now() < resize_deadline,
            "FilmCraft's layout did not settle to the maximized native client size: expected ({native_width}, {native_height}), got ({width}, {height})"
        );
        thread::sleep(Duration::from_millis(12));
    }
    let fullscreen = app.request("ui.menu.invoke", json!({"id":"window.toggleFullScreen"}));
    assert_eq!(fullscreen["fullScreen"], true, "the native test window enters full-screen mode");
    wait_for_fullscreen_window(&hwnd);
    confine_pointer_to(w::GetCursorPos().expect("reapply pointer confinement after entering full-screen mode"));
    let resize_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let resized = app.request("ui.inspect", json!({}));
        let pixels_per_point = resized["pixelsPerPoint"].as_f64().expect("full-screen UI reports pixels per point");
        let fullscreen_client = hwnd.GetClientRect().expect("read full-screen native client dimensions");
        let client_width = f64::from(fullscreen_client.right - fullscreen_client.left);
        let client_height = f64::from(fullscreen_client.bottom - fullscreen_client.top);
        let fullscreen_width = f64::from(fullscreen_client.right - fullscreen_client.left) / pixels_per_point;
        let fullscreen_height = f64::from(fullscreen_client.bottom - fullscreen_client.top) / pixels_per_point;
        let size = resized["window"].as_array().expect("native UI reports its full-screen client layout");
        let width = size[0].as_f64().expect("native UI width is numeric");
        let height = size[1].as_f64().expect("native UI height is numeric");
        let reports_points = (width - fullscreen_width).abs() <= 2.0 && (height - fullscreen_height).abs() <= 2.0;
        let reports_pixels = (width - client_width).abs() <= 2.0 && (height - client_height).abs() <= 2.0;
        if reports_points || reports_pixels {
            break;
        }
        assert!(
            Instant::now() < resize_deadline,
            "FilmCraft's UI did not settle to full-screen dimensions: expected ({fullscreen_width}, {fullscreen_height}), got ({width}, {height})"
        );
        thread::sleep(Duration::from_millis(12));
    }
    let cursors = CursorCatalog::load();
    // Control mode opens inactive by design. A real click inside the topmost test window gives
    // Windows the same activation path as a user, which is required before checking WM_SETCURSOR.
    let client_origin = hwnd.ClientToScreen(w::POINT::default()).expect("map test window to desktop coordinates");
    let activation_point = w::POINT::with(client_origin.x + 40, client_origin.y + 40);
    confine_pointer_to(activation_point);
    w::SetCursorPos(activation_point.x, activation_point.y).expect("move into the test window to activate it");
    let hit_window = w::HWND::WindowFromPoint(activation_point).expect("find the native window at the activation click");
    assert_eq!(hit_window.GetWindowThreadProcessId().1, app.child.id(), "activation click must land in the FilmCraft test window");
    pointer.button(true);
    thread::sleep(Duration::from_millis(25));
    pointer.button(false);
    let foreground_deadline = Instant::now() + Duration::from_secs(2);
    let mut is_foreground = false;
    while Instant::now() < foreground_deadline {
        is_foreground = w::HWND::GetForegroundWindow().is_some_and(|window| window.GetWindowThreadProcessId().1 == app.child.id());
        if is_foreground {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(is_foreground, "FilmCraft's native window must be foreground before sampling its cursor");
    confine_pointer_to(w::GetCursorPos().expect("reapply pointer confinement after native window activation"));
    let _input_lock = PhysicalInputLock::acquire();
    hwnd.SetWindowPos(
        w::HwndPlace::Place(co::HWND_PLACE::TOPMOST),
        w::POINT::default(),
        w::SIZE::default(),
        co::SWP::SHOWWINDOW | co::SWP::NOACTIVATE | co::SWP::NOSIZE | co::SWP::NOMOVE,
    )
    .expect("keep the maximized FilmCraft test window above desktop overlays during cursor sampling");

    for (slider, edge) in [("video", "topCircle"), ("video", "bottomCircle"), ("audio", "topCircle"), ("audio", "bottomCircle")] {
        let id = format!("timeline.trackSlider.{slider}.{edge}");
        let rect = app.circle(&id);
        let center = egui::pos2(rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
        let inspected = app.request("ui.inspect", json!({}));
        let pixels_per_point = inspected["pixelsPerPoint"].as_f64().expect("native UI reports pixels per point");
        assert_circle_in_maximized_window(&app, &hwnd, center, pixels_per_point, &id);
        assert_windows_hand(&app, &hwnd, &cursors, pixels_per_point, center, &format!("{id} hover"));
        pointer.button(true);
        assert_windows_hand(&app, &hwnd, &cursors, pixels_per_point, center, &format!("{id} click"));
        assert_windows_hand(&app, &hwnd, &cursors, pixels_per_point, center + egui::vec2(1.0, 0.0), &format!("{id} drag"));
        pointer.button(false);
    }

    let zoom = app.circle("timeline.zoomBar");
    let zoom_height = zoom[3];
    let zoom_center_y = zoom[1] + zoom_height / 2.0;
    for (edge, x) in [("leftCircle", zoom[0] + zoom_height / 2.0), ("rightCircle", zoom[0] + zoom[2] - zoom_height / 2.0)] {
        let id = format!("timeline.zoomBar.{edge}");
        let center = egui::pos2(x, zoom_center_y);
        let inspected = app.request("ui.inspect", json!({}));
        let pixels_per_point = inspected["pixelsPerPoint"].as_f64().expect("native UI reports pixels per point");
        assert_circle_in_maximized_window(&app, &hwnd, center, pixels_per_point, &id);
        assert_windows_hand(&app, &hwnd, &cursors, pixels_per_point, center, &format!("{id} hover"));
        pointer.button(true);
        assert_windows_hand(&app, &hwnd, &cursors, pixels_per_point, center, &format!("{id} click"));
        pointer.button(false);
    }
}

fn wait_for_fullscreen_window(hwnd: &w::HWND) {
    let screen_width = w::GetSystemMetrics(co::SM::CXSCREEN);
    let screen_height = w::GetSystemMetrics(co::SM::CYSCREEN);
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let bounds = hwnd.GetWindowRect().expect("read the full-screen native window bounds");
        let width = bounds.right - bounds.left;
        let height = bounds.bottom - bounds.top;
        if (width - screen_width).abs() <= 2 && (height - screen_height).abs() <= 2 {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the headed FilmCraft window fills the full display: window {width}x{height}, display {screen_width}x{screen_height}"
        );
        thread::sleep(Duration::from_millis(12));
    }
}
