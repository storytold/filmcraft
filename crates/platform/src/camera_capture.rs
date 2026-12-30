//! macOS camera capture through AVFoundation: device listing, permission, and a live stream whose
//! latest frame is converted to RGBA for the Capture workspace's camera track.

/// One camera the host can list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CameraInfo {
    pub id: String,
    pub name: String,
    pub detail: String,
}

/// One camera picture, RGBA8, rows top to bottom.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CameraFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// The cameras currently connected.
pub fn cameras() -> Vec<CameraInfo> {
    imp::cameras()
}

/// The latest frame of `device_id` (`""` = default camera), scaled to fit `max_width` × `max_height`.
pub fn latest_frame(device_id: &str, max_width: u32, max_height: u32) -> Result<CameraFrame, String> {
    imp::latest_frame(device_id, max_width, max_height)
}

/// The latest retained camera pixel buffer for `device_id` (`""` = default camera), without a copy.
#[cfg(target_os = "macos")]
pub(crate) fn latest_buffer(device_id: &str) -> Result<crate::screen_capture::CapturedBuffer, String> {
    imp::latest_buffer(device_id)
}

#[cfg(target_os = "macos")]
mod imp {
    use super::{CameraFrame, CameraInfo};
    use crate::screen_capture::{CapturedBuffer, PixelBufferRef};

    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
    use std::time::{Duration, Instant};

    use block2::RcBlock;
    use dispatch2::{DispatchQueue, DispatchRetained};
    use objc2::rc::{Allocated, Retained};
    use objc2::runtime::{AnyObject, NSObjectProtocol, ProtocolObject};
    use objc2::{ClassType, DefinedClass, define_class, msg_send};
    use objc2_av_foundation::{
        AVAuthorizationStatus, AVCaptureConnection, AVCaptureDevice, AVCaptureDeviceDiscoverySession, AVCaptureDeviceInput, AVCaptureDevicePosition,
        AVCaptureDeviceType, AVCaptureDeviceTypeBuiltInWideAngleCamera, AVCaptureDeviceTypeContinuityCamera, AVCaptureDeviceTypeExternal, AVCaptureOutput,
        AVCaptureSession, AVCaptureSessionPresetHigh, AVCaptureVideoDataOutput, AVCaptureVideoDataOutputSampleBufferDelegate, AVMediaType, AVMediaTypeVideo,
    };
    use objc2_core_media::CMSampleBuffer;
    use objc2_core_video::{
        CVImageBuffer, CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow, CVPixelBufferGetHeight, CVPixelBufferGetPixelFormatType,
        CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress, kCVPixelFormatType_32BGRA,
    };
    use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSObject, NSString};

    struct CameraShared {
        latest: Mutex<(u64, Option<CapturedBuffer>)>,
        error: Mutex<Option<String>>,
    }

    define_class!(
        // SAFETY: NSObject has no subclassing requirements, and the class implements no `Drop`.
        #[unsafe(super(NSObject))]
        #[ivars = Arc<CameraShared>]
        #[name = "FilmCraftCameraOutput"]
        struct Output;

        // SAFETY: NSObjectProtocol has no additional requirements.
        unsafe impl NSObjectProtocol for Output {}

        // SAFETY: the callback runs on the session's serial dispatch queue and only copies the
        // pixel buffer into the shared slot; it never panics or unwinds.
        unsafe impl AVCaptureVideoDataOutputSampleBufferDelegate for Output {
            #[unsafe(method(captureOutput:didOutputSampleBuffer:fromConnection:))]
            fn capture_output_did_output_sample_buffer(
                &self,
                _output: &AVCaptureOutput,
                sample_buffer: &CMSampleBuffer,
                _connection: &AVCaptureConnection,
            ) {
                // SAFETY: `sample_buffer` is a live sample buffer borrowed for this callback.
                let Some(image) = (unsafe { sample_buffer.image_buffer() }) else {
                    return;
                };
                let shared = self.ivars();
                let format = CVPixelBufferGetPixelFormatType(&image);
                if format != kCVPixelFormatType_32BGRA {
                    *lock(&shared.error) = Some(format!("the camera delivered pixel format {format:#x}, expected 32BGRA"));
                    return;
                }
                let w = CVPixelBufferGetWidth(&image);
                let h = CVPixelBufferGetHeight(&image);
                if w == 0 || h == 0 {
                    *lock(&shared.error) = Some("the camera returned an invalid picture".into());
                    return;
                }
                let frame = CapturedBuffer { width: w as u32, height: h as u32, buffer: Arc::new(PixelBufferRef(image)) };
                let mut slot = lock(&shared.latest);
                slot.0 = slot.0.wrapping_add(1);
                slot.1 = Some(frame);
            }
        }
    );

    fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
        m.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Copies a retained camera pixel buffer into RGBA, scaling down to fit the requested box.
    fn to_rgba(captured: &CapturedBuffer, max_w: u32, max_h: u32) -> Result<CameraFrame, String> {
        let buffer: &CVImageBuffer = &captured.buffer.0;
        let (rw, rh) = (captured.width.max(1) as usize, captured.height.max(1) as usize);
        let row = CVPixelBufferGetBytesPerRow(buffer);
        if row < rw.saturating_mul(4) {
            return Err("the camera returned an invalid picture".into());
        }
        // SAFETY: `buffer` is a live pixel buffer; a read-only lock makes its base address valid.
        if unsafe { CVPixelBufferLockBaseAddress(buffer, CVPixelBufferLockFlags::ReadOnly) } != 0 {
            return Err("the camera pixel buffer could not be locked".into());
        }
        let base = CVPixelBufferGetBaseAddress(buffer);
        let result = if base.is_null() {
            Err("the camera returned an invalid picture".into())
        } else {
            let scale = (f64::from(max_w.max(2)) / rw as f64).min(f64::from(max_h.max(2)) / rh as f64).min(1.0);
            let w = ((rw as f64 * scale).round() as usize).max(2).min(rw);
            let h = ((rh as f64 * scale).round() as usize).max(2).min(rh);
            let mut rgba = vec![0u8; w.saturating_mul(h).saturating_mul(4)];
            let len = row.saturating_mul(rh);
            // SAFETY: the locked pixel buffer owns `row * rh` readable bytes at `base`.
            let src = unsafe { std::slice::from_raw_parts(base as *const u8, len) };
            for y in 0..h {
                let sy = (y * rh / h).min(rh - 1);
                let srow = &src[sy * row..sy * row + rw * 4];
                for x in 0..w {
                    let sx = (x * rw / w).min(rw - 1);
                    let si = sx * 4;
                    let di = (y * w + x) * 4;
                    if let Some(d) = rgba.get_mut(di..di + 4) {
                        d[0] = srow[si + 2];
                        d[1] = srow[si + 1];
                        d[2] = srow[si];
                        d[3] = 255;
                    }
                }
            }
            Ok(CameraFrame { width: w as u32, height: h as u32, rgba })
        };
        // SAFETY: the pixel buffer was locked read-only just above.
        unsafe {
            let _ = CVPixelBufferUnlockBaseAddress(buffer, CVPixelBufferLockFlags::ReadOnly);
        }
        result
    }

    fn media_type() -> Result<&'static AVMediaType, String> {
        // SAFETY: the AVFoundation media-type constants are initialized by the framework.
        unsafe { AVMediaTypeVideo }.ok_or_else(|| "camera media type is unavailable".to_string())
    }

    pub(super) fn cameras() -> Vec<CameraInfo> {
        let Ok(media) = media_type() else { return Vec::new() };
        // SAFETY: the device type constants are framework strings; the array retains them.
        let types: Vec<&AVCaptureDeviceType> =
            unsafe { vec![AVCaptureDeviceTypeExternal, AVCaptureDeviceTypeBuiltInWideAngleCamera, AVCaptureDeviceTypeContinuityCamera] };
        let array = NSArray::from_slice(&types);
        // SAFETY: all arguments are valid framework objects.
        let session = unsafe {
            AVCaptureDeviceDiscoverySession::discoverySessionWithDeviceTypes_mediaType_position(&array, Some(media), AVCaptureDevicePosition::Unspecified)
        };
        // SAFETY: the discovery session is a live object and returns an array of devices.
        let devices = unsafe { session.devices() };
        devices
            .iter()
            .map(|d| {
                // SAFETY: `d` is a live AVCaptureDevice.
                let id = unsafe { d.uniqueID() }.to_string();
                // SAFETY: `d` is a live AVCaptureDevice.
                let name = unsafe { d.localizedName() }.to_string();
                CameraInfo { id, name, detail: "Camera".into() }
            })
            .collect()
    }

    fn ensure_permission() -> Result<(), String> {
        let media = media_type()?;
        // SAFETY: the authorization query only reads the system status for the video media type.
        let status = unsafe { AVCaptureDevice::authorizationStatusForMediaType(media) };
        if status == AVAuthorizationStatus::Authorized {
            return Ok(());
        }
        if status == AVAuthorizationStatus::NotDetermined {
            let (tx, rx) = std::sync::mpsc::channel::<bool>();
            let block = RcBlock::new(move |allowed: objc2::runtime::Bool| {
                let _ = tx.send(allowed.as_bool());
            });
            // SAFETY: the completion block is a valid handler for the permission request.
            unsafe {
                AVCaptureDevice::requestAccessForMediaType_completionHandler(media, &block);
            }
            return match rx.recv_timeout(Duration::from_secs(30)) {
                Ok(true) => Ok(()),
                Ok(false) => Err("camera access was denied: allow FilmCraft in System Settings › Privacy & Security › Camera".into()),
                Err(_) => Err("the camera permission request did not answer in time".into()),
            };
        }
        Err("camera access is not allowed: allow FilmCraft in System Settings › Privacy & Security › Camera".into())
    }

    struct Session {
        session: Retained<AVCaptureSession>,
        _output: Retained<Output>,
        _queue: DispatchRetained<DispatchQueue>,
        shared: Arc<CameraShared>,
        consumed: AtomicU64,
        converted: Option<(u64, CameraFrame)>,
        key: String,
    }

    // SAFETY: the Objective-C handles are only touched while holding the global session mutex
    // (or by AVFoundation's own dispatch queue through the shared state); the class is not tied
    // to a thread.
    unsafe impl Send for Session {}

    impl Drop for Session {
        fn drop(&mut self) {
            // SAFETY: `session` is a live AVCaptureSession; stopping it on drop is safe.
            unsafe {
                self.session.stopRunning();
            }
        }
    }

    static SESSION: Mutex<Option<Session>> = Mutex::new(None);

    fn open_session(device_id: &str) -> Result<Session, String> {
        ensure_permission()?;
        let media = media_type()?;
        let device = if device_id.is_empty() {
            // SAFETY: the default camera query only reads the system's default device.
            unsafe { AVCaptureDevice::defaultDeviceWithMediaType(media) }
        } else {
            let uid = NSString::from_str(device_id);
            // SAFETY: the device lookup is a read-only query for the unique ID string.
            unsafe { AVCaptureDevice::deviceWithUniqueID(&uid) }
        }
        .ok_or_else(|| format!("camera `{device_id}` is not available"))?;
        // SAFETY: a fresh capture session is created; the preset is a framework string.
        let session = unsafe {
            let s = AVCaptureSession::new();
            s.setSessionPreset(AVCaptureSessionPresetHigh);
            s
        };
        // SAFETY: `device` is live; the input initializer returns an error rather than nil.
        let input = unsafe { AVCaptureDeviceInput::deviceInputWithDevice_error(&device) }.map_err(|e| e.localizedDescription().to_string())?;
        // SAFETY: the session is a fresh live object; canAddInput only checks compatibility.
        if !unsafe { session.canAddInput(&input) } {
            return Err("the camera input cannot be added to the capture session".into());
        }
        // SAFETY: the session is configured with the compatible input.
        unsafe { session.addInput(&input) };
        // SAFETY: a fresh video data output is created and configured with a BGRA dictionary.
        let output = unsafe {
            let output = AVCaptureVideoDataOutput::new();
            let key = NSString::from_str("PixelFormatType");
            let value = NSNumber::new_u32(kCVPixelFormatType_32BGRA);
            let key_ref: &NSString = &key;
            let value_ref: &AnyObject = &value;
            let settings: Retained<NSDictionary<NSString, AnyObject>> = NSDictionary::from_slices(&[key_ref], &[value_ref]);
            output.setVideoSettings(Some(&settings));
            output.setAlwaysDiscardsLateVideoFrames(true);
            output
        };
        let shared = Arc::new(CameraShared { latest: Mutex::new((0, None)), error: Mutex::new(None) });
        // SAFETY: Output is a defined NSObject subclass with `Arc<CameraShared>` ivars.
        let delegate: Retained<Output> = unsafe {
            let alloc: Allocated<Output> = msg_send![Output::class(), alloc];
            let this = alloc.set_ivars(Arc::clone(&shared));
            msg_send![super(this), init]
        };
        let queue = DispatchQueue::new("filmcraft.camera.capture", None);
        let proto: &ProtocolObject<dyn AVCaptureVideoDataOutputSampleBufferDelegate> = ProtocolObject::from_ref(&*delegate);
        // SAFETY: `output` is live and the delegate/queue stay retained in the session.
        unsafe { output.setSampleBufferDelegate_queue(Some(proto), Some(&queue)) };
        // SAFETY: the session is a fresh live object; canAddOutput only checks compatibility.
        if !unsafe { session.canAddOutput(&output) } {
            return Err("the camera output cannot be added to the capture session".into());
        }
        // SAFETY: the session is configured with the compatible output.
        unsafe {
            session.addOutput(&output);
            session.startRunning();
        }
        Ok(Session { session, _output: delegate, _queue: queue, shared, consumed: AtomicU64::new(0), converted: None, key: device_id.to_string() })
    }

    fn with_latest<T>(device_id: &str, wait_fresh: bool, f: impl FnOnce(&mut Session, u64, CapturedBuffer) -> Result<T, String>) -> Result<T, String> {
        let mut guard = lock(&SESSION);
        if guard.as_ref().is_some_and(|s| s.key != device_id) {
            *guard = None;
        }
        if guard.is_none() {
            *guard = Some(open_session(device_id)?);
        }
        let Some(session) = guard.as_mut() else {
            return Err("the camera stream did not start".into());
        };
        let start = Instant::now();
        loop {
            let (seq, captured) = {
                let slot = lock(&session.shared.latest);
                (slot.0, slot.1.clone())
            };
            let fresh = seq > session.consumed.load(Ordering::Relaxed);
            if let Some(err) = lock(&session.shared.error).clone() {
                return Err(err);
            }
            let wait = if captured.is_some() { Duration::from_millis(50) } else { Duration::from_millis(5000) };
            if fresh || (!wait_fresh && captured.is_some()) || start.elapsed() >= wait {
                if let Some(captured) = captured {
                    if fresh {
                        session.consumed.store(seq, Ordering::Relaxed);
                    }
                    return f(session, seq, captured);
                }
                if start.elapsed() >= wait {
                    return Err("the camera produced no frame in time".into());
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    pub(super) fn latest_frame(device_id: &str, max_w: u32, max_h: u32) -> Result<CameraFrame, String> {
        with_latest(device_id, true, |session, seq, captured| {
            if let Some((cseq, frame)) = &session.converted
                && *cseq == seq
                && frame.width <= max_w
                && frame.height <= max_h
            {
                return Ok(frame.clone());
            }
            let frame = to_rgba(&captured, max_w, max_h)?;
            session.converted = Some((seq, frame.clone()));
            Ok(frame)
        })
    }

    pub(super) fn latest_buffer(device_id: &str) -> Result<CapturedBuffer, String> {
        with_latest(device_id, false, |_session, _seq, captured| Ok(captured))
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use super::{CameraFrame, CameraInfo};

    pub(super) fn cameras() -> Vec<CameraInfo> {
        Vec::new()
    }

    pub(super) fn latest_frame(_device_id: &str, _max_width: u32, _max_height: u32) -> Result<CameraFrame, String> {
        Err("camera capture is not available on this system yet".into())
    }
}
