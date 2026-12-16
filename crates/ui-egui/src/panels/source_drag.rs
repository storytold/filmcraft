//! Source monitor drag controls and payload.

use craft::behavior::{CancelReason, IconId};
use craft::ui::buttons::IconButton;
use craft::ui::canvas::{CanvasTool, ToolAction, ToolContext, ToolPath, ToolPointer};
use craft::ui::contract::{DragPreview, Props as _, Show as _};
use craft::ui::primitives::Draw;
use craft::ui::style::GlyphRole;
use filmcraft_engine::clip_ops::source_view;
use filmcraft_project::ItemId;
use filmcraft_time::TimeRange;

use crate::{FilmcraftApp, drag::DragPayload};

/// The source range and streams carried by a drag.
#[derive(Clone, Copy, Debug)]
pub struct SourceDrag {
    /// The media item.
    pub item: ItemId,
    /// The selected source range.
    pub range: TimeRange,
    /// Whether video is included.
    pub video: bool,
    /// Whether audio is included.
    pub audio: bool,
}

/// The Source canvas drag tool; the host supplies the current payload before the pass.
#[derive(Clone, Debug, Default)]
pub struct SourceDragTool {
    /// The drag prepared from the current Source selection.
    pub payload: Option<SourceDrag>,
    /// The preview prepared for that payload.
    pub preview: DragPreview,
    started: bool,
}

impl CanvasTool for SourceDragTool {
    fn press(&mut self, pointer: &ToolPointer, cx: &mut ToolContext<'_>) -> ToolAction {
        self.started = false;
        let inside = cx.space().is_some_and(|space| {
            let at = space.view.to_doc(pointer.pos);
            space.document().is_some_and(|doc| (0.0..doc.width).contains(&at.x) && (0.0..doc.height).contains(&at.y))
        });
        if inside && self.payload.is_some() { ToolAction::Claimed } else { ToolAction::Ignored }
    }
    fn drag(&mut self, _: &ToolPointer, cx: &mut ToolContext<'_>) {
        if !self.started
            && let Some(payload) = self.payload
        {
            self.started = true;
            cx.start_drag(DragPayload::Source(payload), self.preview.clone());
        }
    }
    fn release(&mut self, _: &ToolPointer, _: &mut ToolContext<'_>) {}
    fn cancel(&mut self, _: CancelReason, _: &mut ToolContext<'_>) {}
    fn paint(&self, _: &Draw<'_>, _: &ToolContext<'_>) {}
    fn command_form(&self) -> ToolPath {
        ToolPath::Command("source.insert")
    }
}

/// Build a payload for the selected range and available streams.
pub(crate) fn payload(app: &FilmcraftApp, video: bool, audio: bool) -> Option<SourceDrag> {
    let item = app.session.state.source_item?;
    let view = source_view(&app.session, item)?;
    let media = app.session.project.item(view.media)?;
    let video = video && media.has_video();
    let audio = audio && media.has_audio();
    let range = view.selected_range();
    ((video || audio) && range.duration.0 > 0).then_some(SourceDrag { item: view.media, range, video, audio })
}

/// Show the video, audio and combined drag sources.
pub(crate) fn buttons(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    let media = app.session.state.source_item.and_then(|i| source_view(&app.session, i)).and_then(|v| app.session.project.item(v.media));
    let (video, audio) = media.map(|m| (m.has_video(), m.has_audio())).unwrap_or_default();
    for (id, label, icon, v, a, enabled) in [
        ("source.drag.video", tl!("Drag Video Only"), "film", true, false, video),
        ("source.drag.audio", tl!("Drag Audio Only"), "audio", false, true, audio),
        ("source.drag.both", tl!("Drag Video and Audio"), "film_audio", true, true, video && audio),
    ] {
        let source = payload(app, v, a);
        let mut button = IconButton::new(IconId::new(icon)).label(label).automation_key(id).enabled(enabled && source.is_some());
        if v && a {
            // Production drew the filmstrip and the waveform side by side across its 32 px button, each glyph as large
            // as the single ones: the pair takes the large glyph side, so neither shrinks to half a control glyph.
            button = button.glyphs(GlyphRole::ToolRail);
        }
        if let Some(source) = source {
            let drag = DragPayload::Source(source);
            let preview = drag.preview(app);
            button = button.drag_source(drag, preview);
        }
        if button.show(ui).response.drag_started() {
            app.stop_source();
        }
    }
}
