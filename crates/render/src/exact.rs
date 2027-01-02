//! Sources for pictures that are written out.

use filmcraft_media::SharedSource;
use filmcraft_project::ItemId;

use crate::{SourceProvider, StageBinding, StageFallback, StageSource};

/// A [`SourceProvider`] whose sources decode every picture exactly
/// ([`filmcraft_media::exact_source`]): what an export, a proxy, a render preview or an exported
/// frame is rendered from. A decoder registered with a tolerance (#6446)
/// plays the file and never supplies a picture that is written out.
pub struct ExactSources<'a>(pub &'a dyn SourceProvider);

fn exact_stage(source: StageSource) -> StageSource {
    match source {
        StageSource::Original(source) => StageSource::Original(filmcraft_media::exact_source(source)),
        StageSource::Bypassed(source) => StageSource::Bypassed(filmcraft_media::exact_source(source)),
    }
}

impl SourceProvider for ExactSources<'_> {
    fn source(&self, item: ItemId) -> Option<SharedSource> {
        self.0.source(item).map(filmcraft_media::exact_source)
    }
    fn full_res_source(&self, item: ItemId) -> Option<SharedSource> {
        self.0.full_res_source(item).map(filmcraft_media::exact_source)
    }
    fn proxy_source(&self, item: ItemId) -> Option<SharedSource> {
        self.0.proxy_source(item).map(filmcraft_media::exact_source)
    }
    fn bypassed_original(&self, item: ItemId) -> Option<SharedSource> {
        self.0.bypassed_original(item).map(filmcraft_media::exact_source)
    }
    fn stage_source(&self, item: ItemId) -> Option<StageSource> {
        self.0.stage_source(item).map(exact_stage)
    }
    fn stage_source_bound(&self, item: ItemId) -> Option<(StageSource, Option<StageBinding>)> {
        self.0.stage_source_bound(item).map(|(source, binding)| (exact_stage(source), binding))
    }
    fn stage_fallback(&self, item: ItemId, binding: StageBinding, reason: StageFallback) {
        self.0.stage_fallback(item, binding, reason);
    }
    fn stage_original(&self, item: ItemId, binding: StageBinding) {
        self.0.stage_original(item, binding);
    }
}
