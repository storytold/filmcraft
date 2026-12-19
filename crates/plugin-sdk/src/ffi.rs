//! Low-level memory management and panic containment for WASM guests.
//!
//! The host shares buffers with the guest by pointer: it calls `filmcraft_alloc`,
//! writes into the returned address, and passes the pointer back to the guest
//! exports. Rather than dereferencing raw pointers — which would require
//! `unsafe`, forbidden by the workspace lints — every allocation is kept in a
//! registry owned by the guest, and the helpers below copy data in and out of
//! the registered buffers through safe slice APIs. The C-ABI exported symbols
//! and the host are unchanged; only the guest-side glue is safe Rust.

use std::collections::HashMap;
use std::panic::catch_unwind;
use std::sync::{Mutex, OnceLock};

/// Live guest allocations, keyed by the address returned to the host.
/// The `Vec` owns the memory: inserting keeps it alive, removing frees it.
fn registry() -> &'static Mutex<HashMap<usize, Vec<u8>>> {
    static REGISTRY: OnceLock<Mutex<HashMap<usize, Vec<u8>>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Allocates `size` bytes of linear memory for the host and registers the
/// buffer. Returns null when `size` is 0 or the registry lock is poisoned
/// (lock poisoning is not fatal: the allocation is simply refused).
pub fn guest_alloc(size: usize) -> *mut u8 {
    if size == 0 {
        return std::ptr::null_mut();
    }
    let mut buffer = vec![0u8; size];
    let ptr = buffer.as_mut_ptr();
    match registry().lock() {
        Ok(mut map) => {
            map.insert(ptr as usize, buffer);
            ptr
        }
        Err(_) => std::ptr::null_mut(),
    }
}

/// Frees a buffer previously returned by [`guest_alloc`]. Null or unknown
/// pointers are ignored: the host is untrusted input, and a double free must
/// not corrupt the registry.
pub fn guest_dealloc(ptr: *mut u8, _size: usize) {
    if ptr.is_null() {
        return;
    }
    if let Ok(mut map) = registry().lock() {
        map.remove(&(ptr as usize));
    }
}

/// Copies `len` bytes out of a registered buffer. Returns `None` when the
/// pointer is null or unknown, or when `len` exceeds the allocation.
pub fn guest_read(ptr: *mut u8, len: usize) -> Option<Vec<u8>> {
    if ptr.is_null() {
        return None;
    }
    let map = registry().lock().ok()?;
    let buffer = map.get(&(ptr as usize))?;
    if len > buffer.len() {
        return None;
    }
    Some(buffer[..len].to_vec())
}

/// Copies `bytes` into a registered buffer. Returns `false` when the pointer
/// is null or unknown, or when the bytes do not fit the allocation.
pub fn guest_write(ptr: *mut u8, bytes: &[u8]) -> bool {
    if ptr.is_null() {
        return false;
    }
    let Ok(mut map) = registry().lock() else {
        return false;
    };
    let Some(buffer) = map.get_mut(&(ptr as usize)) else {
        return false;
    };
    if bytes.len() > buffer.len() {
        return false;
    }
    buffer[..bytes.len()].copy_from_slice(bytes);
    true
}

/// Reads `count` little-endian `f32` samples out of a registered buffer.
pub fn guest_read_f32s(ptr: *mut u8, count: usize) -> Option<Vec<f32>> {
    let bytes = guest_read(ptr, count.checked_mul(4)?)?;
    Some(
        bytes
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect(),
    )
}

/// Writes little-endian `f32` samples into a registered buffer.
pub fn guest_write_f32s(ptr: *mut u8, samples: &[f32]) -> bool {
    let mut bytes = Vec::with_capacity(samples.len().saturating_mul(4));
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    guest_write(ptr, &bytes)
}

/// Allocates a registered buffer, copies `bytes` into it and packs the pointer
/// and length for the host. Returns 0 on failure.
pub fn guest_alloc_bytes(bytes: &[u8]) -> u64 {
    let ptr = guest_alloc(bytes.len());
    if ptr.is_null() || !guest_write(ptr, bytes) {
        return 0;
    }
    pack_ptr_len(ptr as u32, bytes.len() as u32)
}

/// Packs pointer and length into a single 64-bit value for manifest transmission.
pub fn pack_ptr_len(ptr: u32, len: u32) -> u64 {
    ((ptr as u64) << 32) | (len as u64)
}

/// Executes a guest closure within `catch_unwind` to guarantee no unwinds escape the WASM boundary.
pub fn safe_exec<F, R>(f: F) -> Result<R, i32>
where
    F: FnOnce() -> Result<R, i32> + std::panic::UnwindSafe,
{
    match catch_unwind(f) {
        Ok(res) => res,
        Err(_) => Err(-5), // -5 corresponds to WasmStatusCode::InternalPanic
    }
}
