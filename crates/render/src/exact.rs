//! Sources for pictures that are written out.

use filmcraft_media::SharedSource;
use filmcraft_project::ItemId;

use crate::SourceProvider;

/// A [`SourceProvider`] whose sources decode every picture exactly
/// ([`filmcraft_media::exact_source`]): what an export, a proxy, a render preview or an exported
/// frame is rendered from. A decoder registered with a tolerance (#6446)
/// plays the file and never supplies a picture that is written out.
pub struct ExactSources<'a>(pub &'a dyn SourceProvider);

impl SourceProvider for ExactSources<'_> {
    fn source(&self, item: ItemId) -> Option<SharedSource> {
        self.0.source(item).map(filmcraft_media::exact_source)
    }
    fn plugin_passed_through(&self, effect: &str, why: &str) {
        self.0.plugin_passed_through(effect, why);
    }
}
