# 360° video (Insta360)

Status: implemented through phase 3 of the port plan (2026-12-27): recognition and proxies, live
reprojection, the Reframe panel, the monitor's 360 row, view presets, keyframes, Reorient, the
stabilization settings and the Flat output size. Tiny Planet / Crystal Ball, per-model lens
calibration and the stabilization's own effect are later phases (below).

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
| The Reframe panel | `crates/ui-egui/src/panels/reframe.rs` (`PanelKind::Reframe`) |
| The 360 row under a monitor's picture | `crates/ui-egui/src/panels/insta360.rs` |
| The drag and the wheel on the picture | `crates/ui-egui/src/panels/view360_tool.rs` |
| The tests | `crates/engine/src/insta360.rs` (commands, presets), `crates/ui-egui/tests/it/insta360_ui.rs` (the panel, the row, the drags) |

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
`clip.360KeyframeAdd` / `Remove` / `Prev` / `Next`, and the `clip.360Info` query the panel and the
row read. Reorient lives **outside** the keyframed `Param` angles: keyframes never overwrite it,
and the view's `pose_at` adds it to whatever the keys say.

## Hooks the later phases build on

- **Phase 4 (keyframe UI):** the angles are already base `Param`s with keyframes and the navigator
  commands exist; what remains is the Studio-shaped chrome — diamonds on the clip strip,
  copy/paste, the Keyframe Transition easing and Split View Data.
- **Phase 5 (stabilization):** `horizon_lock`, `flowstate`, `stab_mode` and `direction_lock` are
  stored and shown (and `directionLock: true` implies `flowstate` in the command) but change no
  picture yet; the effect lands with the gyro stream from `metadatasdk` and the bake flags.
- **Phase 6 (bake and export):** `clip.360Output` already resizes the live reprojection; the bake
  job will read the same interpretation.
- **Phase 7 (polish):** `ViewMode` is `Flat | Equirect` today; Tiny Planet and Crystal Ball extend
  it, and the generic equidistant calibration (`calib_max_angle_deg`, the X3's 95°) yields to
  per-model XML profiles.

## Checking it by hand

```
set FILMCRAFT_360_TEST_INSV=<an X3 .insv>
build360.bat run            # or run with --control and drive clip.360* over the channel
```

`FILMCRAFT_UI_SHOTS=<dir>` makes the it-tests render the UI and write PNGs (`insta360-reframe-panel`,
`insta360-turned`, `insta360-360-view`, `insta360-empty-state`) to compare the layout against
Studio's window.