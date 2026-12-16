//! The pictures of the Timeline's Edit Audio Between Frames switch. The switch shows the option it is on, so its two
//! options look different without the lit plate: the unit audio edits land on, fps or Hz.

use craft::ui::primitives::Glyph;
use craft::ui::style::UiTokens;
use egui::{Color32, Painter, Rect};

/// The picture of one option of the switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, craft::ui::contract::MemoProps)]
pub(crate) enum SwitchGlyph {
    /// Audio edits land on frames: the word "fps".
    OnFrames,
    /// Audio edits land between frames, on the samples: the word "Hz".
    BetweenFrames,
}

pub(crate) const ON_FRAMES: SwitchGlyph = SwitchGlyph::OnFrames;
pub(crate) const BETWEEN_FRAMES: SwitchGlyph = SwitchGlyph::BetweenFrames;

/// The widest share of the picture's square the unit words take, and their size before they are fitted, as shares of
/// its side.
const UNIT_WIDTH: f32 = 0.96;
const UNIT_SIZE: f32 = 0.62;

impl Glyph for SwitchGlyph {
    fn paint(&self, painter: &Painter, _: &UiTokens, rect: Rect, color: Color32, _: bool) {
        let side = rect.width().min(rect.height());
        let square = Rect::from_center_size(rect.center(), egui::Vec2::splat(side));
        // the unit audio edits move by: frames of the picture, or samples of the sound
        let word = if *self == SwitchGlyph::BetweenFrames { "Hz" } else { "fps" };
        // both words at one size: the one that fits the wider word, so the pair reads as one switch
        let size = side * UNIT_SIZE;
        let wide = painter.layout_no_wrap("fps".to_owned(), egui::FontId::proportional(size), color).size().x;
        let size = if wide > side * UNIT_WIDTH { size * side * UNIT_WIDTH / wide } else { size };
        painter.text(square.center(), egui::Align2::CENTER_CENTER, word, egui::FontId::proportional(size), color);
    }
}
