//! What the mouse does on the Timeline, as the read-only rows of Keyboard Shortcuts ▸ Fixed Keys. The gestures are
//! the Timeline's own and cannot be changed here. `tests/it/mouse_gestures_ui.rs` plays every row.

use craft::keymap::{Mods, Platform};
use craft::menu::shortcuts::FixedRow;

use crate::FilmcraftApp;

/// The settings [`rows`] reads: the open dialog builds its rows again when they change.
pub(super) fn settings(app: &FilmcraftApp) -> (bool, bool) {
    (app.session.prefs.trim.selection_tool_roll_ripple, app.session.prefs.timeline.mouse_scrolling == "horizontal")
}

/// The rows, grouped by tool. Those a Timeline setting changes read it from [`settings`].
pub(super) fn rows(app: &FilmcraftApp, platform: Platform) -> Vec<FixedRow> {
    const NONE: Mods = Mods::NONE;
    const SHIFT: Mods = Mods::SHIFT;
    const CMD: Mods = Mods::CMD;
    const ALT: Mods = Mods::ALT;
    const CMD_SHIFT: Mods = Mods { shift: true, ..Mods::CMD };
    let held = |mods: Mods| {
        if mods.is_none() { tl!("No keys").to_owned() } else { mods.parts(platform).join(if platform.is_mac() { "" } else { "+" }) }
    };
    let (trims_without_keys, horizontal_wheel) = settings(app);
    let mut rows = Vec::new();
    let mut add = |group: &str, keys: Mods, gesture: &str| rows.push(FixedRow::new(group, gesture, held(keys)));

    let group = tl!("Selection tool");
    add(group, NONE, tl!("Click a clip to select it"));
    add(group, SHIFT, tl!("Click a clip to add it to the selection or remove it"));
    add(group, CMD, tl!("Click a clip to add or remove it without its linked clips"));
    add(group, ALT, tl!("Click a clip to select it without its linked clips"));
    add(group, NONE, tl!("Drag a clip to move it"));
    add(group, SHIFT, tl!("Drag a clip to another track, keeping its time"));
    add(group, ALT, tl!("Drag a clip to copy it"));
    add(group, CMD, tl!("Drag a clip to insert it"));
    // Settings ▸ Trim: the Selection tool picks Roll and Ripple trims without a modifier key.
    if trims_without_keys {
        add(group, NONE, tl!("Click a clip's end to select its Ripple or Roll edit point"));
        add(group, NONE, tl!("Drag a clip's end to ripple trim it"));
        add(group, NONE, tl!("Drag a cut to roll it"));
    } else {
        add(group, NONE, tl!("Click a clip's end to select the edit point"));
        add(group, NONE, tl!("Drag a clip's end to trim it"));
    }
    add(group, SHIFT, tl!("Click a clip's end to add an edit point"));
    add(group, CMD, tl!("Click a clip's end to select its Ripple edit point"));
    add(group, CMD_SHIFT, tl!("Click a cut to select its Roll edit point"));
    add(group, CMD, tl!("Drag a clip's end to ripple trim it"));
    add(group, CMD_SHIFT, tl!("Drag a cut to roll it"));
    // With Trims' own on, Alt does not make a plain trim: it rolls a cut, linked sound too, or ripple trims.
    if !trims_without_keys {
        add(group, ALT, tl!("Drag a clip's end to trim it without its linked clips"));
    }
    add(group, NONE, tl!("Drag a volume line to change its level"));
    add(group, CMD, tl!("Click a clip's volume line to add a keyframe"));
    add(group, ALT, tl!("Click a clip's volume line to add a keyframe"));
    add(group, NONE, tl!("Drag a volume keyframe to move it"));
    add(group, SHIFT, tl!("Drag the volume line or a keyframe of a selected clip to change all selected clips"));
    add(group, NONE, tl!("Click a transition to select it"));
    add(group, SHIFT, tl!("Click a transition to add it to the selection or remove it"));
    add(group, CMD, tl!("Click a transition to add it to the selection or remove it"));
    // A press on the cut under a transition takes the cut, not the transition.
    add(group, NONE, tl!("Drag a transition beside its cut to move it, or its end to resize it"));
    add(group, NONE, tl!("Drag a transition that has no clip on one side of it to resize it"));
    add(group, NONE, tl!("Drag the cut inside a transition to roll it"));
    add(group, NONE, tl!("Click a gap before or between clips to select it"));
    add(group, NONE, tl!("Click empty space to deselect"));
    add(group, NONE, tl!("Drag from empty space to select with a box"));
    add(group, SHIFT, tl!("Drag from empty space to add to the selection with a box"));
    add(group, CMD, tl!("Drag from empty space to add or remove with a box; a linked pair leaves only if the box covers both"));
    add(group, ALT, tl!("Drag from empty space to select with a box, without linked clips"));

    let mut as_selection = |group: &str| {
        let keys = tl!("Same keys").to_owned();
        let gesture = tl!("Click or drag a clip, or drag from empty space, as with the Selection tool");
        rows.push(FixedRow::new(group, gesture, keys));
    };
    let ripple = tl!("Ripple Edit tool");
    as_selection(ripple);
    let rolling = tl!("Rolling Edit tool");
    as_selection(rolling);
    let stretch = tl!("Rate Stretch tool");
    as_selection(stretch);
    let mut add = |group: &str, keys: Mods, gesture: &str| rows.push(FixedRow::new(group, gesture, held(keys)));
    add(ripple, NONE, tl!("Click a clip's end to select its Ripple edit point"));
    add(ripple, SHIFT, tl!("Click a clip's end to add an edit point"));
    add(ripple, NONE, tl!("Drag a clip's end to ripple trim it"));
    add(rolling, NONE, tl!("Click a cut to select its Roll edit point"));
    add(rolling, NONE, tl!("Drag a cut to roll it"));
    add(stretch, NONE, tl!("Drag a clip's end to change its speed"));
    add(stretch, ALT, tl!("Drag a clip's end to change its speed without its linked clips"));

    add(tl!("Remix tool"), NONE, tl!("Drag a music clip's right end to remix it to that length"));
    add(tl!("Slip tool"), NONE, tl!("Drag a clip to slip what it shows"));
    add(tl!("Slide tool"), NONE, tl!("Drag a clip to slide it between its neighbours"));
    let group = tl!("Razor tool");
    add(group, NONE, tl!("Click a clip to split it"));
    add(group, SHIFT, tl!("Click a clip to split every track there"));
    let group = tl!("Pen tool");
    add(group, NONE, tl!("Click a volume line to add a keyframe"));
    add(group, NONE, tl!("Drag a volume line to change its level"));
    add(group, NONE, tl!("Drag a volume keyframe to move it"));
    add(group, SHIFT, tl!("Drag the volume line or a keyframe of a selected clip to change all selected clips"));
    add(tl!("Hand tool"), NONE, tl!("Drag to pan the Timeline"));
    let group = tl!("Zoom tool");
    add(group, NONE, tl!("Click to zoom in"));
    add(group, ALT, tl!("Click to zoom out"));
    for (group, click) in [
        (tl!("Track Select Forward tool"), tl!("Click to select everything from there to the end")),
        (tl!("Track Select Backward tool"), tl!("Click to select everything from the start to there")),
    ] {
        add(group, NONE, click);
        add(group, SHIFT, tl!("Click to do so on that track only, with the clips linked to them"));
        add(group, NONE, tl!("Drag to move the clips it selects"));
        add(group, ALT, tl!("Drag to copy the clips it selects"));
        add(group, CMD, tl!("Drag to insert the clips it selects"));
    }

    let group = tl!("Every tool");
    add(group, NONE, tl!("Drag with the middle button to pan the Timeline"));
    // Settings ▸ Timeline ▸ Timeline mouse scrolling.
    if horizontal_wheel {
        add(group, NONE, tl!("Turn the wheel to scroll in time"));
        add(group, SHIFT, tl!("Turn the wheel to scroll in time"));
        add(group, CMD, tl!("Turn the wheel to scroll the tracks"));
    } else {
        add(group, NONE, tl!("Turn the wheel to scroll the tracks"));
        add(group, SHIFT, tl!("Turn the wheel to scroll in time"));
        add(group, CMD, tl!("Turn the wheel to scroll in time"));
    }
    add(group, ALT, tl!("Turn the wheel to zoom"));
    add(group, NONE, tl!("Turn the wheel over the time ruler to zoom"));
    add(group, SHIFT, tl!("Turn the wheel over a track header to resize the tracks of its kind"));
    rows
}
