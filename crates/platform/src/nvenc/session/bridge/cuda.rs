//! CUDA Driver API, resolved once from the system driver. Retain one primary
//! context for the process. Push it only for the duration of a memory operation.
use super::{OnceLock, c_void};
use windows::{
    Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
    core::{PCSTR, w},
};
type Ptr = *mut c_void;
type Code = i32;
#[repr(C)]
struct Win32Memory {
    kind: u32,
    handle: Ptr,
    name: *const c_void,
    size: u64,
    flags: u32,
    reserved: [u32; 16],
}
#[repr(C)]
struct Buffer {
    offset: u64,
    size: u64,
    flags: u32,
    reserved: [u32; 16],
}
pub(super) struct Driver {
    pub(super) context: usize,
    pub(super) uuid: [u8; 16],
    push: unsafe extern "system" fn(Ptr) -> Code,
    pop: unsafe extern "system" fn(*mut Ptr) -> Code,
    alloc: unsafe extern "system" fn(*mut u64, usize) -> Code,
    free: unsafe extern "system" fn(u64) -> Code,
    import: unsafe extern "system" fn(*mut Ptr, *const Win32Memory) -> Code,
    destroy: unsafe extern "system" fn(Ptr) -> Code,
    map: unsafe extern "system" fn(*mut u64, Ptr, *const Buffer) -> Code,
    stream_create: unsafe extern "system" fn(*mut Ptr, u32) -> Code,
    stream_destroy: unsafe extern "system" fn(Ptr) -> Code,
    copy: unsafe extern "system" fn(u64, u64, usize, Ptr) -> Code,
    sync: unsafe extern "system" fn(Ptr) -> Code,
}
fn check(code: i32, op: &str) -> Result<(), String> {
    if code == 0 { Ok(()) } else { Err(format!("CUDA {op}: {code}")) }
}
pub(super) fn driver() -> Result<&'static Driver, String> {
    static API: OnceLock<Result<Driver, String>> = OnceLock::new();
    API.get_or_init(load).as_ref().map_err(Clone::clone)
}
fn load() -> Result<Driver, String> {
    // SAFETY: resolve only documented Driver API entry points with the matching
    // Win64 ABI. The module and retained primary context stay live for the process.
    unsafe {
        let dll = LoadLibraryExW(w!("nvcuda.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).map_err(|e| e.to_string())?;
        macro_rules! symbol {
            ($name:literal,$($arg:ty),*)=>{
                std::mem::transmute::<unsafe extern "system" fn()->isize,unsafe extern "system" fn($($arg),*)->Code>(
                    GetProcAddress(dll,PCSTR($name.as_ptr().cast())).ok_or("missing CUDA driver entry point")?)
            }
        }
        let init = symbol!(c"cuInit", u32);
        let get = symbol!(c"cuDeviceGet", *mut i32, i32);
        let id = symbol!(c"cuDeviceGetUuid_v2", *mut [u8; 16], i32);
        let retain = symbol!(c"cuDevicePrimaryCtxRetain", *mut Ptr, i32);
        let mut d = Driver {
            context: 0,
            uuid: [0; 16],
            push: symbol!(c"cuCtxPushCurrent_v2", Ptr),
            pop: symbol!(c"cuCtxPopCurrent_v2", *mut Ptr),
            alloc: symbol!(c"cuMemAlloc_v2", *mut u64, usize),
            free: symbol!(c"cuMemFree_v2", u64),
            import: symbol!(c"cuImportExternalMemory", *mut Ptr, *const Win32Memory),
            destroy: symbol!(c"cuDestroyExternalMemory", Ptr),
            map: symbol!(c"cuExternalMemoryGetMappedBuffer", *mut u64, Ptr, *const Buffer),
            stream_create: symbol!(c"cuStreamCreate", *mut Ptr, u32),
            stream_destroy: symbol!(c"cuStreamDestroy_v2", Ptr),
            copy: symbol!(c"cuMemcpyDtoDAsync_v2", u64, u64, usize, Ptr),
            sync: symbol!(c"cuStreamSynchronize", Ptr),
        };
        let mut dev = 0;
        let mut ctx = std::ptr::null_mut();
        check(init(0), "init")?;
        check(get(&mut dev, 0), "device")?;
        check(id(&mut d.uuid, dev), "UUID")?;
        check(retain(&mut ctx, dev), "primary context")?;
        d.context = ctx as usize;
        Ok(d)
    }
}
impl Driver {
    fn with_context<T>(&self, op: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
        struct Current<'a>(&'a Driver);
        impl Drop for Current<'_> {
            fn drop(&mut self) {
                let mut old = std::ptr::null_mut();
                // SAFETY: pop the successful push on this thread, even on early return.
                unsafe {
                    (self.0.pop)(&mut old);
                }
            }
        }
        // SAFETY: the retained context is live, and this scope balances the push.
        check(unsafe { (self.push)(self.context as _) }, "push")?;
        let _current = Current(self);
        op()
    }
}

pub(super) struct Memory {
    stream: usize,
    driver: &'static Driver,
    address: u64,
    bytes: u64,
}
impl Memory {
    pub(super) fn allocate(bytes: u64) -> Result<Self, String> {
        let driver = driver()?;
        let size = usize::try_from(bytes).map_err(|e| e.to_string())?;
        driver.with_context(|| {
            let mut address = 0;
            // SAFETY: valid output pointer in the same context used to open NVENC.
            check(unsafe { (driver.alloc)(&mut address, size) }, "allocate")?;
            let mut stream = std::ptr::null_mut();
            // SAFETY: a private nonblocking stream on this allocation's context.
            // No copy has started if creation fails, so the buffer can be freed.
            unsafe {
                if let Err(e) = check((driver.stream_create)(&mut stream, 1), "create stream") {
                    (driver.free)(address);
                    return Err(e);
                }
            }
            Ok(Self { driver, address, bytes, stream: stream as usize })
        })
    }
    pub(super) fn pointer(&self) -> u64 {
        self.address
    }
    pub(super) fn copy(&mut self, source: &Imported) -> Result<(), String> {
        if self.bytes != source.bytes {
            return Err("CUDA input size mismatch".into());
        }
        let d = self.driver;
        d.with_context(|| {
            // SAFETY: Vulkan ownership passed to CUDA after the submission fence.
            // Source and destination belong to this context with identical sizes.
            unsafe {
                check((d.copy)(self.address, source.address, self.bytes as usize, self.stream as _), "copy")?;
                check((d.sync)(self.stream as _), "synchronize")
            }
        })
    }
}

/// Keep the CUDA mapping paired with exactly one Vulkan allocation.
pub(super) struct Imported {
    driver: &'static Driver,
    address: u64,
    external: usize,
    bytes: u64,
}
impl Imported {
    pub(super) fn new(handle: Ptr, allocation: u64, bytes: u64) -> Result<Self, String> {
        if bytes > allocation {
            return Err("CUDA mapping size mismatch".into());
        }
        let d = driver()?;
        d.with_context(|| {
            let desc = Win32Memory { kind: 2, handle, name: std::ptr::null(), size: allocation, flags: 1, reserved: [0; 16] };
            let buffer = Buffer { offset: 0, size: bytes, flags: 0, reserved: [0; 16] };
            let mut external = std::ptr::null_mut();
            let mut address = 0;
            // SAFETY: Surface owns the dedicated memory and NT handle for the
            // mapping lifetime. Vulkan UUID, release fence and bounds were checked.
            unsafe {
                check((d.import)(&mut external, &desc), "import")?;
                if let Err(e) = check((d.map)(&mut address, external, &buffer), "map") {
                    (d.destroy)(external);
                    return Err(e);
                }
            }
            Ok(Self { driver: d, address, external: external as usize, bytes })
        })
    }
}
impl Drop for Imported {
    fn drop(&mut self) {
        let d = self.driver;
        let _ = d.with_context(|| {
            // SAFETY: CUDA reads are complete. Unmap before releasing the import.
            unsafe {
                (d.free)(self.address);
                (d.destroy)(self.external as _);
            }
            Ok(())
        });
    }
}
impl Drop for Memory {
    fn drop(&mut self) {
        let _ = self.driver.with_context(|| {
            // SAFETY: the encoder unregistered this allocation before dropping it.
            unsafe {
                (self.driver.stream_destroy)(self.stream as _);
                check((self.driver.free)(self.address), "free")
            }
        });
    }
}
