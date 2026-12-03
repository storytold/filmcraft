#![cfg(windows)]

use std::{
    io::{BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    process::{Child, Command, Stdio},
    sync::Mutex,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde_json::{Value, json};
use winsafe::{self as w, co, prelude::Handle};

static NATIVE_UI_TEST_LOCK: Mutex<()> = Mutex::new(());

struct PhysicalInputLock;

impl PhysicalInputLock {
    fn acquire() -> Self {
        let mut message = w::MSG::default();
        let _ = w::PeekMessage(&mut message, None, 0, 0, co::PM::NOREMOVE);
        confine_pointer_to(w::GetCursorPos().expect("read pointer before confining it"));
        Self
    }
}

struct PointerRestore {
    position: w::POINT,
    clip: w::RECT,
}

impl PointerRestore {
    fn capture() -> Self {
        Self { position: w::GetCursorPos().expect("save desktop pointer position"), clip: w::GetClipCursor().expect("save pointer clip region") }
    }
}

impl Drop for PointerRestore {
    fn drop(&mut self) {
        button(false);
        key(co::VK::LSHIFT, false);
        key(co::VK::RSHIFT, false);
        let _ = w::ClipCursor(Some(&self.clip));
        let _ = w::SetCursorPos(self.position.x, self.position.y);
    }
}

struct NativeApp {
    child: Child,
    port: u16,
    token: String,
    data_dir: std::path::PathBuf,
}

impl NativeApp {
    fn launch() -> Self {
        button(false);
        key(co::VK::LSHIFT, false);
        key(co::VK::RSHIFT, false);
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("reserve a local control port");
        let port = listener.local_addr().expect("read the reserved port").port();
        drop(listener);
        let unique = SystemTime::now().duration_since(UNIX_EPOCH).expect("read the current time").as_nanos();
        let token = format!("{unique:032x}{:032x}", u128::from(std::process::id()));
        let data_dir = std::env::temp_dir().join(format!("filmcraft-native-alt-cursor-{}-{unique:x}", std::process::id()));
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
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if app.try_request("ui.inspect", json!({})).is_some_and(|reply| reply["ok"] == true) {
                break;
            }
            assert!(app.child.try_wait().expect("check app startup").is_none(), "FilmCraft exited before exposing its control channel");
            assert!(Instant::now() < deadline, "FilmCraft did not expose its control channel within 30 seconds");
            thread::sleep(Duration::from_millis(50));
        }
        app.request("engine.execute", json!({"command":"file.newSequence","params":{"name":"Alternate cursor probe","video":12,"audio":12}}));
        app
    }

    fn request(&self, method: &str, params: Value) -> Value {
        let reply = self.try_request(method, params).unwrap_or_else(|| panic!("{method} request failed"));
        assert_eq!(reply["ok"], true, "{method} request rejected: {reply}");
        reply["result"].clone()
    }

    fn try_request(&self, method: &str, params: Value) -> Option<Value> {
        let address = format!("127.0.0.1:{}", self.port).parse().ok()?;
        let mut stream = TcpStream::connect_timeout(&address, Duration::from_millis(300)).ok()?;
        stream.set_read_timeout(Some(Duration::from_secs(10))).ok()?;
        writeln!(stream, "{}", json!({"id":1,"token":self.token,"method":method,"params":params})).ok()?;
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).ok()?;
        serde_json::from_str(&line).ok()
    }

    fn rect(&self, id: &str) -> [f32; 4] {
        let elements = self.request("ui.elements", json!({"prefix":id}));
        let element = elements
            .as_array()
            .and_then(|items| items.iter().find(|item| item["id"] == id))
            .unwrap_or_else(|| panic!("missing visible element {id}: {elements}"));
        let rect = element["rect"].as_array().unwrap_or_else(|| panic!("element {id} has no rectangle: {element}"));
        assert_eq!(rect.len(), 4);
        std::array::from_fn(|index| rect[index].as_f64().expect("rectangle coordinate is numeric") as f32)
    }
}

impl Drop for NativeApp {
    fn drop(&mut self) {
        button(false);
        key(co::VK::LSHIFT, false);
        key(co::VK::RSHIFT, false);
        let _ = self.try_request("app.quit", json!({}));
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.data_dir);
    }
}

fn native_coordinate_scale(hwnd: &w::HWND, ui_state: &Value) -> f64 {
    let client = hwnd.GetClientRect().expect("read native client dimensions");
    let ui_width = ui_state["window"][0].as_f64().expect("UI reports a logical window width");
    let ui_height = ui_state["window"][1].as_f64().expect("UI reports a logical window height");
    let scale_x = f64::from(client.right - client.left) / ui_width;
    let scale_y = f64::from(client.bottom - client.top) / ui_height;
    assert!(scale_x.is_finite() && scale_x > 0.0 && scale_y.is_finite() && scale_y > 0.0, "native pointer coordinate scale is positive: {scale_x}x{scale_y}");
    assert!((scale_x - scale_y).abs() < 0.02, "native client-to-UI coordinate scale is consistent: {scale_x}x{scale_y}");
    (scale_x + scale_y) * 0.5
}

fn client_point(hwnd: &w::HWND, point: egui::Pos2, coordinate_scale: f64) -> w::POINT {
    let origin = hwnd.ClientToScreen(w::POINT::default()).expect("map client origin to desktop pixels");
    w::POINT { x: origin.x + (f64::from(point.x) * coordinate_scale).round() as i32, y: origin.y + (f64::from(point.y) * coordinate_scale).round() as i32 }
}

fn move_pointer(hwnd: &w::HWND, point: egui::Pos2, coordinate_scale: f64) {
    send_native_pointer_with_flags(client_point(hwnd, point, coordinate_scale), co::MOUSEEVENTF::MOVE | co::MOUSEEVENTF::ABSOLUTE);
}

fn send_native_pointer_with_flags(target: w::POINT, flags: co::MOUSEEVENTF) {
    confine_pointer_to(target);
    let width = w::GetSystemMetrics(co::SM::CXSCREEN).max(2);
    let height = w::GetSystemMetrics(co::SM::CYSCREEN).max(2);
    let dx = (i64::from(target.x).clamp(0, i64::from(width - 1)) * 65_535 / i64::from(width - 1)) as i32;
    let dy = (i64::from(target.y).clamp(0, i64::from(height - 1)) * 65_535 / i64::from(height - 1)) as i32;
    let sent = w::SendInput(&[w::HwKbMouse::Mouse(w::MOUSEINPUT { dx, dy, dwFlags: flags, ..Default::default() })]).expect("send a native mouse input event");
    assert_eq!(sent, 1, "Windows accepted the native mouse move");
    let actual = w::GetCursorPos().expect("read the native pointer after moving it");
    assert!(
        (actual.x - target.x).abs() <= 1 && (actual.y - target.y).abs() <= 1,
        "Windows moved near the intended native slider point ({}, {}): actual ({}, {})",
        target.x,
        target.y,
        actual.x,
        actual.y
    );
}

fn confine_pointer_to(point: w::POINT) {
    let _ = w::ClipCursor(Some(&w::RECT { left: point.x - 1, top: point.y - 1, right: point.x + 2, bottom: point.y + 2 }));
}

fn move_native_delta(_hwnd: &w::HWND, dx_points: f32, dy_points: f32, coordinate_scale: f64) {
    let current = w::GetCursorPos().expect("read the native pointer before the next physical delta");
    let target = w::POINT {
        x: current.x + (f64::from(dx_points) * coordinate_scale).round() as i32,
        y: current.y + (f64::from(dy_points) * coordinate_scale).round() as i32,
    };
    send_native_pointer_with_flags(target, co::MOUSEEVENTF::MOVE | co::MOUSEEVENTF::ABSOLUTE);
    assert!(w::GetAsyncKeyState(co::VK::LBUTTON), "the native primary button remains held during a relative pointer move");
}

fn inspect_pointer_hovered(app: &NativeApp, point: egui::Pos2, label: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut state = app.request("ui.inspect", json!({}));
    loop {
        if let Some(hover) = state["pointerHoverPos"].as_array()
            && let (Some(x), Some(y)) = (hover.first().and_then(Value::as_f64), hover.get(1).and_then(Value::as_f64))
            && (x - f64::from(point.x)).abs() <= 2.0
            && (y - f64::from(point.y)).abs() <= 2.0
        {
            return state;
        }
        assert!(
            Instant::now() < deadline,
            "FilmCraft did not report the intended pointer position at {label}: expected ({}, {}), pointer {:?}, focused {:?}",
            point.x,
            point.y,
            state["pointerHoverPos"],
            state["input"]["nativeWindowFocused"]
        );
        thread::sleep(Duration::from_millis(8));
        state = app.request("ui.inspect", json!({}));
    }
}

fn wait_for_native_press(app: &NativeApp, point: egui::Pos2, label: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let state = app.request("ui.inspect", json!({}));
        let press_origin = state["pointerPressOrigin"].as_array();
        let press_started_at_point = press_origin.is_some_and(|position| {
            position.first().and_then(Value::as_f64).is_some_and(|x| (x - f64::from(point.x)).abs() <= 2.0)
                && position.get(1).and_then(Value::as_f64).is_some_and(|y| (y - f64::from(point.y)).abs() <= 2.0)
        });
        if state["input"]["primaryButtonDown"] == true && press_started_at_point {
            return state;
        }
        assert!(Instant::now() < deadline, "FilmCraft did not register the primary press at the initial {label} position {point:?}: {state}");
        thread::sleep(Duration::from_millis(8));
    }
}

fn wait_for_modifier(app: &NativeApp, modifier: &str, label: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let state = app.request("ui.inspect", json!({}));
        if state["input"][modifier] == true {
            return state;
        }
        assert!(Instant::now() < deadline, "FilmCraft did not receive native {modifier} for {label}: {state}");
        thread::sleep(Duration::from_millis(8));
    }
}

fn button(pressed: bool) {
    let flags = if pressed { co::MOUSEEVENTF::LEFTDOWN } else { co::MOUSEEVENTF::LEFTUP };
    let sent = w::SendInput(&[w::HwKbMouse::Mouse(w::MOUSEINPUT { dwFlags: flags, ..Default::default() })]).expect("send native mouse button input");
    assert_eq!(sent, 1);
}

fn key(key: co::VK, pressed: bool) {
    let flags = if pressed { co::KEYEVENTF::NoValue } else { co::KEYEVENTF::KEYUP };
    let sent = w::SendInput(&[w::HwKbMouse::Kb(w::KEYBDINPUT { wVk: key, dwFlags: flags, ..Default::default() })]).expect("send native key input");
    assert_eq!(sent, 1);
}

fn activate_window(hwnd: &w::HWND) {
    let current_thread = w::GetCurrentThreadId();
    let target_thread = hwnd.GetWindowThreadProcessId().0;
    let foreground = w::HWND::GetForegroundWindow();
    let foreground_thread = foreground.as_ref().map_or(current_thread, |window| window.GetWindowThreadProcessId().0);
    w::AttachThreadInput(current_thread, foreground_thread, true).expect("attach the test input queue to the foreground window");
    w::AttachThreadInput(current_thread, target_thread, true).expect("attach the test input queue to FilmCraft");
    assert!(hwnd.SetForegroundWindow(), "activate the native FilmCraft window");
    hwnd.SetActiveWindow().expect("activate FilmCraft's native input queue");
    let _ = hwnd.SetFocus();
    w::AttachThreadInput(current_thread, target_thread, false).expect("detach the test input queue from FilmCraft");
    w::AttachThreadInput(current_thread, foreground_thread, false).expect("detach the test input queue from the foreground window");
}

fn prepare_maximized_window(app: &NativeApp) -> (w::HWND, f64, f64) {
    let mut window = None;
    w::EnumWindows(|hwnd| {
        let (_, owner) = hwnd.GetWindowThreadProcessId();
        if window.is_none() && owner == app.child.id() && hwnd.IsWindowVisible() && hwnd.GetWindowText().is_ok_and(|title| title.starts_with("FilmCraft")) {
            window = Some(hwnd);
        }
        true
    })
    .expect("enumerate FilmCraft windows");
    let hwnd = window.expect("find FilmCraft's visible native window");
    hwnd.ShowWindow(co::SW::SHOWMAXIMIZED);
    assert!(hwnd.IsZoomed(), "the native test window remains maximized");
    hwnd.BringWindowToTop().expect("raise the maximized FilmCraft window");
    hwnd.SetWindowPos(
        w::HwndPlace::Place(co::HWND_PLACE::TOPMOST),
        w::POINT::default(),
        w::SIZE::default(),
        co::SWP::SHOWWINDOW | co::SWP::NOSIZE | co::SWP::NOMOVE,
    )
    .expect("raise the maximized FilmCraft window");
    activate_window(&hwnd);

    let initial = app.request("ui.inspect", json!({}));
    let initial_ppp = initial["pixelsPerPoint"].as_f64().expect("native UI reports pixels per point");
    assert!(initial_ppp.is_finite() && initial_ppp > 0.0);
    let client = hwnd.GetClientRect().expect("read maximized client dimensions");
    app.request(
        "ui.resize",
        json!({
            "width": f64::from(client.right - client.left) / initial_ppp,
            "height": f64::from(client.bottom - client.top) / initial_ppp
        }),
    );
    let expected_width = f64::from(client.right - client.left) / initial_ppp;
    let expected_height = f64::from(client.bottom - client.top) / initial_ppp;
    let resized = wait_for_ui_window_size(app, expected_width, expected_height);
    hwnd.SetWindowPos(
        w::HwndPlace::Place(co::HWND_PLACE::TOPMOST),
        w::POINT::default(),
        w::SIZE::default(),
        co::SWP::SHOWWINDOW | co::SWP::NOSIZE | co::SWP::NOMOVE,
    )
    .expect("raise the maximized FilmCraft window after matching its client size");
    assert!(hwnd.IsZoomed(), "synchronizing egui dimensions keeps the native window maximized");
    activate_window(&hwnd);
    // A UI focus command alone does not make Windows deliver native pointer input to the app
    // under the test runner. Activate it with a real click, as a desktop user would.
    let origin = hwnd.ClientToScreen(w::POINT::default()).expect("map client origin to desktop pixels");
    let activation_point = w::POINT::with(origin.x + 40, origin.y + 40);
    confine_pointer_to(activation_point);
    w::SetCursorPos(activation_point.x, activation_point.y).expect("move to a neutral point in the app window");
    let hit_window = w::HWND::WindowFromPoint(activation_point).expect("find the window under the activation point");
    assert_eq!(hit_window.GetWindowThreadProcessId().1, app.child.id(), "the activation point lands inside the test app");
    button(true);
    thread::sleep(Duration::from_millis(25));
    button(false);
    activate_window(&hwnd);
    let foreground_deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if w::HWND::GetForegroundWindow().is_some_and(|window| window.GetWindowThreadProcessId().1 == app.child.id()) {
            break;
        }
        assert!(Instant::now() < foreground_deadline, "FilmCraft's native window did not become foreground after the activation click");
        thread::sleep(Duration::from_millis(10));
    }
    // A failed prior native test can leave the process-wide Shift state held. Reset it here so
    // every alternate-drag check sends a fresh key-down event to FilmCraft.
    key(co::VK::LSHIFT, false);
    let shift_reset_deadline = Instant::now() + Duration::from_secs(1);
    loop {
        let state = app.request("ui.inspect", json!({}));
        if !w::GetAsyncKeyState(co::VK::LSHIFT) && state["input"]["modifiers"]["shift"] != true {
            break;
        }
        assert!(Instant::now() < shift_reset_deadline, "FilmCraft did not release the native Shift state before the drag test: {state}");
        thread::sleep(Duration::from_millis(8));
    }
    let pixels_per_point = resized["pixelsPerPoint"].as_f64().expect("resized native UI reports pixels per point");
    assert!(pixels_per_point.is_finite() && pixels_per_point > 0.0);
    app.request("ui.focus", json!({}));
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let state = app.request("ui.inspect", json!({}));
        let foreground = w::HWND::GetForegroundWindow();
        let foreground_is_filmcraft = foreground.as_ref().is_some_and(|window| window.GetWindowThreadProcessId().1 == app.child.id());
        let pointer_at_activation_point = state["pointerHoverPos"].as_array().is_some_and(|point| {
            point.first().and_then(Value::as_f64).is_some_and(|x| (x - 40.0).abs() <= 2.0)
                && point.get(1).and_then(Value::as_f64).is_some_and(|y| (y - 40.0).abs() <= 2.0)
        });
        if foreground_is_filmcraft && pointer_at_activation_point {
            let coordinate_scale = native_coordinate_scale(&hwnd, &state);
            return (hwnd, pixels_per_point, coordinate_scale);
        }
        assert!(
            Instant::now() < deadline,
            "FilmCraft did not receive native pointer input: inspect {state}, foreground is FilmCraft {foreground_is_filmcraft}, foreground window {:?}, selected window {:?}",
            foreground.as_ref().and_then(|window| window.GetWindowText().ok()),
            hwnd.GetWindowText().ok()
        );
        let origin = hwnd.ClientToScreen(w::POINT::default()).expect("map client origin while restoring native focus");
        let neutral = w::POINT::with(origin.x + 40, origin.y + 40);
        confine_pointer_to(neutral);
        w::SetCursorPos(neutral.x, neutral.y).expect("move to FilmCraft's neutral focus point");
        button(true);
        thread::sleep(Duration::from_millis(20));
        button(false);
        activate_window(&hwnd);
        thread::sleep(Duration::from_millis(8));
    }
}

fn wait_for_ui_window_size(app: &NativeApp, width: f64, height: f64) -> Value {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let state = app.request("ui.inspect", json!({}));
        let size = state["window"].as_array().unwrap_or_else(|| panic!("FilmCraft did not report its UI window size: {state}"));
        let actual_width = size.first().and_then(Value::as_f64).expect("FilmCraft UI width is numeric");
        let actual_height = size.get(1).and_then(Value::as_f64).expect("FilmCraft UI height is numeric");
        if (actual_width - width).abs() <= 2.0 && (actual_height - height).abs() <= 2.0 {
            return state;
        }
        assert!(
            Instant::now() < deadline,
            "FilmCraft UI size did not settle to the native client area: expected ({width}, {height}), got ({actual_width}, {actual_height})"
        );
        thread::sleep(Duration::from_millis(12));
    }
}

#[test]
fn windows_alternate_drag_hides_the_native_cursor_on_every_slider_handle() {
    let _serial = NATIVE_UI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _pointer_restore = PointerRestore::capture();
    let app = NativeApp::launch();
    let (hwnd, _pixels_per_point, coordinate_scale) = prepare_maximized_window(&app);
    let _input_lock = PhysicalInputLock::acquire();
    let zoom = app.rect("timeline.zoomBar");
    let zoom_y = zoom[1] + zoom[3] * 0.5;
    let mut handles = vec![
        ("timeline middle".to_owned(), egui::pos2(zoom[0] + zoom[2] * 0.5, zoom_y), egui::vec2(8.0, 0.0), "zoomBar"),
        ("timeline left edge".to_owned(), egui::pos2(zoom[0] + zoom[3] * 0.5, zoom_y), egui::vec2(8.0, 0.0), "zoomBar"),
        ("timeline right edge".to_owned(), egui::pos2(zoom[0] + zoom[2] - zoom[3] * 0.5, zoom_y), egui::vec2(-8.0, 0.0), "zoomBar"),
    ];
    for slider in ["video", "audio"] {
        let id = format!("timeline.trackSlider.{slider}");
        let rect = app.rect(&id);
        handles.push((format!("{slider} track middle"), egui::pos2(rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5), egui::vec2(0.0, 8.0), "trackSlider"));
        for edge in ["topCircle", "bottomCircle"] {
            let edge_id = format!("{id}.{edge}");
            let rect = app.rect(&edge_id);
            handles.push((format!("{slider} {edge}"), egui::pos2(rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5), egui::vec2(0.0, 8.0), "trackSlider"));
        }
    }

    for (label, start, activation_delta, drag_key) in handles {
        move_pointer(&hwnd, start, coordinate_scale);
        inspect_pointer_hovered(&app, start, &label);
        button(true);
        wait_for_native_press(&app, start, &label);
        key(co::VK::LSHIFT, true);
        wait_for_modifier(&app, "shiftDown", &label);
        move_native_delta(&hwnd, activation_delta.x, activation_delta.y, coordinate_scale);
        let drag_deadline = Instant::now() + Duration::from_millis(250);
        loop {
            let state = app.request("ui.inspect", json!({}));
            if state["timelineSliderDrag"][drag_key] == true {
                break;
            }
            assert!(Instant::now() < drag_deadline, "the native {label} drag did not activate before cursor visibility was checked: {state}");
            thread::sleep(Duration::from_millis(4));
        }

        let deadline = Instant::now() + Duration::from_millis(250);
        loop {
            let mut cursor = w::CURSORINFO::default();
            w::GetCursorInfo(&mut cursor).expect("read native Windows cursor state");
            if cursor.hCursor == w::HCURSOR::NULL || !cursor.flags.has(co::CURSOR::SHOWING) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "Windows kept the cursor visible during alternate drag on {label}: handle {:?}, flags {:?}",
                cursor.hCursor,
                cursor.flags
            );
            thread::sleep(Duration::from_millis(4));
        }
        button(false);
        key(co::VK::LSHIFT, false);
        app.request("ui.inspect", json!({}));
    }
}
