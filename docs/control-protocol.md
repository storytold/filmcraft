# Control protocol & MCP

## Desktop control channel
`filmcraft --control 9886` (or `FILMCRAFT_CONTROL_PORT`) listens on `127.0.0.1:<port>` (loopback only).
The listener requires a 64-character hexadecimal token supplied through `FILMCRAFT_CONTROL_TOKEN`
or an existing token file. Generate a fresh token for each desktop session, then
start the desktop and bridge from that environment:

```sh
export FILMCRAFT_CONTROL_TOKEN="$(python3 -c 'import secrets; print(secrets.token_hex(32))')"
filmcraft --control 9886 &
filmcraft-cli mcp --bridge 127.0.0.1:9886
```

The CLI / MCP bridge reads this variable automatically. The desktop also accepts an existing token
file named by `FILMCRAFT_CONTROL_TOKEN_FILE`. Keep the token private. Without a valid supplied token
or file the listener stays closed and no token is generated. Each connection authenticates once with
an `auth` request or the challenge pair before sending ordinary requests. This replaces the
protocol of earlier releases, where the first ordinary request carried a top-level `"token"`: such
a request is now answered `authentication required` and the connection is closed, so an older
client must send the `auth` request first (the bundled CLI / MCP bridge does). Loopback alone does not restrict clients to the
desktop owner's OS account.

Port 9886 is the documented example; the other Craft apps use their own (PhotoCraft 7878,
GridCraft 7979, WordCraft 7981, EffectCraft 9877). Pick a port nothing else listens on: Blender's
MCP add-ons default to 9876, a frequent neighbour of a video editor. If the port can't be bound
(already in use) or the token is missing, the app still starts but says so on stderr, in the log
file and in the status bar, and the app's own `ui.inspect` state (read in-process, by the UI and
test harnesses) reports it under `control` (`{port, listening, error}`). A listener that failed to
start serves no requests, so the CLI / MCP bridge cannot read that state from it. A bridge that reaches a server which is not FilmCraft reports
"not a FilmCraft control server: something else is listening on this port".

An unauthenticated peer is closed at the authentication deadline. A request that waits past its
reply deadline is not run. Socket I/O also has a timeout; reconnect after a closed connection.

One JSON request per line → one JSON reply per line. The app opts out of macOS App Nap
(`apps/filmcraft/src/app_nap.rs`): a hidden window would otherwise drop the whole process to
background priority, and on a busy machine it would stop answering.

The first frame must authenticate; a refused first frame closes the connection. After authentication,
invalid JSON receives an error with a null id and the connection continues. A repeated `auth` receives
an "already authenticated" error. Request lines are limited to 1 MiB; overlong lines are refused.
At most 16 connections are served at once; further ones get an error and are closed. Transport:
`craft_automation::server`.

```json
{"id": 1, "method": "auth", "params": {"token": "<FILMCRAFT_CONTROL_TOKEN>"}}
{"id": 1, "ok": true, "result": {"authenticated": true}}
{"id": 2, "method": "engine.execute", "params": {"command": "sequence.addEdit", "params": {"seconds": 3}}}
{"id": 2, "ok": true, "result": {"cuts": 2}}
```

Methods (handlers in `crates/ui-egui/src/control.rs`):

| Method | Params | |
|---|---|---|
| `engine.execute` / `ui.menu.invoke` | `{command, params}` | any engine or UI command id |
| `engine.commands` / `ui.menu.list` | – | command registry / menu tree |
| `ui.inspect` | – | UI state (tool, workspace, dock, timeline view, playback, fps…); `frameNumber` and `passNumber` count the UI frames and passes drawn so far, so a client can tell whether the window has drawn since an action; `control` reports the control listener `{port, listening, error}` (`null` when neither `--control` nor a non-empty `FILMCRAFT_CONTROL_PORT` was given) |
| `ui.docking` | – | the panel layout (craft-ui `Layout`), the focused and maximized panel, and `hitRects`: each docking gesture source drawn last frame (`{hit, rect}`) |
| `ui.elements` | `{prefix?}` | every on-screen interactive element: id, `widgetId` (its widget ID as `ui.focus` and `ui.click` take it), label, value, rect (`status.text` carries the status bar's whole message or hint, even when the bar shows it shortened); `window` (the `n` of `panel.float.<n>`) marks an element drawn in a floating panel's own OS window, whose rect is in that window's coordinates |
| `ui.set` | `{tool, workspace, mode, theme, focused, playbackRes, cpuPreview, timeline:{pps,scroll,fit}, program:{…}, source:{…}, panels:{scopes, timecode, reference, events, progress}, mediaBrowser:{…}, export:{…}, keyframeSelection:[…], projectTranscriptQuery}` | `cpuPreview` (`adaptive`, `performance` or `accuracy`; a label or case also works) sets the Program monitor's CPU Preview mode, like `playbackRes` sets its playback resolution; `projectTranscriptQuery` sets the Text ▸ Search query (read back as `ui.inspect` → `ui.project_transcript_query`); `keyframeSelection` replaces the Effect Controls keyframe selection (`[{clip, effect, param, mask?, time}]`, `time` in media ticks; read back as `ui.inspect` → `ui.keyframe_selection`; a click on a lane keyframe selects just that one). `program` and `source` merge monitor view state (see [monitors.md](monitors.md)); `panels` merges into the panel settings (`ui.inspect` → `ui.panels`): Video Scopes `{shown: ["vectorscopeYuv"\|"vectorscopeHls"\|"histogram"\|"parade"\|"waveform"], waveformType, paradeType, colorSpace, brightness, scale, clamp, targets}`, Timecode `{rows: [{source, mode, display?}], showName}` (`display` is optional and is the Sequence Display when absent), Reference Monitor `{ganged, time, display: "composite"\|"scopes", scopes}`, Events `{level, selected}`, Progress `{showFinished}`. `export` merges Export mode state including `preset`, `settings`, `fileName`, `location`, `range`, `customStart`, `customEnd`, `openSections`, `quickOpen`, `quickPath` and `quickPreset`; setting `location` or `quickPath` makes that folder explicit, so it no longer follows later `prefs.set` changes of `general.defaultOutputFolder`. `mediaBrowser` accepts `treeWidth`, `expanded`, and `hover`. Direct UI state keys are `showHeader`, `showStatusBar`, `showMenuBar`, `status`, `graphicsNotice`, and `failedLink`. `gfxEdit` edits graphics. `transcriptExport` merges the choices Transcript Export Settings offers next: `{format: "txt"\|"docx"\|"hwpx", timecodes, speakers}`. Capture holds include `meters`, `voiceover`, `ttsHold`, `colorPanel`, `projectName`, `prefsSetError`, `aboutCredits`, `audio`, `recoveryCandidates`, `updater`, `playback`, `sourceWaveform`, and `renderBar`. `log: {level, source, message, count?}` pushes an event 1–100000 times; `holdPerf: {fps, queued} \| null` holds performance values; `speechAvailable: bool \| null` overrides the speech check for `transcript.generate` enablement shared by the menu, control channel and Text panel. |
| `ui.dialog.set` | `{dialog, field, value}` | Set a dialog field; `presetManager` accepts `query`, `favoritesOnly`, `selected`, and `saveName`. |
| `ui.debug.job` | `{id, label?, status?, done?, total?, error?, etaSeconds?, kind?, queueItem?}` or `{id, clear: true}` | Holds a stand-in job. `kind` is `export`, `quickExport`, `queue`, `preview`, `audioPreview`, or `other` (default); unknown names return an error listing them. `queueItem` places the named queue item in Encoding; clearing returns its items to Ready. |
| `ui.fileDrag` | `{paths, at?, phase: hover\|drop\|cancel}` | Adapts file drag phases to held hover and release. |
| `ui.drop` / `ui.release` | `{paths, hover_only?, x?, y?, control?, coordinates?}` / `{button?, key?}` | `hover_only` holds the hover; a release without a button or key also releases files. |
| `ui.pick` | `{files: [path, ...]}`, `{folder: path}`, `{save: path}`, or `{cancel: true}` | Answers the next host file picker; returns `{"answered": "next"}`. |
| `ui.panel.show` / `ui.panel.close` | `{panel}` | |
| `ui.click` / `ui.move` | `{id}`, `{id, fx, fy}` or `{x,y}`, `button`, `count`, `hold`, `modifiers` | synthetic pointer input. `ui.move {id}` rests the pointer on the centre of the element's rect, `{id, fx, fy}` on that fraction of it (each 0–1, 0.5 by default). `ui.click {id}` (left or right button, nothing else) runs the element's own action; with `count` above 1, `hold`, modifiers, the middle button, `fx` or `fy` it is a pointer press at the element's place, centre by default, as a user's. `id` is the element's key from `ui.elements` or a widget id from `ui.inspect`; `label` names it by its accessible name instead. Click `count` is an integer 0–10 (default 1); `ui.move` takes none |
| `ui.drag` | `{from, to, steps, hold, modifiers}` | press–move–release; `steps` is an integer 0–1024 (default 12; 0 or 1 uses 2 steps); `hold: true` leaves the press down at `to` (mid-drag), for `ui.release` to end |
| `ui.scroll` | `{id|x,y, dx, dy, modifiers}` | wheel / trackpad |
| `ui.key` / `ui.type` | `{key}` (`Cmd+K`, `Space`…; off macOS `Ctrl+K` is the same key) / `{text}` | keyboard input through craft-automation |
| `ui.timeline.hit` / `ui.timeline.locate` | `{x,y,modifiers?}` / `{clip, edge?}` | timeline hit-testing. `hit` reports a clip's `edge` (`In`/`Out`) within 7 px of it (a third of a narrow clip); just left of a cut that is the left clip's Out, from the cut rightwards the right clip's In. `kind` is the trim a press of the current tool with `modifiers` starts there (`trim`, `ripple`, `roll`, `rateStretch`, `remix`), `volume` on an audio clip's Volume line (Selection and Pen tools), or null. On a transition's span it reports `transition` with its `track`, its `transition` id and the `edge` (`In`/`Out`) whose end zone a press resizes, null in the middle. On the ruler it reports `ruler`, or `workArea` with the bar's `edge` on the work area bar |
| `ui.playback` | `{action: play|stop|toggle, speed?}` | |
| `ui.screenshot` | `{path?, panel?}` | PNG of the window or one panel; fails after 10 s when no frame is presented (window hidden, display asleep) |
| `ui.resize`, `app.quit` | `{width,height}` / `{}` | resize or close the native window; `ui.resize` answers `{width,height}` once the window has presented a frame at that size, so the next request reads the new layout, and an error when the window has not reached it within 3 s; `app.quit` quits without the save prompt (unsaved changes stay in the recovery journal), while the command `app.quit` asks first |
| `ui.focus` | `{}` / `{id}` | empty parameters activate the native window; a widget ID requests egui focus without OS activation |
| `perf.stats` | – | performance counters (also the command `perf.stats`, so `engine.execute` and MCP `command_run` reach it; headless sessions return the engine part). `decode`: GOP-cache requests / hits / `cacheHitRate`, decoder seeks, samples decoded and skipped while catching up, `draftFrames` (decoded in draft mode), `h264Threads` (frame-threading workers per H.264 decoder), `liveDecoders` (sources holding a decoder now), `cacheMB` / `cacheBudgetMB` (decoded frames all sources hold, and the shared budget), `planePoolMB` / `planesReused` (idle buffers of the frame pool, the planes of evicted frames and the compositor's float images, which a standalone export frees when it ends; and buffers taken from it instead of allocated), decoder ms (total and per sample), `framesDecoded`, `hardware` (Settings ▸ Playback ▸ Hardware decoding: `enabled`, pictures from hardware decoders `frames` vs `softwareFrames`, `sessions`, `declined` streams, mid-stream `fallbacks`, and why: `reasons`, one entry per distinct cause with `backend`, `codec`, `width`, `height`, `reason` (the decoder's own text), `midStream` and `count`, first seen first, 64 causes at most, with the events past that in `reasonsOmitted`); `playback`: playing, shown / dropped frames and `dropRate` of the current or last play, resolution, `cpuPreview` (the Program monitor's CPU Preview mode), `shownScale` and `shownDraft` (the scale and draft flag of the picture the Program monitor drew last), `draftDecode` (Settings ▸ Playback ▸ Draft decoding), `audio` (desktop: sound is mixed 200 ms ahead of the device; device `callbacks`, `underruns` and `missingFrames` played as silence because the mixer fell behind, `minLeadMs` the least sound left buffered); `frames`: frame-worker jobs, cancelled (while running), `replaced` (dropped while waiting for a newer frame in their view), `requestHitRate`, `decodeMs` / `renderMs` (mean, p50, p95 of the last 256 jobs), queue, render-cost estimate, cache use; `monitor`: the `frame` and `revision` of the picture the Program monitor shows against `playheadFrame` and `projectRevision` (how far a drag or a scrub is ahead of the picture); `ui`: fps and frame ms; `process`: CPU seconds; `gpu`: `planeUploads` (planes uploaded), `reusedUploads` (uploads served by a texture already resident), `readbacks` and `readbackBytes` (GPU-to-CPU reads), alongside the upload, resident NV12 layer and transition counters; `media`, `jobs`. Counters are cumulative: diff two readings to measure an interval ([performance.md](performance.md)) |

For `ui.click` and `ui.drag`, omitted or null counts/steps use the defaults. Out-of-range or
non-integer values return `{"ok": false, "error": "…"}` before queuing any pointer input.
These limits also apply to the MCP bridge's `ui_click`, `ui_drag` and `ui_control` tools.

**Screen capture.** The Capture workspace (`window.workspace.capture`) records a display, region or
the synthetic test pattern, with optional audio, camera, cursor effects, segments and encoding, and
opens a sequence with it: `capture.sources`, `capture.settings` (`source`, `width`, `height`, `fps`,
`quality`, `autoSequence`, `region`, `microphone`, `systemAudio`, `micGain`, `systemGain`,
`countdownSeconds`, `countdownSound`, `targetSequence`, `targetTrack`, `cursorVisible`, `cursorScale`, `clickHighlight`, `zoomMode`,
`zoomFactor`, `zoomDuration`, `zoomActionKeys`, `cursorSmoothing`, `cursorIdleHide`, `keystrokeCallouts`, `keystrokeStyle`, `keystrokePosition`, `keystrokeSize`, `keystrokeOpacity`, `keystrokeShortcutsOnly`, `camera`, `cameraDevice`, `cameraWidth`, `cameraHeight`, `cameraQuality`, `cameraSize`, `cameraCorner`, `cameraMatte`, `cameraMatteBackground`, `cameraMatteBlur`, `cameraMatteFeather`, `segmentSeconds`, `codec`,
`hardwareEncoding`, `gpuCompositing`, `bitrateKbps`, `assistCutSilences`, `assistSilenceSeconds`, `assistCaptions`,
`assistCaptionStyle`, `assistHighlightColor`, `assistVertical`, `assistVerticalWidth`,
`assistVerticalHeight`, `assistChapters`, `assistDenoise`, `assistDenoiseAmount`, `assistDenoiseOn`, `assistNormalize`), `capture.start` (same fields plus `dir`), `capture.pause`,
`capture.resume`, `capture.stop` (`discard`), `capture.status`. With no host screen backend
(headless sessions) `source: "synthetic"` records a generated test pattern. On macOS `capture.sources` lists displays (`screen:<id>`) and titled windows (`window:<id>`) that `source` accepts. `capture.status` reports
`phase` (`idle`/`countdown`/`recording`/`paused`), `countdown`, `frames`, elapsed wall-clock time,
`levels`, `audioTracks`, `camera`, `eventCount`, `keystrokes`, `markers`, `markerList`,
`activeScene`/`sceneReason` (including automatic active-application switches), `matteAvailable` /
`matteReason`, actual `codec`/`encoder`/`hardware`/`fallbackReason`,
the active compositor (`pipeline`: `"gpu"` or `"cpu"`, with `pipelineReason` when a host GPU path
could not start or failed during the take and the CPU fallback is used), load (`frameMs`, smoothed frame work in
milliseconds; `droppedFrames`, target slots missed behind the cadence; `overload`, whether frame
work exceeds the budget), the last take (`last`) and the recent finished takes newest first
(`recent`, at most 8). Each take reports `path`, `frames`, `width`, `height`, `fps`, `duration`
(ticks), `item`, `sequence`, `clip`, `audio`, `events` and the `settings` it was recorded with;
answers do not claim features that could not start. `capture.panel` reads or saves the Capture
panel layout (`leftWidth`, `inspectorWidth`, `leftCollapsed`, `inspectorCollapsed`; widths in
points, 0 uses the default share). `capture.shortcuts` / `.get`
save the system-wide start/pauseResume/stop/discard chords. `capture.recoveries` (`dir`) lists
interrupted takes from their recovery manifests (`partial` and `partialFrames` report an open
segment) and `capture.recover` (`manifest`, `discard`) imports their complete segments and rebuilds
the unfinished trailing segment from its journal. `capture.assist` runs the assisted edit on the active capture
sequence, cutting pauses (`sequence.detectPauses`/`sequence.removePauses` with `minSeconds`,
`keepSeconds`, `motionThreshold`, `audioThresholdDb`), cutting silences, cleaning audio
(denoise/normalize), creating captions, adding chapter markers and a vertical sequence;
`capture.vertical` (`width`, `height`) makes a vertical sequence from the active one directly.
`sequence.detectSilence` and `sequence.removeSilence` (`minSeconds`, `thresholdDb`, `keepSeconds`)
detect or ripple-delete silent spans in the active sequence's audio. `capture.scenes` reads the
capture scenes and active scene (`{"scenes":[…],"activeScene":id,"usingDefaultScene":bool}`), or
replaces them: `{"scenes":[scene],"activeScene":id}`. A scene is
`{"id","name","background":[r,g,b,a],"layers":[{"id","name","visible","locked","source","transform":{"x","y","width","height","rotation"},"opacity","crop"}]}`
(`locked` defaults to `false`);
a layer source is `{"type":"capture","source":"screen:1"}` / `"window:12"` / `"synthetic"`,
`{"type":"camera","device":"synthetic"}`, `{"type":"color","rgba":[r,g,b,a]}` or
`{"type":"text","text":"…","size":0.7,"color":[r,g,b,a],"background":[r,g,b,a]?,"align":0|1|2,"bold":false,"shadow":true,"font":"Inter"}`
(size is relative to the layer box height). An empty `scenes` list returns to the default scene
built from the capture settings; invalid scenes and unknown active scene ids are refused, and
scenes cannot be edited while recording. `capture.scene.activate` takes `scene` (id) or `delta`
(+1 next, -1 previous, wrapping) and works while recording, switching the recorded picture on the
next frame. `capture.shortcuts` also accepts `nextScene` and `previousScene`. With `autoSequence` on,
`targetSequence` and `targetTrack` append the recording to an existing timeline's chosen video
track at its end instead of creating a new sequence (the camera goes on the track above; audio
reuses or adds tracks; assisted edit is skipped). Takes also expose `capture.overlay.list {clip?}`, `capture.overlay.add {clip?, kind:"privacy"|"spotlight"}`,
`capture.overlay.set {clip?, effect, x?, y?, width?, height?, feather?, opacity?, dim?, strength?, style?, shape?}`,
`capture.overlay.remove {clip?, effect}`, `capture.take.trim {clip?, inSeconds?, outSeconds?, ripple?}`
(ripple trim of the take's aligned video, camera and audio clips in one undo step), timed tutorial
annotations `capture.annotation.list {clip?}`, `capture.annotation.add {clip?, kind:"arrow"|"box"|
"ellipse"|"text"|"step", x?, y?, width?, height?, start?, duration?, fade?, text?, color?,
thickness?, fontSize?}`, `capture.annotation.set {clip?, id, …}` and `capture.annotation.remove
{clip?, id}`, and `capture.marker {label?}` (queued while recording, returned as `markerCount` /
`markerList` and converted into sequence markers at the clip start + take time on stop/recover).
Capture presets persist in preferences: `capture.presets` lists them, `capture.preset.save {name,
id?}` saves or replaces, `capture.preset.apply {id}` applies and `capture.preset.remove {id}`
deletes; save/apply/remove are refused while recording. `capture.layouts` lists the built-in
layouts (`screen-camera-corner`, `side-by-side`, `vertical-camera`, `clean-full-screen`) and user
layouts; `capture.layout.save {name}` saves the active sequence's placement, `capture.layout.apply
{layout|id, sequence?}` places and resizes the Screen/Camera clips in one undo step and
`capture.layout.remove {id}` deletes a user layout (built-ins are kept). `capture.exportGif {clip?,
inSeconds?, outSeconds?, fps?, width?, height?, path?, wait?}` starts a GIF export job through
`file.exportMedia`; `capture.thumbnail {clip?, timeSeconds?, path?, width?, format?, setAsPoster?}`
writes a PNG/JPEG still and optionally sets the media poster frame. `capture.audio.cleanup {clip?,
denoise?, amount?, normalize?, on?, target?}` adds DeNoise and/or loudness normalization to the
take's audio clips in one undo step; `capture.audio.duckMusic {clip?}` lowers overlapping
Music/Ambience clips under the capture with `essentialSound.generateDucking`. `capture.camera.matte
{clip?, mode?, color?, blur?, feather?, shrink?}` adds/updates the `camera_background` effect using
the `<camera movie>.matte` sidecar; recording with `cameraMatte` requires a host matte backend and
refuses with its reason otherwise. `capture.scenes` scenes accept optional `triggers:[{"app":str?,
"windowTitleContains":str?}]` (at most 8, editable only while not recording) and the recorder
switches scene automatically when the active application changes and matches a trigger.
`capture.recovery.inspect {manifest}` reports each segment (`complete`, `partial`, `unreadable`,
`recoverable`, frames, duration, reason) read-only; `capture.recover {manifest, segments?:[i],
partial?:bool, discard?:bool}` recovers only the chosen segments (indices from `inspect`,
0-based), skips the partial when `partial:false`, recalculates marker/cursor/key times and still
does the import in one undo step. `capture.audio.cleanup` and the new assist steps are listed in
`capture.assist` reports (`cleanup`). A finished take's Screen clip
carries an editable `cursor_effects` effect with the recorded pointer and key events (`cursorVisible` (`cursorVisible`,
`cursorScale`, `clickHighlight`, `zoomMode` — `off`, `click`, `follow`, `action` or `manual` —, `zoom_action_keys`,
`zoomFactor`, `zoomDuration`, `cursor_smoothing`, `cursor_idle_hide`, `keystroke_callouts`, `keystroke_duration` as effect parameters),
so `effects.setParam` changes the cursor, click highlight, zoom and keystroke callouts without re-encoding the movie.
The cursor track is edited with `capture.cursor.track {clip?}` (events, keys, manual zooms and
parameters), `capture.cursor.remove {clip?, at?|from?, to?, kinds?}` (kinds: `move`, `down`, `up`,
`drag`, `key`, `zoom`), `capture.cursor.move {clip?, kind, from, to}`, `capture.cursor.smooth
{clip?, amount}`, `capture.cursor.idleHide {clip?, seconds}`, `capture.cursor.zoom.add {clip?, at,
x?, y?, factor?, duration?}` and `capture.cursor.zoom.remove {clip?, at}`; `clip` defaults to the
Timeline selection, then the last capture clip, and times are clip-local seconds.
See [capture.md](capture.md).

**Layer compositing.** Each timeline clip can carry a layer composition (`compositing.*`, see
[compositing.md](compositing.md)): `compositing.status {clip?}`, `compositing.ensure` /
`.remove`, `compositing.layer.add {kind, name?, color?, size?, text?, fontSize?}` / `.remove` /
`.set` (name, visible, solo, shy, locked, adjustment, threeD, lightKind, blend, parent,
trackMatte, startTime, inPoint, outPoint, stretch) / `.move` / `.duplicate`, `compositing.layer.add` also
accepts `camera`, `light` (`lightKind`), `null`, `composition`, `media` and `item` (with
`sourceItem` naming another FilmCraft item; cycles between compositions are refused),
`compositing.mask.list` / `.add` / `.set` /
`.remove` (rectangle, ellipse, path masks; vertices, closed, `inTangents`/`outTangents`,
`featherPoints` `[{segment, t, radius, tension}]`, mode, feather, expansion, opacity; list
includes `pathKeys`), `compositing.mask.track` (track a compositing layer mask over a clip's
source footage or a standalone composition's rendered frames across a local timeline range
`startSeconds`/`endSeconds` or playhead direction/frames with `method`
`position`/`positionRotation`/`positionScaleRotation`, writing mask path keyframes; background
job with `wait` and progress/cancel),
`compositing.exposed.list` / `.add` / `.set` / `.remove` (exposed property controls),
`compositing.tracker.list` / `.add` (`rotation`/`scale` options) / `.track` / `.apply`
(applies Position/Rotation/Scale or a keyed Corner Pin effect for Affine/Perspective) /
`.stabilize`,
`compositing.properties` / `.prop.set` (tracker keyframes live in the same property tree),
`compositing.effect.add {effect}` / `.remove {uid}` / `.set {uid, enabled}` /
`.reset {uid}` / `.move {uid, to}` / `.catalog`,
`compositing.properties {layer}` (properties carry `group`, `effectUid`, `spatial`, and keyframe
interpolation, ease and spatial tangent fields), `compositing.expression.presets` (built-in
`presets`: `id`, `label`, `expression`, `colorOnly`; project-saved `custom`: `name`,
`expression`, `colorOnly`), `compositing.expression.validate {layer, uid?|path?, expression,
time?}` (`{valid, value, error, samples}` without storing), `compositing.expressionPreset.add {layer,
uid?|path?, name, expression, colorOnly?}` / `.remove {name}` / `.rename {name, newName}` /
`.move {name, to}` / `.import {presets, replace?}` and `.export {names?}` (project presets stored
in the optional project field `expression_presets`, transferable between projects),
`compositing.prop.set {layer, path?|uid?, value?, time?, key?, expression?}` (`expression`
sets/clears a validated expression on numeric properties: `value`, `time`, `layerTime`,
`compWidth`, `compHeight`, `compDuration`, `frameRate`, `pi`, `e`, strings, `layer("Layer","path")`,
`exposed("Control")`, `+ - * / % ^`, `value[i]`, and functions `abs sin cos tan sqrt floor ceil
round sign exp ln min max pow atan2 clamp lerp mix vec vec2 vec3 vec4 point length dot distance
normalize rgb rgba hsv`; referenced layer/exposed properties evaluate their own expressions
recursively and cycles or chains deeper than 32 levels are refused), `compositing.key.paste {layer, keys:[{path?|uid?, time, value,
inInterp?, outInterp?, inEase?, outEase?}]}`, `compositing.key.moveMany {layer,
moves:[{uid, fromTicks, toTicks}]}` and `compositing.key.removeMany {layer, keys:[{uid,
timeTicks}]}` (batch edits in one undo step),
`compositing.key.add` / `.remove` / `.move` / `.interp` (linear, hold, bezier, ease; `side` both/in/out) / `.ease` (`side`, `speed`, `influence`, optional `dimension`) / `.spatial` (`side`, `vector` or `x`/`y`/`z`, `continuous`, `auto`) / `.options` (`autoBezier`, `continuous`, `roving`), `compositing.timeRemap {layer, enabled?, freeze?, animate?, seconds?, time?}`, `compositing.marker.add` / `.set` / `.remove` (layer markers with `layer`, or composition markers when `layer` is omitted; `time`/`timeTicks`, duration, comment, protected; sorted by time), `compositing.workArea {startSeconds?, endSeconds?}` (read when both omitted),
`compositing.layer.transform {x?, y?, scaleX?,
scaleY?, rotation?, opacity?}` and `compositing.layer.box {time?}`. `clip` defaults to the
Timeline selection; times are clip-local seconds. `composition` (or `item`) targets a standalone
composition item instead; with a composition active and no clip selected they default to it.
`composition.settings {item?, name?, background?, durationSeconds?, fps?, motionBlur?,
motionBlurSamples?, shutterAngle?, workAreaStartSeconds?, workAreaEndSeconds?, resolution?,
verticalGuides?, horizontalGuides?, guides?}` reads/edits composition settings in one undo step.
`composition.create {name?, width?, height?, durationSeconds?, fps?, background?, audio?}` creates
a reusable composition sequence with its own EffectCraft document, background, duration, optional
audio track and dedicated timeline and opens it; `composition.open {item}` opens it; `composition.set {item, name?, background?, durationSeconds?}`
edits its name, background or duration in one undo step;
`composition.insert {item, sequence?, track?, time?, seconds?, duration?, sourceIn?, insert?}`
places it into a sequence as a nested clip (sharing one document across occurrences, trim/speed
with normal clip controls); `composition.delete {item}` removes the item and every clip that
references it in one undo step. `composition.flatten {item?, composition?, path?, format?, width?,
height?, proresProfile?, dnxProfile?, alpha?, wait?}` renders a standalone composition
(background, own tracks, layers and audio) to ProRes QuickTime (default; ProRes 4444 with straight
alpha when the background is transparent, otherwise 422 HQ), DNxHR QuickTime or H.264 MP4 and turns
the composition item into a file media item in place, keeping its id, bin, name and every
occurrence's clip id, trim and effects; `format` is `prores`/`dnxhr`/`h264`, `width`/`height`
(passed together) choose the output size (default sequence size), `proresProfile` is
`proxy|lt|standard|hq|4444|4444xq`, `dnxProfile` is `lb|sq|hq|hqx`, and `alpha` is accepted only
for ProRes 4444/4444xq (DNxHR and H.264 are opaque). `range` is `entire` (default) or `custom`
with times relative to the composition (`startSeconds`/`endSeconds`/`durationSeconds` and frame/
tick/timecode variants; `end` and `duration` are exclusive); the media and item cover that range
and occurrences are trimmed to its overlap (`occurrencesTrimmed`/`occurrencesRemoved`), keeping
each occurrence's speed, reverse playback and frame hold mapped into the flattened media (a held
frame outside the range removes its occurrence). `fps` chooses
the output frame rate, `audio` (default true) toggles audio and `audioTracks` (1-based composition
audio track numbers, omitted = all) selects the tracks mixed into the render. `path` defaults to
`<project dir>/<name> Flattened.mov` (or `.mp4` for H.264; unique name, system temp folder when the
project is unsaved). Both flatten commands start a
background job by default and return `{job, item|clip, path, format, profile, alpha, width, height,
duration, seconds, sourceDuration, sourceSeconds, rangeStart, rangeStartSeconds, fps, audio,
audioTracks, poll: "jobs.list", cancel: "jobs.cancel"}`; `jobs.list` reports progress/status
and, once applied, `result` (report) plus `flatten` (the applied result: `{job, item|clip, path,
format, profile, alpha, width, height, duration, sourceDuration, rangeStart, fps, audio,
audioTracks, frames, bytes, occurrences, occurrencesTrimmed, occurrencesRemoved, unlinked}` for a
composition or `{job, clip, media, sourceItem, path, format, profile, alpha, width, height,
duration, sourceDuration, rangeStart, fps, audio, audioTracks, frames, bytes, droppedEffects}` for
a clip). The media replacement is one undo step
applied when the job finishes before the next command or UI poll; cancelling or changing the
project while it runs discards the render and removes its output; the file stays on disk on
success. `wait: true` renders and applies synchronously and returns the applied result.
`compositing.status` reports `composition`, `duration`, `seconds`, `background` and `linked`
(`{path, stamp, paths}` or `null`) for composition targets. Deleting a composition's document with
`compositing.remove` turns the item into a plain sequence. `compositing.flatten {clip?, path?,
format?, width?, height?, proresProfile?, dnxProfile?, alpha?, range?, start…?, end…?,
duration…?, fps?, audio?, audioTracks?, wait?}` renders a clip through its layer-compositing
document (over a transparent canvas at sequence rate or `fps` for its timeline duration or the
chosen range relative to the clip start) to ProRes 4444 (default; other formats/sizes/range
parameters as for `composition.flatten`) and replaces the clip's source with a new file media
item in the same bin, keeping the clip id/track/markers/transitions/audio link; a custom range
shifts the clip start by the range start and shortens its duration to the range and trims linked
audio clips to the same timeline window (`linkedTrimmed`/`linkedRemoved`). With linked audio
clips, `audio` defaults to true and the linked clips on the selected active-sequence audio
tracks (`audioTracks`, 1-based, omitted = all linked tracks) are mixed and baked into the
flattened media; the first selected linked audio clip becomes the single audio clip playing the
baked media and other selected linked clips are merged (`linkedRemoved`); `audio: false` keeps
the original linked audio, and passing `audio: true`/`audioTracks` without linked audio is
refused. speed/reverse/frame hold are reset to 1:1 playback (a custom output resolution sets
Scale to Frame Size), opacity is baked into alpha, the Opacity blend mode is kept on fresh
intrinsic effects and ignored effects/masks are dropped (`droppedEffects`). It removes the
clip's document in one undo step.
`composition.openEffectCraft {path, name?, bin?, comp?}` opens an EffectCraft `.ecproj` JSON
project as a linked composition item (active comp normalized, external file kept as source of
truth; `comp` picks another composition id, and source active/open ids and comp list are kept);
`composition.selectLinkedComp {item?|composition?, comp}` switches to another composition of the
same linked file;
`composition.reloadLinked {item?|composition?}` reloads it from disk explicitly, and
`composition.unlink {item?|composition?}` detaches it; duplicating a linked item keeps its
document but drops its link. `composition.resolveConflict {item?,
composition?, action: "reload"|"keepLocal"}` resolves a conflict: `reload` reads the external file,
`keepLocal` writes the FilmCraft composition back and records the new stamp. Linked compositions
reload external changes before commands and in the desktop frame loop, write edits back to the
`.ecproj` with stamp-based conflict detection, and report a changed-but-unreadable external file
instead of overwriting it; a dropped `.ecproj` opens as a linked composition and opened files are
listed under File ▸ Open Recent EffectCraft (`composition.openRecentEffectCraft.<i>`,
`composition.clearRecentEffectCraft`). The UI shows Reload/Unlink and conflict controls on the
Compositing viewer (`compositing.linked.reload|render|unlink|conflict|keepLocal`, plus
`compositing.linked.comp` for multiple compositions) and opens a conflict
dialog (`linkedEffectCraftConflict`) with Reload from File, Keep FilmCraft Version and Decide
Later. `.ecprojx` XML plus cross-app locking are not supported. Linked compositions record
`linked.revision` (SHA-256 of the file bytes) and `composition.leaseStatus {item?|composition?}` reports the `<project>.ecproj.lock` write lease
(`present`, `active`, `remainingMs`, `lease`), an explicit error for malformed sidecars;
`composition.renderLinkedFrame {item?,
composition?, time?, width?, height?, quality?: "proxy"|"full", refresh?, allowLocal?, registry?,
cacheDir?, timeoutMs?}` renders a cached PNG (`source: "cache"|"peer"|"local"`, `path`,
`cacheKey`, `width`/`height`, `peer` state). A peer registered in
`Documents/ArtCraft/Links/effectcraft.json` (or `$FILMCRAFT_LINK_DIR`, or `registry`) is asked
through the loopback `filmcraft-link` protocol (version 1: mutually authenticated `hello`/
`challenge`/`auth`/`welcome` handshake, then one `render`/`cancel`/`open`/`status` request);
without a reachable peer the local compositor renders and caches the frame, and `allowLocal:
false` reports the peer error instead. The Compositing preview reuses the proxy cache.

**Scripts.** `script.importText {name, text, format: "plain"|"markdown"?, bin?}` imports text;
Markdown parses simple `#` chapters, `- `/`* ` B-roll bullets, `> ` key points and `[Role] …` prefixes
and opens the document in Social Media mode. `script.setMode {item, mode: "lined"|"socialMedia"}`
switches between lined screenplays and social-media role scripts; `script.setRole {item, line,
endLine?, role: str|null}` sets or clears roles on a row range. Target durations: `script.setPacing
{item, defaultSeconds?, roleSeconds?: {role: seconds|null}}` sets the document default (5 s unless
changed) and per-role durations; `script.setLineDuration {item, line, endLine?, seconds: f|null}`
sets or clears a line's own override. A line resolves to its override, else its role duration, else
the document default; `script.inspect` returns these fields in `document`. `script.createMarkers
{item, sequence?, secondsPerLine?}` creates one timeline marker per non-empty script line (named
from the role and line, starting where the previous line ends and spanning that line's target
duration; `secondsPerLine` overrides pacing with one uniform duration) in one undo step, returning
`markers` and `totalSeconds`, plus `updated`/`added`/`removed`; script markers are linked
(`Marker::script`) and upserted per line without duplicates, while manual markers are untouched
(`onConflict?: "overwrite"|"skip"|"error"` applies to hand-edited or untracked linked markers).
`script.createCaptions {item, sequence?, track?: id|name, format?, name?, replace?: bool,
secondsPerLine?}` creates or reuses the **Script Captions** caption track and inserts one
frame-snapped caption per non-empty line at the cumulative target timings (`replace` defaults to
true, one undo step). `script.createClips {item, sequence?, secondsPerLine?}` places one wrapped
text graphic clip per non-empty line on the active or named sequence at those timings and
durations (one undo step, up to 1000 clips). Generated markers, captions and text clips carry a
link to their script item and line plus an optional `generated` stamp (`fingerprint`, `start`,
`duration`). `script.syncGenerated {item, sequence?, targets?: "active"|"all", dryRun?: bool,
onConflict?: "overwrite"|"skip"|"error"}` updates generated markers, captions and text clips in
place in one undo step after line, order or target-duration changes: existing outputs keep their
IDs and caption settings/graphic design, new lines get new outputs, removed lines lose theirs,
and manual outputs are untouched. `dryRun: true` returns the preview without editing;
`onConflict` chooses whether hand-edited or untracked outputs are overwritten (default), skipped
or refused; `targets: "all"` targets every sequence holding generated outputs for the script.
It returns `{item, dryRun, sequence | targets: "all", markers/captions/clips: {updated, added,
removed, skipped?, ids?}, conflicts: [{kind, id, line, reason}], totalSeconds, sequences}` and
refuses when nothing was generated for the script on the target, a generated track is locked or
retimed outputs would overlap. `script.generatedStatus {item, sequence?, targets?}` reports the
same outputs' state (`upToDate`, `stale`, `conflict`, `missing`), counts per kind, conflicts,
locked tracks and lines without output without changing anything. Linked B-roll media:
`script.linkMedia {item, line, source, sourceIn?, duration?}` attaches a Project media clip,
subclip or multicamera source sequence to a line (`ScriptMediaLink {source?, sourceName,
sourceIn?, duration?, sourceIdentity?}` in `line.media`, camelCase JSON; optional fields omitted
when unset, older scripts read with no link); `sourceIn` must fall inside the source and
`duration` must be positive. `script.unlinkMedia {item, line}` clears it. `script.shootingPlan
{item}` returns non-empty lines in order with cumulative `startSeconds`/`endSeconds`/`seconds`,
`role`, `text`, `isBroll`, `status` (`linked`|`missing`|`unlinked`), `shot`, linked-media fields,
`totalSeconds` and `counts` (`lines`, `broll`, `linked`, `brollLinked`, `missing`, `unlinked`,
`shot`, `brollShot`). `script.setShot {item, line, endLine?, shot: bool}` checks or clears the
optional `ScriptLine.shot` flag on a row range; `script.shootingPlanText {item, format?:
"text"|"markdown"}` returns the plan text (Markdown task list when requested) with `text`,
`lines`, `counts` and `totalSeconds`. `script.suggestMedia {item, line?, limit?}` returns ranked
media suggestions for unlinked B-roll lines (or one explicit line) from line-text tokens matched
against item names and metadata, with a smaller boost from already-linked media tokens and role
matching; already-linked and offline media are excluded, `limit` is 1–20 (default 5), and the
response is `{item, lineCount, count, suggestions: [{line, role, text, candidates: [{item, name,
score, reasons}]}]}` without changing the project.
`script.insertMedia {item, sequence?, lines?, track?, audioTrack?, video?, audio?}` inserts the
linked clip of each non-empty linked line at its cumulative target timing on the **B-roll**
track (created if absent; named/id/`V1` or `"new"`; optional **B-roll Audio** with `audio:
true`; audio-only sources place sound when either channel is enabled), as one overwrite undo
step on the active or named sequence; the span uses `sourceIn`,
marks/subclip/start, `duration` or the line target and is clamped to finite media and frame
snapped. It returns `{item, sequence, inserted, missing, skipped, shorter, clips, items,
track?, audioTrack?}` (`items[].short` marks trimmed clips); validation refusals change nothing.
Inserted linked clips store `TrackItem.script` (`ScriptClipLink {script, line, generated?}`,
with a source/timing stamp). `script.syncMedia {item, sequence?, dryRun?, onConflict?}` retimes
and moves linked B-roll clips to the script's current pacing on the active or named sequence,
updates changed sources/sourceIn, preserves clip IDs and effects, adds clips for newly linked
lines on the existing B-roll tracks, removes duplicates and clips of deleted/unlinked/missing
lines, and refuses when the sequence has no linked B-roll clips for the script. `onConflict`
(`overwrite` default, `skip`, `error`) handles hand-moved/trimmed clips reported as `conflicts`
(`kind: "broll"`, `reason: "edited"|"untracked"`); locked tracks and overlapping retimes change
nothing. Response: `{item, sequence, dryRun, updated, added, removed, skipped, shorter, conflicts,
clips, items}`; `script.deleteLine` and joining lines remove the removed line's linked B-roll
clips in the same undo step.
`script.teleprompter {open?, play?, reset?, next?, prev?, nextRole?, prevRole?, follow?,
speechPause?, fullscreen?, secondDisplay?, textSize?: "small"|"medium"|"large",
lineSpacing?: "compact"|"comfortable"|"wide", showRoles?: bool}` opens/closes the Script panel's
teleprompter, starts or pauses its target timer, resets it, steps lines or role groups manually,
resumes target following, marks/resumes speech pauses (`speechPause: true|false`; the speech timer
excludes marked pauses and pause intervals are recorded), toggles Script-panel maximize, opens or
closes the separate display-only second teleprompter window (same timer, speech timer, line, pace
and display options), and sets the display options saved in UI state (text size, line spacing,
showing roles). It returns `{open, playing, elapsedSeconds, speechElapsedSeconds, speechPaused,
pauseCount, pauses, totalSeconds, line, lines, role, followTarget, fullscreen, secondDisplay, pace,
gapSeconds, textSize, lineSpacing, showRoles}` (`pace`: `onTarget`, `ahead`, `behind`,
`overTarget`; `pauses`: `[{index, startSeconds, endSeconds, durationSeconds, open}]`). With no
parameters it only reads the state.
Workspace `window.workspace.socialmediascript` opens the
built-in **Social Media Script** layout.

**Timeline thumbnails.** `ui.set {timeline: {thumbnails}}` sets the Timeline wrench menu's Show Video
Thumbnails: `off`, `head`, `headAndTail` or `continuous`. `showOverview` turns the Timeline overview
band (`timeline.overview`) off or on: it is part of the Quick Edit workspace only, shown there by
default, and the other workspaces leave it out.

**Selection or explicit targets.** A command that acts on the selection is "not available right now" when
nothing is selected. When `params` name the targets under a key the command documents (`clips` /
`clip`: timeline clips of the active sequence, `items` / `item`: project items), enablement is
checked against those instead and the selection is left as it is; the command's other conditions
still apply. `engine.commands` and the menus always show the selection's enablement.

**Focus.** Driving the app never steals the user's keyboard. Started with `--control`, the app opens
without activating itself. UI requests and screenshots that need a rendered frame bring the window
forward without making it key (macOS `orderFrontRegardless`), so the user's typing keeps going to
the app they are in. Only an explicit `ui.focus {}` activates FilmCraft. Injected keys work on
focused widgets even when the native window is in the background.

`ui.focus {id}` targets an enabled, visible widget registered with a real egui response. It rejects
unknown IDs, non-widget regions and hidden tool aliases. The reply acknowledges the request;
`ui.inspect.keyboardFocus` reports the actual widget ID, matching element IDs, label and active
focus. This is separate from `ui.focused`, which identifies the active panel. Tools, dock tabs,
tab menus and divider handles expose widget IDs through `ui.elements`. Tab/Shift-Tab move widget
focus; Space/Enter activate focused buttons and tabs, with visible focus outlines.

For unattended validation, start with `--control <port> --control-input-only`. This opt-in mode
accepts widget input through control requests and excludes native keyboard, pointer, file-drop
and menu commands. Window close/quit and screenshots remain available. Ordinary launches and
`--control` alone keep native input enabled. `ui.inspect.input` distinguishes `mode`, the observed
`nativeWindowFocused`, and egui's `effectiveWindowFocused`; effective focus does not activate the
OS window or prove physical-keyboard delivery.

Element ids are stable, e.g. `timeline.clip.<id>`, `timeline.track.V1.lock`, `tools.Razor`,
`project.item.<id>`, `effects.item.gaussian_blur`, `panel.tab.Timeline`, `program.transport.playback.toggle`.

Audio mixing: `mixer.*` commands (strips `"A1"`, `"S1"`, `"Mix"` or ids; lanes `volume`, `pan`,
`mute`, `send.<i>.level`, `fx.<slot>.<param>`): `mixer.inspect`, `mixer.setStrip` (volume, pan, mute,
solo, record arm, solo safe, mode Off/Read/Latch/Touch/Write, output, input map, channels),
`mixer.setValue`, `mixer.touch` / `mixer.release` (a fader gesture; recorded during an automation pass;
`release` with `cancel: true` takes the touch back, as Escape does: its samples in the pass and its live
override go, nothing is committed; `clipMixer.release` takes `cancel` too),
`mixer.recordStart` / `mixer.recordStop` (playback runs them), `mixer.addSubmix`, `mixer.deleteSubmix`,
`mixer.addInsert` / `removeInsert` / `setInsert`, `mixer.addSend` / `setSend` / `removeSend`,
`mixer.setKeyframe` / `deleteKeyframe` / `moveKeyframe` / `clearLane`, `mixer.writeAutomation`
(`setKeyframe` takes `keys: [[ticks, value]]` instead of `time` and `value` to write several keyframes in one
step; `moveKeyframe` moves the key at `time` to `newTime` and replies `{"time"}`, where the key landed;
both take a gesture's `merge` key and `begin`, so a drag is one undo step);
`clipMixer.set`; `clip.audioGain {clips?, mode: set|adjust|normalizeMax|normalizeAll, db}`, `clip.audioPeak`;
`effects.setDefaultTransition`. UI ids: `mixer.<A1|S1|Mix>.<fader|value|pan|panValue|mode|mute|solo|
record|soloSafe|output|input|fx.<n>|send.<n>|meter|name>` (popup entries below them, e.g.
`mixer.A1.mode.Touch`, `mixer.A1.fx.0.studio_reverb`), `mixer.showEffects`, `mixer.transport.<cmd>`,
`clipMixer.A1.<fader|pan|mute|solo|keyframe|value>`, `timeline.track.A1.keyframes[.<lane>|.clip]`,
`timeline.track.A1.lane[.kf.<n>]`, `audioGain.mode.<set|adjust|normalizeMax|normalizeAll>`, `audioGain.<ok|cancel|peak>`.

`captions.select {captions, add?, toggle?}`: `toggle` takes a selected caption out of the selection and puts
another in, leaving the other captions and the clip selection as they are. `graphics.template.set`,
`graphics.setRoll` and `graphics.setResponsiveTime` take a gesture's `merge` key (or `true`) and `begin`, as
the other value commands do. `ui.menu.invoke` of `clip.synchronize`, `clip.mergeClips` and
`clip.createMulticam` replies `{"dialog": "synchronize"|"merge"|"multicam"}`; of `mixer.showHideTracks`,
`{"dialog": "showHideTracks", "popover": "showHideTracks"}`.

Essential Sound: `essentialSound.inspect`, `essentialSound.setType {type: dialogue|music|sfx|ambience}`,
`essentialSound.clearType`, `essentialSound.set {key, value}` or `{values: {key: value}}` (keys such as
`repair.noise.on`, `repair.noise.amount` (0–10), `repair.humHz`, `clarity.eqPreset`, `clarity.enhanceTone`,
`creative.reverbPreset`, `ducking.against`, `ducking.reduceDb`, `ducking.fadeS`, `pan.value`,
`volume.levelDb`, `mute`, section switches `<section>.enabled`), `essentialSound.applyPreset {preset, type?}`,
`essentialSound.savePreset {name}`, `essentialSound.deletePreset {name}`, `essentialSound.autoMatch {target?}`,
`essentialSound.generateDucking` (replaces the clip's Volume level keyframes; each clip's result has
`triggers`, `regions`, the new `keyframes` `{time, seconds, levelDb}`, and `replacedKeyframes`, always
present: the `{mediaTime, levelDb}` keyframes the clip had before and lost, empty when it had none. With
nothing to duck under, the clip is left with no keyframes); all take `clips` (default: the selected audio clips). UI ids:
`essentialSound.tab.<Browse|Edit>`, `essentialSound.type.<Dialogue|Music|SFX|Ambience>`,
`essentialSound.clearType`, `essentialSound.preset[.save|.delete|.name|.ok]`,
`essentialSound.section.<Name>[.toggle]`, a row per setting key (`essentialSound.repair.noise.on`,
`essentialSound.repair.noise.amount`, `essentialSound.repair.humHz.<i>`), `essentialSound.autoMatch`,
`essentialSound.ducking.against.<Type>`, `essentialSound.generateDucking`, `essentialSound.volume.on`,
`essentialSound.volume.levelDb`, `essentialSound.mute`, `essentialSound.browse.<Type>.<preset>`.

Project files, auto-save, crash recovery and preferences commands (`file.recover`, `prefs.set`, …) and their
automation ids are listed in [project-files.md](project-files.md). That file also lists the media
management commands and dialog ids: offline media and relinking (`media.findMissing`,
`media.relink`, `media.autoRelink`, `media.search`, `media.makeOffline`, `media.status`, `linkMedia.*`),
proxies (`media.createProxies`, `media.attachProxies`, `media.toggleProxies`, `proxies.*`), ingest
(`project.ingestSettings`) and the Project Manager (`file.projectManager`, `pm.*`).

**Moving clips**: `timeline.move {moves: [{clip, track, time}], insert?, linked?, captions?}` → `{moved: [clip ids]}`.
`time` is ticks or a time object at the sequence rate (`{"seconds": 2}`, `{"frame": 48}`, `{"timecode": "00:00:02:00"}`),
and an entry without a `clip`, `track` or `time` is refused by its index. With Linked Selection on (the default; `linked` overrides the toggle for one call) the linked
partners of a listed clip that are not listed themselves move by the same time offset and stay on
their own tracks, so picture and sound stay in sync. Like a listed clip, a partner overwrites
what is at its destination (or inserts, with `insert`). A partner on a locked track stays where it
is, and so does one whose position would not change (the listed clip only changed track). `moved`
lists every clip that moved, partners included. No clip is moved before the sequence
start: if one would be, all clips of the call land later by the same amount (their spacing is
kept). A `time` beyond the representable range is an "invalid parameters" error. The timeline
panel's drag passes `linked: false`, because it already lists exactly the clips it moves. With
`copy: true` (Option-drag in the timeline) the clips stay where they are and copies land at the
destinations instead (linked partners are copied too, unless `linked: false`); the result lists
the new clips as `copied`, they are selected, and copies of linked clips are linked to each other.
`captions: [caption id]` moves those captions by the same offset as the first listed clip, in the same undo
step (Track Select Forward / Backward drags use it so subtitles stay with the dialogue). If they cannot go
as far as the clips (they would overlap captions that stay, or one is on a locked track) the call fails and
nothing moves; it cannot be combined with `copy`, and the result lists them as `captions`.

**Trim mode** (`crates/engine/src/trim.rs`): `trim.selectEditPoint` / `trim.selectNearest` enter trim
mode (the Program monitor becomes the Trim Monitor, ids `trimMonitor.*`); `trim.monitor` returns what
it shows. With Linked Selection on, selecting an edge includes its unlocked linked partners, even
on untargeted tracks; `add: true` (Shift-click) toggles the group. Regular/ripple trims select the
corresponding In/Out edges. Rolls include only matching linked cuts at the same time, leaving split
audio cuts separate. Each linked group moves once and shares its tightest trim limit; turning
Linked Selection off allows individual edges to be selected and edited.
Dynamic trimming takes an explicit clock (seconds) so it is deterministic: `trim.shuttle
{direction, slow?, clock}` (J/L), `trim.tick {clock}`, `trim.shuttleStop {clock?}` (K, one undo step),
`trim.cancelDynamic` (Esc), `trim.playAround {clock, loop?}` (Space / Shift+K).

**Slip Monitor** (`crates/engine/src/slip.rs`, `crates/ui-egui/src/panels/slip_monitor.rs`): while the
Slip tool (Y) drags a clip, the Program monitor shows the slipped clip's new first and last frames
large, side by side, with the previous clip's last frame and the next clip's first frame half size
above their outer corners (ids `slipMonitor.previous`, `.in`, `.out`, `.next`, their `…Timecode`
labels, `slipMonitor.offsetTimecode` (`+00:00:05:20`) and `slipMonitor.offset` (`Slip: +25 frames`)). `timeline.slipPreview
{clip, delta|deltaFrames}` returns what `timeline.slip` with the same params would do without
editing anything: `previous` / `in` / `out` / `next` (null where no clip touches it; each with
`mediaTime`, `mediaFrame`, `sourceTimecode`; the frame and timecode are the media's own, a subclip's
those of the media its chain of subclips ends in), `shown` (the linked picture when the dragged clip is
sound), `delta` (the slip after clamping at the media's ends), `offsetFrames`, `atLimit` and `clips`
(each slipped clip's new `sourceIn` / `sourceOut`). Linked partners are clamped together, as
`timeline.slip` does them.

**Replace With Clip**: `clip.replaceFromSource`, `clip.replaceFromSourceMatchFrame` and
`clip.replaceFromBin {clips?, item?, keepSourceIn?}` swap the media of the clips and return
`{clips: [ids], item, short: [{clip, shortByFrames}]}`. `short` lists the replaced clips that now
run past the end of their media (the renderer holds the last frame there) with the number of
sequence frames that have no media, at most the clip's length; it is empty when the new media
covers every clip. The edit is the same either way. From Bin starts each clip at the new item's In point; with
`keepSourceIn: true` each clip keeps its own source In instead. A subclip that restricts trims has
no media outside its range, so there a kept In is moved to the subclip's first or last frame, and
the result's `sourceInClamped: [ids]` (present with `keepSourceIn`) names the clips it was moved for.

**Colour** (`crates/engine/src/color.rs`): `sequence.colorSettings {workingSpace: rec709|rec2100-pq|
rec2100-hlg, wideGamut, autoToneMap, hlgSdr?: ootf|bt2446}`, `clip.interpretFootage {items?, colorSpace?: auto|<id>, pixelAspect?: [num, den]|file}`,
`color.spaces`, `media.colorInfo {item}`; LUTs: `lut.import {path, name?}`, `lut.list`,
`lut.remove {id}`, `lut.export {lut, path, format?}`, `lumetri.setInputLut` / `lumetri.setLook
{clip?, lut: lib:<id>|builtin:<id>|"", path?}`, `lumetri.setSection {clip?, section, on?}`,
`lumetri.applyMatch {clip?, referenceTime|referenceFrame|referenceTimecode, faceDetection?}`,
`lumetri.exportCube {clip?, path, size?=33}` (the clip's Color Grading grade, an Apply Match result too,
sampled on a 2..65 lattice in the sequence's output encoding and written as a 3D `.cube`; the
result's `leftOut` names what a LUT cannot hold: vignette, sharpen, HSL Secondary denoise and blur,
and the clip's other effects; Rec. 709 sequences without wide gamut only; the Color Grading panel menu
entry `panel.menu.LumetriColor.exportCube` asks for the path). Without
params the menu entries open dialogs (ids `colorDialog.space.<id>`, `colorDialog.working.<id>`,
`colorDialog.wideGamut`, `colorDialog.autoToneMap`, `colorDialog.hlgSdr.<id>`, `colorDialog.ok|cancel`). Color Grading panel ids:
`lumetri.input_lut`, `lumetri.look_lut`, `lumetri.switch.<section>`, `lumetri.section.<section>`,
`lumetri.match.*`; HDR scopes: `scopes.hdrWaveform`. `file.exportMedia {sdr: true}` exports an HDR
sequence as tone-mapped SDR.

**Keyboard shortcuts** (`crates/engine/src/shortcuts.rs`): `shortcuts.list {query?, panel?}`,
`shortcuts.get`, `shortcuts.set {command, keys, panel?, add?, keepConflicts?}`, `shortcuts.clear`,
`shortcuts.undo` / `shortcuts.redo`, `shortcuts.conflicts {platform?}`, `shortcuts.forKey {key}`,
`shortcuts.resolve {keys, panel?}`, `shortcuts.presets`, `shortcuts.loadPreset` / `savePreset` /
`deletePreset {name}`, `shortcuts.export` / `import {path}`, `shortcuts.audit`. Keys use `Cmd` (⌘ /
Ctrl), `Ctrl` (macOS ⌃), `Alt`, `Shift`. Off macOS `Cmd` and `Ctrl` are one key, so a built-in `Ctrl`
shortcut in a saved or imported set gives way to another command's `Cmd` one there: `shortcuts.import`
answers with those it took out, `dropped: [{set, command, keys, panel, runs}]`. The dialog (Edit ▸
Keyboard Shortcuts…, ⌥⌘K) uses ids
`shortcuts.*` engine commands remain available. Set the shortcuts dialog through `ui.dialog.set` fields `search`, `command`, `pressed`, and `assign`.

## Agents in the open window

While agents may use FilmCraft (Settings › AI Integrations › Let AI agents use this window,
`integrations.connectAgents`; with the suite's `AI-MCP` flag the ArtCraft Launcher's switch
instead), the app runs a second server for them (`craft_automation::agents::AgentLink`), separate
from `--control`: loopback only, on Settings › AI Integrations › Control Port (0 picks a free one), with the token in `agent-token`
in the data folder (created owner-only) and the connection in `agent-connection.json` beside it.
It speaks the same methods and the same JSON lines without a `token` field: a connection first
authenticates once with the challenge handshake (`auth.challenge {clientNonce}` answered with
`{serverNonce, serverProof}`, then `auth {proof}`; HMAC-SHA256 proofs keyed by the token, as in
`craft_automation::security`), or with `auth {token}`. `filmcraft-cli mcp` finds it by itself
([agents.md](agents.md#agents-in-the-open-window)); `ui.inspect` reports it under `agents`
(`port`, `launchFlags`, `error`, `mcpFlag`, `allowed`).

## MCP
`filmcraft-cli mcp` serves MCP on stdio; the MCP client starts it, registered by the CLI's absolute
path (setup for both routes: [agents.md § Setting up an MCP client](agents.md#setting-up-an-mcp-client)).
Plain `mcp` drives the open window while agents may use FilmCraft (above); while they may but
FilmCraft is closed, When FilmCraft Is Closed (`--when-closed`) opens it, works headless or answers
an error; while they may not, it works headless; `--headless` (or `--demo` / `--project p.fcproj`) always runs an in-process session, not
confined to folders yet. `--bridge 127.0.0.1:9886` to an app started with `--control` still works
for now; it is deprecated. Tools: `command_list`, `command_run`,
`command_batch`, `doc_inspect`, `render_preview`, `project_inspect`, `sequence_inspect`, `media_import`,
`render_frame`, `ui_inspect`, `ui_elements`, `ui_click`, `ui_drag`, `ui_key`, `ui_type`, `ui_screenshot`,
`ui_control`; resources `filmcraft://document` and `filmcraft://commands`. `.mcp.json` registers both.
Annotations, argument checking, errors and export progress / cancellation:
[agents.md § Conventions](agents.md#conventions).

Time is in ticks (254 016 000 000 per second); commands also accept `seconds`, `frame` or `timecode`.
A `timecode` that sets a media file's own start (`clip.modifyTimecode`, `file.newOfflineFile`) is read
in that file's count: drop-frame when the clip counts drop-frame, and for a new offline file when the
label uses `;` at 29.97 or 59.94 fps. A field that overflows carries into the next one first, so
`01;00;00;30` is `01;00;01;00`.

## Parameter dialogs

From a menu, a shortcut or `ui.menu.invoke`, a command sent without parameters opens the dialog
that asks for them (Sequence Settings…, Add Tracks…, Audio Gain…, Interpret Footage…, Remix
Properties…, New Project…, New Sequence…, Color Management…, Find…, Media Properties…, Simplify Sequence…, Link
Media…, Make Offline…, Create Proxies…, Project Manager… and the other dialog commands).
`engine.execute` never does (#1540): an agent can neither see nor close a dialog. The engine command runs with the parameters given (so `sequence.addTracks {}`
adds its default one video track, `clip.audioGain {}` answers "need `db`"), and
`sequence.settings {}` answers `{"settings"}`, the active sequence's settings as `sequence.inspect`
reports them, instead of showing them. The same goes for the Clip Mismatch Warning (the clip goes into
the sequence as it is), and for the export settings dialogs and file pickers of commands sent without a
`path`: the engine command runs as given, which is an error for most of them, while `file.save` saves a
project that already has a path to that path, and `file.newProject` starts an unsaved "Untitled".
Confirmations (`file.revert`, `file.recover`, Close Project and Quit with unsaved changes) still ask, except
New Project's and Demo Project's: the [copy they keep](project-files.md#auto-save) of the unsaved changes, or
their refusal when no copy can be kept, stands in for the question.

## Panel docking commands

`ui.menu.invoke` and `engine.execute` route these frontend commands:

| Command | Parameters | Result |
| --- | --- | --- |
| `window.floatPanel` | `{panel?, rect?: [x,y,width,height]}` | Move an existing panel into a floating group. Omitted panel uses the focused panel; without a rect it floats inside the dock area, 24 points from its top-left corner, at the size a drag floats it at. |
| `window.dockPanel` | `{panel?, anchor?, zone?: "center"\|"left"\|"right"\|"top"\|"bottom", before?}` | Move into the anchor's tab group or a side split; `before` names an existing destination tab for precise ordering. Floating destinations accept tabs only. Without `anchor`, a side `zone` docks the panel along that edge of the whole workspace, at a quarter of its width or height. |
| `window.closePanel` | `{panel?}` | Close a docked or floating panel without closing its project documents. |

Invalid source/target identities and non-finite or out-of-range geometry return an error with
the layout unchanged. `ui.inspect.ui.dock.floating` reports floating windows and their
logical-point rectangles. `panel.drag.<Panel>` locates the drag bar of each panel's group;
`panel.float.<index>.move`, `.resize` (bottom-right corner) and `.resize.<Edge>` locate floating
geometry handles; `dock.gutter.<path>`
locates a split divider (`a`/`b` per split level), `dock.corner.<outer path>.<inner path>` the
four-way handle where two dividers meet, `panel.float.<index>.gutter.<path>` and
`panel.float.<index>.corner.<outer path>.<inner path>` the same inside a floating window;
`ui.docking` lists every docking gesture source. Named workspace saves include floating windows.

Every panel in the Window menu is a docking target; the Templates, Graphic Styles and Palettes
panels (`Templates`, `Graphic Styles`, `Palettes`; panel ids `GraphicTemplates`,
`GraphicStyles`, `GraphicPalettes`) are independent panels alongside Essential Graphics.

The panels use craft-ui's shared docking with its split-tree settings. Its control commands
(`window.panel.move`, `.float`, `.dock`, `.activate`, `.close`, `.closeGroup`, `.closeOthers`,
`.minimize`, `.layout`; see craft-libs `docs/ui-docking.md`) route here too; the three
commands above are FilmCraft's names for `window.panel.float`, `.dock` and `.close`.

`window.dockAction` accepts `{action}` using the shared docking action's JSON form. It
covers tab moves and ordering, split and floating geometry, activation, and closing.
For example, `{"action":{"ResizeSplit":{"path":[],"size":{"Ratio":0.3}}}}`
resizes the root split; path entries use `false` for the first child and `true` for
the second. `{"action":{"MoveFloating":{"panel":"Info","rect":[45,65,420,320]}}}`
repositions and resizes the floating group containing Info. Invalid actions leave the
layout unchanged. Pointer gestures dispatch through this same catalog command.

### Edit clip log fields together

Use **Clip → Edit Metadata…** or right-click selected media clips or subclips in Project.
Mixed fields show “mixed”. Leave an input blank to keep each clip’s value, or check
Clear to remove it. Undo reverses the whole edit.

`clip.editMetadata` accepts `{"items":[1,2],"fields":{"Scene":"42A","Take":""}}`.
Omit `items` to use the Project selection. Omitted fields stay unchanged and an empty
string removes a field. Use Description, Scene, Shot, Take, Log Note, Comment, Tape Name,
Client or Camera Angle. Invalid clips or fields and more than 16 MiB of new values
reject the entire edit. The result reports the number of changed clips in `changed`.

### Stored metadata field identity

Project metadata keys are case-sensitive: `Scene` and `scene` retain independent values.
`metadata.get` returns each row's display `name` and command `id`. Pass the `id` back to
`metadata.set`; a row named `Name` in the Metadata section is distinct from the clip name.

An explicit selector `metadata:<exact key>` addresses only `ProjectItem.metadata`, in
`metadata.set`, project columns/sorting, and Find/search-bin queries. For example,
`{"field":"metadata:Name","value":"Original camera name"}` never renames the clip.
Only one prefix is removed: a literal key `metadata:Name` is addressed with
`metadata:metadata:Name`. Spaces, Unicode and case in the remaining key are retained.
Explicit setters preserve an empty string as a present value; legacy unqualified setters
still remove an ordinary metadata field when given an empty value. Internal layout keys
are not offered as metadata fields.

`project.columns.list` returns selector `name` and presentation `label` for each available
column. Colliding stored headings show their exact selector, such as `metadata:Name`, so a literal heading named `Name (metadata)` is also distinguishable. Built-in column names
and existing ordinary custom headings stay valid; built-in command aliases remain
case-insensitive, while metadata lookup never falls back to a different case variant.
The metadata map and project file format are unchanged. Older preferences that used the
new reserved `metadata:` prefix as a literal heading must select that field again using
its qualified selector; no original metadata value is rewritten.
