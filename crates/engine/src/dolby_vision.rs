//! A movie's Dolby Vision configuration in FilmCraft. FilmCraft decodes a Dolby Vision stream's
//! base layer and does not apply the Dolby Vision metadata, so it can't show a stream whose base
//! layer needs that metadata to show ([`refusal`]): its picture would play with wrong colours.
//! Import and relink refuse such a file ([`showable`]). A clip that already has one shows the
//! unreadable slate and says why instead of its picture, while its sound still plays, as for a
//! picture FilmCraft can't decode ([`crate::media_pool`]). The clip's information shows the
//! configuration under [`CAPTION`], as craft-media labels it
//! ([`DolbyVisionSummary::label`](craft_media::dolby_vision::DolbyVisionSummary::label)).

use filmcraft_media::{MediaError, MediaInfo, SharedSource};

pub use craft_media::dolby_vision::{BaseLayer, DolbyVisionSummary};

/// The caption the clip's information shows the configuration's label under
/// ([`DolbyVisionSummary::label`](craft_media::dolby_vision::DolbyVisionSummary::label)).
pub const CAPTION: &str = "Dolby Vision";

/// Why FilmCraft can't show the picture `info` describes: its video is Dolby Vision whose base
/// layer needs the Dolby Vision metadata to show (profile 5), or that has no base layer. None when
/// it can.
pub fn refusal(info: &MediaInfo) -> Option<String> {
    let dv = info.video.as_ref()?.dolby_vision?;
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
