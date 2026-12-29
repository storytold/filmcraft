# 360° video (Insta360)

Status: implemented through phase 6 of the port plan (2026-12-27): recognition and proxies, live
reprojection, the Reframe panel, the monitor's 360 row, view presets, Reorient, the Flat output
size, the view's keyframes as a working set, the stabilization's own effect — the recording's
gyro stream stabilizing the live view (FlowState and its types, Direction Lock, Horizon Lock) —
and the bake: the MediaSDK stitching a recording into an equirectangular master in the
background — and the export, which renders the timeline through the same plan, the reframed
view and its keyframes included. Phase 7's first steps are in: **Tiny Planet and Crystal Ball** as
the viewfinder's planet views, the **per-model lens calibration**, and the **Flat view over a
baked master** — the equirect picture re-framed by its own longitude and latitude — and the
**i18n completeness** of the 360 strings (all below); the CameraSDK's USB camera branch is
deferred (below).

A 360° recording — an `.insv` file an Insta360 camera writes — is a dual-fisheye or equirectangular
picture the editor aims like a camera inside the sphere: the view (yaw, pitch, roll, field of
view) reprojects every frame live, and a clip's view can be keyed over time.

## Where things live

| Piece | Place |
| --- | --- |
| Recognition, `.lrv` proxies, pair stitching, the SDK bindings, the per-model calibration (`MODEL_CALIB`, `model_max_angle`) | `crates/media` (`insta360`), `crates/mediasdk`, `crates/metadatasdk` |
| The clip's view model (`Insta360Interpret`, `Param` angles, `ViewPose`, `pose_at`) | `crates/project/src/insta360.rs`, stored per clip as `TrackItem::insta360` |
| The live reprojection (GPU `FxOp::Reproject`, the fused layout, the equirect source, the output size) | `crates/render`, `crates/gpu` (`fx.wgsl`) |
| The commands and the preset table | `crates/engine/src/insta360.rs` |
| The bake job (the stitch, its progress, the import of the master) | `crates/engine/src/bake.rs` |
| The bake helper process (the SDK in its own address space) | `crates/mediasdk/src/bin/mediasdk_bake.rs` |
| The gyro track (quat math, IMU integration, smoothing) | `crates/media/src/gyro.rs`; filled from the `metadatasdk` IMU stream at import and lazily by the stabilization commands (`crates/engine/src/insta360.rs`) |
| The stabilization correction | `crates/project/src/insta360.rs` (`stab_correction`), applied by the warp as `ViewPose.stab` |
| The Reframe panel | `crates/ui-egui/src/panels/reframe.rs` (`PanelKind::Reframe`) |
| The 360 row under a monitor's picture | `crates/ui-egui/src/panels/insta360.rs` |
| The drag and the wheel on the picture | `crates/ui-egui/src/panels/view360_tool.rs` |
| The strip's keyframe lane (the diamonds under the Program ruler) | `crates/ui-egui/src/panels/monitor_time.rs` (`keys_360`) |
| A key surviving a split or a trim | `crates/project/src/insta360.rs` (`split_at` / `trim_in` rebase), `crates/project/src/keyframe.rs` (`Param::put_key`) |
| The tests | `crates/engine/src/insta360.rs` (commands, presets, the gyro fill, the bake mapping), `crates/engine/src/bake.rs` (the bake's output conventions and a real recording's bake), `crates/engine/src/export_tests.rs` (the keyframed clip's export), `crates/media/src/gyro.rs` (the integration and the references), `crates/project` / `crates/edit` (the rebase, the mode table), `crates/media/src/insta360.rs` (the planet views' polar mapping, the per-model calibration, the equirect source's longitude-latitude sampling), `crates/render/src/tests.rs` (the stabilized frame, the baked master's re-frame), `crates/ui-egui/tests/it/insta360_ui.rs` (the panel, the row, the drags, the lane, the switches) |

The view is stored **per clip**: `TrackItem::insta360` is a `serde` default field, so a project
from before the feature loads unchanged. The media-level `Interpretation::insta360` is the
fallback — a clip without its own view reads its media's — which is also what the Source monitor
and same-name files from different folders use; the import **seeds** it with the recording's
camera model's lens calibration ([The per-model calibration](#the-per-model-calibration-phase-7)),
so a fresh clip reprojects through the camera's own lens from the first frame.

## Naming

The user-facing words carry no brand (clean-room, AGENTS §22–23): the menu group is **Clip ▸ 360
Video**, the panel **Reframe**, the section **Stabilization**; "Insta360" appears only in the
badge's tooltip and the docs. The internal names keep it: the `insta360` modules and the
`mediasdk` / `metadatasdk` crates, the `clip.360*` command ids, and the automation keys —
`reframe.*` for the panel, `monitor.360.*` for the row (both panels' `Segmented` entries are keyed:
`reframe.viewfinder.flat` / `…360` / `…tinyPlanet` / `…crystalBall`, and the row's likewise).

The strings translate through the catalog like every other label. Preset names that collide with
the alignment labels ("Left", "Right", "Top") take the `360 preset` context, and the camera's
"Roll", the "View" section and the stabilization's "Advanced" take the `360` context, so a preset
never picks up an alignment translation (`crates/ui-egui/src/i18n/ru.tsv`). The Russian catalog's
360 block is the port's completed set — the menu, the panel and the row, the keyframe buttons and
their tooltips, the stabilization's labels, the planet views, Natural View and the bake job's
status verb — and `insta360_strings_keep_their_russian_rows`
([`crates/ui-egui/src/i18n/tests.rs`](../../crates/ui-egui/src/i18n/tests.rs)) pins it: every
preset and section keeps its row, and no row outlives its source.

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
| Tiny Planet / Crystal Ball | the mode, yaw 0, pitch 0, FOV 90 (the planet views below) |

The numbers are Studio's own preset values, reproduced clean-room through the port plan's table;
the per-model lens calibration is a separate table of Studio's own (below). The FOV limits are the
model's: 30–150° (`FOV_MIN`/`FOV_MAX`), pitch clamped to ±89°.

## The per-model calibration (phase 7)

The equidistant warp calibrates through the view's `max_angle_deg` — the camera model's own lens
half-angle, the Distortion control. Studio carries it as a **compiled per-model table** in its
`studio_worker.dll`: 35 records whose calibration-angle column runs 91° (the first 360 cameras) to
100° (the newest), paired row-for-row with the camera-name list the recordings' EXIF carries — the
only exact 35↔35 match in the binary. [`MODEL_CALIB`](../../crates/media/src/insta360.rs)
reproduces that table clean-room: every name on it in both the canonical spelling metadatasdk's
`camera_type` matches and the EXIF spelling the camera's own files carry, plus the Antigravity A1
in both spellings — 39 entries, 91° to 100°. `model_max_angle(camera)` resolves a recording's
camera type, case aside; a model the table does not carry — the PanoClip lens accessory, a file
whose metadata names no camera — keeps the generic 95° ([`MAX_ANGLE_DEG`]). The X3's 94° is the
table's; the port plan's "X3's 95°" came from lens-spec research, not this table.

**The import seeds the media's view** with it (`recording_view` in
[`crates/engine/src/insta360.rs`](../../crates/engine/src/insta360.rs)): a recording the
MetaDataSDK reads carries `Interpretation::insta360` whose pose is its model's calibration —
Studio's out-of-box behaviour. A clip that grows a view (`clip.360View`, the keyframe commands)
**inherits** that calibration into its own `Insta360Interpret` (`fresh_view`); `clip.360Distortion`
then overrides it with the clip's own. `clip.360Info` reports the **effective** calibration — the
clip's own when it has one, the media's otherwise — which is what the warp calibrates through
either way and what the Reframe panel's Distortion field shows. A file the SDK cannot parse — the
tests' fake `.insv`s, a baked master — seeds no view and stands on the generic constant.

## The planet views (phase 7)

`ViewMode` is `Flat | Equirect | TinyPlanet | CrystalBall` (`crates/media/src/insta360.rs`); the
last two wrap the sphere onto the picture with a **polar projection** — the pixel's distance from
the canvas centre in half-heights is the zenith angle, its angle around the centre the azimuth
(`polar_ray`, the CPU's source of truth; `fx.wgsl`'s `view_dir` agrees through the uniform's
mode id, `ViewMode::shader_id`). The view's centre is the zenith, and the FOV is the centre-to-rim
span: **Tiny Planet** wraps the field of view itself onto the disc (FOV 90 puts the horizon at the
rim); **Crystal Ball** doubles it (FOV 90 wraps the whole sphere, the nadir at the rim), both
clamped to 180°. Pixels beyond the rim sample the rim's angle. The warp applies wherever a mode
applies — drag, wheel, keyframes and the bake's master alike — and, like Flat, the planet views
honor the clip's output size (Equirect is the one mode that fills the frame). `clip.360View`
takes `"tinyPlanet"` / `"crystalBall"` as the mode; `clip.360Info` reports those names.

## Commands

Every command takes an optional `clip` and defaults to the selection's first 360 clip, gated on a
360 clip being selected (`Clip ▸ 360 Video`): `clip.360View` (the one write path — static fields or
a keyframe at clip time; drags run it merged so one gesture is one undo step), `clip.360Preset`,
`clip.360Reorient`, `clip.360Reset` (`all` / `reorient` / `view`), `clip.360Output`,
`clip.360HorizonLock`, `clip.360Stabilization`, `clip.360Distortion`,
`clip.360KeyframeAdd` / `Remove` / `Prev` / `Next`, the phase-4 keyframe set — `clip.360KeyframeClear`,
`clip.360ApplyWhole`, `clip.360KeyframeCopy` / `Paste` / `Move` — and the `clip.360Info` query the
panel, the row and the strip's lane read. `clip.360Bake` (in `crates/engine/src/bake.rs`) starts
the MediaSDK's stitch of the recording. Reorient lives **outside** the keyframed `Param` angles:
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

The flags build a **reference orientation** per frame — Studio's mode table. All of FlowState's
modes run through the **aligned cascade** (`GyroTrack::smoothed_cascade`), Studio's
multi-stabilizer chain (`GetMultipleStabilizerRawQuat` + `SetMultiInsStabilizerAligned`): a wide
boxcar over the track's heading/pitch/roll angles gives the trajectory (stage 1), then a narrow
boxcar over the first stage's output removes the residual shake (stage 2), each low-passing what
the previous passed. The whole table is prefix-summed and cached on the track
(`StabTables` behind a `RefCell`, built once per window pair), so a frame costs an O(1) lookup
plus a **slerp** between the two neighbouring samples — the same 10 ms grid the live orientation
reads.

| Flag | Reference |
| --- | --- |
| FlowState · Standard | the cascade over the ±4 s trajectory window and the ±0.4 s residual window |
| FlowState · Advanced | that, then levelled (the horizon flat) |
| FlowState · FPV | the same cascade over the looser ±5 s trajectory window — the drone's glide |
| FlowState · Tilt Recovery | smoothed heading and roll; the pitch eases back to the first frame's over 2 s once it leaves a 2° band |
| FlowState · Jitter | half-way between the live motion and the cascade — the shake stays, damped |
| Direction Lock | the reference heading is the first frame's, held |
| Horizon Lock 360° / 45° | levelled; 45° also holds the heading within ±45° of the anchor |

The windows are measured, not guessed: on the real 32 s walking recording
(`VID_20260730_084643_00_004.insv`), the std of the per-0.1 s step angle of the displayed view
is 4.97° raw, 2.06° under a single ±2 s boxcar, 1.56° under ±3 s, and **1.42° under the ±4 s +
±0.4 s cascade** — the ≤1.5° target (`the_cascade_smoothness_metric_on_the_real_recording`,
env-gated on `FILMCRAFT_360_TEST_INSV`; `FILMCRAFT_360_GRID=1` re-measures the window ladder).
The residual a boxcar leaves is not shake but sub-0.25 Hz sway, which only a wider window
touches — hence the widening from the original ±2 s.

The correction `C = S·q⁻¹` rides the pose as `ViewPose.stab` and is the warp's **outermost** turn
— after the Euler angles, in both the GPU shader (`fx.wgsl`'s uniform `p2`) and the CPU path. A
slow pan passes through the windows unchanged; the shake cancels where the boxcar means its
samples. The clip's own flags drive this (`view_of` reads the gyro at the frame's media
time); the media-level fallback view stays unstabilized — it carries no flags.

The **stabilization zoom** pays what the correction still swings (Studio's
`SetGyroFilterRenderFovAdjust` hides the residual shake behind a tightened render FOV):
`zoom = clamp(1 + θ̃/fov°, 1.0, 1.5)`, θ̃ the boxcar-smoothed correction magnitude the cascade
leaves (degrees, O(1) from the cached table). `Insta360Interpret::stab_zoom` computes it into
`ViewPose.zoom`, and the reproject applies the crop before its mode branch — `u' = 0.5 +
(u − 0.5)/zoom`, same for `v'`, in both `fx.wgsl` and the CPU `fused_uv` — narrowing the ray
cones about the frame centre so the sampled region moves inboard and never past the lens circle.

`directionLock: true` implies `flowstate` in the command, and switching FlowState off releases
Direction Lock with it. `bake_request` in `crates/engine/src/insta360.rs` maps the two flags onto
the MediaSDK's `StitchRequest` for the phase-6 bake, together with the clip's bake settings below.

**Studio parity — two deliberate skips** from the Studio binary's render path: the 2D *rotation
fix* matrix (Studio's 2D-reflow orientation correction; our reprojection already emits its
`out_w×out_h` canvas under the placement matrix) and `SetVideoDelayMs` (the live-capture
latency knob; reading a file, we take alignment from `first_timestamp_us`).

## The bake (phase 6)

`clip.360Bake` (Clip ▸ 360 Video) hands the clip's recording to the MediaSDK and stitches it
into an equirectangular `.mp4` master in the background — the stabilizer's job shape: a `Job`
with the SDK's own 0..=100 percent as its progress, `jobs.cancel` cancelling the stitch, and
`bake::poll` (before every headless command and on every UI frame) importing the finished file
into the project, giving it the equirect 360 interpretation and publishing the job's result. A
stopped or failed bake removes the file it reserved; a replaced document discards the bake.

- The request is [`bake_request`](../../crates/engine/src/insta360.rs)'s: the clip's own
  interpretation carries the stabilization (FlowState, Direction Lock), the picture settings
  follow the probe's conventions, and the clip's **bake settings** ride the stitch request — the
  stitch type, the Studio Color suite (the eleven ±100 sliders), ColorPlus with its strength,
  Deflicker, Defringe and the accessory type, all written by `clip.360BakeSettings` onto the
  clip's `Insta360Interpret.bake` and edited from the Reframe panel's Bake section. A slider left
  at 0 rides as `None` — the SDK's own default — exactly as a Color Grading clip's untouched
  slider does. `stitchType` picks the SDK's stitcher
  (`template` / `optFlow` / `dynamicStitch` / `aiStitch`, default optical flow; the command's own
  `stitchType` overrides, else the clip's bake setting); `wait` runs the
  job to its end on the calling thread (the CLI and the tests). The output size follows the
  recording's own picture — a packed 2:1 keeps its size, a square single lens doubles into 2:1 —
  because the SDK refuses an unset size.
- The stitch runs in `mediasdk_bake.exe` ([`crates/mediasdk/src/bin/mediasdk_bake.rs`](../../crates/mediasdk/src/bin/mediasdk_bake.rs))
  beside the executable that asked, over a `PROGRESS`/`INFO`/`OK`/`ERROR` stdout protocol: the
  SDK's GPU contexts and its teardown are process-fatal when they share an address space with
  the editor's (wgpu, Media Foundation), so an abort must cost the job, never the app, and
  cancel is the engine killing the helper. With no helper beside the executable — the tests, a
  bare CLI — the engine stitches in-process instead. Build it a release (`build360.bat build -p
  filmcraft-mediasdk --bin mediasdk_bake --release`) and copy it beside the editor.
- The output goes to the `destination` folder when given, else the project's Captured and
  Generated scratch folder's `Bakes`, else a `Bakes` folder next to the recording, under the
  recording's own name with a `_360` suffix, numbered on a collision — the proxies' convention.
- The imported master reads as `ViewMode::Equirect` over a picture the warp knows is an equirect
  panorama (`ViewPose::src_equirect`): a clip of it takes any view — a Flat view re-frames the
  baked picture ([below](#the-flat-view-over-a-baked-master-phase-7)) — and its own Equirect view
  shows the picture as it is. The master rides as ordinary media; it carries no gyro, so a bake
  bakes in the stabilization the recording's own flags asked for.

## The Flat view over a baked master (phase 7)

The warp samples a source picture two ways ([`insta360::fused_uv_blend`](../../crates/media/src/insta360.rs),
mirrored by `fx.wgsl`'s `view_dir`/`lens_uv`/`seam_weight` through the uniform's `p1.y`): on the
camera's **fused dual-fisheye** working image every ray lands in the lens circle that sees it (the
equidistant mapping); on an **equirect panorama** — a baked master, `ViewPose::src_equirect` — the
ray's own longitude and latitude name the picture's pixel (the inverse of `equirect_ray`, the seam
wrapping), so a Flat view re-frames the picture and an Equirect view is the picture. The layout is
the media's, never the clip's: `view_of` inherits it from the media's view onto a clip's own pose,
so a clip of a baked master re-frames the picture whatever view it grows. The lens calibration
(`max_angle_deg`, the Distortion control) stays circles' business — an equirect source ignores it.

The two 190° lenses **overlap** at the seam, and the warp feathers the switch across the whole
overlap the way Insta360 Studio does — a hard lens cut leaves each lens's distorted outer ring
ending the picture on its own. `fused_uv_blend` returns where each lens alone would put the pixel
plus the front lens's weight: 1 where the front lens alone sees the ray, 0 where the rear alone
does, a smoothstep across the band between (`cos(max)`…`−cos(max)` of the ray's z — ±4° on the
X3's 94° calibration); the render (`gpufx.rs`'s `sample_reprojected`) and the shader mix the two
lenses' own bilinear samples by that weight, taking one alone at the weight's ends. An equirect
source has no seam to feather — both pixels are the one the ray names.

The band's width is the clip's **stitch type** (the Bake panel's combo, `BakeSettings::stitch_type`):
`SeamMode::band` reads the SDK's own quality order as a dissolve width — template ×1 (the
calibration overlap itself, `k` = 1), optFlow ×1.5, dynamicStitch ×2.5, aiStitch ×4 — and both
edges of the band scale by it (`cos(max)·k`…`−cos(max)·k` of the ray's z), the smoothstep between
unchanged, so a better stitch dissolves the seam further without moving where it ends. The type
rides the live view (`Insta360Interpret::pose_at` sets `ViewPose::seam`, and the band's width goes
to the shader as the uniform's `p1.w`) — switching it changes the monitor's picture at once, while
the bake answers it at the next bake through the SDK's own stitcher. Stored poses carry the
default (template, ×1); only the interpretation answers, so an old project keeps its seam.

The Bake panel's **accessory** picker bends the live lens the same way: `pose_at` scales the
calibration by `accessory_fov_scale` (media) — a dive case's **water** side magnifies the view
by the underwater 4/3 rule (the flat port refracts through water, the half-angle scales by
¾ — the X3's 94° becomes 70.5°, the seam's band with it), while its air side, the lens guards
and the ND filters leave the geometry to the bake (the air side refracts through air, the
guards are flat glass, the filters only darken). Like the stitch type, the accessory rides the
interpretation, so the monitor answers the switch at once and the bake answers it at the next
bake through the SDK's own correction profile.

## The export

Exporting renders the timeline through the same plan the monitor shows, so a 360 clip exports
its reframed view — Flat reprojects into the picture, Equirect fills the frame — with the view's
keyframes applied per frame (`view_of` reads the clip's `Param`s at the frame's time). The
bake is the optional stage before the final: bake the recording into its master (seam quality
from the SDK's own stitcher), place the master, and export from it — the master is ordinary
media by then. `exporting_a_keyframed_360_clip_renders_its_views` (in
[`crates/engine/src/export_tests.rs`](../../crates/engine/src/export_tests.rs)) checks the
chain on the real recording: the file lasts the exported range, the pictures at the two
keyframe times differ, and the Equirect export plays.

## Golden tests

Two golden scenes in [`crates/golden/tests/golden.rs`](../../crates/golden/tests/golden.rs)
pin the whole 360 rendering chain pixel-for-pixel, with the media replaced by a procedural
colour chart — six longitude sectors with a 30° grid, the white front-axis mark, the polar cap —
painted in both camera layouts (the fused dual-fisheye pair and the equirect panorama) at
640×320, so the fused frame tiles the two lens circles exactly:

- `insta360_view` — a clip-level view (yaw 25°, pitch 15°, FOV 75°) over a fused source: the
  dual-fisheye → Flat reproject through the whole stack (the equidistant model, placement
  letterboxing 2:1 into 16:9). The view sits inside the front lens, so the seam's feather
  (weight 1 everywhere) leaves the scene untouched — the scene pins the warp, not the seam.
- `insta360_baked_master` — a clip's Flat view over a baked equirect master (`src_equirect`
  inherited from the media view, I360.22): yaw 180° shows the chart's back hemisphere, pinning
  the longitude/latitude sampling of a source that is itself a panorama.

Both run on the CPU and the GPU compositor alike (`gpu_matches_cpu_on_golden_scenes`), so a
change to `fused_uv`/`fused_uv_blend`, the shader, or the reproject plumbing that moves a pixel
shows up here before it can reach an export.

## The final comparison with Studio

The port is complete; this is what the side-by-side of FilmCraft's own window shots
(`FILMCRAFT_UI_SHOTS`, the `insta360_ui` tests — `insta360-reframe-panel`, `insta360-turned`,
`insta360-360-view`, `insta360-stabilization`, `insta360-empty-state`, `insta360-strip-keyframe`)
against Insta360 Studio 6.0.8's window shows, and where the clean-room implementation parts
ways from it on purpose.

**Reproduced (layout and behaviour):** the window shape — media library left with the 360
badge on the recording's thumbnails, monitor centre, inspector right, timeline below; the
360 row under the monitor (Flat/360 toggle, view preset chips, the keyframe controls
beside the picture — Studio carries its «Ключевой кадр» button under the monitor the same
way); the Video panel's view section — the angle fields (pan/tilt/roll), the FOV and
Distortion fields, the keyframe navigation, the reset; the keyframe diamonds on the clip
strip with seek-on-click and move-on-drag; the stabilization controls (FlowState, the mode
list, Direction Lock); the empty state that names what to select; the dark chip-styled theme.

**Parted ways (recorded, not regressions):**

- Studio's icon rail (Видео / Стабилизация / Сшивание / …) becomes FilmCraft's docked
  panels and workspaces — the same content in a general NLE's container; the Reframe panel
  is a panel, not a rail tab.
- Studio's dewarp-type chips (DEWARP / MEGA / ULTRA / LINEAR, a set that depends on the
  camera model — measured 100° / 83.9° / 79° / 58.6° in 6.0.8) become the catalogue's
  named presets (Front…FPV, Wide…MaxView, Natural View); the measured values stay as the
  table's provenance (the plan's research notes).
- Keyframe Transition is the base `Param` system's per-key interpolation (Bezier and
  ease presets), not Studio's dedicated easing glyphs; Advanced smoothing is the
  stabilization's Advanced mode, not a separate button.
- Studio is a player with an editing strip; FilmCraft is a full NLE — the same 360 tools
  serve sequences, tracks, and the export chain.

The deferred branch (the camera, below) is the only scope left out; everything the plan's
letters carry (A1, B1–B5, C1–C5, D1–D3, H1–H2, I1, plus the phase-7 polish) is in.

## The camera branch (deferred)

The CameraSDK's USB path — a camera plugged into the machine, its files listed, downloaded and
imported — is **not part of the port**. The plan lists it among phase 7's deferred items, the
function spec gives it no letter (neither the core minimum nor the second echelon carries it),
and the spec itself calls it a separate branch: not needed for editing from files, it is the
«камера в FilmCraft» path. Nothing in the editing scope needs it — the recordings arrive by card
or folder like any other media, and the branch would add the device workflow on top: the
discovery, the file list, the download with its progress, the camera's own controls.

What the slice would be when the branch is taken: a `camerasdk` crate mirroring `metadatasdk`'s
shape — a `build.rs` gated on `INSTA360_CAMERASDK_DIR`, a C++ shim over `DeviceDiscovery` and
`Camera`, a stub beside it — engine commands over it (list the devices, list a camera's files,
download under a job's progress), and an import entry that takes the downloaded recordings as
ordinary media; the pairing, the proxies and the per-model calibration then all follow from the
files' own names and metadata. The open question only a device answers: whether the SDK's
teardown is process-fatal like the MediaSDK's — the bake's helper process — or lives in the
editor's address space. No camera is connected to this machine today, and the branch stays
deferred until one is.

## Checking it by hand

```
set FILMCRAFT_360_TEST_INSV=<an X3 .insv>
build360.bat run            # or run with --control and drive clip.360* over the channel
```

`FILMCRAFT_UI_SHOTS=<dir>` makes the it-tests render the UI and write PNGs (`insta360-reframe-panel`,
`insta360-turned`, `insta360-360-view`, `insta360-stabilization`, `insta360-empty-state`,
`insta360-strip-keyframe`) to compare the layout against Studio's window.