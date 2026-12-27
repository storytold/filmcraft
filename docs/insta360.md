# 360° video (Insta360)

Status: implemented through phase 5 of the port plan (2026-12-27): recognition and proxies, live
reprojection, the Reframe panel, the monitor's 360 row, view presets, Reorient, the Flat output
size, the view's keyframes as a working set, and the stabilization's own effect — the recording's
gyro stream stabilizing the live view (FlowState and its types, Direction Lock, Horizon Lock).
Tiny Planet / Crystal Ball, per-model lens calibration and the bake are later phases (below).

A 360° recording — an `.insv` file an Insta360 camera writes — is a dual-fisheye or equirectangular
picture the editor aims like a camera inside the sphere: the view (yaw, pitch, roll, field of
view) reprojects every frame live, and a clip's view can be keyed over time.

## Where things live

| Piece | Place |
| --- | --- |
| Recognition, `.lrv` proxies, pair stitching, the SDK bindings | `crates/media` (`insta360`), `crates/mediasdk`, `crates/metadatasdk` |
| The clip's view model (`Insta360Interpret`, `Param` angles, `ViewPose`, `pose_at`) | `crates/project/src/insta360.rs`, stored per clip as `TrackItem::insta360` |
| The live reprojection (GPU `FxOp::Reproject`, the fused layout, the output size) | `crates/render`, `crates/gpu` (`fx.wgsl`) |
| The commands and the preset table | `crates/engine/src/insta360.rs` |
| The gyro track (quat math, IMU integration, smoothing) | `crates/media/src/gyro.rs`; filled from the `metadatasdk` IMU stream at import and lazily by the stabilization commands (`crates/engine/src/insta360.rs`) |
| The stabilization correction | `crates/project/src/insta360.rs` (`stab_correction`), applied by the warp as `ViewPose.stab` |
| The Reframe panel | `crates/ui-egui/src/panels/reframe.rs` (`PanelKind::Reframe`) |
| The 360 row under a monitor's picture | `crates/ui-egui/src/panels/insta360.rs` |
| The drag and the wheel on the picture | `crates/ui-egui/src/panels/view360_tool.rs` |
| The strip's keyframe lane (the diamonds under the Program ruler) | `crates/ui-egui/src/panels/monitor_time.rs` (`keys_360`) |
| A key surviving a split or a trim | `crates/project/src/insta360.rs` (`split_at` / `trim_in` rebase), `crates/project/src/keyframe.rs` (`Param::put_key`) |
| The tests | `crates/engine/src/insta360.rs` (commands, presets, the gyro fill, the bake mapping), `crates/media/src/gyro.rs` (the integration and the references), `crates/project` / `crates/edit` (the rebase, the mode table), `crates/render/src/tests.rs` (the stabilized frame), `crates/ui-egui/tests/it/insta360_ui.rs` (the panel, the row, the drags, the lane, the switches) |

The view is stored **per clip**: `TrackItem::insta360` is a `serde` default field, so a project
from before the feature loads unchanged. The media-level `Interpretation::insta360` stays as the
fallback — a clip without its own view reads its media's — which is also what the Source monitor
and same-name files from different folders use.

## Naming

The user-facing words carry no brand (clean-room, AGENTS §22–23): the menu group is **Clip ▸ 360
Video**, the panel **Reframe**, the section **Stabilization**; "Insta360" appears only in the
badge's tooltip and the docs. The internal names keep it: the `insta360` modules and the
`mediasdk` / `metadatasdk` crates, the `clip.360*` command ids, and the automation keys —
`reframe.*` for the panel, `monitor.360.*` for the row (both panels' `Segmented` entries are keyed:
`reframe.viewfinder.flat` / `…360`, `monitor.360.viewfinder.flat` / `…360`).

The strings translate through the catalog like every other label. Preset names that collide with
the alignment labels ("Left", "Right", "Top") take the `360 preset` context, and the camera's
"Roll", the "View" section and the stabilization's "Advanced" take the `360` context, so a preset
never picks up an alignment translation (`crates/ui-egui/src/i18n/ru.tsv`).

## The preset table

`PRESET_TABLE` in `crates/engine/src/insta360.rs` is the single source for the chips (both the
panel's and the row's), `find_preset` and the tests:

| Preset | Sets |
| --- | --- |
| Front / Back / Left / Right | yaw 0 / 180 / −90 / 90, pitch 0, FOV 90 |
| Top | pitch 89, FOV 90 |
| FPV | pitch −10, FOV 100 |
| Wide / Narrow / UltraWide / UltraWide+ / MaxView | only the FOV: 75 / 45 / 110 / 130 / 150 |
| Horizon Lock 360 / 45 | only the Horizon Lock |
| Natural View | yaw 0, pitch 0, FOV 75 **and** the lens calibration 103° |

The numbers are Studio's own preset values, reproduced clean-room through the port plan's table;
the per-model XML profiles in Studio's `data` directory stay for phase 7's per-model calibration.
The FOV limits are the model's: 30–150° (`FOV_MIN`/`FOV_MAX`), pitch clamped to ±89°.

## Commands

Every command takes an optional `clip` and defaults to the selection's first 360 clip, gated on a
360 clip being selected (`Clip ▸ 360 Video`): `clip.360View` (the one write path — static fields or
a keyframe at clip time; drags run it merged so one gesture is one undo step), `clip.360Preset`,
`clip.360Reorient`, `clip.360Reset` (`all` / `reorient` / `view`), `clip.360Output`,
`clip.360HorizonLock`, `clip.360Stabilization`, `clip.360Distortion`,
`clip.360KeyframeAdd` / `Remove` / `Prev` / `Next`, the phase-4 keyframe set — `clip.360KeyframeClear`,
`clip.360ApplyWhole`, `clip.360KeyframeCopy` / `Paste` / `Move` — and the `clip.360Info` query the
panel, the row and the strip's lane read. Reorient lives **outside** the keyframed `Param` angles:
keyframes never overwrite it, and the view's `pose_at` adds it to whatever the keys say.

## The view's keyframes (phase 4)

The four angles are plain `Param`s, so a keyframe is one of theirs: keyed at a **clip-relative**
time (the engine's `clip_time` pins a parameterless time to the playhead inside the clip, and the
renderer reads the view at `t − clip.start` — the same mapping the lane and the commands use).

- **The navigator** (stopwatch row, in both the panel and the monitor's row) adds, removes, steps
  to the previous / next key, all at the playhead.
- **Copy / Paste** carry every angle's keys at the playhead through the session's clipboard
  (`EditorState::keyframes_360`) and put them at the playhead's new clip time; `clip.360Info`
  reports `keyframeCopied` so the Paste button gates on it.
- **Clear** drops every angle's keys (the clip returns to its static view); **Apply to Whole
  Clip** freezes the playhead's view as the static one and drops the keys — the two end an
  animation differently.
- **Split View Data** runs the razor with the clip: `timeline.razor` carries the
  `insta360.split_at` hook, and `TrackItem::split_at` / `trim_in` rebase the key times onto the
  footage they were keyed at (`Param::put_key` keeps a Param sorted through it), so a key never
  slides when the clip is cut.
- **The strip's lane** (C3): under the Program ruler, `KeyframeLane` draws one diamond per clip
  time any angle is keyed at (automation keys `program.360keys.keyframe.<clipTicks>`). A click
  seeks the playhead to the key; a drag grabs every angle's key at that time and, on release,
  runs `clip.360KeyframeMove` with the lane's delta — one undo step, clamped to the clip's span.
  The lane keeps no selection of its own; every press re-reports the grabbed key.
- **Easing (C4)** needs no new code: a key carries its `Interpolation` and eases through
  `Param`'s own evaluation, and the diamond's glyph follows the first angle keyed at its time.

## The stabilization (phase 5)

The recording's IMU stream becomes a **gyro track**: `metadatasdk` parses it and
`crates/media/src/gyro.rs` integrates it into per-frame orientations — decimated to 100 Hz,
right-multiplied quaternion substeps, the world frame taken from the first sample, the up vector
from the accelerometer. The track rides the **media** (`Interpretation.gyro`), filled at import
and filled lazily by the stabilization commands for a project saved before it existed.

The flags build a **reference orientation** per frame — Studio's mode table:

| Flag | Reference |
| --- | --- |
| FlowState · Standard | the motion smoothed over a ±0.4 s window (chordal mean) |
| FlowState · Advanced | that smoothing, then levelled (the horizon flat) |
| FlowState · FPV | the same over a looser ±1.5 s window — the drone's glide |
| FlowState · Tilt Recovery | smoothed heading and roll; the pitch eases back to the first frame's over 2 s once it leaves a 2° band |
| FlowState · Jitter | half-way between the live motion and the smoothing — the shake stays, damped |
| Direction Lock | the reference heading is the first frame's, held |
| Horizon Lock 360° / 45° | levelled; 45° also holds the heading within ±45° of the anchor |

The correction `C = S·q⁻¹` rides the pose as `ViewPose.stab` and is the warp's **outermost** turn
— after the Euler angles, in both the GPU shader (`fx.wgsl`'s uniform `p2`) and the CPU path. A
slow pan passes through Standard's window unchanged; the shake cancels where the chordal mean
pairs its samples. The clip's own flags drive this (`view_of` reads the gyro at the frame's media
time); the media-level fallback view stays unstabilized — it carries no flags.

`directionLock: true` implies `flowstate` in the command, and switching FlowState off releases
Direction Lock with it. `bake_request` in `crates/engine/src/insta360.rs` maps the two flags onto
the MediaSDK's `StitchRequest` for the phase-6 bake.

## Hooks the later phases build on

- **Phase 6 (bake and export):** `bake_request` already maps a clip's interpretation onto the
  SDK's `StitchRequest` (the stabilization flags, the picture settings at defaults); the bake job
  and the export read the same interpretation `clip.360Output` resizes the live reprojection with.
- **Phase 7 (polish):** `ViewMode` is `Flat | Equirect` today; Tiny Planet and Crystal Ball extend
  it, and the generic equidistant calibration (`calib_max_angle_deg`, the X3's 95°) yields to
  per-model XML profiles.

## Checking it by hand

```
set FILMCRAFT_360_TEST_INSV=<an X3 .insv>
build360.bat run            # or run with --control and drive clip.360* over the channel
```

`FILMCRAFT_UI_SHOTS=<dir>` makes the it-tests render the UI and write PNGs (`insta360-reframe-panel`,
`insta360-turned`, `insta360-360-view`, `insta360-stabilization`, `insta360-empty-state`,
`insta360-strip-keyframe`) to compare the layout against Studio's window.