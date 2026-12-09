//! A movie's Dolby Vision configuration in FilmCraft. FilmCraft decodes a Dolby Vision stream's
//! base layer and does not apply the Dolby Vision metadata, so it takes into use only a stream
//! whose base layer shows without that metadata ([`showable`]); any other would play with wrong
//! colours. The clip's information shows the configuration under [`CAPTION`], as craft-media
//! labels it ([`DolbyVisionSummary::label`](craft_media::dolby_vision::DolbyVisionSummary::label)).

use filmcraft_media::{MediaError, SharedSource};

pub use craft_media::dolby_vision::{BaseLayer, DolbyVisionSummary};

/// The caption the clip's information shows the configuration's label under
/// ([`DolbyVisionSummary::label`](craft_media::dolby_vision::DolbyVisionSummary::label)).
pub const CAPTION: &str = "Dolby Vision";

/// `src`, or why FilmCraft can't show it: its video is Dolby Vision whose base layer needs the
/// Dolby Vision metadata to show (profile 5), or that has no base layer.
pub fn showable(src: SharedSource) -> Result<SharedSource, MediaError> {
    match src.info().video.as_ref().and_then(|v| v.dolby_vision) {
        Some(dv) if !dv.base_layer_compatible() => {
            Err(MediaError::Unsupported(format!("Dolby Vision profile {} has no HDR10, SDR or HLG base layer, so FilmCraft can't show it", dv.profile)))
        }
        _ => Ok(src),
    }
}
