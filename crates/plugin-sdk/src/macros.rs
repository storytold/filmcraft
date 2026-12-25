//! Declarative export macro for FilmCraft WASM plugins.
//!
//! The generated exports keep the C ABI exactly (`filmcraft_alloc`,
//! `filmcraft_dealloc`, `filmcraft_get_manifest`, `filmcraft_process_video_frame`
//! / `filmcraft_process_audio_block`), but the glue is safe Rust: buffers the
//! host shares by pointer are copied through the allocation registry
//! ([`crate::ffi`]) instead of being dereferenced as raw pointers.

/// Exports all required C-ABI symbols (`filmcraft_alloc`, `filmcraft_dealloc`,
/// `filmcraft_get_manifest`, `filmcraft_process_video_frame`) for a [`crate::VideoEffect`].
#[macro_export]
macro_rules! export_video_effect {
    ($effect_ty:ty, $manifest_json:expr) => {
        #[unsafe(no_mangle)]
        pub extern "C" fn filmcraft_alloc(size: u32) -> u32 {
            $crate::ffi::guest_alloc(size as usize) as u32
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn filmcraft_dealloc(ptr: u32, size: u32) {
            $crate::ffi::guest_dealloc(ptr as *mut u8, size as usize);
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn filmcraft_get_manifest() -> u64 {
            $crate::ffi::guest_alloc_bytes($manifest_json.as_bytes())
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn filmcraft_process_video_frame(
            in_ptr: u32,
            out_ptr: u32,
            width: u32,
            height: u32,
            params_ptr: u32,
            params_len: u32,
        ) -> i32 {
            $crate::ffi::safe_exec(|| {
                if in_ptr == 0 || out_ptr == 0 || width == 0 || height == 0 {
                    return Err(-1); // InvalidDimensions
                }

                let num_pixels = (width as usize).checked_mul(height as usize).ok_or(-1)?;
                let byte_len = num_pixels.checked_mul(4).ok_or(-1)?;

                // Copy the host's input buffer through the registry, process it
                // in place, then copy the result into the host's output buffer.
                let mut pixels = $crate::ffi::guest_read(in_ptr as *mut u8, byte_len).ok_or(-2)?; // BufferSizeMismatch

                let params: serde_json::Value = if params_ptr != 0 && params_len > 0 {
                    match $crate::ffi::guest_read(params_ptr as *mut u8, params_len as usize) {
                        Some(bytes) => serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
                        None => serde_json::Value::Null,
                    }
                } else {
                    serde_json::Value::Null
                };

                let mut frame = match $crate::VideoFrame::new(&mut pixels, width, height) {
                    Some(f) => f,
                    None => return Err(-2), // BufferSizeMismatch
                };

                let mut effect = <$effect_ty>::default();
                match <$effect_ty as $crate::VideoEffect>::process_frame(&mut effect, &mut frame, &params) {
                    Ok(()) => {}
                    Err(_) => return Err(-4), // ExecutionFailed
                }
                drop(frame); // end the borrow of `pixels` before writing it out

                if !$crate::ffi::guest_write(out_ptr as *mut u8, &pixels) {
                    return Err(-2); // BufferSizeMismatch
                }
                Ok(0)
            })
            .unwrap_or_else(|err_code| err_code)
        }
    };
}

/// Exports all required C-ABI symbols (`filmcraft_alloc`, `filmcraft_dealloc`,
/// `filmcraft_get_manifest`, `filmcraft_process_audio_block`) for an [`crate::AudioEffect`].
#[macro_export]
macro_rules! export_audio_effect {
    ($effect_ty:ty, $manifest_json:expr) => {
        #[unsafe(no_mangle)]
        pub extern "C" fn filmcraft_alloc(size: u32) -> u32 {
            $crate::ffi::guest_alloc(size as usize) as u32
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn filmcraft_dealloc(ptr: u32, size: u32) {
            $crate::ffi::guest_dealloc(ptr as *mut u8, size as usize);
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn filmcraft_get_manifest() -> u64 {
            $crate::ffi::guest_alloc_bytes($manifest_json.as_bytes())
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn filmcraft_process_audio_block(
            data_ptr: u32,
            num_channels: u32,
            num_samples: u32,
            sample_rate: u32,
            params_ptr: u32,
            params_len: u32,
        ) -> i32 {
            $crate::ffi::safe_exec(|| {
                if data_ptr == 0 || num_channels == 0 || num_samples == 0 || sample_rate == 0 {
                    return Err(-1); // InvalidDimensions / invalid args
                }

                let total_floats = (num_channels as usize).checked_mul(num_samples as usize).ok_or(-1)?;

                // Copy the host's planar block through the registry, process it
                // in place, then copy it back into the same buffer.
                let mut samples = $crate::ffi::guest_read_f32s(data_ptr as *mut u8, total_floats).ok_or(-2)?;

                let params: serde_json::Value = if params_ptr != 0 && params_len > 0 {
                    match $crate::ffi::guest_read(params_ptr as *mut u8, params_len as usize) {
                        Some(bytes) => serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
                        None => serde_json::Value::Null,
                    }
                } else {
                    serde_json::Value::Null
                };

                let channels: Vec<&mut [f32]> = samples.chunks_exact_mut(num_samples as usize).collect();
                let mut block = match $crate::audio_block::AudioBlock::new(channels, sample_rate) {
                    Some(b) => b,
                    None => return Err(-2), // BufferSizeMismatch
                };

                let mut effect = <$effect_ty>::default();
                match <$effect_ty as $crate::AudioEffect>::process_block(&mut effect, &mut block, &params) {
                    Ok(()) => {}
                    Err(_) => return Err(-4), // ExecutionFailed
                }
                drop(block); // end the borrows of `samples` before writing them out

                if !$crate::ffi::guest_write_f32s(data_ptr as *mut u8, &samples) {
                    return Err(-2); // BufferSizeMismatch
                }
                Ok(0)
            })
            .unwrap_or_else(|err_code| err_code)
        }
    };
}
