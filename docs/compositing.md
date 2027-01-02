# Layer compositing

FilmCraft clips can carry a **layer composition**: a small layered project in the spirit of a
compositing page, entered on a timeline clip and rendered back into that clip. The model, effects
library and CPU compositor are vendored from [EffectCraft](https://github.com/storytold/effectcraft)
(MIT OR Apache-2.0, commit `b2af70654a77dcfcf7dec2526006582ea5bb81d5`). Everything stays pure Rust
and runs on the CPU reference renderer (the GPU renderer plans such frames on the CPU).

## Model

A document is a serialized EffectCraft `Project` with one composition (`filmcraft-compositing`):

- the **Source** layer is the clip's own picture, static and transparent behind it;
- new layers are added on top: **solid** (colour rectangle, half the frame by default),
  **adjustment** (its effects apply to everything below), **text**, **shape**, **camera**,
  **light** and **null**, plus **composition** and **media** layers that reference another
  FilmCraft project item;
- every layer has a property tree (Transform, effects, text/contents) with keyframes and the
  parameter UI hints of the effect registry (308 built-in effects);
- the composition is sized to the sequence when the document is first enabled, and runs at the
  sequence frame rate for the clip's duration.

Documents are stored in `filmcraft_project::Project::compositing`, a map from timeline `ClipId` to
project JSON. The field is optional (`#[serde(default)]` like other recent additions, so a file
without it reads as empty and an older build ignores it. Saving, undo/redo, autosave and project
folder mode keep the documents with the project.

Lifecycle rules keep the map aligned with the timeline: deleting a clip prunes its document in
that same edit (undo restores both), copy/paste and Lift/Extract carry the document under the
pasted clip's fresh id, Add Edit, Add Edit to All Tracks and Razor give both halves of a split
clip the document, duplicating a sequence item copies its clips' documents onto the copies,
importing a project remaps the source documents onto the imported clips, and exporting a
selection keeps only the documents of the kept sequences' clips. Resizing a sequence does not
invalidate a document:
the renderer scales the composition to the sequence's new output size (resampling if the aspect
changed), and any compositing edit scales the document's comp size, layer positions, anchors and
sizes so the layout keeps its relative place.

## Standalone composition items

A composition does not have to be attached to a clip. A **Composition** is a reusable project
item: a sequence item carrying its own EffectCraft document (`Sequence::composition`), canvas
background, duration, frame rate and optional audio track. It appears in the Project panel like
any other item, opens in its own Timeline (`composition.open`, double-click / Enter, or the
Project menu's **Open Composition Timeline**) and is edited in the Compositing workspace exactly
like a clip document.

- **Create:** in the Project panel, **New Item ▸ Composition…** opens the New Composition form
  (name, width, height, duration, background colour, optional audio track); confirming creates
  the composition in the panel's bin and opens it. By command,
  `composition.create {name?, width?, height?, durationSeconds?, fps?, background?, audio?, bin?}`
  creates the composition sequence with one video track named `Composition` (and an audio track
  when `audio: true`), a default document whose `Background` layer is the canvas background, and
  opens it. Defaults: the active sequence's size and frame rate, 5 s, dark background, no audio
  track. `background` accepts `#RRGGBB`, `#RRGGBBAA` or `[r, g, b, a]` in 0..255.
- **Edit:** `composition.set {item, name?, background?, durationSeconds?}` edits the composition's
  name, canvas background or duration in one undo step (layers spanning the old duration follow
  it; shorter layers keep their Out point). Every `compositing.*` command accepts `composition`
  (or `item`) as the target, and
  `clip`/`item` target a clip when editing in the clip's sequence. With a composition open and no
  clip selected, the commands target the open composition. Layers, effects, properties, keyframes
  and the preview are the same code as clip compositing.
- **Insert:** `composition.insert {item, sequence?, track?, time?, seconds?, duration?, sourceIn?,
  insert?}` places the composition into the target (default: active) sequence through
  `timeline.place`, as a nested sequence clip. `composition` defaults to its own item duration;
  clips can be trimmed, slipped, sped up/slowed down, frozen and retimed with the normal clip
  controls. `sourceIn` offsets into the composition's own time; the shared document is evaluated
  at the clip's mapped source time. Placement is one undo step and refuses cycles (a composition
  cannot contain itself).
- **Reuse:** placing the same composition item twice (or in several sequences) shares one
  document: editing a layer or keyframe updates every occurrence immediately; duplicating the
  composition item (`edit.duplicate`) makes an independent document. `sequence.settings` resizes
  the composition sequence and syncs the document's dimensions in the same undo step.
- **Background and tracks:** the composition sequence paints its `background` first; clips on its
  own video tracks render over that background, and the composition document's layers render over
  the result (its `Background` layer carries the base). Its audio track(s), when present, mix like
  any nested sequence's audio when placed in another timeline. Hide or remove the `Background`
  layer for a transparent overlay.
- **Removal and flattening:** `compositing.remove {item}` clears a composition's layer document
  and turns the item into a plain sequence (occurrences remain as empty nested clips); undo
  restores it. `composition.delete {item}` deletes the project item and, in the same undo step,
  every clip in every sequence that references it (undo restores both); `project.delete` has the
  same effect. Deleting one occurrence on a timeline leaves the composition item and its other
  occurrences untouched. `composition.flatten {item?, composition?, path?, format?, width?, height?, proresProfile?,
  dnxProfile?, alpha?, range?, startSeconds?/startFrame?/startTime?, endSeconds?/endFrame?/endTime?,
  durationSeconds?/durationFrame?/durationTime?, fps?, audio?, audioTracks?, wait?}` renders the
  composition (canvas background, its own tracks, document layers and audio, at the composition
  frame rate by default and the chosen range) to a video file and turns the composition item into
  a file media item in place (same item id, bin and name; undo restores the composition sequence
  and drops the media item). Existing nested clips keep their ids and effects and now play the
  rendered media; a custom range re-trims every occurrence to the rendered part: an occurrence
  overlapping the range keeps the same frames with its start, duration and source-in adjusted for
  its speed and reverse playback, a held frame inside the range keeps its clip timing with the
  hold and source offset shifted into the flattened media, and occurrences outside the range
  (including a held frame outside it) and transitions referencing them are removed, reported as
  `occurrencesTrimmed`/`occurrencesRemoved`. `format` is `prores` (default), `dnxhr` or `h264`; `width`/`height` (passed together) choose the
  output resolution, defaulting to the sequence size, and `proresProfile` (`proxy`, `lt`, `standard`,
  `hq`, `4444`, `4444xq`) or `dnxProfile` (`lb`, `sq`, `hq`, `hqx`) refine the codec. `alpha`
  defaults to on only for ProRes when the background is transparent (ProRes 4444 / 4444 XQ); DNxHR
  and H.264 are opaque, and requesting alpha with them or with a 4:2:2 ProRes profile is refused.
  `range` is `entire` (default) or `custom`; a custom range is relative to the composition
  timeline, starts at zero unless `start…` is given, and ends at the composition end unless
  `end…` or `duration…` is given (`end` and `duration` cannot both be passed; the range must fit
  the composition). The rendered media, result `duration`/`seconds` and flattened item cover the
  range only; `sourceDuration`/`sourceSeconds` and `rangeStart`/`rangeStartSeconds` report the
  original length and offset. `fps` (number or `"num/den"`) chooses the output frame rate
  (default composition rate, reported as `fps`). `audio` defaults to true; `audioTracks` lists
  1-based audio track numbers of the composition to mix (omitted = all tracks; the other tracks
  are muted only in the render snapshot), cannot be empty or combined with `audio: false`, and
  `audio: false` writes video only. `path` defaults to `<project folder>/<name> Flattened.mov`
  for ProRes/DNxHR or `.mp4` for H.264 (numbered when occupied, the system temp folder when the
  project is unsaved). A composition's own clips stay in the project bin; a linked `.ecproj`
  composition is detached from its file (`unlinked: true`; the external file is left on disk).
  Both `composition.flatten` and `compositing.flatten {clip?, path?, format?, width?, height?,
  proresProfile?, dnxProfile?, alpha?, range?, start…?, end…?, duration…?, fps?, audio?,
  audioTracks?, wait?}` run as background jobs by default: the command returns
  `{job, ..., path, poll: "jobs.list", cancel: "jobs.cancel"}` immediately, the Progress panel /
  `jobs.list` show the render progress and status, and when it finishes the media replacement is
  applied as one undo step before the next command (and on the UI frame poll). `jobs.list` then
  reports the finished job's `result` (report path/frames/seconds/bytes) and its detailed applied
  `flatten` result; cancelling stops the render, removes any partial output and leaves the project
  untouched. A render whose project changed or was replaced while it ran is discarded (file
  removed, job error `the project changed while flattening ran; nothing was applied`). `wait: true`
  runs the same render and apply synchronously and returns the final result. A clip's own
  `compositing.flatten` bakes the clip-attached document as described under Rendering: same clip
  id/track/timing and audio link, a new media item, a transparent ProRes 4444 file, opacity in
  alpha and blend mode kept; ignored clip effects/motion/masks are dropped. Flatten leaves the
  rendered file on disk.
- **Persistence and interchange:** project files (`file.save`/`saveAs`, autosave, project folders)
  keep `Sequence::composition` as an optional field and project import preserves it. FCPXML, OTIO
  and EDL have no place for EffectCraft documents: their exports carry the composition item's
  tracks (or nothing when it has no clips), not its layers; report the loss like other FilmCraft
  effects. Projects written by older builds ignore the composition field and read the item as a
  plain sequence.

## Linked EffectCraft projects (`.ecproj`)

A composition can be linked to an EffectCraft project file (JSON `.ecproj` envelope: `savedBy`,
`schema`, `activeComp`/`openComps`, project members). Opening it creates a composition item whose
document is the file's active composition, normalized to FilmCraft's internal item 1 (so all
`compositing.*` commands and the renderer work unchanged) while keeping the other comps, footage
items and render-queue entries in the document. Relative footage paths that exist beside the file
are resolved for rendering and written back in their original relative spelling.

- **Open:** **File ▸ Open EffectCraft Project…**, Project panel **New Item ▸ EffectCraft
  Project…**, dropping an `.ecproj` on the window or Project panel, or
  `composition.openEffectCraft {path, name?, bin?, comp?}`. The command validates the file's schema,
  reads its active comp (`comp` when given, else `activeComp`, the first open comp, or the first
  comp), applies its size, frame rate, duration and background, adds the composition item to the
  bin and opens it in the Compositing workspace. The source's active id, open comp ids and all its
  compositions are kept on `linked` (`activeComp`, `openComps`, `comps`). Opened projects are kept in **File ▸ Open Recent EffectCraft**
  (`composition.openRecentEffectCraft.<i>`, `composition.clearRecentEffectCraft`) newest first,
  up to ten. The status/command result carries `linked: {path, stamp, paths}`.
- **Live reload:** before commands (except project replacement/save/undo-history operations) and
  from the desktop frame loop every half second, FilmCraft compares the file's size and
  modification time with the recorded stamp. A changed, readable file reloads the composition
  before the next command or UI refresh, so edits saved in EffectCraft appear here and in
  Programme/export. A file that changed but cannot be read is left untouched and the edit fails
  with a "changed on disk" error instead of overwriting it; fix the external file and use
  **Reload**. A conflict whose file could not be reloaded opens a **EffectCraft Project Changed
  on Disk** dialog (`linkedEffectCraftConflict`) offering **Reload from File** (keep the external
  version), **Keep FilmCraft Version** (write the local composition back over the file) and
  **Decide Later**. The same choices remain in the viewer's linked banner
  (`compositing.linked.conflict`, `compositing.linked.keepLocal`, `compositing.linked.reload`).
- **Writeback:** every FilmCraft edit that changes the linked composition's document (layers,
  effects, properties, keyframes, masks, trackers, exposed controls, composition settings/name/
  background/duration, or a sequence resize that scales the composition) checks the stamp first,
  serializes the document through `Project::to_file_json_with_view` as an `.ecproj` file with
  `savedBy` set to this FilmCraft build's version, restoring the source project's item ids,
  `activeComp` and `openComps` (FilmCraft's internal item 1 is remapped back to the source active
  comp id), and atomically replaces the external file, then records its new stamp and revision. The composition is the
  source of truth in the external file; undo/redo restores FilmCraft snapshots but a linked
  composition reloads the current file on the next command.
- **Commands:** `composition.reloadLinked {item?|composition?}` reloads explicitly from the file
  (errors on unreadable/invalid content); `composition.selectLinkedComp {item?|composition?,
  comp}` switches to another composition id of the same `.ecproj` (listed in `linked.comps`);
  `composition.resolveConflict {item?|composition?, action}` resolves a conflict with `reload`
  (reload the external file) or `keepLocal` (write the FilmCraft composition back and record the
  new stamp); `composition.unlink {item?|composition?}` detaches the composition (it keeps its
  embedded document as a normal standalone composition, and future edits no longer touch the
  file). Deleting the composition item deletes only the FilmCraft item; the `.ecproj` file is
  left on disk. Duplicating a linked composition item (`edit.duplicate`) keeps its document but
  drops the link, so the copy is independent and never writes back to the source file.
  `compositing.status` reports `linked` (`null` when detached), including `activeComp`,
  `openComps` and `comps`.
- **Revision:** opening, reloading or writing back records the file's SHA-256 revision
  (`linked.revision`, shown by `compositing.status`). Render cache keys include it, so a new
  revision never reuses pixels from an older one.
- **Write lease:** every FilmCraft writeback creates an advisory sidecar `<project>.ecproj.lock`
  exclusively before checking the stamp and replacing the atomic file, then removes it only if it
  still carries its own instance token. The JSON lease (`program`, actually `protocol: 1`,
  `document`, `owner`, `instance`, `pid`, `acquiredAtMs`, `expiresAtMs`) lasts 30 seconds; a live
  lease held by another app (for example `effectcraft`) blocks the write with its owner, pid and
  remaining time, and the edit is rolled back. An expired lease left by a crashed writer is
  reclaimed after re-checking it, while a malformed or newer-protocol sidecar fails closed with an
  explicit error. `composition.leaseStatus {item?|composition?}` reports `{present, active,
  remainingMs, lease}` or an error for an invalid sidecar. Browsers skip the lease because
  exclusive file creation is unavailable there; apps must honor the same sidecar protocol for
  mutual exclusion.
- **Render on demand and cache (`composition.renderLinkedFrame`):** renders a linked composition
  at `time` (ticks or a time object), `width`/`height` (default the composition size) and
  `quality` (`proxy` default or `full`) to a PNG in the linked render cache. The cache key hashes
  the source app/document/revision/target, time, size, quality, colour space and format; files live
  under `<media cache>/Linked Renders/effectcraft/<key[..2]>/<key>.png` (or the `cacheDir` param).
  A matching entry is returned as `source: "cache"`; `refresh: true` bypasses it. Otherwise
  FilmCraft asks a registered EffectCraft link peer through the shared loopback protocol
  (`filmcraft-link`): an authenticated challenge handshake (the token never crosses the wire)
  followed by a `render` request, verifying the cache key and document revision before copying
  the PNG into FilmCraft's cache (`source: "peer"`). Without a reachable peer it falls back to the
  local CPU compositor and caches that result (`source: "local"` with the peer error; `allowLocal:
  false` returns the error instead). The Compositing preview consults the proxy cache for linked
  compositions, and the linked banner offers **Render linked frame** (`compositing.linked.render`)
  which renders the current frame and invalidates its preview texture.
- **Peer registration:** a running source app publishes a JSON registration in
  `Documents/ArtCraft/Links/effectcraft.json` (or `$FILMCRAFT_LINK_DIR/effectcraft.json`, or the
  command's `registry` path): `{protocol: 1, app: "effectcraft", name?, version, endpoint:
  "127.0.0.1:<port>", token, cacheDir?}`. The endpoint must be loopback; the owner-only file
  carries the token. The wire protocol is newline-delimited JSON: client `hello` → server
  `challenge` (app, version, capabilities, nonce) → client `auth` (HMAC proof) → server `welcome`
  (server proof) → one `LinkRequest` (`render`, `cancel`, `open`, `status`) and `LinkResponse`
  (`render`, `cancelled`, `opened`, `status`, `error`). Messages are capped at 1 MiB and rendered
  PNGs at 128 MiB, with a 33.5 megapixel limit. The protocol types, cache keys and server/client
  transport live in `filmcraft-link` (`crates/link`), ready to move to craft-libs for every app.
- **Panel:** the Compositing viewer shows a linked banner with the file name, full path, a
  composition selector when the file has several compositions (`compositing.linked.comp`),
  **Reload**, **Render linked frame** and **Unlink** controls (`compositing.linked`,
  `compositing.linked.reload`, `compositing.linked.render`, `compositing.linked.unlink`).

Limits of the link: `.ecprojx` XML files are not supported by the shared `.ecproj` format crate;
one composition is active in FilmCraft at a time (the selector switches between the file's
compositions; other comps travel along in the document, but nested comp layers referencing them
are EffectCraft items without a FilmCraft resolver); unsaved edits held in EffectCraft's memory are invisible until EffectCraft writes the
file; the write lease is advisory, so an app that ignores `<project>.ecproj.lock` can still race
FilmCraft between its stamp check and its write (the check catches changes up to the edit, and the
reload loop catches them afterwards); duplicating a linked composition item keeps its document but drops the
link, so copies are independent; the peer server is not yet
implemented by EffectCraft, so until it is, `composition.renderLinkedFrame` falls back to the
local CPU compositor, and sequence/preview export paths other than the Compositing preview cache
lookup still render locally; EffectCraft expressions/scripts, GPU renderer, render-queue execution
and media import remain unavailable as listed below.

## Nested composition and media layers

`compositing.layer.add {kind: "composition"|"media"|"item", sourceItem}` adds another project
item as a footage-backed layer:

- a **composition** item renders its sequence (background, tracks and EffectCraft document)
  through the normal `seq_canvas` path at the layer's source time, so edits to the referenced
  composition show in every layer that uses it;
- a **media** item (or subclip) renders its source picture through the normal `render_item`
  path;
- `kind: "item"` infers the kind from the project item; `sourceItem` is the FilmCraft item id
  and is reported on the layer as `sourceItem`/`kind`.

The layer is still an ordinary EffectCraft footage layer: it has the full transform, mask,
effect, keyframe and 3D property tree, and its duration defaults to the referenced item's
duration. References are stored in the document (`filmcraft:<kind>:<item id>`), so saving,
copying and project import keep them. A composition cannot contain itself directly or through
another composition: `compositing.layer.add` checks the reference graph and refuses cycles. The
host resolver also stops at `MAX_NEST_DEPTH` nested sequences. In the Layers panel the
**Add project item** selector creates these layers, and **Open source** opens the referenced
composition or media item.

## Rendering

`filmcraft-render` checks `Project::compositing` when it builds a clip's base layer
(`compositing_layer` in `crates/render/src/lib.rs`):

1. the clip's normal picture is rendered by `base_layer` at the output scale;
2. `filmcraft_compositing::render` converts it to premultiplied sRGB and hands it to the vendored
   `Renderer` as footage item 2; the composition's Frame 0 is clip-local time (`t - clip.start`);
3. the composited frame is converted back to linear premultiplied RGBA f32, replaces the clip's
   source picture, and the clip's FilmCraft opacity and blend mode apply around it.

`compositing.flatten {clip?, path?, format?, width?, height?, proresProfile?, dnxProfile?,
alpha?, range?, start…?, end…?, duration…?, fps?, audio?, audioTracks?, wait?}` bakes that
composited layer into a video file (sequence frame rate by default, or `fps`; over the clip's
timeline duration or the chosen `range` relative to the clip start; clip start is shifted to
zero for rendering so Frame 0 stays at the clip's start; default output ProRes 4444 with alpha
at sequence size; `format`, `width`/`height`, profiles, `alpha` and range parameters work as for
`composition.flatten`) and replaces the clip's source with a new file media item in the item's
bin. A custom range shifts the clip's timeline start by the range start and shortens its
duration to the range duration (reported as `linkedTrimmed`/`linkedRemoved`). Clip flatten
includes the clip's linked audio clips by default when it has linked audio (`audio` defaults to
true only then; `audio: true` or `audioTracks` without linked audio is refused, `audio: false`
stays silent): the linked audio clips on the selected active-sequence audio tracks (1-based
`audioTracks`, omitted = all linked tracks; the composition document itself has no audio
layers) are mixed in a temporary sequence with their track effects and clip gain, baked into
the flattened media, and the first selected linked audio clip becomes the single audio clip
playing that media with fresh intrinsic audio effects; other selected linked audio clips are
merged away (`linkedRemoved` counts them). A custom range trims every linked audio clip to the
flattened timeline window, keeping the original source when `audio: false` or on an unselected
track. Beyond that the clip keeps its id, track, markers, transitions, enabled state and link;
its speed, reverse, frame hold, field options, scale-to-frame and multicam selection are reset
to play the baked frames one to one (a custom output resolution sets Scale to Frame Size so the
baked picture still fills the sequence frame).
Opacity is baked into the alpha and the clip gets fresh intrinsic effects (Motion, Opacity at 100 % and Time
Remap); its old Opacity blend mode is kept on the fresh Opacity effect, while standard effects,
masks and other effect settings the composition ignored are dropped (`droppedEffects` counts
them). The clip's `Project::compositing` document is removed; one undo step restores it, the
original source item and effects, and removes the baked media item. The existing source item is
left in the project; the rendered file stays on disk. `path` defaults to
`<project folder>/<name> Flattened.mov` (unique name, system temp folder when the project is
unsaved). The command runs asynchronously by default (`wait: true` for synchronous use) with a
job, progress and cancellation as described under Removal and flattening.

A standalone composition sequence renders through the same `seq_canvas` path as any sequence:
the canvas starts with its background, its own video tracks (if any) composite over it, and the
composition document renders at the sequence time over that base (its Frame 0 is sequence time).
When nested into another sequence it is evaluated at the clip's mapped source time, so trim and
speed retime it; its audio tracks mix through the normal nested-sequence audio path. Previews in
the Compositing panel use `compositing::preview_composition_rgba8` (`render_sequence_rgba8`), so
panel preview, Program monitor and export share one renderer. When a document contains nested
composition or media layers, `filmcraft-render`'s `NestedResolver` (`ExternalSource`) supplies
their frames to the vendored renderer for the clip preview, the standalone composition path, the
Program monitor and export alike.

Compositing clips and composition sequences make the frame a CPU frame for the GPU planner
(`plan::layered_at`), so the Program monitor and exports agree. A malformed document or a
dimension mismatch logs a warning; a clip falls back to its plain picture and a composition
sequence shows its background/tracks without the layers.

## Commands

For agents, the CLI, MCP and the panel (`compositing.*`; every command accepts `clip` or uses the
Timeline selection, or `composition`/`item` to target a standalone composition):

| Command | Purpose |
|---|---|
| `compositing.status` | `{clip?|composition?}` — whether the target has a document, size, duration/background (composition), layers and effects |
| `compositing.ensure` / `compositing.remove` | attach a default document (Source layer only) / detach it |
| `compositing.layer.add` | `kind`: `solid`, `adjustment`, `text`, `shape`, `camera`, `light`, `null`, `composition`, `media` or `item` (with `sourceItem` for project items); optional `name`, `color`, `size`, `text`, `fontSize`, `lightKind` (`Point`, `Spot`, `Parallel`, `Ambient`, `Environment`) |
| `compositing.layer.remove` / `.set` / `.move` / `.duplicate` | remove, edit (`name`, `visible`, `solo`, `shy`, `locked`, `adjustment`, `blend`, `parent`, `trackMatte`, `startTime`, `inPoint`, `outPoint` in seconds, `threeD`, `lightKind`), reorder (0 = top), or duplicate a layer |
| `compositing.mask.list` / `.add` / `.set` / `.remove` | list, add (`kind`: `rectangle`, `ellipse`, `path`; `center`/`size`/`vertices`, `closed`, `inTangents`/`outTangents` per vertex, `featherPoints` `[{segment, t, radius, tension}]`, `mode`, `feather`, `expansion`, `opacity`, `inverted`), edit (vertices, tangents, feather points, mode, feather, expansion, opacity, enabled) or remove a layer mask; list entries include `pathKeys` |
| `compositing.mask.track` | track a compositing layer mask over a clip's source footage or a standalone composition's rendered frames across a local timeline range (`layer`, `uid?`|`mask?`, `direction`: `forward`/`backward`, `method`: `position`/`positionRotation`/`positionScaleRotation`, `startSeconds?`/`endSeconds?`, `startFrame?`/`endFrame?`, `frames?`, `wait?`); writes mask path keyframes in one merged undo step and runs as a progress/cancel background job by default |
| `compositing.effect.add` / `.remove` | add by effect id or display name; remove by instance `uid` |
| `compositing.effect.set` / `.reset` / `.move` | enable/disable (`enabled`), reset parameters and keys to defaults (keeping the instance `uid`), or reorder (`to`, 0 = first) an effect |
| `compositing.effect.catalog` | the effect registry (id, name, category) |
| `compositing.exposed.list` / `.add` / `.set` / `.remove` | list, expose a layer property as a simplified control, rename or remove an exposed control |
| `compositing.tracker.list` / `.add` / `.track` / `.apply` / `.stabilize` | list, create (`rotation`/`scale` options for Transform/Stabilize), track preview frames into feature-center/confidence keys, apply the solved motion to a target layer (Position/Rotation/Scale for Transform/Stabilize, or a keyed Corner Pin effect for Affine/Perspective), or add the stabilization effect |
| `compositing.properties` | flattened editable properties of a layer with paths, values, UI hints, key counts |
| `compositing.expression.presets` | the built-in expression preset catalogue (`presets`: `id`, `label`, `expression`, `colorOnly`) and the project's saved presets (`custom`: `name`, `expression`, `colorOnly`) |
| `compositing.expression.validate` | validate and evaluate expression text for a property without storing it (`layer`, `uid?`|`path?`, `expression`, `time?`/`timeTicks?`), returning `{valid, value, error, time, durationSeconds, samples}` (five samples across the composition duration) for live field feedback |
| `compositing.expressionPreset.add` / `.remove` / `.rename` / `.move` | save or update a project expression preset (`layer`, `uid?`|`path?`, `name`, `expression`, `colorOnly?`, validated in the property's context), remove one by `name`, rename (`name`, `newName`), or reorder (`name`, `to` 0-based); stored in the project's optional `expression_presets` field |
| `compositing.expressionPreset.export` / `.import` | export all or `names` presets as `{presets:[...]}` and import them into another project (`presets`, `replace?`, syntax-checked; reports `imported`/`updated`/`skipped`) |
| `compositing.key.spatial` | edit a spatial motion-path keyframe tangent (`layer`, `uid?`|`path?`, `time`, `side`: `in`/`out`/`both`, `vector` or `x`/`y`/`z` relative to the key value, `continuous?`, `auto?`) |
| `compositing.timeRemap` | enable, disable, freeze or animate a layer's Time Remap (`layer`, `enabled?`, `freeze?`, `animate?`, `seconds?`, `time?`) |
| `compositing.marker.add` / `.set` / `.remove` | add, edit (time, duration, comment, protected; reorders by time) or remove a layer marker (`layer`, `index`) or, when `layer` is omitted, a composition marker (`index`); `time?`/`timeTicks?`, `durationSeconds?`, `comment?`, `protected?`; `composition.settings` lists composition `markers` |
| `compositing.key.options` | set keyframe options `autoBezier?`, `continuous?` and `roving?` (re-times roving keys along the motion path) |
| `compositing.workArea` | read (`startSeconds`, `endSeconds`) or set the compositing document's work area (`startSeconds?`, `endSeconds?`) |
| `compositing.prop.set` | set `path` or `uid`; with `time` and `key: true` keys it; animated properties key at `time`; `expression` sets or clears (`null`/empty) a simple expression, validated against the property including recursive references and cycles |
| `compositing.key.add` / `.remove` / `.move` / `.interp` / `.ease` | add or replace, remove, retime, set interpolation (`linear`, `hold`, `bezier`, `ease`, optional `side`: `both`, `in`, `out`) or edit separate in/out Bezier easing handles (`side`, `speed`, `influence`, optional `dimension`) |
| `compositing.key.paste` | paste copied keys on a layer in one edit (`keys`: `[{path?|uid?, time, value, inInterp?, outInterp?, inEase?, outEase?}]`); used by the graph editor clipboard |
| `compositing.key.moveMany` / `.removeMany` | move selected keys in time (`moves`: `[{uid, fromTicks, toTicks}]`) or delete them (`keys`: `[{uid, timeTicks}]`) in one undo step |
| `compositing.layer.transform` | set any of `x`, `y`, `scaleX`, `scaleY`, `rotation`, `opacity` in one edit (preview handles use it) |
| `compositing.layer.box` | the layer's transform box at a time (centre, size, rotation, corners) for preview handles |
| `composition.create` | create a standalone composition item with its own timeline/document and open it |
| `composition.open` | open a composition item in its dedicated timeline |
| `composition.set` | rename, change the background or duration of a composition item |
| `composition.settings` | read or edit a composition's frame rate, duration, background, motion blur (`motionBlur`, `motionBlurSamples`, `shutterAngle`), work area, resolution and guides (`verticalGuides`, `horizontalGuides` or `guides`) |
| `composition.insert` | insert a composition item into a sequence as a trimmed/reused nested clip |
| `composition.delete` | delete a composition item and all clips that reference it (one undo step) |
| `composition.flatten` | start a background job rendering a standalone composition to ProRes, DNxHR or H.264 (`path?`, `format?`, `width?`, `height?`, `proresProfile?`, `dnxProfile?`, `alpha?`, `range?`, `startSeconds?`/`startFrame?`, `endSeconds?`/`endFrame?`, `durationSeconds?`, `fps?`, `audio?`, `audioTracks?`, `wait?`) and turning the item into media in place on completion (one undo step) |
| `compositing.flatten` | start a background job rendering a clip through its compositing document to ProRes, DNxHR or H.264 with optional linked audio (`clip?`, `path?`, `format?`, `width?`, `height?`, `proresProfile?`, `dnxProfile?`, `alpha?`, `range?`, `startSeconds?`, `endSeconds?`, `durationSeconds?`, `fps?`, `audio?`, `audioTracks?`, `wait?`) and replacing its source with a new media item in place on completion (one undo step) |
| `composition.openEffectCraft` | open an EffectCraft `.ecproj` file as a linked composition item (`path`, optional `name`, `bin`) |
| `composition.reloadLinked` | reload the linked EffectCraft project file into its composition (explicit reload; errors if unreadable) |
| `composition.selectLinkedComp` | switch the linked composition to another composition id of the same `.ecproj` (`item?|composition?`, `comp`) |
| `composition.resolveConflict` | resolve a linked project conflict: `action: "reload"` reloads the file, `action: "keepLocal"` writes the local composition back |
| `composition.unlink` | detach a linked composition from its `.ecproj` file, keeping its embedded document |
| `composition.renderLinkedFrame` | render a linked composition frame through the link cache/peer/local fallback (`item?`, `time?`, `width?`, `height?`, `quality?`, `refresh?`, `allowLocal?`, `registry?`, `cacheDir?`, `timeoutMs?`) |
| `composition.leaseStatus` | inspect the linked file's `.lock` write lease (`item?|composition?`), returning `present`, `active`, `remainingMs` and the lease record |

`profile`/`path` forms accept `transform/opacity`, `effects/ec.blur.gaussian#1/blurriness`, an
EffectCraft match path (`effects/#1/blurriness`) or a `uid` (`@57`).

## Panel and workspace

Window ▸ Workspaces ▸ **Compositing** opens a focused layer-compositing layout with separate
panels for the tasks a composition needs:

- **Project** and **Compositing Effects** tabs on the left (the effect browser lists the 308
  EffectCraft effects with category filter, search and click-to-add on the selected layer);
- the large **Compositing** viewer in the middle with a contextual tool bar (Select, Hand, Zoom,
  Text, Shape, Rotate), **Fit** / **100%** zoom, wheel zoom, Hand pan, step back/play-pause/step forward,
  checkerboard transparency, safe guides, **Draft preview** resolution and the composition
duration/background controls;
- **Compositing Controls** and **Tracker** tabs on the right. Controls holds the selected layer's
  keyframe strip, effect search, **Exposed Controls**, a **Masks** section (rectangle/ellipse
  masks, list, enabled, mode, inverted, feather, expansion, opacity, per-vertex coordinates,
  per-vertex in/out Bezier tangents and variable feather points, plus Start/End fields and
  **Track mask** / **Track backward** / **Stop tracking** for clip compositing masks) and grouped,
  collapsible property sections (Transform, Text, Contents, and one section per effect with
  Enabled, Reset, Up/Down and Remove actions); every animatable property has an **Expression**
  field plus **Example**/**Clear**/**?** buttons and an **Expose** action, and the keyframe strip
  opens the graph editor for the active animated property. **Tracker** creates
  Transform/Stabilize/Affine/Perspective/Raw motion trackers (with optional Rotation and Scale
  tracking for Transform/Stabilize), runs tracking over preview frames, applies the solved motion
  to a target layer (Position/Rotation/Scale, or a keyed Corner Pin effect for
  Affine/Perspective) and adds the stabilization effect, with its track-point properties
  editable;
  numbers use range/step fields with units, vectors use comma-separated numeric fields, booleans
  checkboxes, colours `#RRGGBB` fields and popups selectors, each animatable property has a
  **Key** button at the playhead;
- **Layers** and **Composition Timeline** (with the sequence **Timeline** as a tab) across the
  bottom. **Layers** adds solid, adjustment, text and shape layers plus camera, light, null and
  any project composition/media item, lists them top first with Visible, Solo, Lock, Up/Down,
  Duplicate, Open source and Remove controls, and edits the selected layer's
  name, 3D layer switch, light type, blend mode, track matte (kind and layer), parent,
  In/Out/Start times, Stretch % and Shy. Layers also adds camera, light and null layers. The
  **Composition Timeline** shows the composition duration ruler (click or drag to scrub the
  playhead), one bar per layer with Visible/Solo/Lock/Shy switches, draggable bars (move, trim
  in, trim out), an approximate time zoom with Zoom in/Zoom out/Fit and a horizontal pan bar,
  a layer/property search field, **Hide shy layers**, Previous key/Next key navigation, and
  keyframe lanes for the selected layer; adding or duplicating a layer selects it, brings the
  Composition Timeline forward and scrolls its new bar into view; clicking a layer in the Layers
  panel also reveals its bar there; clicking a keyframe selects it and the interpolation strip
  offers Linear, Hold and Easy Ease with a curve preview, plus separate In/Out speed and
  influence fields (and a dimension selector for vector properties);
- **Info**, **Markers** and **History** are available as secondary tabs beside Project and
  Compositing Effects; Info adds the composition pointer coordinates, sampled colour, dimensions
  and duration;
- the selected layer's box in the viewer has handles to drag (move), resize from the
  bottom-right handle (scale) and rotate from the top handle, with an X/Y/W×H HUD; edits commit on
  release as one `compositing.layer.transform`. The Text and Shape tools click in the preview to
  create a layer at that point; the Hand and Zoom tools move and scale the view.

The Program monitor, Tools rail, Audio Meters and general Effects panel stay out of this
workspace; switch to another workspace for editing or audio. The viewer offers **Enable Layer
Compositing** / **Remove compositing** for clip targets; a standalone composition item keeps its
own document and shows **Composition duration**, **Composition background** and **Flatten to
Media** (`compositing.flatten`) controls; a clip with a document shows **Flatten to Media** and
**Remove compositing** on the viewer. Flatten options in the viewer choose **Format**
(`compositing.flatten.format`: ProRes / DNxHR / H.264), **Profile** (ProRes flavors,
`compositing.flatten.profile`), **Width**/**Height** (`compositing.flatten.width|height`, empty =
sequence size) and **Alpha** (`compositing.flatten.alpha`: Auto / On / Off). **Start** and
**Duration** (`compositing.flatten.start|duration`, seconds; empty = whole composition/clip),
**Frame Rate** (`compositing.flatten.fps`, empty = composition/clip rate) and, for a standalone
composition, or a clip with linked audio, **Audio** (`compositing.flatten.audio`: All / No
audio / Track n) choose the rendered range, output rate and audio tracks. The
keyframe strip shows the selected layer's animated properties: markers can be clicked to move the
playhead or dragged to a new time (one `compositing.key.move` edit).

All edits go through the registered commands, so the panels and automation do the same work. The
panels and workspace are English-only for now (translations follow in craft-i18n); keyboard focus
and automation ids follow the `compositing.*` key scheme (`compositing.preview`,
`compositing.zoom.fit|full`, `compositing.tool.select|hand|zoom|text|shape|rotate`,
`compositing.view.checker|guides|draft`, `compositing.playback.back|play|forward`,
`compositing.effect.item.<id>` in the browser,
`compositing.effect.enabled|reset|up|down|remove.<uid>`,
`compositing.layer.blend|matteKind|matteLayer|parent|inPoint|outPoint|startTime`,
`compositing.view3d`, `compositing.tracker.kind|add|track|apply|stabilize|target`,
`compositing.expose.<uid>`, `compositing.exposed.name|value|remove.<id>`,
`compositing.layer.threeD|lightKind`, `compositing.layer.projectItem` (add a project
composition/media item as a layer) and `compositing.layer.open.<id>` (open the referenced item),
`compositing.mask.add.rectangle|ellipse`, `compositing.mask.mode|inverted|feather.x|feather.y`,
`compositing.mask.vertex.<i>.x|y|in.x|in.y|out.x|out.y`,
`compositing.mask.feather.add|remove.<i>` and `compositing.mask.feather.<i>.segment|t|radius|tension`,
preview tangent handle regions `compositing.mask.tangent.<i>.in|out` and feather controls
`compositing.mask.feather.<i>.point|handle`,
`compositing.tracker.rotation|scale`, `compositing.timeline.layer|bar|key.<uid>.<time>`,
`compositing.timeline.zoom.in|out|fit`, `compositing.timeline.search|hideShy`,
`compositing.timeline.key.prev|next`, `compositing.timeline.visible|solo|lock|shy.<id>`,
`compositing.layer.stretch|shy`, `compositing.key.interp.linear|hold|ease`, `compositing.key.curve`,
`compositing.key.inSpeed|inInfluence|outSpeed|outInfluence`, `compositing.key.dimension`,
`composition.settings.open`, `composition.export.open`,
`compositing.linked|linked.path|linked.reload|linked.unlink` for a linked EffectCraft project and
`compositing.keyMarker.<uid>.<time>` for strip markers).

## Provenance and limits

Vendored crates are in `crates/compositor-{geom,color,raster,keyframe,path,project,text,effects,model,track,segment,render}`
(packages `filmcraft-compositor-*`), copied from EffectCraft at the commit above with tests and
fixtures kept where they are unit tests. Their dependency keys keep the upstream names
(`effectcraft-project`, …) so the source stays close to upstream and can be compared. Small
adaptations to the craft-libs revision FilmCraft pins: `prim.rs` and `extrude.rs` use the
older `craft-mesh-ops` shape/extrude entry points. `docs/effects.md` is EffectCraft's generated
effect catalogue, adapted to FilmCraft's docs folder.

Current limits (stated rather than hidden):

- **CPU only** here: the EffectCraft GPU kernels, the full expression/scripting runtime
  (`effectcraft-expr`), media import (`effectcraft-media`), Lottie/AEP interchange and its UI are
  not vendored. A small FilmCraft expression host evaluates arithmetic expressions on numeric
  layer properties (see below); the rest of EffectCraft's expression language is not available.
- Nested composition and media layers are resolved by the host as picture frames at the layer's
  source time; they are not EffectCraft `LayerSource::Comp`/imported-footage layers, so per-layer
  effects on the referenced FilmCraft item itself do not apply (put them on the nested layer or
  inside the referenced composition), and nested layers do not expose per-instance overrides.
- Splits in dedicated commands outside Add Edit/Razor (multicam, scene detection, split video
  options) do not copy the document to the newly created piece yet.
- FilmCraft's own clip effects/motion do not stack around the composition's output (opacity and
  blend do); put the effects inside the composition. A nested composition clip's FilmCraft
  trim/speed/motion/opacity do apply around the composition's output.
- `composition.flatten` and `compositing.flatten` bake to ProRes, DNxHR or H.264 in background
  jobs (progress and cancellation through `jobs.list`/`jobs.cancel`; custom width/height scales
  with the default Fit scaling, and a custom resolution sets Scale to Frame Size on affected
  clips/occurrences); cancelling or editing the project while a render runs discards that render,
  and `compositing.flatten` resets clip timing flags to 1:1 playback of the baked frames and drops
  clip effects/motion/masks that the composition did not apply.
- EffectCraft's vendored reimport/Lottie layers remain unavailable (see above); a composition's
  own timeline tracks hold FilmCraft clips and audio, while its visual layers live in the
  EffectCraft document.
- Linked `.ecproj` files: no `.ecprojx` XML; only the active comp is editable here; external
  in-memory edits are not seen until saved; stamp checks catch changes between reloads and the
  `.ecproj.lock` lease is advisory (an app that ignores it can still write simultaneously);
  duplicating a linked composition keeps the document but drops the link.
- Mask paths can be created as rectangle, ellipse or polygon (Pen + Finish mask) and their vertices
  edited on the preview or in Controls; per-vertex Bezier tangents are edited by dragging the
  selected mask's In/Out handles on the preview (Alt/Option-drag a corner vertex pulls symmetric
  handles; the handle regions `compositing.mask.tangent.<i>.in|out` expose them, and with the
  preview focused the arrow keys nudge the selected handle by 1 canvas pixel, Shift for 10),
  or numerically in Controls with the keyboard-accessible In/Out X/Y fields. Variable feather
  points draw their path point and radius handle on the preview: dragging the radius handle sets
  the signed feather radius along the path normal, dragging the path point slides the feather
  point along the path, and with the preview focused the arrow keys grow (Right/Up) or shrink
  (Left/Down) the selected feather radius by 1 pixel (Shift for 10); the same values remain
  editable in Controls.
- The keyframe interpolation strip sets Linear, Hold or Easy Ease on the selected key with a
  curve preview and edits separate in/out influence and speed values per dimension. The
  **Graph editor** (`compositing.graph`) plots the active animated property's value curve with
  draggable Bezier In/Out handles (`compositing.graph.handle.in|out.<uid>.<time>`), Shift/Cmd
  clicks select several keys (`compositing.graph.key.<uid>.<time>` and the keyframe strips),
  dragging empty graph space with a rectangle marquee selects the enclosed keys, dragging a
  selected key moves all selected keys together in time (`compositing.key.moveMany`, one undo
  step), **Delete keys** / Delete / Backspace removes all selected keys together
  (`compositing.key.removeMany`, one undo step), and **Copy keys**/**Paste keys**
  (`compositing.key.copy|paste`, and Cmd/Ctrl+C/V when the graph has focus) paste copied keys at
  the playhead on matching property paths in one undo step (`compositing.key.paste`). Spatial
  motion-path properties also show a motion-path canvas (`compositing.graph.path`) with draggable
  In/Out tangent handles (`compositing.graph.spatial.in|out.<uid>.<time>`,
  `compositing.key.spatial`; Alt breaks a continuous tangent). The strip above the graph enables,
  animates, freezes or disables **Time Remap** (`compositing.timeRemap.enable|animate|freeze|disable`,
  `compositing.timeRemap`), adds/removes a layer marker at the playhead and shows draggable layer
  markers (`compositing.graph.marker.<n>`, `compositing.marker.add|set|remove`); **Work area
  start**/**Work area end** set the document's work area at the playhead and its edge handles
  (`compositing.graph.workArea.start|end`) drag it (`compositing.workArea`); composition markers
  are drawn separately at the top (`compositing.graph.compMarker.<n>`, **Add comp marker**/
  **Remove comp marker**). The composition timeline's keyframe interpolation header exposes
  keyboard-accessible **Auto Bezier**, **Continuous** and **Roving** checkboxes
  (`compositing.key.options`) and, for spatial keys, numeric In/Out tangent X/Y fields
  (`compositing.key.spatialInX|Y`, `compositing.key.spatialOutX|Y`) in addition to keyboard
  easing value fields. Timeline zoom/pan uses Zoom buttons and a scrollbar rather than
  pinch/wheel gestures, and the timeline does not yet have the full native keyboard shortcut set.
- **Export composition…** opens FilmCraft's Export workspace and render queue for the active
  composition sequence; EffectCraft's own `render_queue` output-module settings are not wired.
- Tracking writes feature-center/confidence keys for the selected tracker and applies the
  solved motion to a target layer: Position plus Rotation/Scale for Transform/Stabilize with
  two or more tracked points (or the inverse motion for Stabilize), and a keyed Corner Pin
  effect for Affine/Perspective trackers. **Add stabilization effect** adds the vendored
  `ec.distort.warpstabilizer` effect whose parameters are edited in Controls. Roto contour mask
  tracking is available on a clip's compositing document or a standalone composition:
  `compositing.mask.track {clip?|composition?|item?, layer, uid?|mask?, direction?, method?,
  startSeconds?/endSeconds?/startFrame?/endFrame?, frames?, wait?}` follows clip footage or the
  composition's rendered frames across the local timeline range and writes the solved mask paths
  as mask path keyframes (`pathKeys` in `compositing.mask.list`), one merged undo step; the
  Masks section of Controls has Start/End fields, a **Track method** picker, **Track mask**,
  **Track backward** and **Stop tracking** (`compositing.mask.track.start|end|method`,
  `compositing.mask.track.backward`, `compositing.mask.track.stop`). A clip needs media; a
  standalone composition renders its layers at each frame and works when the picture under the
  mask has detail to track.
- Exposed controls are stored in the composition's `essential` model and shown in the Controls
  panel; per-instance overrides on nested composition layers remain unavailable because those
  layers are host-resolved footage layers.
- Numeric layer properties accept expressions (`compositing.expr.<uid>` field in each property
  with autocomplete, a **Preset** picker, **Example**, **Clear** and **?** help buttons, or
  `compositing.prop.set {expression}`): `value` (the keyframed/base value, scalar or vector),
  `time` (comp seconds), `layerTime`, `compWidth`, `compHeight`, `compDuration`, `frameRate`,
  `pi`, `e`, quoted strings and `layer("Layer","path")`/`exposed("Control")` references (read
  from the referenced layer's property or exposed control at the same time; `thisLayer` names
  the current layer). A referenced property's own expression is evaluated recursively, with
  cycle detection (self, mutual or through exposed controls) and a 32-level depth limit;
  invalid recursive references and cycles are refused when setting. Arithmetic is
  `+ - * / % ^` with parentheses and unary signs, indices such as `value[0]`, and functions
  `abs`, `sin`, `cos`, `tan`, `sqrt`, `floor`, `ceil`, `round`, `sign`, `exp`, `ln`, `min`, `max`,
  `pow`, `atan2`, `clamp`, `lerp`/`mix`, `vec`/`vec2`/`vec3`/`vec4`/`point`, `length`, `dot`,
  `distance`, `normalize`, `rgb`, `rgba` and `hsv` (rgb fills a four-channel color with alpha 1).
  The expression field completes variables and constants, functions (inserting `(`), layer
  names and property paths inside `layer("…","…")`, and exposed control names inside
  `exposed("…")`; Tab or Enter accepts the highlighted suggestion. While the field is focused,
  `compositing.expression.validate` checks the draft and shows a live error or evaluated
  **Preview** (`compositing.expr.<uid>.status`) with the scalar range across the clip/composition
  duration and a hex value for colors. Built-in presets
  (`compositing.expression.presets`) are **Oscillate** (`value + sin(time * 2) * 10`),
  **Fade In** (`value * clamp(time, 0, 1)`), **Fade Out**
  (`value * clamp(compDuration - time, 0, 1)`), **Pulse** (`value * (0.5 + 0.5 * sin(time * 6))`),
  **Time ramp** (`value + time * 10`) and, on color properties, **Hue cycle**
  (`hsv(time * 60, 1, 1)`). The **Preset name** field with **Save preset**/**Remove preset**/
  **Rename preset**/**Preset up**/**Preset down**/**Copy preset**/**Paste presets**
  (`compositing.expr.<uid>.preset.name|save|remove|rename|up|down|copy|paste`,
  `compositing.expressionPreset.add|remove|rename|move|import`; `compositing.expressionPreset.export`
  for automation) keeps user presets in the project (`expression_presets`, an optional field
  ignored by older builds), lets them be reordered/renamed and copied between projects through
  the preset clipboard, and adds them to the picker. Expressions are validated on set in the property's project context
  (syntax, unknown names, missing layers/controls, recursive references, result dimension and
  finiteness) and rendered through the host; empty or `null` clears one. Strings as results,
  footage, loops, random values and the rest of the EffectCraft expression language are not
  implemented.
