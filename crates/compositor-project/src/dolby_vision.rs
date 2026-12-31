//! A movie's Dolby Vision configuration, as footage records it ([`crate::Footage::dolby_vision`])
//! and its information names it ([`captioned`]).
//!
//! What the configuration says, what its base layer shows as and how it is labelled are
//! craft-media's ([`DolbyVisionSummary`], [`DolbyVisionSummary::label`]); EffectCraft only puts
//! the format's name before that label. Footage shows the stream's base layer and doesn't apply
//! the Dolby Vision metadata. The configuration doesn't change those pixels, except that a movie
//! whose container states no colour in full takes its base layer's colour from it, so there it
//! decides how the pixels are read.

pub use craft_media::dolby_vision::{BaseLayer, DolbyVisionSummary};

/// "Dolby Vision 8.4 (HLG base layer)": craft-media's [label](DolbyVisionSummary::label) of the
/// configuration after the format's name, which, like a codec's, isn't translated. `translate`
/// translates the base layer's name (`String::from` keeps it English).
pub fn captioned(dv: &DolbyVisionSummary, translate: impl FnOnce(&'static str) -> String) -> String {
    format!("Dolby Vision {}", dv.label(translate))
}
