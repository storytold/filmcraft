//! One process-wide order for the first use of NVIDIA's drivers on Linux.
//!
//! NVIDIA's VA-API driver (`nvidia_drv_video.so`) calls `cuInit` while it is being loaded, so
//! inside the dynamic loader's lock, and a first `cuInit` takes CUDA's lock and then loads
//! libraries itself, which needs the dynamic loader's lock. A first VA-API display opening on one
//! thread and a first `cuInit` on another (a decode starting while an export opens NVENC, two
//! tests at once) can each hold the lock the other waits for: both threads hang inside the driver.
//!
//! [`ready`] opens the shared VA-API display first, then starts CUDA. A later CUDA user can retry
//! a failed `cuInit`. Those retries must also exclude a VA-API display opening after a failure or
//! GPU reset. VA-API itself never initiates a retry.

use std::sync::{Mutex, OnceLock, PoisonError};

type Init = unsafe extern "C" fn(u32) -> i32;

enum Caller {
    VaApi,
    Cuda,
}

enum Startup {
    Cold,
    Failed,
    Ready,
}

struct DriverOrder<T> {
    driver: OnceLock<Result<T, String>>,
    startup: Mutex<Startup>,
}

impl<T> DriverOrder<T> {
    const fn new() -> Self {
        Self { driver: OnceLock::new(), startup: Mutex::new(Startup::Cold) }
    }

    fn ready(&self, caller: Caller, load: impl FnOnce() -> Result<T, String>, init: impl FnOnce(&T) -> i32) -> Result<(), String> {
        // Loading includes the initial VA-API probe, which takes this same mutex in vaInitialize.
        let driver = self.driver.get_or_init(load).as_ref().map_err(Clone::clone)?;
        let mut startup = self.startup.lock().unwrap_or_else(PoisonError::into_inner);
        match (&*startup, caller) {
            (Startup::Ready, _) | (Startup::Failed, Caller::VaApi) => return Ok(()),
            (Startup::Cold, _) | (Startup::Failed, Caller::Cuda) => {}
        }
        let st = init(driver);
        if st != 0 {
            *startup = Startup::Failed;
            return Err(format!("cuInit failed ({st})"));
        }
        *startup = Startup::Ready;
        Ok(())
    }
}

// Keep the library and its entry point together. A missing driver still needs a restart.
static CUDA: DriverOrder<(libloading::Library, Init)> = DriverOrder::new();

pub(crate) fn ready() -> Result<(), String> {
    CUDA.ready(Caller::Cuda, load_cuda, init_cuda)
}

/// Keep later VA-API probes off the startup lock, including on machines without CUDA.
pub(crate) fn warm_up() {
    static WARMED: OnceLock<()> = OnceLock::new();
    WARMED.get_or_init(|| {
        let _ = CUDA.ready(Caller::VaApi, load_cuda, init_cuda);
    });
}

pub(crate) fn with_va_init<T>(initialize: impl FnOnce() -> T) -> T {
    let _guard = CUDA.startup.lock().unwrap_or_else(PoisonError::into_inner);
    initialize()
}

fn init_cuda((_, init): &(libloading::Library, Init)) -> i32 {
    // SAFETY: the library supplying this function remains loaded and cuInit takes flags 0.
    unsafe { init(0) }
}

fn load_cuda() -> Result<(libloading::Library, Init), String> {
    let _ = crate::vaapi::va::open_shared_probe();
    // SAFETY: loading the CUDA driver runs its library initialisers only; `cuInit` has the
    // signature in NVIDIA's public CUDA Driver API reference and takes flags 0.
    unsafe {
        let library = libloading::Library::new("libcuda.so.1").map_err(|e| format!("no NVIDIA CUDA driver: {e}"))?;
        let init: Init = *library.get(b"cuInit\0").map_err(|e| e.to_string())?;
        Ok((library, init))
    }
}

#[cfg(all(test, target_pointer_width = "64"))]
mod tests {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::sync::{Arc, Barrier};
    use std::time::{Duration, Instant};

    use super::Caller;

    const CHILD: &str = "FILMCRAFT_DRIVER_ORDER_CHILD";

    #[test]
    fn failed_cuda_start_retries_without_reloading_and_keeps_success() {
        let order = super::DriverOrder::new();
        let mut attempts = 0;
        let mut ready = || {
            order.ready(
                Caller::Cuda,
                || {
                    assert!(order.startup.try_lock().is_ok(), "the VA-API probe must be able to take the lock");
                    Ok(std::cell::Cell::new(false))
                },
                |driver| {
                    assert!(order.startup.try_lock().is_err(), "a VA-API display must not open during cuInit");
                    attempts += 1;
                    if driver.replace(true) { 0 } else { 802 }
                },
            )
        };
        assert_eq!(ready(), Err("cuInit failed (802)".into()));
        assert_eq!(ready(), Ok(()));
        assert_eq!(ready(), Ok(()));
        assert_eq!(attempts, 2);
    }

    #[test]
    fn only_cuda_retries_a_failed_start_whichever_driver_went_first() {
        for first in [Caller::Cuda, Caller::VaApi] {
            let order = super::DriverOrder::new();
            let attempts = std::cell::Cell::new(0);
            let start = |caller| {
                order.ready(
                    caller,
                    || Ok(()),
                    |_| {
                        attempts.set(attempts.get() + 1);
                        if attempts.get() == 1 { 802 } else { 0 }
                    },
                )
            };
            assert_eq!(start(first), Err("cuInit failed (802)".into()));
            assert_eq!(start(Caller::VaApi), Ok(()));
            assert_eq!(attempts.get(), 1);
            assert_eq!(start(Caller::Cuda), Ok(()));
            assert_eq!(attempts.get(), 2);
        }
    }

    #[test]
    fn missing_cuda_library_is_only_looked_up_once() {
        let order = super::DriverOrder::<()>::new();
        let mut loads = 0;
        for _ in 0..2 {
            let result = order.ready(
                Caller::Cuda,
                || {
                    loads += 1;
                    Err("no driver".into())
                },
                |_| panic!("no cuInit without a library"),
            );
            assert_eq!(result, Err("no driver".into()));
        }
        assert_eq!(loads, 1);
    }

    /// The first VA-API display, NVENC session, NVDEC probe and CUDA device of a process, all
    /// started at once, finish instead of hanging inside the driver. First use happens once per
    /// process, so each try runs in a fresh child process (this test, re-run); a child that does
    /// not finish in time is a hang. Skips without an NVIDIA CUDA device.
    #[test]
    fn concurrent_first_use_of_va_api_and_cuda_does_not_hang() {
        if std::env::var_os(CHILD).is_some() {
            first_use_from_several_threads();
            return;
        }
        if crate::nvenc::device::Device::new().is_err() {
            eprintln!("no NVIDIA CUDA device, skipping");
            return;
        }
        let exe = std::env::current_exe().unwrap();
        for attempt in 0..3 {
            let mut child = Command::new(&exe)
                .args(["--exact", "driver_order::tests::concurrent_first_use_of_va_api_and_cuda_does_not_hang", "--test-threads=1"])
                .env(CHILD, "1")
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(60);
            let status = loop {
                if let Some(status) = child.try_wait().unwrap() {
                    break Some(status);
                }
                if Instant::now() > deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(Duration::from_millis(50));
            };
            let status = status.unwrap_or_else(|| panic!("try {attempt}: the first VA-API and CUDA use hung"));
            let mut out = String::new();
            child.stdout.take().unwrap().read_to_string(&mut out).unwrap();
            assert!(status.success() && out.contains("1 passed"), "try {attempt}: the child failed ({status}):\n{out}");
        }
    }

    fn first_use_from_several_threads() {
        type Use = fn();
        let uses: [Use; 5] = [
            || {
                let _ = crate::vaapi::va::probe();
            },
            || drop(crate::nvenc::device::Device::new()),
            || drop(crate::nvdec::cuvid::probe()),
            || {
                let _ = crate::nvenc::available();
            },
            || {
                let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
                desc.backends = wgpu::Backends::VULKAN;
                let adapters = pollster::block_on(wgpu::Instance::new(desc).enumerate_adapters(wgpu::Backends::VULKAN));
                drop(adapters.iter().find_map(|adapter| crate::nvenc::gpu::open_device(adapter, &Default::default())));
            },
        ];
        let start = Arc::new(Barrier::new(uses.len()));
        let threads: Vec<_> = uses
            .into_iter()
            .map(|first_use| {
                let start = start.clone();
                std::thread::spawn(move || {
                    start.wait();
                    first_use();
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
    }
}
