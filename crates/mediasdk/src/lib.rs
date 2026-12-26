//! Rust bindings for the Insta360 MediaSDK — the library behind Insta360
//! Studio's stitching: FlowState stabilization, the stitch types and the AI
//! stitching models.
//!
//! The SDK is proprietary C++, distributed through Insta360's developer
//! program; this crate never vendors it. `build.rs` looks for an extracted
//! package at `INSTA360_MEDIASDK_DIR` and compiles the C++ shim (`shim/`)
//! against it. Without the package the crate compiles this stub: [`available`]
//! is false and every call reports [`MediaSdkError::NotConfigured`].

use std::path::{Path, PathBuf};

#[cfg(mediasdk_linked)]
use std::ffi::{CStr, CString};
#[cfg(mediasdk_linked)]
use std::os::raw::{c_char, c_int};
#[cfg(mediasdk_linked)]
use std::sync::OnceLock;

/// The stitching presets the SDK exposes (`ins::STITCH_TYPE`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StitchType {
    /// Template-based stitching: the fastest.
    #[default]
    Template,
    /// Optical-flow stitching: better seams at a moderate cost.
    OptFlow,
    /// Dynamic optical-flow stitching: per-frame flow for moving scenes.
    DynamicStitch,
    /// AI stitching: the highest quality and the slowest; the SDK's model
    /// root must be set at [`init`].
    AiStitch,
}

#[cfg(mediasdk_linked)]
impl StitchType {
    fn to_raw(self) -> i32 {
        match self {
            Self::Template => 0,
            Self::OptFlow => 1,
            Self::DynamicStitch => 2,
            Self::AiStitch => 3,
        }
    }
}

/// One bake request: the inputs, the output, and the picture parameters.
/// Paths must be valid Unicode — the SDK takes UTF-8 strings.
#[derive(Clone, Debug)]
pub struct StitchRequest {
    /// Input `.insv` files: one, or the `_00_`/`_10_` pair of a split-file
    /// recording (the SDK auto-pairs a renamed file passed alone).
    pub inputs: Vec<PathBuf>,
    /// The `.mp4` to write.
    pub output: PathBuf,
    /// The stitching preset.
    pub stitch_type: StitchType,
    /// Output picture size; `None` keeps the SDK default (the source size).
    pub output_size: Option<(u32, u32)>,
    /// Output bitrate in bits/s; `None` matches the input.
    pub bitrate: Option<u64>,
    /// FlowState gyro stabilization.
    pub flowstate: bool,
    /// DirectionLock stabilization (implies [`Self::flowstate`]).
    pub directionlock: bool,
    /// Denoise the stitched picture.
    pub denoise: bool,
    /// CUDA acceleration (the SDK's GPU version requires it).
    pub cuda: bool,
    /// H.265 encoder instead of H.264.
    pub h265: bool,
    /// 10-bit export (SDK 3.2+; downgraded to 8-bit when the source is 8-bit).
    pub ten_bit: bool,
    /// ImageFusion (not with [`StitchType::Template`]).
    pub stitch_fusion: bool,
}

/// Media file properties as the SDK sees them.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MediaFileInfo {
    /// An `ins::MediaFileType` value (the capture mode).
    pub media_type: i32,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub bitrate: i64,
    pub duration_ms: i64,
}

/// Why a call did not produce a result.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum MediaSdkError {
    /// The build has no MediaSDK: set `INSTA360_MEDIASDK_DIR` to an extracted
    /// package and rebuild.
    #[error("Insta360 MediaSDK is not configured for this build")]
    NotConfigured,
    /// A path could not be passed to the SDK (it requires UTF-8 strings).
    #[error("path is not valid Unicode for the SDK")]
    BadPath,
    /// The SDK reported a failure.
    #[error("MediaSDK failed: {0}")]
    Failed(String),
}

/// The shim's request struct, mirroring `MsStitchParams`.
#[cfg(mediasdk_linked)]
#[repr(C)]
struct MsStitchParams {
    inputs: *const *const c_char,
    input_count: c_int,
    output: *const c_char,
    stitch_type: c_int,
    output_width: c_int,
    output_height: c_int,
    bitrate: i64,
    flowstate: c_int,
    direction_lock: c_int,
    denoise: c_int,
    cuda: c_int,
    h265: c_int,
    ten_bit: c_int,
    stitch_fusion: c_int,
}

/// The shim's media info struct, mirroring `MsMediaInfo`.
#[cfg(mediasdk_linked)]
#[repr(C)]
struct MsMediaInfo {
    media_type: c_int,
    width: c_int,
    height: c_int,
    fps: f64,
    bitrate: i64,
    duration_ms: i64,
}

#[cfg(mediasdk_linked)]
unsafe extern "C" {
    fn MsInit(model_root_dir: *const c_char, log_path: *const c_char, log_level: c_int) -> c_int;
    fn MsVersion() -> *const c_char;
    fn MsGetMediaFileInfo(inputs: *const *const c_char, input_count: c_int, out: *mut MsMediaInfo) -> c_int;
    fn MsStitchJobNew(params: *const MsStitchParams) -> *mut std::ffi::c_void;
    fn MsStitchJobStart(job: *mut std::ffi::c_void) -> c_int;
    fn MsStitchJobWait(job: *mut std::ffi::c_void) -> c_int;
    fn MsStitchJobProgress(job: *const std::ffi::c_void) -> c_int;
    fn MsStitchJobDone(job: *const std::ffi::c_void) -> c_int;
    fn MsStitchJobError(job: *const std::ffi::c_void) -> *const c_char;
    fn MsStitchJobCancel(job: *mut std::ffi::c_void);
    fn MsStitchJobFree(job: *mut std::ffi::c_void);
}

#[cfg(mediasdk_linked)]
static INIT: OnceLock<Result<(), MediaSdkError>> = OnceLock::new();

#[cfg(mediasdk_linked)]
fn c_string(path: &Path) -> Result<CString, MediaSdkError> {
    CString::new(path.to_string_lossy().into_owned()).map_err(|_| MediaSdkError::BadPath)
}

/// The package's `bin/models` directory when the build knows its root, so the
/// AI features find their models without the environment variable.
#[cfg(mediasdk_linked)]
fn default_model_dir() -> Option<PathBuf> {
    let dir = option_env!("FILMCRAFT_MEDIASDK_DIR")?;
    let models = Path::new(dir).join("bin").join("models");
    models.is_dir().then_some(models)
}

#[cfg(mediasdk_linked)]
fn do_init(model_root_dir: Option<&Path>) -> Result<(), MediaSdkError> {
    let dir = model_root_dir.map(Path::to_path_buf).or_else(default_model_dir);
    let c_dir = match dir.as_deref() {
        Some(p) => Some(c_string(p)?),
        None => None,
    };
    let rc = unsafe { MsInit(c_dir.as_ref().map_or(std::ptr::null(), |c| c.as_ptr()), std::ptr::null(), 2) };
    if rc != 0 {
        return Err(MediaSdkError::Failed(format!("MsInit returned {rc}")));
    }
    Ok(())
}

/// Whether this build links a real MediaSDK.
pub fn available() -> bool {
    cfg!(mediasdk_linked)
}

/// Initialise the SDK once per process. `model_root_dir` overrides the
/// package's `bin/models` default (the AI features read their models from it).
pub fn init(model_root_dir: Option<&Path>) -> Result<(), MediaSdkError> {
    #[cfg(mediasdk_linked)]
    {
        INIT.get_or_init(|| do_init(model_root_dir)).clone()
    }
    #[cfg(not(mediasdk_linked))]
    {
        let _ = model_root_dir;
        Err(MediaSdkError::NotConfigured)
    }
}

/// The SDK version, e.g. `"3.2.0"`; `None` when no MediaSDK is linked or
/// [`init`] has not run yet.
pub fn version() -> Option<String> {
    #[cfg(mediasdk_linked)]
    {
        let s = unsafe { MsVersion() };
        if s.is_null() {
            None
        } else {
            let text = unsafe { CStr::from_ptr(s) }.to_string_lossy();
            (!text.is_empty()).then(|| text.into_owned())
        }
    }
    #[cfg(not(mediasdk_linked))]
    {
        None
    }
}

/// Query media file properties of 1..2 input files.
pub fn media_file_info(inputs: &[&Path]) -> Result<MediaFileInfo, MediaSdkError> {
    #[cfg(mediasdk_linked)]
    {
        if inputs.is_empty() || inputs.len() > 2 {
            return Err(MediaSdkError::Failed("1..2 input files expected".into()));
        }
        let c: Vec<CString> = inputs.iter().map(|p| c_string(p)).collect::<Result<_, _>>()?;
        let ptrs: Vec<*const c_char> = c.iter().map(|s| s.as_ptr()).collect();
        let mut out: MsMediaInfo = unsafe { std::mem::zeroed() };
        let rc = unsafe { MsGetMediaFileInfo(ptrs.as_ptr(), c.len() as c_int, &mut out) };
        if rc != 0 {
            return Err(MediaSdkError::Failed(format!("MsGetMediaFileInfo returned {rc}")));
        }
        Ok(MediaFileInfo {
            media_type: out.media_type,
            width: out.width.max(0) as u32,
            height: out.height.max(0) as u32,
            fps: out.fps,
            bitrate: out.bitrate,
            duration_ms: out.duration_ms,
        })
    }
    #[cfg(not(mediasdk_linked))]
    {
        let _ = inputs;
        Err(MediaSdkError::NotConfigured)
    }
}

/// An in-flight stitch job: [`StitchJob::start`] launches it, the job thread
/// polls [`StitchJob::progress`], blocks in [`StitchJob::wait`] and may
/// [`StitchJob::cancel`] from any thread. One thread drives a job at a time;
/// the job is `Send` so the engine can move it between its threads.
pub struct StitchJob {
    #[cfg_attr(mediasdk_absent, allow(dead_code))]
    job: *mut std::ffi::c_void,
}

// Safety: the shim's job is driven by one thread at a time (start, poll,
// wait) while any thread may cancel it; moving it between the threads that
// do so is the engine's job model.
unsafe impl Send for StitchJob {}

impl StitchJob {
    /// Create and start a stitch job for `request`.
    pub fn start(request: &StitchRequest) -> Result<Self, MediaSdkError> {
        #[cfg(mediasdk_linked)]
        {
            start_job(request)
        }
        #[cfg(not(mediasdk_linked))]
        {
            let _ = request;
            Err(MediaSdkError::NotConfigured)
        }
    }

    /// The last progress percentage the SDK reported, 0..=100.
    pub fn progress(&self) -> i32 {
        #[cfg(mediasdk_linked)]
        {
            unsafe { MsStitchJobProgress(self.job) }
        }
        #[cfg(not(mediasdk_linked))]
        {
            let _ = self;
            0
        }
    }

    /// Whether the job finished (success, error or cancel).
    pub fn done(&self) -> bool {
        #[cfg(mediasdk_linked)]
        {
            unsafe { MsStitchJobDone(self.job) != 0 }
        }
        #[cfg(not(mediasdk_linked))]
        {
            let _ = self;
            true
        }
    }

    /// The SDK's last error text, when it reported one.
    pub fn error(&self) -> Option<String> {
        #[cfg(mediasdk_linked)]
        {
            let s = unsafe { MsStitchJobError(self.job) };
            if s.is_null() { None } else { Some(unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned()) }
        }
        #[cfg(not(mediasdk_linked))]
        {
            let _ = self;
            None
        }
    }

    /// Cancel from any thread; [`Self::wait`] then reports the cancellation.
    pub fn cancel(&self) {
        #[cfg(mediasdk_linked)]
        {
            unsafe { MsStitchJobCancel(self.job) }
        }
        #[cfg(not(mediasdk_linked))]
        {
            let _ = self;
        }
    }

    /// Block until the stitch finishes or is cancelled.
    pub fn wait(&self) -> Result<(), MediaSdkError> {
        #[cfg(mediasdk_linked)]
        {
            let rc = unsafe { MsStitchJobWait(self.job) };
            match rc {
                0 => Ok(()),
                -2 => Err(MediaSdkError::Failed("cancelled".into())),
                code => {
                    let text = self.error().map(|t| format!(": {t}")).unwrap_or_default();
                    Err(MediaSdkError::Failed(format!("SDK error {code}{text}")))
                }
            }
        }
        #[cfg(not(mediasdk_linked))]
        {
            let _ = self;
            Err(MediaSdkError::NotConfigured)
        }
    }
}

#[cfg(mediasdk_linked)]
fn start_job(request: &StitchRequest) -> Result<StitchJob, MediaSdkError> {
    if request.inputs.is_empty() || request.inputs.len() > 2 {
        return Err(MediaSdkError::Failed("1..2 input files expected".into()));
    }
    let c_inputs: Vec<CString> = request.inputs.iter().map(|p| c_string(p)).collect::<Result<_, _>>()?;
    let c_output = c_string(&request.output)?;
    let input_ptrs: Vec<*const c_char> = c_inputs.iter().map(|s| s.as_ptr()).collect();
    let params = MsStitchParams {
        inputs: input_ptrs.as_ptr(),
        input_count: input_ptrs.len() as c_int,
        output: c_output.as_ptr(),
        stitch_type: request.stitch_type.to_raw(),
        output_width: request.output_size.map_or(i32::MIN, |(w, _)| w as i32),
        output_height: request.output_size.map_or(i32::MIN, |(_, h)| h as i32),
        bitrate: request.bitrate.map_or(i64::MIN, |b| b as i64),
        flowstate: request.flowstate as c_int,
        direction_lock: request.directionlock as c_int,
        denoise: request.denoise as c_int,
        cuda: request.cuda as c_int,
        h265: request.h265 as c_int,
        ten_bit: request.ten_bit as c_int,
        stitch_fusion: request.stitch_fusion as c_int,
    };
    let job = unsafe { MsStitchJobNew(&params) };
    if job.is_null() {
        return Err(MediaSdkError::Failed("the SDK refused the stitch request".into()));
    }
    let rc = unsafe { MsStitchJobStart(job) };
    if rc != 0 {
        unsafe { MsStitchJobFree(job) };
        return Err(MediaSdkError::Failed(format!("MsStitchJobStart returned {rc}")));
    }
    Ok(StitchJob { job })
}

impl Drop for StitchJob {
    fn drop(&mut self) {
        #[cfg(mediasdk_linked)]
        if !self.job.is_null() {
            unsafe {
                MsStitchJobCancel(self.job);
                MsStitchJobFree(self.job);
            }
            self.job = std::ptr::null_mut();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// End to end through the shim: initialisation runs the SDK's `InitEnv`
    /// and the version comes back as text. The test binary links
    /// `MediaSDK.dll`, so the package's `bin` directory must be reachable
    /// (on `PATH`, or the DLLs hard-linked beside the binary).
    #[cfg(mediasdk_linked)]
    #[test]
    fn the_sdk_initialises_and_reports_its_version() {
        init(None).expect("MediaSDK init");
        let v = version().expect("version after init");
        assert!(!v.is_empty(), "empty version string");
    }

    #[cfg(not(mediasdk_linked))]
    #[test]
    fn the_stub_reports_unavailable() {
        assert!(!available());
        assert_eq!(init(None), Err(MediaSdkError::NotConfigured));
        assert_eq!(version(), None);
    }

    /// The camera's own report of a recording matches what ffprobe reads of the same file:
    /// an Insta360 X3 recording at 2880 x 2880, 29.97 fps, 29 796 ms and 46 885 594 bits/s.
    /// Point `FILMCRAFT_360_TEST_INSV` at a recording to run it; without the variable it
    /// passes doing nothing.
    #[cfg(mediasdk_linked)]
    #[test]
    fn the_camera_report_matches_ffprobe() {
        let Ok(path) = std::env::var("FILMCRAFT_360_TEST_INSV") else { return };
        init(None).expect("MediaSDK init");
        let info = media_file_info(&[std::path::Path::new(&path)]).expect("media file info");
        assert_eq!((info.width, info.height), (2880, 2880), "picture size");
        assert!((info.fps - 30000.0 / 1001.0).abs() < 0.01, "fps {}", info.fps);
        assert_eq!(info.duration_ms, 29796, "duration");
        assert_eq!(info.bitrate, 46885594, "bitrate");
    }
}
