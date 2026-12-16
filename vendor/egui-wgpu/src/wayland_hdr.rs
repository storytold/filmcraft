//! Wayland output luminance and Vulkan swapchain metadata.
//! Adapted from storytold/lightcraft#1700, copyright 2026 ArtCraft Team and the LightCraft contributors.
//! SPDX-License-Identifier: MIT OR Apache-2.0

use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use core::time::Duration;
use std::ffi::OsStr;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::Instant;
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, backend::WaylandError, delegate_noop,
    protocol::{wl_callback, wl_output, wl_registry},
};
use wayland_protocols::wp::color_management::v1::client::{
    wp_color_management_output_v1::WpColorManagementOutputV1,
    wp_color_manager_v1::WpColorManagerV1,
    wp_image_description_info_v1::{self, WpImageDescriptionInfoV1},
    wp_image_description_v1::{self, WpImageDescriptionV1},
};
use winit::platform::wayland::MonitorHandleExtWayland as _;

/// Maximum time to wait for a Wayland color-management roundtrip before clearing
/// the pending slot so a retry or newly selected monitor can proceed.
const QUERY_TIMEOUT: Duration = Duration::from_secs(2);

/// Maximum number of concurrent in-flight Wayland query worker threads so repeated
/// roundtrip timeouts cannot accumulate unbounded blocked threads.
const MAX_IN_FLIGHT_WORKERS: usize = 2;

/// Backoff interval between non-blocking Wayland socket reads while waiting for a roundtrip
/// reply before [`QUERY_TIMEOUT`] expires.
const ROUNDTRIP_POLL_INTERVAL: Duration = Duration::from_millis(5);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Luminance {
    pub white: u32,
    max: u32,
    target: Option<u32>,
}

impl Luminance {
    pub fn headroom(self) -> Option<f32> {
        let max = self.target.unwrap_or(self.max);
        (self.white > 0 && max > 0).then(|| max as f32 / self.white as f32)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DisplaySocketError {
    /// `WAYLAND_SOCKET` is set: it is a one-shot inherited fd owned by the windowing layer
    /// and must not be consumed or removed from the process environment.
    InheritedWaylandSocket,
    /// `WAYLAND_DISPLAY` is missing or empty (for example when winit already consumed and
    /// removed a one-shot `WAYLAND_SOCKET`).
    MissingWaylandDisplay,
    /// `WAYLAND_DISPLAY` is relative and `XDG_RUNTIME_DIR` is missing or not absolute.
    MissingRuntimeDir,
}

impl DisplaySocketError {
    fn reason(self) -> &'static str {
        match self {
            Self::InheritedWaylandSocket => "inherited WAYLAND_SOCKET cannot be reopened safely",
            Self::MissingWaylandDisplay => {
                "WAYLAND_DISPLAY is unset (e.g. session launched with a one-shot WAYLAND_SOCKET)"
            }
            Self::MissingRuntimeDir => "XDG_RUNTIME_DIR is unset or not an absolute path",
        }
    }
}

fn resolve_display_socket_from(
    wayland_socket: Option<&OsStr>,
    wayland_display: Option<&OsStr>,
    runtime_dir: Option<&OsStr>,
) -> Result<PathBuf, DisplaySocketError> {
    if wayland_socket.is_some() {
        return Err(DisplaySocketError::InheritedWaylandSocket);
    }
    let Some(display) = wayland_display.filter(|value| !value.is_empty()) else {
        return Err(DisplaySocketError::MissingWaylandDisplay);
    };
    let display_path = Path::new(display);
    if display_path.is_absolute() {
        return Ok(display_path.to_path_buf());
    }
    let Some(runtime_dir) = runtime_dir.map(Path::new).filter(|path| path.is_absolute()) else {
        return Err(DisplaySocketError::MissingRuntimeDir);
    };
    Ok(runtime_dir.join(display_path))
}

fn resolve_display_socket() -> Result<PathBuf, DisplaySocketError> {
    resolve_display_socket_from(
        std::env::var_os("WAYLAND_SOCKET").as_deref(),
        std::env::var_os("WAYLAND_DISPLAY").as_deref(),
        std::env::var_os("XDG_RUNTIME_DIR").as_deref(),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QueryResult {
    Measured(Option<Luminance>),
    ConnectFailed,
}

struct PendingQuery {
    monitor: u32,
    started: Instant,
    rx: mpsc::Receiver<(u32, QueryResult)>,
}

struct WorkerGuard {
    in_flight: Arc<AtomicUsize>,
}

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        self.in_flight.fetch_sub(1, Ordering::AcqRel);
    }
}

#[derive(Default)]
pub(super) struct OutputQuery {
    monitor: Option<u32>,
    pending: Option<PendingQuery>,
    in_flight: Arc<AtomicUsize>,
    unsupported_socket: bool,
    warned_connect_failure: bool,
    warned_worker_cap: bool,
    pub levels: Option<Luminance>,
}

impl OutputQuery {
    fn try_acquire_worker_slot(&self) -> Option<WorkerGuard> {
        self.in_flight
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                (count < MAX_IN_FLIGHT_WORKERS).then_some(count + 1)
            })
            .ok()
            .map(|_| WorkerGuard {
                in_flight: Arc::clone(&self.in_flight),
            })
    }

    fn poll_pending(&mut self, current: Option<u32>, now: Instant) -> bool {
        let Some(pending) = &self.pending else {
            return false;
        };
        match pending.rx.try_recv() {
            Ok((id, result)) => {
                match result {
                    QueryResult::Measured(levels) => {
                        self.warned_connect_failure = false;
                        if current == Some(id) {
                            self.levels = levels;
                        }
                    }
                    QueryResult::ConnectFailed => {
                        if !self.warned_connect_failure {
                            self.warned_connect_failure = true;
                            log::warn!(
                                "Wayland HDR output luminance query could not connect to the \
                                 display socket (e.g. sandboxed session using an inherited \
                                 WAYLAND_SOCKET); falling back to SDR luminance."
                            );
                        }
                        if current == Some(id) {
                            self.levels = None;
                        }
                    }
                }
                self.pending = None;
                false
            }
            Err(mpsc::TryRecvError::Empty) => {
                let stale_monitor = current != Some(pending.monitor);
                let timed_out = now.saturating_duration_since(pending.started) >= QUERY_TIMEOUT;
                if timed_out || stale_monitor {
                    if timed_out {
                        log::warn!(
                            "Wayland HDR output luminance query timed out after {QUERY_TIMEOUT:?}; \
                             clearing pending slot."
                        );
                    }
                    self.pending = None;
                    false
                } else {
                    true
                }
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.pending = None;
                self.levels = None;
                false
            }
        }
    }

    fn step(
        &mut self,
        current: Option<u32>,
        now: Instant,
        mut spawn: impl FnMut(u32, WorkerGuard) -> Option<mpsc::Receiver<(u32, QueryResult)>>,
    ) -> Option<Luminance> {
        if current != self.monitor {
            self.monitor = current;
            self.levels = None;
        }
        if self.poll_pending(current, now) {
            return self.levels;
        }
        if let Some(id) = current {
            if let Some(guard) = self.try_acquire_worker_slot() {
                self.warned_worker_cap = false;
                if let Some(rx) = spawn(id, guard) {
                    self.pending = Some(PendingQuery {
                        monitor: id,
                        started: now,
                        rx,
                    });
                }
            } else if !self.warned_worker_cap {
                self.warned_worker_cap = true;
                log::warn!(
                    "Wayland HDR output luminance query reached the limit of \
                     {MAX_IN_FLIGHT_WORKERS} stalled workers; waiting for a worker to exit."
                );
            }
        }
        self.levels
    }

    pub fn read(&mut self, window: &winit::window::Window) -> Option<Luminance> {
        use winit::raw_window_handle::{HasWindowHandle as _, RawWindowHandle};
        let current = window
            .window_handle()
            .ok()
            .filter(|h| matches!(h.as_raw(), RawWindowHandle::Wayland(_)))
            .and_then(|_| window.current_monitor())
            .map(|m| m.native_id());
        if self.unsupported_socket {
            self.monitor = current;
            self.levels = None;
            return None;
        }
        let socket_path = if current.is_some() {
            match resolve_display_socket() {
                Ok(path) => Some(path),
                Err(err) => {
                    self.unsupported_socket = true;
                    self.monitor = current;
                    self.pending = None;
                    self.levels = None;
                    log::warn!(
                        "Wayland HDR output luminance queries are unsupported in this session: {}; \
                         falling back to SDR luminance.",
                        err.reason()
                    );
                    return None;
                }
            }
        } else {
            None
        };
        self.step(current, Instant::now(), move |id, guard| {
            let socket_path = socket_path.clone()?;
            let (tx, rx) = mpsc::channel();
            std::thread::Builder::new()
                .name("wayland-hdr-output".into())
                .spawn(move || {
                    let result = read_output(id, &socket_path);
                    let _ = tx.send((id, result));
                    drop(guard);
                })
                .is_ok()
                .then_some(rx)
        })
    }
}

#[derive(Default)]
struct State {
    id: u32,
    output: Option<wl_output::WlOutput>,
    manager: Option<WpColorManagerV1>,
    luminance: Luminance,
    done: bool,
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        s: &mut Self,
        reg: &wl_registry::WlRegistry,
        ev: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = ev
        {
            match interface.as_str() {
                "wl_output" if name == s.id => {
                    s.output = Some(reg.bind(name, version.min(4), qh, ()))
                }
                "wp_color_manager_v1" => s.manager = Some(reg.bind(name, version.min(2), qh, ())),
                _ => {}
            }
        }
    }
}
delegate_noop!(State: ignore wl_output::WlOutput);
delegate_noop!(State: ignore WpColorManagerV1);
delegate_noop!(State: ignore WpColorManagementOutputV1);

impl Dispatch<WpImageDescriptionV1, ()> for State {
    fn event(
        _: &mut Self,
        desc: &WpImageDescriptionV1,
        ev: wp_image_description_v1::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if matches!(
            ev,
            wp_image_description_v1::Event::Ready { .. }
                | wp_image_description_v1::Event::Ready2 { .. }
        ) {
            desc.get_information(qh, ());
        }
    }
}
impl Dispatch<WpImageDescriptionInfoV1, ()> for State {
    fn event(
        s: &mut Self,
        _: &WpImageDescriptionInfoV1,
        ev: wp_image_description_info_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use wp_image_description_info_v1::Event;
        match ev {
            Event::Luminances {
                max_lum,
                reference_lum,
                ..
            } => {
                s.luminance.max = max_lum;
                s.luminance.white = reference_lum;
            }
            Event::TargetLuminance { max_lum, .. } => s.luminance.target = Some(max_lum),
            Event::Done => s.done = true,
            _ => {}
        }
    }
}

impl Dispatch<wl_callback::WlCallback, Arc<AtomicBool>> for State {
    fn event(
        _: &mut Self,
        _: &wl_callback::WlCallback,
        ev: wl_callback::Event,
        done: &Arc<AtomicBool>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(ev, wl_callback::Event::Done { .. }) {
            done.store(true, Ordering::Release);
        }
    }
}

/// Perform one Wayland roundtrip using non-blocking socket I/O bounded by `deadline`, so a
/// stalled compositor cannot trap the worker thread past [`QUERY_TIMEOUT`] and exhaust
/// [`MAX_IN_FLIGHT_WORKERS`].
fn roundtrip_until(
    connection: &Connection,
    queue: &mut EventQueue<State>,
    s: &mut State,
    deadline: Instant,
) -> bool {
    let sync_done = Arc::new(AtomicBool::new(false));
    let qh = queue.handle();
    let _sync = connection.display().sync(&qh, Arc::clone(&sync_done));

    loop {
        if queue.dispatch_pending(s).is_err() {
            return false;
        }
        if sync_done.load(Ordering::Acquire) {
            return true;
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return false;
        };
        if remaining.is_zero() {
            return false;
        }
        match queue.flush() {
            Ok(()) => {}
            Err(WaylandError::Io(err)) if err.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(remaining.min(ROUNDTRIP_POLL_INTERVAL));
                continue;
            }
            Err(_) => return false,
        }
        if let Some(guard) = queue.prepare_read() {
            match guard.read() {
                Ok(_) => {}
                Err(WaylandError::Io(err)) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                        return false;
                    };
                    if remaining.is_zero() {
                        return false;
                    }
                    std::thread::sleep(remaining.min(ROUNDTRIP_POLL_INTERVAL));
                }
                Err(_) => return false,
            }
        }
    }
}

fn read_output(id: u32, socket_path: &Path) -> QueryResult {
    read_output_with_timeout(id, socket_path, QUERY_TIMEOUT)
}

fn read_output_with_timeout(id: u32, socket_path: &Path, timeout: Duration) -> QueryResult {
    let Ok(stream) = UnixStream::connect(socket_path) else {
        return QueryResult::ConnectFailed;
    };
    let _ = stream.set_nonblocking(true);
    let Ok(connection) = Connection::from_socket(stream) else {
        return QueryResult::ConnectFailed;
    };
    let deadline = Instant::now() + timeout;
    let mut queue = connection.new_event_queue();
    let qh = queue.handle();
    let _reg = connection.display().get_registry(&qh, ());
    let mut s = State {
        id,
        ..Default::default()
    };
    if !roundtrip_until(&connection, &mut queue, &mut s, deadline) {
        return QueryResult::Measured(None);
    }
    let (Some(manager), Some(wl_output)) = (s.manager.as_ref(), s.output.as_ref()) else {
        return QueryResult::Measured(None);
    };
    let output = manager.get_output(wl_output, &qh, ());
    let _description = output.get_image_description(&qh, ());
    for _ in 0..3 {
        if !roundtrip_until(&connection, &mut queue, &mut s, deadline) {
            return QueryResult::Measured(None);
        }
        if s.done {
            return QueryResult::Measured(Some(s.luminance));
        }
    }
    QueryResult::Measured(None)
}

/// Vulkan requires the device extension at device creation, before the first swapchain exists.
#[expect(
    unsafe_code,
    reason = "wgpu has no safe API for enabling a Vulkan device extension"
)]
pub(super) fn open_device(
    adapter: &wgpu::Adapter,
    desc: &wgpu::DeviceDescriptor<'_>,
) -> Option<(wgpu::Device, wgpu::Queue)> {
    // SAFETY: The HAL adapter comes from this adapter. Only the advertised extension is
    // added, and the imported device uses the same features, limits and memory hints.
    unsafe {
        let hal = adapter.as_hal::<wgpu_hal::vulkan::Api>()?;
        if !hal
            .physical_device_capabilities()
            .supports_extension(ash::ext::hdr_metadata::NAME)
        {
            return None;
        }
        let open = hal
            .open_with_callback(
                desc.required_features,
                &desc.required_limits,
                &desc.memory_hints,
                Some(Box::new(|args| {
                    args.extensions.push(ash::ext::hdr_metadata::NAME)
                })),
            )
            .ok()?;
        drop(hal);
        adapter.create_device_from_hal(open, desc).ok()
    }
}

/// Peak luminance in nits for `VK_EXT_hdr_metadata`, using measured output levels when
/// available and falling back to neutral SDR reference luminance (`203` nits for BT.2100 PQ,
/// `80` nits for scRGB) when luminance info becomes unavailable.
fn metadata_peak_nits(levels: Option<Luminance>, space: wgpu::SurfaceColorSpace) -> f32 {
    let sdr_white = if space == wgpu::SurfaceColorSpace::Bt2100Pq {
        203.0
    } else {
        80.0
    };
    let Some(levels) = levels else {
        return sdr_white;
    };
    let Some(headroom) = levels.headroom() else {
        return sdr_white;
    };
    let white = if space == wgpu::SurfaceColorSpace::Bt2100Pq {
        levels.white as f32
    } else {
        80.0
    };
    (headroom * white).clamp(1.0, 10_000.0)
}

#[expect(unsafe_code, reason = "wgpu has no safe API for VK_EXT_hdr_metadata")]
pub(super) fn set_metadata(
    device: &wgpu::Device,
    surface: &wgpu::Surface<'_>,
    levels: Option<Luminance>,
    space: wgpu::SurfaceColorSpace,
) -> bool {
    let peak = metadata_peak_nits(levels, space);
    // SAFETY: The painter owns this configured surface and its device on this thread.
    // Keep both HAL guards alive across the extension call. Reconfiguration is serialized
    // with painting, and the swapchain belongs to this device.
    unsafe {
        let Some(dev) = device.as_hal::<wgpu_hal::vulkan::Api>() else {
            return false;
        };
        if !dev
            .enabled_device_extensions()
            .contains(&ash::ext::hdr_metadata::NAME)
        {
            return false;
        }
        let Some(surf) = surface.as_hal::<wgpu_hal::vulkan::Api>() else {
            return false;
        };
        let Some(swap) = surf.raw_native_swapchain() else {
            return false;
        };
        let ext = ash::ext::hdr_metadata::Device::new(
            dev.shared_instance().raw_instance(),
            dev.raw_device(),
        );
        let xy = |x, y| ash::vk::XYColorEXT { x, y };
        let metadata = ash::vk::HdrMetadataEXT::default()
            .display_primary_red(xy(0.64, 0.33))
            .display_primary_green(xy(0.30, 0.60))
            .display_primary_blue(xy(0.15, 0.06))
            .white_point(xy(0.3127, 0.3290))
            .min_luminance(0.0)
            .max_luminance(peak)
            .max_content_light_level(peak)
            .max_frame_average_light_level(peak);
        ext.set_hdr_metadata(&[swap], &[metadata]);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_socket_resolution_rejects_inherited_wayland_socket_and_missing_env() {
        assert_eq!(
            resolve_display_socket_from(
                Some(OsStr::new("5")),
                Some(OsStr::new("wayland-0")),
                Some(OsStr::new("/run/user/1000")),
            ),
            Err(DisplaySocketError::InheritedWaylandSocket),
            "inherited WAYLAND_SOCKET must not be reopened or bypassed"
        );
        assert_eq!(
            resolve_display_socket_from(None, None, Some(OsStr::new("/run/user/1000"))),
            Err(DisplaySocketError::MissingWaylandDisplay),
            "missing WAYLAND_DISPLAY must report unsupported state explicitly"
        );
        assert_eq!(
            resolve_display_socket_from(None, Some(OsStr::new("wayland-0")), None),
            Err(DisplaySocketError::MissingRuntimeDir),
            "relative WAYLAND_DISPLAY requires XDG_RUNTIME_DIR"
        );
        assert_eq!(
            resolve_display_socket_from(
                None,
                Some(OsStr::new("wayland-0")),
                Some(OsStr::new("relative/dir")),
            ),
            Err(DisplaySocketError::MissingRuntimeDir),
            "XDG_RUNTIME_DIR must be an absolute path"
        );
        assert_eq!(
            resolve_display_socket_from(
                None,
                Some(OsStr::new("wayland-1")),
                Some(OsStr::new("/run/user/1000")),
            ),
            Ok(PathBuf::from("/run/user/1000/wayland-1")),
            "relative WAYLAND_DISPLAY joins with XDG_RUNTIME_DIR"
        );
        assert_eq!(
            resolve_display_socket_from(None, Some(OsStr::new("/tmp/custom-wl")), None),
            Ok(PathBuf::from("/tmp/custom-wl")),
            "absolute WAYLAND_DISPLAY does not require XDG_RUNTIME_DIR"
        );
    }

    #[derive(Default)]
    struct StalledSpawner {
        held: Vec<(u32, mpsc::Sender<(u32, QueryResult)>, WorkerGuard)>,
        spawns: usize,
    }

    impl StalledSpawner {
        fn spawn(&mut self, id: u32, guard: WorkerGuard) -> mpsc::Receiver<(u32, QueryResult)> {
            self.spawns += 1;
            let (tx, rx) = mpsc::channel();
            self.held.push((id, tx, guard));
            rx
        }
    }

    #[test]
    fn output_query_timeout_clears_pending_slot_and_caps_stalled_workers() {
        let mut query = OutputQuery::default();
        let mut spawner = StalledSpawner::default();
        let t0 = Instant::now();

        // Initial query spawns worker #1 for monitor 1.
        query.step(Some(1), t0, |id, g| Some(spawner.spawn(id, g)));
        assert_eq!(spawner.spawns, 1, "first query spawns worker #1");

        // Before deadline on the same monitor, pending slot blocks duplicate spawns.
        query.step(Some(1), t0 + Duration::from_millis(500), |id, g| {
            Some(spawner.spawn(id, g))
        });
        assert_eq!(
            spawner.spawns, 1,
            "active query within deadline must not respawn"
        );

        // At deadline, pending slot clears and worker #2 can start (e.g. for a newly selected monitor).
        query.step(Some(2), t0 + QUERY_TIMEOUT, |id, g| {
            Some(spawner.spawn(id, g))
        });
        assert_eq!(
            spawner.spawns, 2,
            "timed-out slot must clear so newly selected monitor can be queried"
        );

        // Second timeout hits MAX_IN_FLIGHT_WORKERS cap (2): no 3rd worker is spawned.
        query.step(Some(2), t0 + QUERY_TIMEOUT * 2, |id, g| {
            Some(spawner.spawn(id, g))
        });
        assert_eq!(
            spawner.spawns, MAX_IN_FLIGHT_WORKERS,
            "stalled workers must stay bounded by MAX_IN_FLIGHT_WORKERS"
        );

        // Once a stalled worker exits and drops its guard, new queries resume automatically.
        spawner.held.remove(0);
        query.step(Some(2), t0 + QUERY_TIMEOUT * 3, |id, g| {
            Some(spawner.spawn(id, g))
        });
        assert_eq!(
            spawner.spawns,
            MAX_IN_FLIGHT_WORKERS + 1,
            "exiting stalled worker frees a slot for subsequent queries"
        );
    }

    #[test]
    fn output_query_monitor_change_abandons_stale_pending_slot_before_deadline() {
        let mut query = OutputQuery::default();
        let mut spawner = StalledSpawner::default();
        let t0 = Instant::now();

        query.step(Some(1), t0, |id, g| Some(spawner.spawn(id, g)));
        assert_eq!(spawner.spawns, 1, "monitor 1 query starts");

        // Switching to monitor 2 before the deadline clears the stale slot for monitor 1
        // and immediately queries monitor 2 while a worker slot is available.
        query.step(Some(2), t0 + Duration::from_millis(100), |id, g| {
            Some(spawner.spawn(id, g))
        });
        assert_eq!(
            spawner.spawns, 2,
            "switching monitors must not remain blocked by an earlier monitor's stalled query"
        );
        assert_eq!(
            spawner.held[1].0, 2,
            "second worker must target the newly selected monitor"
        );
    }

    #[test]
    fn output_query_preserves_completed_results_and_handles_disconnect() {
        let mut query = OutputQuery::default();
        let t0 = Instant::now();
        let expected = Luminance {
            white: 250,
            max: 1000,
            target: None,
        };

        let (tx1, rx1) = mpsc::channel();
        let mut rx1 = Some(rx1);
        query.step(Some(1), t0, |_, _guard| rx1.take());
        tx1.send((1, QueryResult::Measured(Some(expected))))
            .expect("receiver open");

        // Even at/past the deadline, a completed message already in the channel is preserved.
        let (tx2, rx2) = mpsc::channel();
        let mut rx2 = Some(rx2);
        let levels = query.step(
            Some(1),
            t0 + QUERY_TIMEOUT + Duration::from_secs(1),
            |_, _g| rx2.take(),
        );
        assert_eq!(
            levels,
            Some(expected),
            "completed result already queued must be preserved even past deadline"
        );

        // Non-timeout worker disconnect clears pending and levels.
        drop(tx2);
        let levels = query.step(
            Some(1),
            t0 + QUERY_TIMEOUT + Duration::from_secs(2),
            |_, _| None,
        );
        assert_eq!(levels, None, "disconnected worker must clear stale levels");
    }

    #[test]
    fn metadata_peak_nits_uses_measured_levels_and_sdr_fallback() {
        let hdr = Luminance {
            white: 250,
            max: 1000,
            target: None,
        };
        assert!(
            (metadata_peak_nits(Some(hdr), wgpu::SurfaceColorSpace::Bt2100Pq) - 1000.0).abs()
                < 1e-3,
            "PQ metadata peak should match measured HDR max luminance"
        );
        assert!(
            (metadata_peak_nits(Some(hdr), wgpu::SurfaceColorSpace::ExtendedSrgbLinear) - 320.0)
                .abs()
                < 1e-3,
            "scRGB metadata peak should scale 80 nits by measured headroom"
        );
        assert!(
            (metadata_peak_nits(None, wgpu::SurfaceColorSpace::Bt2100Pq) - 203.0).abs() < 1e-3,
            "PQ fallback metadata should reset to neutral 203 nits SDR white"
        );
        assert!(
            (metadata_peak_nits(None, wgpu::SurfaceColorSpace::ExtendedSrgbLinear) - 80.0).abs()
                < 1e-3,
            "scRGB fallback metadata should reset to neutral 80 nits SDR white"
        );
        assert!(
            (metadata_peak_nits(
                Some(Luminance::default()),
                wgpu::SurfaceColorSpace::Bt2100Pq
            ) - 203.0)
                .abs()
                < 1e-3,
            "invalid zero luminance should also reset to neutral SDR fallback"
        );
    }

    #[test]
    fn stalled_wayland_peer_exits_at_deadline_and_releases_worker_slot() {
        use std::os::unix::net::UnixListener;

        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let sock_path = std::env::temp_dir().join(format!(
            "egui-wgpu-stalled-wayland-{}-{nanos:x}.sock",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path).expect("bind test unix socket");
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let accept_thread = std::thread::spawn(move || {
            // Accept the connection and keep it open without replying until the test explicitly
            // releases it, so peer disconnection cannot satisfy the deadline assertion.
            let _peer = listener.accept().ok();
            let _ = release_rx.recv();
        });

        let query = OutputQuery::default();
        let guard = query
            .try_acquire_worker_slot()
            .expect("initial worker slot must be free");
        let (done_tx, done_rx) = mpsc::channel();
        let worker_path = sock_path.clone();
        let worker_thread = std::thread::spawn(move || {
            let result = read_output_with_timeout(1, &worker_path, Duration::from_millis(40));
            drop(guard);
            let _ = done_tx.send(result);
        });

        let result = done_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("stalled compositor roundtrip must finish at its 40 ms deadline while peer stays open");
        assert_eq!(
            result,
            QueryResult::Measured(None),
            "stalled compositor roundtrip must exit with None at deadline"
        );
        assert_eq!(
            query.in_flight.load(Ordering::Acquire),
            0,
            "exiting timed-out worker must release its in-flight slot"
        );

        let _ = release_tx.send(());
        let _ = worker_thread.join();
        let _ = accept_thread.join();
        let _ = std::fs::remove_file(&sock_path);
    }
}
