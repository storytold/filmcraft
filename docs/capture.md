# Capture

The **Capture** workspace (`Window ▸ Workspaces ▸ Capture`, `window.workspace.capture`) records the
screen and puts the recording on a timeline ready to edit. This page describes what works today
and the parts named in the panel as coming later.

## Sources and region

- **Screens.** On macOS the desktop app installs a CoreGraphics backend
  (`filmcraft_platform::screen_capture`) that lists the active displays and grabs one on demand.
  The first grab asks the system for Screen Recording permission; without it the Capture panel and
  `capture.start` say which setting to allow. A generated **Test pattern** source is always
  available for headless sessions, tests and the control channel.
- **Region.** The Capture panel's settings (resolution, cadence, codec, bitrate, camera, cursor, audio, region,
assisted edit, segments and shortcuts) are saved in the preferences and restored at the next
launch; `capture.settings` and `capture.start` store the settings they apply.
`capture.settings` `region` is `{ x, y, width, height }` in normalized source
  coordinates (or `null` for the whole source). In the panel, **Select region** starts a drag on
  the preview; **Full screen** clears it. The synthetic source crops the pattern the same way.
- **Camera.** The panel can record a camera picture alongside the screen (`camera`, `cameraDevice`).
  On macOS the desktop app lists the connected cameras through AVFoundation and asks for Camera
  permission on first use; a **Test camera** source (generated picture) is always available for
  headless sessions and tests. The camera is written to `Camera <n>.mov` beside the screen movie
  and placed on a separate **Camera** video track over the screen clip, sized (`cameraSize`, 10–50 %
  of the sequence width) and positioned in the chosen corner (`cameraCorner`: `topRight`,
  `topLeft`, `bottomRight`, `bottomLeft`) with an editable Motion effect. `cameraWidth`,
  `cameraHeight` and `cameraQuality` control the camera film. **Camera background** (`cameraMatte`:
  `"off"`, `"blur"` or `"remove"`; `cameraMatteBackground`, `cameraMatteBlur`, `cameraMatteFeather`)
  writes a per-frame person matte sidecar `<camera movie>.matte` beside the camera film (header
  `FCMT`, version 1, width, height, fps, then one 8-bit matte per camera frame) and attaches a
  `camera_background` effect to the imported Camera clip so the background is blurred or replaced
  while the subject stays intact. Recording with `cameraMatte` requires a host matte backend: the
  engine reports `matteAvailable`/`matteReason` and refuses the start with that reason when none is
  installed. The synthetic matte backend (`SyntheticMatte`, ellipse subject) covers headless runs
  and tests; the macOS app installs `DesktopMatte`, which currently reports that Vision person
  segmentation is not linked in this build, so the switch is disabled with that message instead of
  silently drawing an ellipse. `capture.camera.matte {clip?, mode?, color?, blur?, feather?}`
  edits the effect after the take.
- **Windows.** The source list also contains the titled on-screen windows (`window:<id>`), from
  ScreenCaptureKit's window list with their application and size. Capturing one follows the window
  wherever it moves; regions are normalized to the window. Cursor, click and zoom effects also work
  for a window source (the cursor position is normalized to the window's frame, refreshed with the
  source list).

## Scenes

Capture scenes compose several sources into one recorded picture:

- a **scene** has an id, name, background RGBA colour and an ordered list of **layers** (bottom
  first);
- a layer shows a screen/window/synthetic capture (`capture`, with its source id), a camera
  (`camera`, device id), a solid colour (`color`) or text (`text`: content, relative size, colour,
  optional background, alignment, bold, shadow, font), with a normalized placement (`x`, `y`,
  `width`, `height`, `rotation`), opacity, visibility, an optional lock (`locked`) and an optional
  normalized crop. A locked layer stays in the composed picture but its placement, crop and
  properties are kept until the layer is unlocked;
- the default scene is derived from the capture settings: one full-canvas capture layer using the
  chosen `source` and `region`. It is used when no scenes are stored (or after
  `capture.scenes { "scenes": [] }`);
- with `autoSequence` and legacy `camera` on, a default-scene capture keeps recording the camera to
  its separate movie and **Camera** track as before. When a scene contains a camera layer, the
  camera is composited into the recorded picture instead and no separate camera movie is made;
- the recorder composes the active scene at each frame (scale, rotation, crop, opacity and
  blending, parallelised across rows), and cursor events are mapped from the capture layer that
  carries the pointer to canvas coordinates so the editable Cursor Effects still line up;
- on macOS the ScreenCaptureKit backend keeps one live stream per source/size/region, so a scene
  can show several screens or windows at once;
- scenes and the active scene are stored in the capture preferences and restored at the next
  launch. `capture.scenes` reads or replaces them (see [control-protocol.md](control-protocol.md));
  an invalid scene (duplicate ids, empty capture source, non-finite transform or crop) or an
  unknown active scene is refused, and scenes cannot change while recording.

The active scene can be switched live (from the panel or `capture.scene.activate`) while a
recording runs, taking effect on the next recorded frame; editing the scene and its layers is
disabled during a recording. A scene can also carry up to eight **automatic triggers**
(`triggers: [{app?, windowTitleContains?}]`, validated non-empty and bounded): when the
application in front changes during a recording and matches a trigger, the recorder switches to
that scene on the next frame and reports the reason in `capture.status.sceneReason`; manual
`capture.scene.activate` stays in effect until the active application or its frontmost window
title changes again. On macOS the frontmost application comes from AppKit (`NSWorkspace`, no
Accessibility permission for id/name) and its frontmost normal window title comes from
CoreGraphics' window list (`CGWindowListCopyWindowInfo`; macOS requires Screen Recording
permission for window names, so without it titles are absent and title-only triggers do not
fire). The app/window-title fields and combined app + title triggers can be added from the
Setup **Layer** section's **Automatic triggers** controls. Other platforms have no active-window binding yet and
report that reason from `filmcraft_platform::active_app::availability()`; triggers can still be
saved and edited. On the CPU path static text layers are rasterized once and cached and
the compositor runs per row in parallel; that path stays the fallback for synthetic sources,
Motion JPEG or software encoding, scenes over one GPU pass's limits (16 layers, 8 texture layers),
or when GPU composition is unavailable/off.

On macOS the host installs a zero-copy **GPU capture pipeline** (`crates/platform/src/capture_gpu.rs`,
controlled by `gpuCompositing`, default on): ScreenCaptureKit display/window frames and AVFoundation
camera frames stay as IOSurface-backed CoreVideo `CVPixelBuffer`s, are mapped straight to Metal
textures through `CVMetalTextureCache`, composited by one Metal compute kernel into an
IOSurface-backed BGRA `CVPixelBuffer` (with the same masks, transforms, crop, opacity and straight
alpha blending as the CPU compositor), and passed directly to VideoToolbox (`VtEncoder::encode_pixel_buffer`)
with no full RGBA copy in the recording loop. A small 640×360 RGBA preview is rendered from the same
GPU inputs on the same kernel about eight times a second. `capture.status.pipeline` reports `"gpu"`
or `"cpu"`; when the host offered the GPU path and it could not start, `pipelineReason` says why and
the take continues on the CPU compositor. If the GPU pipeline fails while recording, the frames
already written are finalized as their own segment, the recorder switches to the CPU compositor
for the rest of the take, and `pipelineReason` records the failure; segment rotation starts a fresh
GPU compositor and encoder session for the next segment. The GPU path needs the hardware H.264/HEVC encoder
(`hardwareEncoding`; `auto`/`h264` with hardware, or `hevc`). Release measurements on a real display
(3 layers: display, colour band, cached title strip; 3 s per configuration) are in
[performance.md](performance.md#capture-gpu-pipeline-macos): about 1.2 ms/frame at 1080p30, 1.8 ms at
1080p60 and 3.6 ms at 4K30, with no dropped target frames; the CPU 4K profile earlier measured about
73 ms/frame on a synthetic three-layer scene.

## Panel

The Capture panel has scenes, layers and recent takes on the left, a live preview with its
toolbar and the Start / Pause / Resume / Stop / Discard controls in the middle, and the capture
inspector on the right. The two vertical dividers are draggable to resize the scenes/layers and
inspector columns (double-click a divider to restore its default width, or focus it and use the
left/right arrows, Shift for larger steps, Home to reset; automation ids
`capture.left.splitter` and `capture.inspector.splitter`). The center heading has
`capture.left.toggle` and `capture.inspector.toggle` buttons to collapse or reopen the left
column and the inspector, giving the preview the freed room. The column widths and collapsed
sides are remembered in the UI state and saved in the capture preferences through
`capture.panel`. The inspector keeps the **Setup** shortcuts (**Capture**, **Layer**,
**Audio**, **Advanced**; automation keys `capture.tab.capture`, `capture.tab.layer`,
`capture.tab.audio`, `capture.tab.advanced`) and the **Review** tabs (**Take**, **Cursor**).
Setup is one scrolling list of collapsible sections in a logical order: **Source & region**
(`capture.section.source`: capture source and region selection), **Output**
(`capture.section.output`: 720p/1080p/4K, 15/30/60 fps and countdown), **Audio**
(`capture.section.audio`: microphone, system audio and peaks), **Camera**
(`capture.section.camera`), **Timeline placement** (`capture.section.timeline`: automatic
placement, destination timeline and video track), **Layer** (`capture.section.layer`: selected
layer properties and automatic triggers), **Cursor effects** (`capture.section.cursorEffects`:
visibility, size, click highlights, keystroke callouts and zoom), **Encoding**
(`capture.section.encoding`: codec, hardware encoding, GPU composition, bitrate or JPEG
quality), **Assisted edit** (`capture.section.assist`: cut pauses/silences, captions, vertical
reframe, chapters and audio cleanup), **Recording shortcuts** (`capture.section.shortcuts`) and
**Capture presets** (`capture.section.presets`). Source & region, Output, Audio, Camera,
Timeline placement and Layer start open; the advanced sections and Capture presets start
collapsed and open from their header (Enter or Space toggles the disclosure). The Setup
shortcut buttons keep their old tab automation keys and open and scroll to the matching
sections: Capture opens Source & region, Output, Camera and Timeline placement; Layer opens
Layer; Audio opens Audio; Advanced opens Cursor effects, Encoding, Assisted edit and Recording
shortcuts.
The transport bar sits in a panel directly under the center heading, above the preview and
summary, so Start / Pause / Resume / Stop / Discard / Mark and the single timer stay visible at
all times; the heading shows only the state badge (`capture.state`: Ready, Starting, Recording,
Paused). While a take is recording, the Setup and Review tabs are replaced by a compact
**Recording** panel (`capture.lockedHint`, `capture.recordingHint`, live active-scene selector
`capture.scene.active`), the preview editing toolbar and preflight row are hidden, and they
return when the take stops.
The center column keeps a compact session summary under the title (active scene, output size,
frame rate, codec and destination, microphone/system meters, and GPU/CPU pipeline and overload
status while recording); its **Preflight** line says **Ready to record** or lists warnings for a
missing capture source, an unavailable camera or microphone, a scene layer source that is gone,
an empty visible scene, an unavailable camera background matte, or a missing/invalid destination
timeline. Pipeline fallback and automatic scene-switch reasons appear during recording when the
host reports them. A recording-lock hint appears above the inspector tabs while a take is
running, saving a take switches the inspector to **Take**, and selecting a layer outside a
recording opens and scrolls to the **Layer** section in Setup.

The **Capture presets** section (collapsed by default) saves and applies named capture setups:
name and save the current settings, choose a saved preset, apply it or remove it. Presets persist
in preferences and applying one is refused while recording.

**Preflight warnings are actionable.** When setup is ready the row shows **Ready to record**
(`capture.preflight.ready`); otherwise a compact **N check(s) need attention** count
(`capture.preflight.count`) precedes one clickable warning link per issue
(`capture.preflight.<code>`, e.g. `source`, `sceneSource`, `sceneCamera`, `sceneEmpty`,
`microphone`, `systemAudio`, `camera`, `cameraMatte`, `destination`). Activating a warning (click,
Enter or Space) switches to Setup, expands the responsible section (even when it was collapsed),
selects the implicated scene layer when there is one, focuses the faulty control
(`request_focus`) and scrolls it into view; for example a missing destination timeline opens
**Timeline placement** and focuses the timeline selector, an empty scene opens **Layer** and
focuses **Add layer**, and an unavailable microphone opens **Audio** and focuses the first
available microphone (or **No microphone**).

The **Take** tab reviews the selected or last capture clip. The take heading with the duration,
the strip of thumbnails (click one to move the playhead, with a white playhead marker), the
rendered preview at the playhead with overlay handles, and a fixed action bar stay above the
scrolling controls: **Apply trim** (`capture.take.trim.apply`, one undoable ripple trim that
keeps the camera and linked audio clips aligned and leaves cursor/overlay effects on the right
media time), **Export GIF** (`capture.exportGif`), **Save thumbnail** (`capture.thumbnail`,
PNG/JPEG at a bounded width) and **Set poster thumbnail** (`setAsPoster`). Below them are four
accordions: **Trim & take** (`capture.review.section.trim`, open by default: **Trim in** /
**Trim out** and **Reset trim fields**), **Overlays & annotations**
(`capture.review.section.overlays`, open by default), **Layout templates**
(`capture.review.section.layout`, collapsed by default) and **Retouch audio**
(`capture.review.section.audio`, collapsed by default). Overlays add **Privacy blur** (blur or
mosaic over a normalized rectangle), **Spotlight** (a dimmed outside with a clear rectangular or
elliptical zone) and **Rounded frame** (`capture_frame`: corner radius, margin, background,
border) effects to the clip. Each overlay is listed by effect index and has a box over the
preview: drag the box to move it, drag the bottom-right handle to resize, edit
X/Y/Width/Height or strength/dim numerically, switch the privacy style, or remove it; overlay
edits are one undo step each. The preview and exports render the same overlays.
**Annotations** add timed tutorial arrows, boxes, ellipses, text and numbered steps
(`capture_annotations` on the clip, 200 per clip at most, text 512 bytes at most); select one to
edit its start/duration/text or remove it, with fade in/out and arrow/box/ellipse/text/step
rendering above the cursor. **Layout templates** apply or save capture layouts
(`screen-camera-corner`, `side-by-side`, `vertical-camera`, `clean-full-screen`) in one undo
step. **Retouch audio** runs **Reduce noise**/`capture.audio.cleanup`, **Normalize levels** and
**Duck music under capture** (reusing `essentialSound.generateDucking` on overlapping
Music/Ambience clips).

The **Camera** section of Setup also offers the camera background switch and its blur and colour
controls, disabled with a reason when no matte backend is available.

The **Layer** section's scene properties include **Automatic triggers**: add or remove an
application name/bundle id trigger for the active scene; triggers are disabled while recording.

The **Assisted edit** section adds the assisted-edit options **Cut pauses** (with the minimum
pause length), **Reduce microphone noise** (amount and microphone/system/both choice) and
**Normalize captured audio levels**. The **Cursor effects** section includes keystroke callout
style (box/pill/text), position (five anchors), size, opacity and **Shortcuts only** (plain
letters and digits are hidden; modified chords and named special keys remain).

The **Cursor** tab has a strip of the clip's clicks, drags, key presses and manual zooms over the
clip's duration; when no cursor track is available yet, its empty state links directly to
**Cursor effects settings** and **Capture settings**. Markers can be clicked to move the playhead or dragged to a new time; the
selected marker can be removed. The strip also offers the zoom mode (Off / On click / Follow
cursor / On action / Manual zoom), **Include keystrokes** for action zoom, cursor smoothing and
idle hiding steps, and **Add zoom at playhead** for a manual zoom. All edits go through the
`capture.cursor.*` commands and are undoable.

The preview refreshes about ten times a second while the panel is visible, including during a
recording (from the recorder's latest frame, so previewing never re-grabs the screen), and shows
the cursor/click/zoom effects as recorded. Its toolbar offers **Fit**, **50%** and **100%** zoom
(drag the empty canvas or use the wheel to pan when zoomed; **Reset view** restores Fit and zero
pan, and the toolbar shows the selected layer and a locked state when relevant), a thirds
**grid**, **safe margins** (5% and 10%), the layer **frame width** (thin/normal/thick) and
**crop layer** handles for the selected capture layer; the crop handles trim the source in place
and **Reset crop** restores the whole source. While a layer is selected the cursor changes over
its body, corners, rotation handle and crop handles (move, resize, rotate, crop, grab/grabbing
pan); **Escape** exits crop mode or cancels a region selection.

The left column edits scenes and the active scene's layers: each scene row has a thumbnail, an
inline name edited by double-click, a drag handle to reorder scenes and compact add, duplicate
and delete icons; the scene heading shows the scene count and the rename/reorder hint. The
Layers heading shows the layer count and a **Filter layers** field (name or source) with an
empty-filter message, the selected row stays highlighted, and hovering a layer row outlines
that layer in the preview so the list and canvas agree. Each layer row has a source thumbnail,
an inline name edited by double-click, a drag handle to reorder layers (disabled while a filter
is active), and compact icons for visibility (eye), lock, move up/down, duplicate and delete;
the active scene's layers can be added from the **Add layer** picker (screen/window capture,
camera, colour or text). The selected layer's properties (source, capture
source, colour, text content/font/colour/background/bold/shadow/alignment/size, and position X/Y,
width, height, rotation and opacity) are in the **Layer** section; a locked layer shows why its
properties are disabled.

In the preview, the selected layer has a frame, four corner resize handles and a rotation handle;
dragging moves, resizes or rotates the layer, snapping to the canvas edges/centre and the other
layers' edges/centres with guide lines, and rotation snaps to 15° steps. A small HUD beside the
layer shows its X/Y position and width × height (or the crop values in crop mode) while dragging.
Layer edits are disabled while recording, but clicking another scene (or its
next/previous-scene shortcut) switches the active scene live during a recording.

**Recent takes** lists the last finished recordings (newest first) with a thumbnail, duration,
size and frame rate, and **Open sequence**, **Reveal in Finder** and **Reuse settings** actions
(the last restores the take's saved capture settings). Interrupted captures from the recovery
manifests appear in the same list with **Recover** and **Discard** actions.

## Recording

- **Countdown.** `capture.settings` `countdownSeconds` (0–10, 0 = start at once) holds the start
  with `capture.status.phase = "countdown"` and `countdown` seconds left; Cancel
  (`capture.stop { discard: true }`) stops without a file. `countdownSound` is stored for the host.
- **Wall-clock timing.** Frames are written with sample durations taken from the wall clock
  (pauses and the countdown excluded), so the movie's length matches the take even when a grab or
  encode is slower than the target frame interval. The live timer and `capture.status.elapsed`
  report the same clock. While recording the panel shows the active pipeline (`GPU` or `CPU`) and
  smoothed frame work (`capture.pipeline`), and when frame work exceeds the cadence budget or target
  slots are missed it shows an **Overload · N dropped frame(s)** badge (`capture.overload`);
  `capture.status` exposes `pipeline`, `frameMs`, `overload` and `droppedFrames`.
- **Audio.** A microphone (desktop cpal input, or `"synthetic"` for the test tone) and system
  audio (`systemAudio`; synthetic for the test pattern) are recorded as 16-bit PCM tracks in the
  `.mov` and placed on linked **Capture Audio** / **System Audio** tracks. `micGain` and
  `systemGain` scale each source; `capture.status.levels` carries live peaks. On macOS the system
  audio is captured through ScreenCaptureKit (`crates/platform/src/system_audio.rs`), with the
  application's own output excluded; a refused capture returns a clear error rather than recording
  silence.
- **Cursor effects.** `cursorVisible` (default on), `cursorScale` (0.25–4), `clickHighlight`
  (default on), and `zoomMode` (`"off"`, `"click"`, `"follow"` or `"action"`) with `zoomFactor`
  (1–4) and `zoomDuration` (0.1–5 s) control the cursor, click ripple and zoom. `"click"` pulses the zoom
  around each click; `"follow"` keeps a steady zoom centred on the smoothed pointer, clamped to
  the frame edges; `"action"` zooms on clicks, drags (held while dragging) and, with
  `zoomActionKeys`, key presses. `cursorSmoothing` (0–1 s) smooths the drawn cursor path and
  `cursorIdleHide` (0–10 s, 0 = off) hides the pointer after it stays still. A fourth zoom mode,
  **Manual** in Cursor Effects, plays zooms added after the take on the cursor track.
  `keystrokeCallouts` (default off) draws the latest key press as a callout
  near the bottom centre. Pointer movement is
  sampled during the take (about 30 Hz), and key presses come from the same macOS system event
  tap (US key labels with Cmd/Alt/Ctrl/Shift modifiers; auto-repeats and modifier-only keys are
  skipped); the synthetic test pattern emits deterministic key presses for headless runs and
  tests. The recorded movie holds clean frames: the
  take's Screen clip gets an editable **Cursor Effects** effect holding the packed pointer and key
  events, and the program monitor and every export draw the cursor, click ring, zoom and
  keystroke callouts from it. Change its parameters later in Effect Controls or with
  `effects.setParam` (show cursor, size, click highlight, zoom mode, factor, duration, show
  keystrokes, keystroke duration/style/position/size/opacity, shortcuts only) without re-encoding
  the movie. Keystroke callouts classify modified chords and named special keys as shortcuts so
  **Shortcuts only** can hide plain typing while keeping commands visible. The preview shows the effect
  while recording, including keystroke callouts. Events and keys are also saved in a sidecar
  `<movie>.events.json` (`cursorEvents` and `keyEvents` in the take) and in the recovery manifest
  so recovered takes keep them; the last take records the sidecar path. With automatic sequence
  off the movie is imported without a clip, so only the sidecar holds the events.
- **Segments and recovery.** `segmentSeconds` (default 30, 0 = one file) rotates the recording
  into complete movie files (`Capture 1.mov`, `Capture 1-2.mov`, …). A recovery manifest
  `<first>.take.json` is written atomically after each segment and as soon as the open segment
  starts writing; it is removed after a normal stop imports the take. Each open movie also has a
  small journal `<movie>.partial` recording its track configuration (including codec sample
  entries) and the size, duration and sync flag of every written sample; normal close removes it.
  If the app or machine crashes, `capture.recoveries` lists interrupted takes in the recordings
  folder (`partial: true` and `partialFrames` for the open segment) and `capture.recover` imports
  the complete segments — skipping an unreadable trailing one — and rebuilds the unfinished
  trailing segment from its raw movie bytes and journal (video and PCM audio, MJPEG/H.264/HEVC,
  stopping at the last complete sample when the file was cut short) into a new sequence;
  `discard: true` deletes them, including the unfinished segment and its journal. In the
  **Interrupted takes** list, **Inspect** (`capture.recovery.inspect`) expands the manifest's
  segments with Complete / Recovered partial / Unreadable badges, frame counts and reasons; tick
  the segments to keep and **Recover selected** passes their indices to `capture.recover
  {manifest, segments, partial}` (only those are placed and marker/cursor times are recalculated;
  a missing/unreadable segment is refused or skipped with a reason), while **Discard** asks for a
  confirmation (`capture.recovery.confirm`) before deleting everything. `capture.recovery.inspect`
  is read-only and bounded against corrupt or oversized manifests.
- **Encoding.** `codec` is `"auto"` (hardware H.264 when available, else Motion JPEG), `"mjpeg"`,
  `"h264"` or `"hevc"`; `hardwareEncoding` chooses whether hardware is allowed for an explicit
  codec, and `bitrateKbps` is the target rate. `capture.status` and `capture.stop` report the
  actual `codec`, `encoder` and `hardware`, with `fallbackReason` when a requested codec fell back
  to Motion JPEG. Motion JPEG stays the always-available fallback. The hardware encoder is the
  same VideoToolbox/NVENC/QSV/AMF encoder the export uses.
- **Sequence and destination.** Stopping imports the movie(s) and, with automatic placement on
  (`autoSequence`, default on), either creates a new sequence or appends to an existing timeline:
  - With `targetSequence` empty, a new sequence is created and opened with a **Screen** track,
    optional **Camera** track and one audio track per captured source.
  - With `targetSequence` set to an existing sequence (and `targetTrack` to one of its video
    tracks; empty picks its first video track), the **Screen** clip(s) are appended at the end of
    that timeline on the chosen track and the playhead moves to the new clip. The camera, when
    enabled, goes on the video track directly above the chosen one (a **Camera** track is added
    when the chosen track is on top), and each captured audio source reuses the existing audio
    tracks in order or adds the missing ones. No new sequence is created and the assisted edit is
    skipped, so an existing timeline is never rewritten. A target that is no longer in the project
    or is not a video track is refused when the capture starts.
  - The destination timeline and track are saved with the other capture settings.
  All of it is one undoable step. `autoSequence: false` imports the media only.
- **Location.** Recordings go to Project Settings ▸ Scratch Disks ▸ Captured, else next to the
  project, else `Screen Recordings` in the data or temporary directory, as voice-over recordings do.
  `capture.start` accepts `dir` to choose another folder.

## Shortcuts

`capture.shortcuts` stores system-wide shortcuts for `start`, `pauseResume`, `stop`, `discard`,
`nextScene`, `previousScene` and `marker` (chord strings such as `"Cmd+Shift+9"`; empty turns one
off). `marker` queues `capture.marker` during an active recording (not during countdown/pause). The desktop app registers them with
the framework keymap's global-hotkey set, so they work while FilmCraft is in the background; the
settings dialog reports a refused chord (taken by another app or unsuitable for global use).
`capture.shortcuts.get` reads the saved set.

## Assisted edit

`capture.settings` `assistCutPauses` (with `assistPauseSeconds`), `assistCutSilences` (with
`assistSilenceSeconds`), `assistDenoise` (with `assistDenoiseAmount` and `assistDenoiseOn` =
`microphone` / `system` / `both`), `assistNormalize`, `assistCaptions` (with
`assistCaptionStyle` and `assistHighlightColor`), `assistVertical` (with `assistVerticalWidth` /
`assistVerticalHeight`) and `assistChapters` turn on the assisted edit, which also runs
automatically after a capture stops when one is on; `capture.assist` runs it on the active
sequence. Each step reports `done`, `skipped` or `error` in the result; the step order is cut
pauses, cut silences, audio cleanup, chapters, captions, vertical reframe:

- **Cut pauses** analyses the sequence at about four samples per second (at most 500 low-resolution
  frames) for stretches where the picture barely changes, no pointer/key event occurs and the
  audio is below the threshold (default −45 dBFS); it keeps `keepSeconds` at edges, refuses to
  delete the whole sequence, and ripple-deletes the ranges in one undo step. The generic commands
  `sequence.detectPauses` / `sequence.removePauses` take `minSeconds`, `keepSeconds`,
  `motionThreshold` and `audioThresholdDb`; Preview/Remove buttons in the take tools use the same
  omission. Cursor events stay on media time, so they remain aligned after the ripple.
- **Audio cleanup** adds a `DeNoise` effect (`amount` 0–100, default 40) to the selected captured
  audio tracks (`assistDenoiseOn`) and/or normalizes clip gain to −16 LUFS (target overridable)
  using the measured integrated loudness; silent clips report `normalizeSkipped` instead of
  claiming success. `capture.audio.cleanup {clip?, denoise?, amount?, normalize?, on?, target?}`
  runs the same edit on the take's audio clips. There is no new DSP: both reuse the existing
  DeNoise effect and loudness measurement used by Essential Sound.
- **Cut silences** analyses the sequence's audio (mono 16 kHz, RMS threshold −45 dBFS, shortest
  `assistSilenceSeconds`, 0.15 s kept at each edge) and ripple-deletes the silent spans on all
  tracks. The generic commands `sequence.detectSilence` and `sequence.removeSilence` expose the
  same detection for any sequence.
- **Automatic captions** transcribes the capture's media (`transcript.generate`, using the
  installed transcriber or Whisper model), creates a caption track (`transcript.createCaptions`)
  and applies the chosen animated style and highlight colour (`captions.setStyle`). Without a
  speech recogniser the step reports the error from `transcript.generate`.
- **Vertical reframe** creates a new sequence (`<name> (Vertical)`) at the chosen size, copies the
  clips and audio tracks, scales the picture to cover the vertical frame and adds Motion position
  keyframes following the recorded cursor events. `capture.vertical` creates one from the active
  sequence directly.
- **Chapters** adds markers named `Part 1`, `Part 2`, … at the starts of the sequence's clips.

## Layouts, exports and retouch audio

Capture layouts (`capture.layouts`) come with four built-ins: **Screen + camera corner**,
**Side by side**, **Vertical with camera** and **Clean full screen**. Applying one normalises the
sequence size (if it names one), places each clip on the Screen track with Motion, applies
`capture_frame` corners/margins to Screen and Camera clips and hides or places the Camera track in
one undo step; media is never re-encoded. `capture.layout.save {name}` stores the active take's
placement as a user layout (32 at most, validated/clamped), `capture.layout.remove {id}` removes
user layouts and refuses built-ins. Applying layouts is disabled while recording.

`capture.exportGif {clip?, inSeconds?, outSeconds?, fps?, width?, height?, path?}` exports a
bounded clip range (default the full clip, at most 120 s) through the existing GIF export job:
default 640 px wide at the take aspect, 15 fps, default path beside the take or in the configured
export folder, progress and cancel via `jobs.list`/`jobs.cancel` and `wait: true` supported.
`capture.thumbnail {clip?, timeSeconds?, path?, width?, format?, setAsPoster?}` renders a PNG/JPEG
still at a clip-local time (default 10% of the take) with a bounded width and can set the take
media's poster frame.

`capture.audio.cleanup` applies DeNoise and/or normalization to the capture's audio clips in one
undo step; `capture.audio.duckMusic {clip?}` finds Music/Ambience clips overlapping the take,
types them if needed and calls the existing `essentialSound.generateDucking` so the music ducks
under the capture's voice (keyframes remain editable in Essential Sound). Non-destructive:
effects and keyframes live on the clips, survive save/open and undo/redo; limit: DeNoise reduces
noise with the existing effect and does not promise to remove very loud noise, and silent clips
are reported as skipped by normalize.

## Platform capabilities

`filmcraft_platform::capture_support::capabilities()` reports what is usable per capability with a
reason when not, and `capture.status` reports `matteAvailable`/`matteReason`. Today:

- **macOS:** ScreenCaptureKit display/window capture, system audio, AVFoundation camera, cursor
  and click/key event taps, global shortcuts, frontmost-application and window-title scene
  triggers and the Metal/VideoToolbox zero-copy pipeline are implemented. Camera person matte
  segmentation (Vision) is not linked in this build: the switch is disabled with that reason and
  synthetic matte tests cover the pipeline; no real-camera
  benchmark numbers have been measured on a camera-less host (see
  [performance.md](performance.md#capture-gpu-pipeline-macos)).
- **Windows:** the engine traits, synthetic source/audio/camera and software/H.264 fallbacks work;
  native screen/window capture (Windows Graphics Capture/DXGI), WASAPI system audio, Media
  Foundation camera, low-level cursor/key observation and global `RegisterHotKey` shortcuts are
  not implemented yet and are reported unavailable with that reason instead of offering dead
  switches. The export encoders (NVENC/QSV/AMF) remain available for export.
- **Linux:** synthetic capture works; native PipeWire/xdg-desktop-portal or X11 screen capture,
  PipeWire monitor system audio, V4L2 camera, X11/Wayland pointer-key observation and global
  shortcuts are not implemented yet and are likewise reported unavailable with reasons. VA-API /
  NVDEC decoders and export encoders remain available.
- **Camera matte, active-application triggers and flattening** are unavailable with explicit
  reasons as described above; no unsupported feature is reported as done.
- `cargo run --release -p filmcraft-platform --example capture_bench -- --help` lists the
  benchmark options (`--camera-device`, `--width/--height/--fps`, `--codec`, `--matte`,
  `--scenes`, `--json`, `--seconds`); with no camera device it says so and measures the display
  path without inventing camera numbers.

## Commands

`capture.sources`, `capture.scenes`, `capture.scene.activate`, `capture.settings`, `capture.start`,
`capture.pause`, `capture.resume`, `capture.stop`, `capture.status`, `capture.shortcuts`,
`capture.shortcuts.get`, `capture.recoveries`, `capture.recovery.inspect`, `capture.recover`,
`capture.assist`, `capture.vertical`, `capture.marker`, `capture.take.trim`,
`capture.overlay.*`, `capture.annotation.*`, `capture.cursor.*`, `capture.presets`,
`capture.preset.*`, `capture.layouts`, `capture.layout.*`, `capture.exportGif`,
`capture.thumbnail`, `capture.audio.cleanup`, `capture.audio.duckMusic`, `capture.camera.matte`,
`sequence.detectSilence`, `sequence.removeSilence`, `sequence.detectPauses`,
`sequence.removePauses` are documented in [control-protocol.md](control-protocol.md).

## Not built yet

These remain unavailable and are reported with a reason rather than offered as switches that do
nothing:

- **Native capture on Windows and Linux** beyond the synthetic source, synthetic audio/camera and
  software/H.264 fallback: Windows Graphics Capture/Media Foundation/WASAPI/RegisterHotKey and
  Linux PipeWire/xdg-desktop-portal/V4L2/X11 or Wayland input are not implemented; see **Platform
  capabilities**.
- **Camera person matte segmentation** on real cameras: the sidecar/renderer/effect path, camera
  options and synthetic backend are implemented, but the macOS Vision segmentation binding is not
  linked in this build and other systems have no backend; the switch is disabled with the reason.
- **Automatic scene triggers by window title or on non-macOS hosts**: macOS matches the frontmost
  application; window titles and Windows/Linux active-window bindings are not available yet.
- **Flattening a composition to rendered media** (see [compositing.md](compositing.md)); export the
  sequence or a frame instead.
