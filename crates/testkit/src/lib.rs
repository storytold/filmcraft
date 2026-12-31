//! Test-only helpers shared by every FilmCraft crate (used as a dev-dependency only).
//!
//! - [`oracle`]: find `ffmpeg` / `ffprobe` (env vars, `PATH`, well-known dirs) and skip — or, with
//!   `FILMCRAFT_REQUIRE_ORACLES=1`, fail — when they are missing ([`require_ffmpeg!`] & co.).
//! - [`cuts`]: assert that audio reads do not depend on where requests start.
//! - [`film`]: a made film drawn as a function of time, and measures of its pictures (frame rate
//!   tests).
//! - [`fixtures`]: the shared fixture directory (`<workspace>/target/fixtures/<crate>`) and
//!   collision-free temporary names for concurrent generators.
//! - [`golden`]: RGBA8 images, PNG I/O, image-difference metrics and golden-file checks
//!   (`FILMCRAFT_BLESS=1` regenerates references).
//!
//! ffmpeg/ffprobe are external test oracles and fixture generators only; they are never linked
//! or shipped (standards/clean-room.md).

pub mod cuts;
pub mod deadline;
pub mod film;
pub mod fixtures;
pub mod golden;
pub mod oracle;
pub mod wav;

pub use deadline::{set_progress, with_deadline};
pub use fixtures::{fixtures_dir, temp_path, workspace_root};
pub use oracle::{
    ffmpeg, ffmpeg_has_encoder, ffmpeg_or_skip, ffmpeg_supports_format, ffmpeg_version, ffmpeg_with_format_or_skip, ffprobe, ffprobe_or_skip, oracles_required,
    skip,
};

/// `let ff = require_ffmpeg!();` — the ffmpeg path, or return from the test after printing
/// `SKIPPED: … ffmpeg not found` (a hard failure with `FILMCRAFT_REQUIRE_ORACLES=1`).
/// `require_ffmpeg!(value)` returns `value` instead of `()`.
#[macro_export]
macro_rules! require_ffmpeg {
    () => {
        match $crate::ffmpeg_or_skip(concat!(module_path!(), ":", line!())) {
            Some(p) => p,
            None => return,
        }
    };
    ($ret:expr) => {
        match $crate::ffmpeg_or_skip(concat!(module_path!(), ":", line!())) {
            Some(p) => p,
            None => return $ret,
        }
    };
}

/// Like [`require_ffmpeg!`] for ffprobe.
#[macro_export]
macro_rules! require_ffprobe {
    () => {
        match $crate::ffprobe_or_skip(concat!(module_path!(), ":", line!())) {
            Some(p) => p,
            None => return,
        }
    };
    ($ret:expr) => {
        match $crate::ffprobe_or_skip(concat!(module_path!(), ":", line!())) {
            Some(p) => p,
            None => return $ret,
        }
    };
}

/// `let (ffmpeg, ffprobe) = require_oracles!();` — both tools or skip.
#[macro_export]
macro_rules! require_oracles {
    () => {
        ($crate::require_ffmpeg!(), $crate::require_ffprobe!())
    };
}
