//! A movie's Dolby Vision configuration in FilmCraft. FilmCraft decodes a Dolby Vision stream's
//! base layer and does not apply the Dolby Vision metadata, so it can't show a stream whose base
//! layer needs that metadata to show ([`refusal`]): its picture would play with wrong colours.
//! Importing the file itself or relinking to it refuses such a file ([`showable`]). A timeline
//! document keeps the clip linked and reports the file as offline, as a saved project opened
//! again does ([`crate::interchange`]). A clip that already has one shows the unreadable slate
//! and says why instead of its picture, while its sound still plays, as for a picture FilmCraft
//! can't decode ([`crate::media_pool`]). The clip's information shows the
//! configuration under [`CAPTION`], as craft-media labels it
//! ([`DolbyVisionSummary::label`](craft_media::dolby_vision::DolbyVisionSummary::label)). A track
//! whose samples switch between sample descriptions that describe Dolby Vision differently is a
//! combination refused the same way: the source reads and decodes the picture from one
//! description, and can't say what a frame named by another one is.

use filmcraft_media::{MediaError, MediaInfo, SharedSource};

pub use craft_media::dolby_vision::{BaseLayer, DolbyVisionSummary};

/// The caption the clip's information shows the configuration's label under
/// ([`DolbyVisionSummary::label`](craft_media::dolby_vision::DolbyVisionSummary::label)).
pub const CAPTION: &str = "Dolby Vision";

/// Why FilmCraft can't show the picture `info` describes: its video is Dolby Vision whose base
/// layer needs the Dolby Vision metadata to show (profile 5), or that has no base layer; or its
/// samples switch between sample descriptions that describe Dolby Vision differently, which is a
/// combination no one configuration can speak for. None when it can.
pub fn refusal(info: &MediaInfo) -> Option<String> {
    let video = info.video.as_ref()?;
    if video.dolby_vision_switches {
        return Some("Dolby Vision configuration changes between samples, so FilmCraft can't show it".into());
    }
    let dv = video.dolby_vision?;
    (!dv.base_layer_compatible()).then(|| format!("Dolby Vision profile {} has no HDR10, SDR or HLG base layer, so FilmCraft can't show it", dv.profile))
}

/// `src`, or why FilmCraft can't show it ([`refusal`]): a file being taken into use (imported,
/// relinked to, attached as a proxy) is refused rather than brought in to show only the slate.
pub fn showable(src: SharedSource) -> Result<SharedSource, MediaError> {
    match refusal(src.info()) {
        Some(why) => Err(MediaError::Unsupported(why)),
        None => Ok(src),
    }
}
