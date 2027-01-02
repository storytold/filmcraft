# Keyboard parity with Premiere Pro

FilmCraft's **Premiere Pro Compatible** shortcut preset (Edit ▸ Keyboard Shortcuts…) follows
Premiere's default keyboard (macOS). The table lives in `crates/engine/src/shortcut_presets.rs`:
`PREMIERE` (application-wide keys and a few panel keys) and `PREMIERE_PANEL` (panel-scoped keys
that FilmCraft Default uses as well). `presets::premiere()` is the whole preset.

Keyboard Shortcuts ▸ Export… / Import… write and read FilmCraft's own JSON preset files. An imported
file becomes a custom preset named after the set in it (or the file), with " (Imported)" added when
that is a built-in preset's name, so an exported built-in set comes back as its own entry (#2489).
Premiere's `.kys` files can't be imported yet: choosing one says so.

Every entry names a FilmCraft command id. Engine commands run through `Session::execute`; UI
commands (frames, panels, monitor zoom, Project and Text panel navigation) run through
`menus::invoke`. Both are reachable by id from the CLI (`filmcraft-cli exec <id>`), the control
channel (`engine.execute` / `ui.menu.invoke`) and MCP (`command_run`).

Tests: `crates/engine/src/keyboard_tests.rs` (no key used twice in one scope; behaviour of the
keyboard commands, with undo) and `crates/ui-egui/tests/it/keyboard_ui.rs` (no dangling ids in the
tables, no conflicts in FilmCraft Default or the Premiere preset, keys pressed in the headless app).

## Edit (A B T, F9 F10)

Choose **Edit ▸ Keyboard Shortcuts… ▸ Edit (A B T, F9 F10)** for a layout based on
[DaVinci Resolve's Edit page](https://documents.blackmagicdesign.com/UserManuals/DaVinci-Resolve-20-Editors-Guide.pdf).
Switching shortcut sets leaves the workspace and theme alone. Save any changes to a custom set
before switching. Choose **FilmCraft Default** to restore the usual shortcuts.

| Action | Windows and Linux | macOS |
|---|---|---|
| Selection, Razor, Ripple Edit | A, B, T | A, B, T |
| Insert, Overwrite from Source | F9, F10 | F9, F10 |
| Add Edit, toggle clip enabled, Match Frame | Ctrl+B, D, F | Command+B, D, F |
| Clear In, Out, both | Alt+I, Alt+O, Alt+X | Option+I, Option+O, Option+X |
| Trim backward, forward | Comma, period | Comma, period |
| Toggle snapping, fit sequence | N, Shift+Z | N, Shift+Z |
| Zoom Timeline in, out | Ctrl+=, Ctrl+- | Command+=, Command+- |
| Clear selected Timeline clips and leave a gap | Backspace | Delete (⌫) |
| Ripple delete selected Timeline clips and close the gap | Delete | Forward Delete (⌦) or Fn+Delete |

T selects FilmCraft's Ripple Edit tool. Roll, Slip and Slide remain separate tools.
The two deletion shortcuts above apply when the Timeline has focus. See the
[agreed key mapping](https://github.com/storytold/filmcraft/issues/6090#issuecomment-7685393612)
and the [Edit page decision in #6107](https://github.com/storytold/filmcraft/issues/6107#resolve-edit-page-decision),
which follows the [DaVinci Resolve 21.1 Reference Manual, chapter 43, pp. 909–910](https://documents.blackmagicdesign.com/UserManuals/DaVinciResolveReferenceManual.pdf#page=909).
Other panels keep their own shortcuts. Undo restores the clips and their positions.
On keyboards that use the function row for system controls, you may need Fn for F9 and F10.

With Effect Controls focused, Delete and Backspace remove selected keyframes. With no selected keyframes, they
remove a selected removable effect or mask; Clear also removes a selected transition. Holding either key does not
continue into a second delete.

## Keyboard commands (M3.12)

This table collects commands from Premiere's keyboard, including the ones FilmCraft also exposes
in menus. Modules: `filmcraft_engine::keyboard` (engine) and `filmcraft_ui_egui::panels::keyboard`
(UI); their module docs list each id.

| Group | Commands | Keys |
|---|---|---|
| Navigation | Go to Next/Previous Edit Point (targeted tracks), …on Any Track, Go to Selected Clip Start/End, Reveal Nested Sequence | Down/Up, Shift+Down/Up, Shift+Home/End, Cmd+Alt+F |
| Selection | Select Clip at Playhead, Select Next/Previous Clip, Select Find Box, Open Search | D, Cmd+Down/Up, Shift+F, Cmd+Shift+F |
| Trimming | Extend Previous/Next Edit To Playhead; Nudge Clip Selection Left/Right One/Five Frames, Up/Down; Slip and Slide Clip Selection Left/Right One/Five Frames | Shift+Q/W; Cmd+(Shift+)Left/Right, Alt+Up/Down; Cmd+Alt+(Shift+)Left/Right; Alt+(Shift+), / . (Timeline) |
| Targeting | Toggle All Video/Audio Targets, Toggle All Source Video/Audio; Toggle Target Video/Audio 1–8, Move All Video/Audio Targets Up/Down, Toggle Mute/Solo for targeted audio, Toggle Track Output for targeted video (unbound, as in Premiere) | Cmd+0/9, Cmd+Alt+0/9 |
| Tracks | Expand/Minimize All Tracks (again restores), Increase/Decrease Video/Audio Tracks Height, Show Next/Previous Screen | Shift+= / Shift+-, Cmd+= / Cmd+- / Alt+= / Alt+-, PageDown/PageUp (Timeline) |
| Work area | Set Work Area Bar In/Out Point (`sequence.setWorkAreaIn` / `setWorkAreaOut` in `filmcraft_engine::commands`; the Timeline panel menu's Work Area Bar shows and hides the bar) | Alt+[ / Alt+] (Timeline) |
| Monitors | Zoom Program/Source Monitor to 100%/Fit, Full Screen Program Monitor (the picture alone; Esc leaves it), Play In to Out with Preroll/Postroll, Play from Playhead to Out Point, Export Frame, Set/Clear Poster Frame | Cmd+Shift+1/0, Cmd+Alt+Shift+1/0, Ctrl+`, Shift+Space, Ctrl+Space, Shift+E, Cmd+P / Alt+P |
| Panels | Maximize or Restore Active Frame / Frame Under Cursor, Select Next/Previous Panel, Toggle Source/Program Monitor Focus, Workspaces 7–9 | Shift+`, `, Ctrl+Shift+. / ,, Alt+Shift+7/8/9 |
| Audio | Increase/Decrease Clip Volume (1 dB) and …Many (Settings ▸ Audio ▸ Large Volume Adjustment), Nudge Volume ±1/±3 dB, Toggle Audio During Scrubbing (off by default; hold Alt while dragging the playhead to hear it) | ] / [, Shift+] / Shift+[, Shift+S |
| Graphics | Increase/Decrease Font Size and Leading by One/Five Units, Left/Center/Right align text, Begin Text Editing, Nudge Selected Object by one/five (graphic layers, else Motion position) | Cmd+Alt+(Shift+)Left/Right, Alt+(Shift+)Up/Down, Cmd+Shift+L/C/R, Cmd+Alt+', Cmd+(Shift+)arrows (Program, Properties) |
| History panel | Delete (Delete Redoable Actions, which asks for OK first) | Backspace |
| Project panel | List/Icon/Toggle View, Hover Scrub, Thumbnail Size Next/Previous (and = / -), Move/Extend Selection, Mark In / Out of the hover-scrubbed clip | Cmd+PageUp/PageDown, Shift+\, Shift+H, Shift+] / Shift+[, arrows, Home/End, PageUp/PageDown, I / O |
| Text panel | Navigate/Select to Previous/Next Word and Line, Start/End of Segment, Delete (lift), Ripple Delete (extract), Show Program Transcript, Merge/Split Segments | arrows, Shift+arrows, Home/End, Shift+Home, Cmd+Shift+Down, Alt+Backspace, Backspace, Shift+X, Alt+M / Alt+S |
| Lined Script panel | Clear selected mark, candle, or setup thumbnail (the whole setup); text fields keep normal editing | Backspace / Delete |
| Other | Help (F1), Quit (Cmd+Q; File ▸ Quit on Windows and Linux, native app menu on macOS), Media Browser ▸ Open In Source Monitor (imports the file first), Send to Media Encoder (= Send to Export Queue, Alt+Shift+M), Metadata panel Play/Loop | |

Existing commands that only lacked their Premiere key were added to the table too (Close, Close
Project, Import from Media Browser, Get Media File Properties, Paste Attributes, Find, Edit
Original, Make Subclip, Audio Channels, the Graphics New Layer / Arrange / Select Layer commands,
Program monitor Show Rulers / Show Guides / Snap / Lock Guides, New Bin From Selection, Paste and
Paste Insert in the Timeline, the Audio Track Mixer Loop). The Audio Track Mixer menu's
Show/Hide Tracks… and Meter Input(s) Only are the commands `mixer.showHideTracks` and
`mixer.meterInputOnly`, on Cmd+Alt+T and Ctrl+Shift+I with the Audio Track Mixer focused.

FilmCraft Default keeps its own keys where they differ (Shift+E is Clip ▸ Enable there, so Export
Frame has no default key; the Premiere preset moves Shift+E to Export Frame and Enable to ⇧⌘E).

## One key per marker color

Edit ▸ Keyboard Shortcuts lists an Add Marker command for each of the 16 marker colors
(`markers.add.<color>`, under Markers), unbound in every built-in preset. Bind one to add a
marker of that color in one keystroke; it marks the Source clip when the Source monitor has
focus, as Add Marker does. On a frame that already has a marker, the key opens that marker's
Edit Marker dialog instead of adding a second one, as Add Marker's key does. A color renamed in Settings ▸ Labels shows under its new name in
the Markers menu and in `shortcuts.list`; the Keyboard Shortcuts dialog names the built-in color.
Tests: `crates/engine/src/marker_color_commands.rs` and
`crates/ui-egui/tests/it/marker_color_keys_ui.rs`.

## Skipped Premiere default shortcuts

| Premiere command (key, scope) | Reason |
|---|---|
| Generative Media Tool (⇧V) | Adobe Firefly cloud generation; not part of FilmCraft. |
| Add to object / Subtract from object (⌘= / ⌘-) | Refine an AI object mask (Object Mask tool); FilmCraft has no AI object masks. |
| Change Draw Mode (⌥⌘L) | Premiere's shape draw modes for the Pen/shape tools; FilmCraft's shape tools have no draw modes. |
| Production panel: New Project, New Folder, Close Project, Make a Copy, Move Selection Home/End/Page Up/Page Down, Move To Trash, Open Project, Zoom In/Out (12 keys) | Productions (shared multi-project folders) are not implemented; there is no Production panel. |
| Search panel: Open in Source Monitor (⇧O) | No separate Search panel; Open Search (⇧⌘F) focuses the Project panel search. |
| Effect Controls: Loop During Audio-Only Playback (⌘L) | FilmCraft has no audio-only playback mode. |
| Effects panel: New Custom Bin (⌘/), Delete Custom Item (Delete) | The Effects panel has no custom bins (effect presets live in the Presets bin). |
| Media Browser: Select Directory List / Select Media List (⇧← / ⇧→) | The directory tree and media list take no separate keyboard focus. |
| Project panel: Delete Selection with Options (⌘Delete) | Needs the "delete instances in sequences" dialog; plain Clear (Backspace) deletes. |
| Project panel: Next/Previous Column Field, Next/Previous Row Field (Tab, ⇧Tab, Return, ⇧Return) | The list view has no inline-editable metadata cells. |
| Text panel: Edit Segment (Return) | No inline transcript text editing (corrections go through `transcript.set`). |
| Text panel: Follow Active Monitor (⇧C), Show Source Transcript (⇧Z) | Only sequence transcripts exist; source clips have no transcript view. |

## Mouse on the Timeline

What a click, a drag and the wheel do on the Timeline, with the keys held. Edit ▸ Keyboard Shortcuts… lists the same
rows under Show ▸ Fixed Keys, where they can be read and searched but not changed. The list covers clips, clip ends,
cuts, volume lines, transitions, gaps and other empty track space, and the wheel; it leaves out the ruler's own drags,
markers, track headers (but for the wheel), drops from other panels and the other panels. Tests:
`crates/ui-egui/tests/it/mouse_gestures_ui.rs` plays every row, and the Selection tool's rows for a clip's end or a cut
again with the trim setting below on.

Hold the keys when you press. For a drag of a clip, hold Shift, Alt/Option or Ctrl/Command until you let go.

### Selection tool

The Rectangle, Ellipse and Type tools work the same way on the Timeline.

| Gesture | Windows and Linux | macOS |
|---|---|---|
| Click a clip to select it | — | — |
| Click a clip to add it to the selection or remove it | Shift | Shift |
| Click a clip to add or remove it without its linked clips | Ctrl | Command |
| Click a clip to select it without its linked clips | Alt | Option |
| Drag a clip to move it | — | — |
| Drag a clip to another track, keeping its time | Shift | Shift |
| Drag a clip to copy it | Alt | Option |
| Drag a clip to insert it | Ctrl | Command |
| Click a clip's end to select the edit point | — | — |
| Click a clip's end to add an edit point | Shift | Shift |
| Click a clip's end to select its Ripple edit point | Ctrl | Command |
| Click a cut to select its Roll edit point | Ctrl+Shift | Command+Shift |
| Drag a clip's end to trim it | — | — |
| Drag a clip's end to ripple trim it | Ctrl | Command |
| Drag a cut to roll it | Ctrl+Shift | Command+Shift |
| Drag a clip's end to trim it without its linked clips | Alt | Option |
| Drag a volume line to change its level | — | — |
| Click a clip's volume line to add a keyframe | Ctrl | Command |
| Click a clip's volume line to add a keyframe | Alt | Option |
| Drag a volume keyframe to move it | — | — |
| Drag the volume line or a keyframe of a selected clip to change all selected clips | Shift | Shift |
| Click a transition to select it | — | — |
| Click a transition to add it to the selection or remove it | Shift | Shift |
| Click a transition to add it to the selection or remove it | Ctrl | Command |
| Drag a transition beside its cut to move it, or its end to resize it | — | — |
| Drag a transition that has no clip on one side of it to resize it | — | — |
| Drag the cut inside a transition to roll it | — | — |
| Click a gap before or between clips to select it | — | — |
| Click empty space to deselect | — | — |
| Drag from empty space to select with a box | — | — |
| Drag from empty space to add to the selection with a box | Shift | Shift |
| Drag from empty space to add or remove with a box; a linked pair leaves only if the box covers both | Ctrl | Command |
| Drag from empty space to select with a box, without linked clips | Alt | Option |

With Settings ▸ Trim ▸ Allow Selection tool to choose Roll and Ripple trims without modifier key, a drag with no key
held rolls a cut when it starts right on it and ripple trims a clip's end elsewhere, and a click selects the edit point of
that kind. The dialog then lists this in place of the two rows with no key for a clip's end. It also leaves out the
Alt/Option row for a clip's end, which does not hold then: an Alt/Option drag right on a cut rolls it, linked sound too,
and elsewhere ripple trims without the linked clips.

### Other tools

The Ripple Edit, Rolling Edit and Rate Stretch tools click and drag clips, and drag from empty space, as the Selection
tool does.

| Tool | Gesture | Windows and Linux | macOS |
|---|---|---|---|
| Ripple Edit | Click a clip's end to select its Ripple edit point | — | — |
| Ripple Edit | Click a clip's end to add an edit point | Shift | Shift |
| Ripple Edit | Drag a clip's end to ripple trim it | — | — |
| Rolling Edit | Click a cut to select its Roll edit point | — | — |
| Rolling Edit | Drag a cut to roll it | — | — |
| Rate Stretch | Drag a clip's end to change its speed | — | — |
| Rate Stretch | Drag a clip's end to change its speed without its linked clips | Alt | Option |
| Remix | Drag a music clip's right end to remix it to that length | — | — |
| Slip | Drag a clip to slip what it shows | — | — |
| Slide | Drag a clip to slide it between its neighbours | — | — |
| Razor | Click a clip to split it | — | — |
| Razor | Click a clip to split every track there | Shift | Shift |
| Pen | Click a volume line to add a keyframe | — | — |
| Pen | Drag a volume line to change its level | — | — |
| Pen | Drag a volume keyframe to move it | — | — |
| Pen | Drag the volume line or a keyframe of a selected clip to change all selected clips | Shift | Shift |
| Hand | Drag to pan the Timeline | — | — |
| Zoom | Click to zoom in | — | — |
| Zoom | Click to zoom out | Alt | Option |
| Track Select Forward | Click to select everything from there to the end | — | — |
| Track Select Forward | Click to do so on that track only, with the clips linked to them | Shift | Shift |
| Track Select Forward | Drag to move the clips it selects | — | — |
| Track Select Forward | Drag to copy the clips it selects | Alt | Option |
| Track Select Forward | Drag to insert the clips it selects | Ctrl | Command |
| Track Select Backward | Click to select everything from the start to there | — | — |
| Track Select Backward | Click to do so on that track only, with the clips linked to them | Shift | Shift |
| Track Select Backward | Drag to move the clips it selects | — | — |
| Track Select Backward | Drag to copy the clips it selects | Alt | Option |
| Track Select Backward | Drag to insert the clips it selects | Ctrl | Command |

A transition with no clip on one side of it, such as a fade at the end of a track, has no cut and cannot be moved: a
drag on its middle or on its end over the clip changes its length, and its end at the clip's edge stays. A selected gap is
closed with Delete, which moves the later clips.

On a volume line, a Ctrl/Command or Alt/Option click with the Selection tool adds a keyframe and does not change the
selection. A trim that would break sync on a sync-locked track is refused, for example an Alt/Option ripple trim of a
clip whose linked sound has a clip after it. On a locked track a click with the Selection tool anywhere on a clip selects
the clip, also at its end, on a transition or on its volume line. A gap takes no click there, and drags that edit are
refused.

### Every tool

The wheel rows depend on Settings ▸ Timeline ▸ Timeline Mouse Scrolling. It starts as horizontal on Windows and as
vertical elsewhere. Set to vertical:

| Gesture | Windows and Linux | macOS |
|---|---|---|
| Drag with the middle button to pan the Timeline | — | — |
| Turn the wheel to scroll the tracks | — | — |
| Turn the wheel to scroll in time | Shift | Shift |
| Turn the wheel to scroll in time | Ctrl | Command |
| Turn the wheel to zoom | Alt | Option |
| Turn the wheel over the time ruler to zoom | — | — |
| Turn the wheel over a track header to resize the tracks of its kind | Shift | Shift |

Set to horizontal, the wheel alone and with Shift scrolls in time, and with Ctrl/Command it scrolls the tracks.

## Numpad keys

FilmCraft's shortcut engine runs on egui, which maps numpad digits to the same `Key::Num*` variants as the main keyboard row. This means **numpad digits cannot currently be bound independently** of their main-keyboard equivalents — binding `0` on the numpad binds `0` everywhere, and vice versa.

This is because egui reports numpad digits as the main-row digit keys (it does not expose distinct `Key::Numpad*` variants).

- `0` is bound to **Multi-Camera Record On/Off Toggle** in the Premiere-compatible preset; rebind it if you rely on numpad `0` for something else (Edit ▸ Keyboard Shortcuts…).

See [#2645](https://github.com/storytold/filmcraft/issues/2645) for upstream egui tracking.
