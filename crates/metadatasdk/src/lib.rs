//! Rust bindings for the Insta360 MetaDataSDK — the metadata streams an
//! `.insv` recording carries: the gyro trace that drives FlowState
//! stabilization, GPS fixes, and the camera identity.
//!
//! The SDK is proprietary C++; `build.rs` looks for an extracted package at
//! `INSTA360_METADATASDK_DIR` and compiles the C++ shim (`shim/`) against it.
//! Without the package the crate compiles this stub: [`available`] is false
//! and [`parse`] reports [`MetaDataSdkError::NotConfigured`]. The parser
//! needs no environment initialisation (unlike the MediaSDK).

use std::path::Path;

#[cfg(metadatasdk_linked)]
use std::ffi::{CStr, CString};
#[cfg(metadatasdk_linked)]
use std::os::raw::{c_char, c_int};

/// One gyro sample: the accelerometer in g and the gyroscope's angular
/// velocity in rad/s, timestamped on the camera clock in microseconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GyroSample {
    pub timestamp_us: i64,
    /// Accelerometer [x, y, z], g (≈ 1 at rest).
    pub acceleration: [f64; 3],
    /// Angular velocity [x, y, z], rad/s.
    pub rotation: [f64; 3],
}

/// One GPS fix recorded with the clip.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GpsSample {
    /// On the camera clock, the same microseconds as the gyro samples.
    pub timestamp_us: i64,
    pub latitude: f64,
    /// `'N'` or `'S'`.
    pub north_south: char,
    pub longitude: f64,
    /// `'E'` or `'W'`.
    pub east_west: char,
    /// Metres above sea level.
    pub altitude: f64,
}

/// Everything one recording's metadata carries.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ParsedMeta {
    /// The camera model, e.g. `"Insta360 X4"`.
    pub camera_type: String,
    pub fireware_version: String,
    pub serial_number: String,
    /// The video's first frame on the camera clock, microseconds — the gyro
    /// stream pre-rolls before it.
    pub first_timestamp_us: i64,
    pub gyro: Vec<GyroSample>,
    /// Empty on cameras or modes without GPS.
    pub gps: Vec<GpsSample>,
}

/// Why a call did not produce a result.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum MetaDataSdkError {
    /// The build has no MetaDataSDK: set `INSTA360_METADATASDK_DIR` to an
    /// extracted package and rebuild.
    #[error("Insta360 MetaDataSDK is not configured for this build")]
    NotConfigured,
    /// A path could not be passed to the SDK (it requires UTF-8 strings).
    #[error("path is not valid Unicode for the SDK")]
    BadPath,
    /// The SDK reported a failure.
    #[error("MetaDataSDK failed: {0}")]
    Failed(String),
}

/// The shim's sample structs, mirroring `MdGyroSample` / `MdGpsSample`.
#[cfg(metadatasdk_linked)]
#[repr(C)]
struct MdGyroSample {
    timestamp: i64,
    acceleration: [f64; 3],
    rotation: [f64; 3],
}

#[cfg(metadatasdk_linked)]
#[repr(C)]
struct MdGpsSample {
    timestamp_us: i64,
    latitude: f64,
    /// The C `char` is one byte; `u8` keeps the ASCII fix direction castable.
    north_south: u8,
    longitude: f64,
    east_west: u8,
    altitude: f64,
}

#[cfg(metadatasdk_linked)]
unsafe extern "C" {
    fn MdParserNew() -> *mut std::ffi::c_void;
    fn MdParse(parser: *mut std::ffi::c_void, path: *const c_char) -> c_int;
    fn MdGyroCount(parser: *const std::ffi::c_void) -> c_int;
    fn MdGpsCount(parser: *const std::ffi::c_void) -> c_int;
    fn MdGetGyro(parser: *const std::ffi::c_void, index: c_int, out: *mut MdGyroSample) -> c_int;
    fn MdGetGps(parser: *const std::ffi::c_void, index: c_int, out: *mut MdGpsSample) -> c_int;
    fn MdCameraType(parser: *const std::ffi::c_void) -> *const c_char;
    fn MdFireWareVersion(parser: *const std::ffi::c_void) -> *const c_char;
    fn MdSerialNumber(parser: *const std::ffi::c_void) -> *const c_char;
    fn MdFirstTimeStamp(parser: *const std::ffi::c_void) -> i64;
    fn MdParserFree(parser: *mut std::ffi::c_void);
}

#[cfg(metadatasdk_linked)]
fn c_str(ptr: *const c_char) -> String {
    if ptr.is_null() { String::new() } else { unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned() }
}

/// Whether this build links a real MetaDataSDK.
pub fn available() -> bool {
    cfg!(metadatasdk_linked)
}

/// Parse one recording's metadata. The parser handle lives and dies inside
/// the call; the result owns everything it returns.
pub fn parse(path: &Path) -> Result<ParsedMeta, MetaDataSdkError> {
    #[cfg(metadatasdk_linked)]
    {
        let c_path = CString::new(path.to_string_lossy().into_owned()).map_err(|_| MetaDataSdkError::BadPath)?;
        let parser = unsafe { MdParserNew() };
        if parser.is_null() {
            return Err(MetaDataSdkError::Failed("the SDK refused to create a parser".into()));
        }
        let result = (|| {
            let rc = unsafe { MdParse(parser, c_path.as_ptr()) };
            if rc != 0 {
                return Err(MetaDataSdkError::Failed(format!("MdParse returned {rc}")));
            }
            let gyro_count = unsafe { MdGyroCount(parser) }.max(0) as usize;
            let gps_count = unsafe { MdGpsCount(parser) }.max(0) as usize;
            let mut gyro = Vec::with_capacity(gyro_count);
            for i in 0..gyro_count {
                let mut sample = unsafe { std::mem::zeroed::<MdGyroSample>() };
                if unsafe { MdGetGyro(parser, i as c_int, &mut sample) } != 0 {
                    break;
                }
                gyro.push(GyroSample { timestamp_us: sample.timestamp, acceleration: sample.acceleration, rotation: sample.rotation });
            }
            let mut gps = Vec::with_capacity(gps_count);
            for i in 0..gps_count {
                let mut sample = unsafe { std::mem::zeroed::<MdGpsSample>() };
                if unsafe { MdGetGps(parser, i as c_int, &mut sample) } != 0 {
                    break;
                }
                gps.push(GpsSample {
                    timestamp_us: sample.timestamp_us,
                    latitude: sample.latitude,
                    north_south: sample.north_south as char,
                    longitude: sample.longitude,
                    east_west: sample.east_west as char,
                    altitude: sample.altitude,
                });
            }
            Ok(ParsedMeta {
                camera_type: c_str(unsafe { MdCameraType(parser) }),
                fireware_version: c_str(unsafe { MdFireWareVersion(parser) }),
                serial_number: c_str(unsafe { MdSerialNumber(parser) }),
                first_timestamp_us: unsafe { MdFirstTimeStamp(parser) },
                gyro,
                gps,
            })
        })();
        unsafe { MdParserFree(parser) };
        result
    }
    #[cfg(not(metadatasdk_linked))]
    {
        let _ = path;
        Err(MetaDataSdkError::NotConfigured)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(metadatasdk_linked)]
    #[test]
    fn a_missing_file_is_an_error() {
        // The test binary links InsMetaDataSDK.dll, so the package's bin
        // directory must be reachable (on PATH or hard-linked beside it).
        let err = parse(Path::new("does-not-exist.insv")).expect_err("a missing file fails");
        assert!(matches!(err, MetaDataSdkError::Failed(_)), "got {err:?}");
    }

    #[cfg(not(metadatasdk_linked))]
    #[test]
    fn the_stub_reports_unavailable() {
        assert!(!available());
        assert_eq!(parse(Path::new("anything.insv")), Err(MetaDataSdkError::NotConfigured));
    }
}
