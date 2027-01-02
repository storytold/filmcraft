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
    fn renders_offline(&self) -> bool {
        self.0.renders_offline()
    }
}

/// A [`SourceProvider`] for audio that is written out, not heard while it renders (an export,
/// Render Audio): a plug-in effect is started in its format's offline mode, where it may take as
/// long as it needs. Chains and graphs with plug-ins are not shared with realtime renders.
pub struct OfflineSources<'a>(pub &'a dyn SourceProvider);

impl SourceProvider for OfflineSources<'_> {
    fn source(&self, item: ItemId) -> Option<SharedSource> {
        self.0.source(item)
    }
    fn plugin_passed_through(&self, effect: &str, why: &str) {
        self.0.plugin_passed_through(effect, why);
    }
    fn renders_offline(&self) -> bool {
        true
    }
}
