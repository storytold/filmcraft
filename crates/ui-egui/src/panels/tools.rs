//! The Tools panel: the framework's tool rail over the app's tool groups. A grouped tool's slot shows
//! one tool; a held press, a drag off the button or a right click opens the group to pick another.

use craft::ui::buttons::ActiveLook;
use craft::ui::contract::{Props as _, Tracked};
use craft::ui::docking::{DockGrid, DockSizes};
use craft::ui::rails::{LastUsed, RailTool, ToolRail, ToolSlot};

use crate::FilmcraftApp;
use crate::state::Tool;

/// What the Tools panel's rail keeps between passes: its slots and the tool each slot showed last.
#[derive(Clone, Debug)]
pub struct ToolRailState {
    /// The rail's slots, built once from `Tool::groups()`.
    pub slots: Tracked<Vec<ToolSlot<Tool>>>,
    /// The tool each slot showed last.
    pub last_used: Tracked<LastUsed<Tool>>,
}

impl Default for ToolRailState {
    fn default() -> Self {
        ToolRailState { slots: Tracked::new(tool_slots()), last_used: Tracked::new(LastUsed::default()) }
    }
}

/// The rail's slots, one per `Tool::groups()` entry with the group index as its slot id. Each tool runs its
/// own command and is keyed by its variant name, so a slot's button is `tools.<Tool>` and a flyout row
/// `tools.select.<Tool>`.
pub fn tool_slots() -> Vec<ToolSlot<Tool>> {
    Tool::groups()
        .into_iter()
        .enumerate()
        .map(|(index, group)| {
            let tools = group.into_iter().map(|tool| RailTool::new(tool, craft::keymap::CommandRef::new(tool.command_id())).key(format!("{tool:?}"))).collect();
            ToolSlot::new(index as u32, tools)
        })
        .collect()
}

/// Shows the Tools panel in the room `ui` has. Picking a tool runs its command, which sets `app.ui.tool`. The
/// current tool is a solid accent square with a light glyph, as production drew it. A rail too short for its tools (a
/// short window, a large interface zoom) scrolls, and shows its scroll bar at rest, so the tools past its end are seen
/// to be there (row 1846).
pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    let rail = &app.ui.tool_rail;
    let room = rail_room(ui, rail.slots.len());
    let output = ui.scope_builder(egui::UiBuilder::new().max_rect(room), |ui| {
        ToolRail::new(tl!("Tools"), &rail.slots, &app.ui.tool, &rail.last_used)
            .automation_key("tools")
            .active_look(ActiveLook::Solid)
            .bar_at_rest()
            .show_rail(ui, |_, _| {})
    });
    if let Some(last_used) = output.inner.last_used {
        *app.ui.tool_rail.last_used = last_used;
    }
}

/// The room a rail of `cells` tools lays out in: the panel's, or a few points past its end where the rail's end padding
/// is all that keeps one more column out. The rail adds a column only when the padding beyond it fits whole, so a tool
/// would wrap below a gap wide enough to hold it. The padding may shrink to the gap between two buttons; the panel
/// clips the rest of it.
fn rail_room(ui: &egui::Ui, cells: usize) -> egui::Rect {
    let mut room = ui.available_rect_before_wrap();
    let env = craft::ui::runtime::env::Env::of(ui);
    let space = &env.tokens.tokens().space;
    let spare = (space.pad.control - space.gap.tight).max(0.0);
    let grid = DockGrid::rail(cells).resolved(&DockSizes::of_scope(ui));
    let columns = grid.steps_within(room.width() + spare);
    if columns > grid.steps_within(room.width()) {
        let past = grid.width(columns) - room.width();
        if ui.layout().prefer_right_to_left() {
            room.min.x -= past;
        } else {
            room.max.x += past;
        }
    }
    room
}
