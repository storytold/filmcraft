//! Sources for pictures that are written out.

use filmcraft_media::{MediaError, SharedSource};
use filmcraft_project::ItemId;

use crate::{FrameErrorReporter, SourceProvider};

/// A [`SourceProvider`] whose sources decode every picture exactly
/// ([`filmcraft_media::exact_source`]): what an export, a proxy, a render preview or an exported
/// frame is rendered from. A decoder registered with a tolerance (#6446)
/// plays the file and never supplies a picture that is written out.
pub struct ExactSources<'a>(pub &'a dyn SourceProvider);

impl SourceProvider for ExactSources<'_> {
    fn source(&self, item: ItemId) -> Option<SharedSource> {
        self.0.source(item).map(filmcraft_media::exact_source)
    }

    fn report_video_frame_error(&self, item: ItemId, error: &MediaError) {
        self.0.report_video_frame_error(item, error);
    }

    fn video_frame_error_reporter(&self, item: ItemId) -> Option<FrameErrorReporter> {
        self.0.video_frame_error_reporter(item)
    }
}
