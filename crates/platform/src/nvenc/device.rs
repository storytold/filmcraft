//! Devices passed to nvEncOpenEncodeSessionEx. Public APIs are safe; handles stay in this module.
use std::ffi::c_void;

#[cfg(target_os = "linux")]
pub use cuda::Device;
#[cfg(target_os = "linux")]
pub use cuda::Pinned;
#[cfg(target_os = "windows")]
pub use directx::Device;

#[cfg(target_os = "windows")]
mod directx {
    use super::c_void;
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
    use windows::Win32::Graphics::Direct3D11::{D3D11_CREATE_DEVICE_FLAG, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device};
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory1};
    use windows::core::Interface;

    /// NVIDIA's PCI vendor id.
    const NVIDIA: u32 = 0x10DE;

    pub struct Device(ID3D11Device);
    impl Device {
        pub const KIND: u32 = super::super::ffi::NV_ENC_DEVICE_TYPE_DIRECTX;
        pub fn new() -> Result<Self, String> {
            nvidia_device().map(Self)
        }
        pub fn as_raw(&self) -> *mut c_void {
            self.0.as_raw()
        }
    }
    /// A Direct3D 11 device on the first NVIDIA adapter (what an NVENC session is opened on).
    fn nvidia_device() -> Result<ID3D11Device, String> {
        // SAFETY: plain COM / D3D calls with valid out-pointers; the adapter outlives the call.
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().map_err(|e| format!("no DXGI: {e}"))?;
            let mut i = 0;
            while let Ok(adapter) = factory.EnumAdapters1(i) {
                i += 1;
                let Ok(desc) = adapter.GetDesc1() else { continue };
                if desc.VendorId != NVIDIA {
                    continue;
                }
                let mut device = None;
                let adapter: IDXGIAdapter = adapter.cast().map_err(|e| e.to_string())?;
                if D3D11CreateDevice(
                    &adapter,
                    D3D_DRIVER_TYPE_UNKNOWN,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_FLAG(0),
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    None,
                )
                .is_ok()
                    && let Some(d) = device
                {
                    return Ok(d);
                }
            }
        }
        Err("no NVIDIA adapter".into())
    }
}

#[cfg(target_os = "linux")]
mod cuda {
    use super::c_void;
    use std::marker::PhantomData;
    use std::rc::Rc;
    type GetDevice = unsafe extern "C" fn(*mut i32, i32) -> i32;
    type Retain = unsafe extern "C" fn(*mut *mut c_void, i32) -> i32;
    type Release = unsafe extern "C" fn(i32) -> i32;
    type Push = unsafe extern "C" fn(*mut c_void) -> i32;
    type Pop = unsafe extern "C" fn(*mut *mut c_void) -> i32;
    type CopyToHost = unsafe extern "C" fn(*mut c_void, u64, usize) -> i32;
    type MemAllocHost = unsafe extern "C" fn(*mut *mut c_void, usize) -> i32;
    type MemFreeHost = unsafe extern "C" fn(*mut c_void) -> i32;

    /// A thread-local context stack entry; it cannot move to another thread.
    pub struct Current<'a> {
        _device: &'a Device,
        pop: Pop,
        _thread: PhantomData<Rc<()>>,
    }

    /// One retained primary CUDA context. Retaining does not change the calling thread's
    /// current context; NVENC receives the explicit context handle. No toolkit is needed.
    pub struct Device {
        context: *mut c_void,
        ordinal: i32,
        release: Release,
        _library: libloading::Library,
    }

    impl Device {
        pub const KIND: u32 = super::super::ffi::NV_ENC_DEVICE_TYPE_CUDA;
        pub fn new() -> Result<Self, String> {
            // `cuInit` runs once per process, in the order that keeps it from racing the VA-API
            // driver's own (crate::driver_order).
            crate::driver_order::ready()?;
            // SAFETY: CUDA driver API signatures from NVIDIA's public Driver API reference.
            // Resolve all symbols before retaining; keep the library alive until after release.
            unsafe {
                let library = libloading::Library::new("libcuda.so.1").map_err(|e| format!("no NVIDIA CUDA driver: {e}"))?;
                let get: libloading::Symbol<GetDevice> = library.get(b"cuDeviceGet\0").map_err(|e| e.to_string())?;
                let retain: libloading::Symbol<Retain> = library.get(b"cuDevicePrimaryCtxRetain\0").map_err(|e| e.to_string())?;
                let release: Release = *library.get(b"cuDevicePrimaryCtxRelease_v2\0").map_err(|e| e.to_string())?;
                let mut ordinal = 0;
                let st = get(&mut ordinal, 0);
                if st != 0 {
                    return Err(format!("no CUDA device ({st})"));
                }
                let mut context = std::ptr::null_mut();
                let st = retain(&mut context, ordinal);
                if st != 0 {
                    return Err(format!("cuDevicePrimaryCtxRetain failed ({st})"));
                }
                if context.is_null() {
                    let _ = release(ordinal);
                    return Err("CUDA returned a null primary context".into());
                }
                Ok(Self { context, ordinal, release, _library: library })
            }
        }
        pub fn as_raw(&self) -> *mut c_void {
            self.context
        }

        pub fn push_current(&self) -> Result<Current<'_>, String> {
            // SAFETY: signatures match the CUDA driver headers; the retained context and
            // library outlive the guard, whose Drop balances the push on this same thread.
            unsafe {
                let push: Push = *self._library.get(b"cuCtxPushCurrent_v2\0").map_err(|e| e.to_string())?;
                let pop: Pop = *self._library.get(b"cuCtxPopCurrent_v2\0").map_err(|e| e.to_string())?;
                let st = push(self.context);
                if st != 0 {
                    return Err(format!("cuCtxPushCurrent failed ({st})"));
                }
                Ok(Current { _device: self, pop, _thread: PhantomData })
            }
        }

        /// Copy a driver-owned device address into page-locked host memory. DMA
        /// transfers into locked pages directly, without the driver staging through a
        /// buffer of its own; callers unmap the surface after, so nothing stays held.
        pub fn copy_out(&self, source: u64, destination: &mut [u8]) -> Result<(), String> {
            let _current = self.push_current()?;
            source.checked_add(u64::try_from(destination.len()).map_err(|_| "CUDA copy length overflows")?).ok_or("CUDA copy address overflows")?;
            // SAFETY: the synchronous copy writes at most destination.len() bytes to its
            // live buffer; the context and library are live through the call.
            unsafe {
                let copy: CopyToHost = *self._library.get(b"cuMemcpyDtoH_v2\0").map_err(|e| e.to_string())?;
                let st = copy(destination.as_mut_ptr().cast(), source, destination.len());
                if st != 0 {
                    return Err(format!("cuMemcpyDtoH failed ({st})"));
                }
            }
            Ok(())
        }

        pub fn uuid(&self) -> Result<[u8; 16], String> {
            type GetUuid = unsafe extern "C" fn(*mut [u8; 16], i32) -> i32;
            let mut uuid = [0; 16];
            // SAFETY: the retained device is live, and CUDA writes its UUID into
            // the provided 16-byte output.
            let st = unsafe {
                let get = self._library.get::<GetUuid>(b"cuDeviceGetUuid_v2\0").map_err(|e| e.to_string())?;
                get(&mut uuid, self.ordinal)
            };
            if st == 0 { Ok(uuid) } else { Err(format!("cuDeviceGetUuid failed ({st})")) }
        }

        pub fn allocate(&self, bytes: usize) -> Result<u64, String> {
            type Allocate = unsafe extern "C" fn(*mut u64, usize) -> i32;
            let _current = self.push_current()?;
            let mut address = 0;
            // SAFETY: the CUDA context is current and the output pointer points
            // to a writable CUdeviceptr. The owning session releases it.
            let st = unsafe {
                let allocate = self._library.get::<Allocate>(b"cuMemAlloc_v2\0").map_err(|e| e.to_string())?;
                allocate(&mut address, bytes)
            };
            if st == 0 && address != 0 { Ok(address) } else { Err(format!("cuMemAlloc failed ({st})")) }
        }

        /// # Safety
        /// The address comes from this device and no operation retains it.
        pub unsafe fn free(&self, address: u64) {
            type Free = unsafe extern "C" fn(u64) -> i32;
            let Ok(_current) = self.push_current() else { return };
            // SAFETY: the caller supplies an unowned allocation from the current device.
            unsafe {
                if let Ok(free) = self._library.get::<Free>(b"cuMemFree_v2\0") {
                    free(address);
                }
            }
        }

        /// A page-locked host buffer of `len` bytes: a destination the DMA engine can
        /// write directly, without the driver staging through a buffer of its own.
        pub fn pinned(&self, len: usize) -> Result<Pinned, String> {
            let _current = self.push_current()?;
            // SAFETY: driver API signatures; the context is current for the call's
            // duration and the library outlives the resolved symbols it hands back.
            unsafe {
                let alloc: MemAllocHost = *self._library.get(b"cuMemAllocHost_v2\0").map_err(|e| e.to_string())?;
                let free: MemFreeHost = *self._library.get(b"cuMemFreeHost\0").map_err(|e| e.to_string())?;
                let mut address = std::ptr::null_mut();
                let st = alloc(&mut address, len);
                if st != 0 {
                    return Err(format!("cuMemAllocHost failed ({st})"));
                }
                if address.is_null() {
                    return Err("cuMemAllocHost returned a null pointer".into());
                }
                Ok(Pinned { address, len, free })
            }
        }
    }

    /// A page-locked host buffer for device-to-host DMA (see [`Device::pinned`]).
    pub struct Pinned {
        address: *mut c_void,
        len: usize,
        free: MemFreeHost,
    }

    impl Pinned {
        pub fn len(&self) -> usize {
            self.len
        }

        /// The buffer's bytes, whole: a copy into it is complete once `copy_out`
        /// returned, and nothing writes it while borrowed.
        pub fn as_slice(&self) -> &[u8] {
            // SAFETY: live allocation of `len` bytes, read-only for the borrow's life.
            unsafe { std::slice::from_raw_parts(self.address.cast::<u8>(), self.len) }
        }

        /// The buffer for a copy to land into; exclusive for the borrow's life.
        pub fn as_bytes_mut(&mut self) -> &mut [u8] {
            // SAFETY: live allocation of `len` bytes, single exclusive borrow.
            unsafe { std::slice::from_raw_parts_mut(self.address.cast::<u8>(), self.len) }
        }
    }

    // SAFETY: page-locked allocations are context resources without thread affinity;
    // every use pushes the context first, and the free logs its error if none runs.
    unsafe impl Send for Pinned {}
    // SAFETY: as for Send.
    unsafe impl Sync for Pinned {}

    impl Drop for Pinned {
        fn drop(&mut self) {
            // SAFETY: owns one successful cuMemAllocHost_v2 and frees it exactly once.
            let st = unsafe { (self.free)(self.address) };
            if st != 0 {
                log::warn!("cuMemFreeHost failed ({st})");
            }
        }
    }

    impl Drop for Current<'_> {
        fn drop(&mut self) {
            let mut previous = std::ptr::null_mut();
            // SAFETY: this guard owns one successful push on this thread; previous is
            // a valid out-pointer and the library is retained by the borrowed device.
            let st = unsafe { (self.pop)(&mut previous) };
            if st != 0 {
                log::warn!("cuCtxPopCurrent failed ({st})");
            }
        }
    }

    impl Drop for Device {
        fn drop(&mut self) {
            // SAFETY: balances this object's successful retain, after the NVENC session is
            // destroyed. Release drops our reference, not other users' primary-context references.
            unsafe {
                let st = (self.release)(self.ordinal);
                if st != 0 {
                    log::warn!("cuDevicePrimaryCtxRelease failed ({st})");
                }
            }
        }
    }
}
