//! One process-wide order for the first use of NVIDIA's drivers on Linux.
//!
//! NVIDIA's VA-API driver (`nvidia_drv_video.so`) calls `cuInit` while it is being loaded, so
//! inside the dynamic loader's lock, and a first `cuInit` takes CUDA's lock and then loads
//! libraries itself, which needs the dynamic loader's lock. A first VA-API display opening on one
//! thread and a first `cuInit` on another (a decode starting while an export opens NVENC, two
//! tests at once) can each hold the lock the other waits for: both threads hang inside the driver.
//!
//! So every first use goes through [`ready`]: it opens the shared VA-API display first (which loads
//! the VA-API driver and keeps it loaded) and then runs `cuInit` once, and everyone else waits for
//! both. The VA-API entries ([`crate::vaapi::va::probe`] and the sessions' shared display) and the
//! CUDA ones (the CUDA device NVENC, NVDEC and the GPU export open, and the NVENC and NVDEC library
//! loads) call it. Without libva, a render node or the NVIDIA driver each step fails fast.

use std::sync::OnceLock;

type Init = unsafe extern "C" fn(u32) -> i32;

/// `libcuda.so.1`, kept loaded for the life of the process once `cuInit` succeeded, or why not
/// (kept too, like the VA-API probe's answer: a driver installed later needs a restart).
static CUDA: OnceLock<Result<libloading::Library, String>> = OnceLock::new();

/// Load the VA-API driver and then initialise CUDA, once per process. Returns why CUDA is not
/// usable; a missing VA-API driver is not an error here (VA-API reports it through its probe).
pub(crate) fn ready() -> Result<(), String> {
    CUDA.get_or_init(|| {
        // The VA-API driver first, so its `cuInit` never runs under the loader lock while another
        // thread's first `cuInit` is loading a library.
        let _ = crate::vaapi::va::open_shared_probe();
        init_cuda()
    })
    .as_ref()
    .map(|_| ())
    .map_err(Clone::clone)
}

fn init_cuda() -> Result<libloading::Library, String> {
    // SAFETY: loading the CUDA driver runs its library initialisers only; `cuInit` has the
    // signature in NVIDIA's public CUDA Driver API reference and takes flags 0.
    unsafe {
        let library = libloading::Library::new("libcuda.so.1").map_err(|e| format!("no NVIDIA CUDA driver: {e}"))?;
        let init: libloading::Symbol<Init> = library.get(b"cuInit\0").map_err(|e| e.to_string())?;
        let st = init(0);
        if st != 0 {
            return Err(format!("cuInit failed ({st})"));
        }
        Ok(library)
    }
}

#[cfg(all(test, target_pointer_width = "64"))]
mod tests {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::sync::{Arc, Barrier};
    use std::time::{Duration, Instant};

    const CHILD: &str = "FILMCRAFT_DRIVER_ORDER_CHILD";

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
