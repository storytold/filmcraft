//! macOS system audio capture through ScreenCaptureKit: a continuous stream of the computer's
//! output audio as planar float samples, for the Capture workspace's System Audio track.

/// One open system-audio stream.
#[cfg(target_os = "macos")]
pub struct SystemAudioStream {
    session: imp::Session,
}

#[cfg(target_os = "macos")]
impl SystemAudioStream {
    pub fn read(&mut self, frames: usize) -> Vec<Vec<f32>> {
        self.session.read(frames)
    }

    pub fn discard(&mut self) {
        self.session.discard();
    }

    pub fn stop(&mut self) {
        self.session.stop();
    }

    /// A decode or capture error reported by the stream, if any.
    pub fn error(&self) -> Option<String> {
        self.session.error()
    }
}

/// Whether system audio capture can be attempted on this system.
pub fn available() -> bool {
    cfg!(target_os = "macos")
}

/// Starts capturing the computer's output audio. `sample_rate` is requested from ScreenCaptureKit
/// (48000 is what the capture recorder uses).
#[cfg(target_os = "macos")]
pub fn start(sample_rate: u32) -> Result<SystemAudioStream, String> {
    Ok(SystemAudioStream { session: imp::start(sample_rate)? })
}

#[cfg(not(target_os = "macos"))]
pub fn start(_sample_rate: u32) -> Result<SystemAudioStream, String> {
    Err("system audio capture is not available on this system yet".into())
}

#[cfg(target_os = "macos")]
mod imp {
    use std::collections::VecDeque;
    use std::ffi::c_void;
    use std::ptr;
    use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
    use std::time::{Duration, Instant};

    use block2::RcBlock;
    use dispatch2::{DispatchQueue, DispatchRetained};
    use objc2::rc::{Allocated, Retained};
    use objc2::runtime::{NSObjectProtocol, ProtocolObject};
    use objc2::{ClassType, DefinedClass, define_class, msg_send};
    use objc2_core_audio_types::{
        AudioBuffer, AudioBufferList, AudioStreamBasicDescription, kAudioFormatFlagIsFloat, kAudioFormatFlagIsNonInterleaved, kAudioFormatFlagIsSignedInteger,
        kAudioFormatLinearPCM,
    };
    use objc2_core_media::{CMAudioFormatDescriptionGetStreamBasicDescription, CMBlockBuffer, CMSampleBuffer};
    use objc2_foundation::{NSArray, NSError, NSObject};
    use objc2_screen_capture_kit::{SCContentFilter, SCShareableContent, SCStream, SCStreamConfiguration, SCStreamOutput, SCStreamOutputType, SCWindow};

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(value: *const c_void);
    }

    #[repr(C)]
    struct Abl2 {
        number_buffers: u32,
        buffers: [AudioBuffer; 2],
    }

    struct Shared {
        channels: usize,
        rate: u32,
        /// Planar ring buffers: one VecDeque of samples per channel.
        samples: Mutex<Vec<VecDeque<f32>>>,
        error: Mutex<Option<String>>,
    }

    define_class!(
        // SAFETY: NSObject has no subclassing requirements, and the class implements no `Drop`.
        #[unsafe(super(NSObject))]
        #[ivars = Arc<Shared>]
        #[name = "FilmCraftSystemAudioOutput"]
        struct Output;

        // SAFETY: NSObjectProtocol has no additional requirements.
        unsafe impl NSObjectProtocol for Output {}

        // SAFETY: the callback runs on the stream's serial dispatch queue and only appends
        // decoded PCM samples to the shared buffers; it never panics or unwinds.
        unsafe impl SCStreamOutput for Output {
            #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
            fn stream_did_output_sample_buffer_of_type(
                &self,
                _stream: &SCStream,
                sample_buffer: &CMSampleBuffer,
                r#type: SCStreamOutputType,
            ) {
                if r#type != SCStreamOutputType::Audio {
                    return;
                }
                if let Err(e) = decode_samples(sample_buffer, self.ivars()) {
                    *lock(&self.ivars().error) = Some(e);
                }
            }
        }
    );

    fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
        m.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn decode_samples(buffer: &CMSampleBuffer, shared: &Shared) -> Result<(), String> {
        // SAFETY: `buffer` is a live audio CMSampleBuffer borrowed for this callback.
        let Some(desc) = (unsafe { buffer.format_description() }) else {
            return Ok(());
        };
        // SAFETY: CMAudioFormatDescription is CMFormatDescription; the pointer is null when the
        // description is not an audio format description.
        let asbd_ptr = unsafe { CMAudioFormatDescriptionGetStreamBasicDescription(&desc) };
        if asbd_ptr.is_null() {
            return Ok(());
        }
        // SAFETY: the pointer points to the format description's ASBD, read-only.
        let asbd: &AudioStreamBasicDescription = unsafe { &*asbd_ptr };
        let format = asbd.mFormatID;
        let flags = asbd.mFormatFlags;
        let bits = asbd.mBitsPerChannel;
        let asbd_channels = asbd.mChannelsPerFrame.clamp(1, 8) as usize;
        let float = flags & kAudioFormatFlagIsFloat != 0;
        let non_interleaved = flags & kAudioFormatFlagIsNonInterleaved != 0;
        if format != kAudioFormatLinearPCM || !(float || flags & kAudioFormatFlagIsSignedInteger != 0) {
            return Err(format!("unsupported system audio format ({format:#x}, flags {flags:#x})"));
        }
        if !matches!(bits, 16 | 32) {
            return Err(format!("unsupported system audio sample size: {bits} bits"));
        }
        let mut abl = Abl2 {
            number_buffers: 0,
            buffers: [
                AudioBuffer { mNumberChannels: 0, mDataByteSize: 0, mData: ptr::null_mut() },
                AudioBuffer { mNumberChannels: 0, mDataByteSize: 0, mData: ptr::null_mut() },
            ],
        };
        let mut block: *mut CMBlockBuffer = ptr::null_mut();
        // SAFETY: `abl` holds two AudioBuffer entries, enough for the configured stereo stream;
        // the returned block buffer is retained and released below.
        let status = unsafe {
            buffer.audio_buffer_list_with_retained_block_buffer(
                ptr::null_mut(),
                (&mut abl as *mut Abl2).cast::<AudioBufferList>(),
                std::mem::size_of::<Abl2>(),
                None,
                None,
                0,
                &mut block,
            )
        };
        if status != 0 {
            return Err(format!("could not read system audio buffers (OSStatus {status})"));
        }
        let mut decoded: Vec<Vec<f32>> = vec![Vec::new(); shared.channels];
        let bytes = (bits / 8) as usize;
        let sample = |ptr: *const u8| -> f32 {
            // SAFETY: the caller passes a pointer inside a buffer of at least `bytes` bytes.
            let raw = unsafe { std::slice::from_raw_parts(ptr, bytes) };
            if float && bits == 32 {
                f32::from_ne_bytes([raw[0], raw[1], raw[2], raw[3]])
            } else if bits == 16 {
                f32::from(i16::from_ne_bytes([raw[0], raw[1]])) / 32768.0
            } else {
                f32::from_ne_bytes([raw[0], raw[1], raw[2], raw[3]]) as f32 / 2_147_483_648.0
            }
        };
        let nbuf = (abl.number_buffers as usize).min(2);
        if non_interleaved && nbuf >= 1 {
            // One buffer per channel.
            for (c, buf) in abl.buffers[..nbuf].iter().enumerate() {
                if c >= shared.channels || buf.mData.is_null() {
                    continue;
                }
                let frames = (buf.mDataByteSize as usize) / bytes;
                // SAFETY: the buffer owns `mDataByteSize` bytes of PCM samples.
                let data = buf.mData as *const u8;
                for i in 0..frames {
                    // SAFETY: `i * bytes` is inside the buffer's byte size.
                    let p = unsafe { data.add(i * bytes) };
                    let v = sample(p);
                    decoded[c].push(if v.is_finite() { v.clamp(-1.0, 1.0) } else { 0.0 });
                }
            }
        } else if nbuf >= 1 {
            // Interleaved: one buffer with all channels.
            let buf = &abl.buffers[0];
            if !buf.mData.is_null() {
                let ch = asbd_channels;
                let frame_bytes = ch * bytes;
                let frames = (buf.mDataByteSize as usize).checked_div(frame_bytes).unwrap_or(0);
                // SAFETY: the buffer owns `mDataByteSize` bytes of PCM samples.
                let data = buf.mData as *const u8;
                for i in 0..frames {
                    for c in 0..shared.channels {
                        let cc = c.min(ch - 1);
                        // SAFETY: `i * frame_bytes + cc * bytes` is inside the buffer.
                        let p = unsafe { data.add(i * frame_bytes + cc * bytes) };
                        let v = sample(p);
                        decoded[c].push(if v.is_finite() { v.clamp(-1.0, 1.0) } else { 0.0 });
                    }
                }
            }
        }
        if !block.is_null() {
            // SAFETY: the block buffer came from the retained-block-buffer call and is released once.
            unsafe { CFRelease(block.cast()) };
        }
        if let Some(e) = lock(&shared.error).as_ref() {
            return Err(e.clone());
        }
        let mut ring = lock(&shared.samples);
        let cap = (shared.rate as usize).saturating_mul(shared.channels).saturating_mul(10).max(48_000);
        for (c, samples) in decoded.into_iter().enumerate() {
            if let Some(dst) = ring.get_mut(c) {
                // Keep at most 10 seconds buffered: drop the oldest if the recorder fell behind.
                let overflow = dst.len().saturating_add(samples.len()).saturating_sub(cap);
                for _ in 0..overflow.min(dst.len()) {
                    dst.pop_front();
                }
                dst.extend(samples);
            }
        }
        Ok(())
    }

    pub(super) struct Session {
        stream: Retained<SCStream>,
        _output: Retained<Output>,
        _queue: DispatchRetained<DispatchQueue>,
        shared: Arc<Shared>,
    }

    // SAFETY: the Objective-C handles are touched only from the stream's owner thread (and the
    // background callback through the shared buffers); the class is not tied to a thread.
    unsafe impl Send for Session {}

    impl Session {
        pub(super) fn error(&self) -> Option<String> {
            lock(&self.shared.error).clone()
        }

        pub(super) fn read(&mut self, frames: usize) -> Vec<Vec<f32>> {
            let mut ring = lock(&self.shared.samples);
            ring.iter_mut()
                .map(|ch| {
                    let n = frames.min(ch.len());
                    ch.drain(..n).collect()
                })
                .collect()
        }

        pub(super) fn discard(&mut self) {
            for ch in lock(&self.shared.samples).iter_mut() {
                ch.clear();
            }
        }

        pub(super) fn stop(&mut self) {
            // SAFETY: `stream` is a live SCStream; stopping it asynchronously is safe.
            unsafe {
                self.stream.stopCaptureWithCompletionHandler(None);
            }
        }
    }

    impl Drop for Session {
        fn drop(&mut self) {
            self.stop();
        }
    }

    fn error_text(err: *mut NSError) -> String {
        if err.is_null() {
            return "ScreenCaptureKit returned an error".into();
        }
        // SAFETY: the callback hands us either null or a live NSError for its duration.
        let err: &NSError = unsafe { &*err };
        err.localizedDescription().to_string()
    }

    fn shareable_content() -> Result<Retained<SCShareableContent>, String> {
        let (tx, rx) = std::sync::mpsc::channel::<Result<usize, String>>();
        let block = RcBlock::new(move |content: *mut SCShareableContent, err: *mut NSError| {
            let result = if !err.is_null() {
                Err(error_text(err))
            } else if content.is_null() {
                Err("ScreenCaptureKit returned no shareable content".into())
            } else {
                // SAFETY: `content` is a live callback argument; retain it before sending.
                let retained = unsafe { Retained::retain(content) };
                retained.map(|r| Retained::into_raw(r) as usize).ok_or_else(|| "ScreenCaptureKit content was null".into())
            };
            let _ = tx.send(result);
        });
        // SAFETY: the block is a valid completion handler.
        unsafe {
            SCShareableContent::getShareableContentWithCompletionHandler(&block);
        }
        let ptr = rx.recv_timeout(Duration::from_secs(5)).map_err(|_| "ScreenCaptureKit did not answer in time".to_string())??;
        // SAFETY: the pointer came from Retained::into_raw with +1 retain count.
        unsafe { Retained::from_raw(ptr as *mut SCShareableContent) }.ok_or_else(|| "ScreenCaptureKit content was null".into())
    }

    pub(super) fn start(sample_rate: u32) -> Result<Session, String> {
        let rate = sample_rate.clamp(8_000, 192_000);
        let content = shareable_content()?;
        // SAFETY: `content` is a live SCShareableContent.
        let displays = unsafe { content.displays() };
        let display = displays.iter().next().ok_or_else(|| "no display available for system audio capture".to_string())?;
        // SAFETY: the display is live and the empty array excludes no windows.
        let filter: Retained<SCContentFilter> = unsafe {
            let alloc: Allocated<SCContentFilter> = msg_send![SCContentFilter::class(), alloc];
            let windows = NSArray::<SCWindow>::new();
            SCContentFilter::initWithDisplay_excludingWindows(alloc, &display, &windows)
        };
        // SAFETY: configuration is a fresh SCStreamConfiguration.
        let config = unsafe { SCStreamConfiguration::new() };
        // SAFETY: all setters only configure the fresh object.
        unsafe {
            config.setWidth(2);
            config.setHeight(2);
            config.setCapturesAudio(true);
            config.setSampleRate(rate as isize);
            config.setChannelCount(2);
            config.setExcludesCurrentProcessAudio(true);
            config.setShowsCursor(false);
        }
        let shared = Arc::new(Shared { channels: 2, rate, samples: Mutex::new(vec![VecDeque::new(); 2]), error: Mutex::new(None) });
        // SAFETY: Output is a defined NSObject subclass with `Arc<Shared>` ivars.
        let output: Retained<Output> = unsafe {
            let alloc: Allocated<Output> = msg_send![Output::class(), alloc];
            let this = alloc.set_ivars(Arc::clone(&shared));
            msg_send![super(this), init]
        };
        // SAFETY: `filter` and `config` are live; no delegate is needed.
        let stream: Retained<SCStream> = unsafe {
            let alloc: Allocated<SCStream> = msg_send![SCStream::class(), alloc];
            SCStream::initWithFilter_configuration_delegate(alloc, &filter, &config, None)
        };
        let queue = DispatchQueue::new("filmcraft.system-audio", None);
        let proto: &ProtocolObject<dyn SCStreamOutput> = ProtocolObject::from_ref(&*output);
        // SAFETY: `output` implements SCStreamOutput and stays retained; `queue` is live.
        unsafe { stream.addStreamOutput_type_sampleHandlerQueue_error(proto, SCStreamOutputType::Audio, Some(&queue)) }
            .map_err(|e| e.localizedDescription().to_string())?;
        let (tx, rx) = std::sync::mpsc::channel::<Option<String>>();
        let block = RcBlock::new(move |err: *mut NSError| {
            let msg = if err.is_null() { None } else { Some(error_text(err)) };
            let _ = tx.send(msg);
        });
        // SAFETY: the block is a valid completion handler for the live stream.
        unsafe {
            stream.startCaptureWithCompletionHandler(Some(&block));
        }
        let started = rx.recv_timeout(Duration::from_secs(5)).map_err(|_| "system audio capture did not start in time".to_string())?;
        if let Some(e) = started {
            return Err(e);
        }
        // Wait briefly for the first real audio buffer so a silent/misconfigured start is caught.
        let wait = Instant::now();
        while wait.elapsed() < Duration::from_millis(800) {
            if lock(&shared.error).is_some() {
                break;
            }
            if lock(&shared.samples).iter().any(|c| !c.is_empty()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        if let Some(e) = lock(&shared.error).clone() {
            return Err(e);
        }
        Ok(Session { stream, _output: output, _queue: queue, shared })
    }
}
