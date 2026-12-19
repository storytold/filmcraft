//! Sources for pictures that are written out.

use filmcraft_media::SharedSource;
use filmcraft_project::ItemId;

use crate::{SourceProvider, StageSource};

/// A [`SourceProvider`] whose sources decode every picture exactly
/// ([`filmcraft_media::exact_source`]): what an export, a proxy, a render preview or an exported
/// frame is rendered from. A decoder registered with a tolerance (#6446)
/// plays the file and never supplies a picture that is written out.
pub struct ExactSources<'a>(pub &'a dyn SourceProvider);

impl SourceProvider for ExactSources<'_> {
    fn source(&self, item: ItemId) -> Option<SharedSource> {
        self.0.source(item).map(filmcraft_media::exact_source)
    }
    fn full_res_source(&self, item: ItemId) -> Option<SharedSource> {
        self.0.full_res_source(item).map(filmcraft_media::exact_source)
    }
    fn stage_source(&self, item: ItemId) -> Option<StageSource> {
        Some(match self.0.stage_source(item)? {
            StageSource::Original(src) => StageSource::Original(filmcraft_media::exact_source(src)),
            StageSource::Bypassed(src) => StageSource::Bypassed(filmcraft_media::exact_source(src)),
        })
    }
}
