#![allow(unsafe_code)]
//! Test-only bridge to Apple's independent pixel-transfer operation.

use std::ptr::NonNull;

use objc2_core_foundation::{CFDictionary, CFRetained, CFString, CFType};
use objc2_core_video::{
    CVAttachmentMode, CVImageBuffer, CVPixelBufferCreate, CVPixelBufferGetBaseAddress, CVPixelBufferGetBaseAddressOfPlane,
    CVPixelBufferGetBytesPerRow, CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
    CVPixelBufferUnlockBaseAddress, kCVImageBufferColorPrimaries_ITU_R_709_2, kCVImageBufferColorPrimariesKey,
    kCVImageBufferTransferFunction_ITU_R_709_2, kCVImageBufferTransferFunctionKey, kCVImageBufferYCbCrMatrix_ITU_R_709_2,
    kCVPixelBufferIOSurfacePropertiesKey,
};
use objc2_video_toolbox::{VTPixelTransferSession, VTSessionSetProperty, kVTPixelTransferPropertyKey_DestinationYCbCrMatrix};

use super::{H, W};

pub(super) struct Transfer {
    session: CFRetained<VTPixelTransferSession>,
    source: CFRetained<CVImageBuffer>,
    dest: CFRetained<CVImageBuffer>,
}

fn buffer(format: [u8; 4]) -> CFRetained<CVImageBuffer> {
    let io = CFDictionary::<CFString, CFType>::from_slices(&[], &[]);
    // SAFETY: immutable CoreVideo attribute key.
    let attrs = CFDictionary::<CFString, CFType>::from_slices(&[unsafe { kCVPixelBufferIOSurfacePropertiesKey }], &[io.as_ref()]);
    let mut raw = std::ptr::null_mut();
    // SAFETY: attributes have the documented CF types and raw is a valid out pointer.
    let status = unsafe { CVPixelBufferCreate(None, W as usize, H as usize, u32::from_be_bytes(format), Some(attrs.as_ref()), NonNull::from(&mut raw)) };
    assert_eq!(status, 0, "create transfer buffer");
    // SAFETY: successful Create returns a retained reference.
    unsafe { CFRetained::from_raw(NonNull::new(raw).expect("transfer buffer")) }
}

struct Lock<'a>(&'a CVImageBuffer, CVPixelBufferLockFlags);

impl<'a> Lock<'a> {
    fn new(buffer: &'a CVImageBuffer, flags: CVPixelBufferLockFlags) -> Self {
        // SAFETY: buffer stays retained throughout the lock.
        assert_eq!(unsafe { CVPixelBufferLockBaseAddress(buffer, flags) }, 0, "lock transfer buffer");
        Self(buffer, flags)
    }
}

impl Drop for Lock<'_> {
    fn drop(&mut self) {
        // SAFETY: new locked this live buffer with the same flags.
        unsafe { CVPixelBufferUnlockBaseAddress(self.0, self.1) };
    }
}

impl Transfer {
    pub(super) fn new() -> Self {
        let mut raw = std::ptr::null_mut();
        // SAFETY: raw is a valid out pointer; None selects the default allocator.
        let status = unsafe { VTPixelTransferSession::create(None, NonNull::from(&mut raw)) };
        assert_eq!(status, 0, "create pixel transfer");
        // SAFETY: successful Create returns a retained session.
        let session = unsafe { CFRetained::from_raw(NonNull::new(raw).expect("transfer session")) };
        let source = buffer(*b"BGRA");
        let dest = buffer(*b"420v");
        // SAFETY: all keys/values are immutable framework constants. Both objects are retained,
        // and the transfer session is toll-free usable as a VTSessionRef for its properties.
        let status = unsafe {
            source.set_attachment(kCVImageBufferColorPrimariesKey, kCVImageBufferColorPrimaries_ITU_R_709_2.as_ref(), CVAttachmentMode::ShouldPropagate);
            source.set_attachment(kCVImageBufferTransferFunctionKey, kCVImageBufferTransferFunction_ITU_R_709_2.as_ref(), CVAttachmentMode::ShouldPropagate);
            VTSessionSetProperty(
                session.as_ref(),
                kVTPixelTransferPropertyKey_DestinationYCbCrMatrix, Some(kCVImageBufferYCbCrMatrix_ITU_R_709_2.as_ref()),
            )
        };
        assert_eq!(status, 0, "set transfer matrix");
        Self { session, source, dest }
    }

    pub(super) fn convert(&mut self, rgba: &[u8]) -> [Vec<u8>; 3] {
        let (w, h) = (W as usize, H as usize);
        assert_eq!(rgba.len(), w * h * 4);
        {
            let _lock = Lock::new(&self.source, CVPixelBufferLockFlags(0));
            let base = CVPixelBufferGetBaseAddress(&self.source).cast::<u8>();
            let stride = CVPixelBufferGetBytesPerRow(&self.source);
            assert!(!base.is_null() && stride >= w * 4);
            // SAFETY: locked packed BGRA, created here at W × H; stride includes padding.
            let dst = unsafe { std::slice::from_raw_parts_mut(base, stride * h) };
            for (input, output) in rgba.chunks_exact(w * 4).zip(dst.chunks_exact_mut(stride)) {
                for (src, dst) in input.chunks_exact(4).zip(output[..w * 4].chunks_exact_mut(4)) {
                    dst.copy_from_slice(&[src[2], src[1], src[0], src[3]]);
                }
            }
        }
        // SAFETY: valid unlocked source and destination buffers retained by self.
        assert_eq!(unsafe { self.session.transfer_image(&self.source, &self.dest) }, 0, "convert BGRA to 420v");
        let _lock = Lock::new(&self.dest, CVPixelBufferLockFlags::ReadOnly);
        let mut packed = [Vec::new(), Vec::new(), Vec::new()];
        for (plane, rows) in [(0, h), (1, h / 2)] {
            let base = CVPixelBufferGetBaseAddressOfPlane(&self.dest, plane).cast::<u8>();
            let stride = CVPixelBufferGetBytesPerRowOfPlane(&self.dest, plane);
            assert!(!base.is_null() && stride >= w);
            // SAFETY: locked video-range NV12 created at W × H; luma has H rows and the
            // interleaved chroma plane H/2, each stride returned by CoreVideo.
            let src = unsafe { std::slice::from_raw_parts(base, stride * rows) };
            for row in src.chunks_exact(stride) {
                if plane == 0 {
                    packed[0].extend_from_slice(&row[..w]);
                } else {
                    for pair in row[..w].chunks_exact(2) {
                        packed[1].push(pair[0]);
                        packed[2].push(pair[1]);
                    }
                }
            }
        }
        packed
    }
}
