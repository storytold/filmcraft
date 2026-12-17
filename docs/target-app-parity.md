# Parity with Adobe Premiere Pro

> **Last reviewed:** 2026-11-15 · **Last updated:** 2026-11-15 · **Change:** minor (FilmCraft v0.20.0 and v0.20.1 (Flatpak updater fix); ProRes decode and encode, MP3 decode and encode, VP8 and MJPEG decode, Ogg audio, containers, exact time formats and EDL reading and writing now come from craft-libs; export names the encoder that ran and when hardware encoding fell back to software (#3952), APV 4:4:4 exports carry full-resolution chroma (#4656) and resampled audio no longer depends on where a read starts (#4710); narration ships natural voices in official packages (#2318, #3773); the scrub playhead no longer waits for the audio device (#2633); graphics start tries each mode in a child process and falls back to the integrated GPU when the chosen adapter cannot draw to the window (#2553, #2581, #2634); Project panel Reveal in Project scrolls to the source clip and restores a sideways-scrolled list (#4760); update prompts open release notes through the desktop host and the updater reports installing, ready, installed and failed; project files are capped at 256 MiB on every read; interchange, still and animated decode, audio buffers, mixer graphs, AV1/HEVC/MPEG-2 decoding, pin chains and CFB storages take bounded work; screenshots, session logs and voice-over takes use private temp folders; CI runs a nightly release dry run, clippy and tests for Windows-only crates, and Harden-Runner on every job; percentages and hours not re-measured) · **Target:** Adobe Premiere Pro 2026 (26.5.2, macOS)

> **Last reviewed:** 2026-10-10 · **Last updated:** 2026-11-08 · **Change:** minor (AVI import #650, E-AC-3 decode #647 and Russian menus #610 no longer counted as missing; percentages and hours not re-measured) · **Target:** Adobe Premiere Pro 2026 (26.5.2, macOS)

> **Naming update (2026-11-08):** First-party feature labels now follow the selected ArtCraft naming scheme in [PR #1880](https://github.com/storytold/filmcraft/pull/1880). Capabilities, estimates and parity scores were not re-measured.

The authoritative assessment of how close FilmCraft is to Premiere Pro, and how much work is left.
[ROADMAP.md](../ROADMAP.md) summarizes it; [gaps.md](gaps.md) lists every shortfall one at a time.
The deep checklists are [file-format-parity.md](file-format-parity.md),
[codec-parity.md](codec-parity.md), [hardware-parity.md](hardware-parity.md),
[ui-parity.md](ui-parity.md) and [localization-parity.md](localization-parity.md).

## Headline

| | Value | Kind |
|---|---|---|
| **Feature breadth** | **~86%** | Partly measured: menus 92% (label diff, below), effects / transitions / audio effects 100% (unit tests); the other areas are estimated |
| **Ready for real work** | **~56%** (range 51–61%) | Estimated depth per area, combined with written weights ([formula](#three-readiness-numbers)) |
| **Mainstream practitioner** | **~55%** | Weekly editing areas only, with written discounts ([method](#mainstream-practitioner)) |
| **Essentials user** | **~60%** | Core features at default settings, with written discounts ([method](#essentials-user)) |
| **Stage** | **alpha** | ~19 points and ~400–700 h from beta, and beta also needs `.prproj` import ([why](#stage)) |
| **Remaining to beta** | **~400–700 Opus 5.5 agent-hours** | Estimated, calibrated below |
| **Remaining to full parity** | **~1,550–2,750 Opus 5.5 agent-hours** (to ~95%: ~1,450–2,600) | Estimated; ~70% parallelizes |
| Codebase (measured 2026-10-10) | 45 crates + 3 apps, ~343,000 lines of Rust, 2,520 `#[test]` functions, 1,098 commits, 268 merged PRs, 69 authors | `git`, `gh`, `grep` |

The previous estimate (2026-10-05) was breadth ~87%, ready ~50–60%, and "~210–325 agent-hours to
100%". The breadth figure is one point lower now because this pass counts the file formats Premiere
lists and we lack (WMV, camera RAW, EXR / DPX / PSD stills, `.prproj`, DVD / Blu-ray / DCP
export) rather than only the formats we have. The hours went up because the old figure covered the
checklist only and left out plugins, AI, localization, `.prproj` and the depth work that 188 open
issues now document. That is new evidence, not drift: see [Calibration](#calibration).

## What we measured against, and how

- **Target:** Adobe Premiere Pro 2026, version **26.5.2** (Spotlight `kMDItemVersion` of the
  installed `/Applications/Adobe Premiere Pro 2026`), plus Adobe Media Encoder 2026 for export.
- **Menus (measured).** The maintainers' native menu-bar dump of Premiere 26.5.2
  (`plan/premiere/menus.json`, taken 2026-09-30 through System Events; local only, never
  committed) has 433 leaf items. Removing Adobe-cloud, account, help, macOS system and
  recent-file entries leaves 375. A label match against the string literals of `crates/engine`,
  `crates/ui-egui`, `crates/edit` and `crates/project` finds **338 of 375 (90.1%)**; of the 37
  misses, 9 are dynamic or system items (About, AutoFill, Dictation, Emoji, window names), so
  in-scope coverage is **338 / 366 ≈ 92%**. Real misses: Spelling (2), Render and Replace /
  Restore Unrendered, Enhance Speech toggle, Auto-Tag Audio Types, Auto Reframe Sequence, Generate
  / Reassociate Source Clips, Project Shortcut, Refresh All Projects, Export Selection as Premiere
  Project, 5 workspaces (Essentials, Metalogging, Prelude, Starter, Text-Based Editing),
  Audio Clip / Track Effect Editor, Sequence Index, AI Models and Collaboration settings, UXP /
  Exchange plug-in entries. A label match is presence only, and can over-count (a label that
  exists in a different place); it is a lower bound on misses, not proof of behaviour. The script
  was ad hoc; `cargo xtask parity` now measures the shipped menu bar against the snapshot,
  reporting presence and placement separately (not yet re-run for this figure); the other areas
  are gap [G7](gaps.md#g7-no-measured-parity-tool-in-ci).
- **Effects (measured by tests).** `premiere_26_video_effects_catalogue`,
  `premiere_audio_set_is_complete_and_foldered` and `premiere_26_transition_tree` check the
  catalogue against Premiere's Effects panel: video effects 93/93 (+Legacy, Obsolete), audio
  effects 53/53, video transitions 84/84 (+21 Legacy), audio transitions 3/3. Beyond Premiere we
  ship a 360 re-cut (Immersive Video ▸ Sphere Reframe), recreated from the vendor
  plugin's parameter surface, ranges and presets included: FOV Control runs 1° to 178° and
  Distortion Control 0 to 1.8, the derived Frame Range covers part of that travel and carries no
  stopwatch, Pan/Tilt/Roll hold any number of turns, and Fov Preset writes the four rows the plugin
  names - TinyPlanet (98, 155°, 1.0, aimed at the nadir), MegaView (76, 88°, 0.95), UltraWide (73,
  79°, 0.95) and Dewarp (52, 100°, 0.4). The lens itself is measured too, not only its
  parameter list, at thirteen of the plugin's own end-points: FOV 79 / 88 / 100 / 155 at Distortion 0,
  0.4, 0.95, 1.0 and 1.8, in either Projection mode, one of them aimed 45 degrees off centre and two of
  them Tiny Planet. Each was registered against the source sphere by tracing the room's straight wall
  seam, its near corner, the doorway into its alcove and the line the ceiling makes down the picture, and
  each was rendered by FilmCraft through its control channel and scored against the same 622x350 crop.
  What the plugin's engine library ships is the construction, not a pace: the pass that cuts the frame is
  carried in it as a plain string of GPU source.
  Distortion Control is a *distance* measured in sphere radii, and the pass back-projects every frame
  point twice: once through a rectilinear window seen from an eye pushed that many radii back along the
  view axis, and once through a generalised Panini - a cylinder of unit radius standing the same
  distance behind the sphere's centre, with the frame's window widened to the arc that eye then covers
  and one focal shared by both axes of it. The Projection row picks which of the two a pixel reads, and
  that is the whole difference between the two modes: "No Distortion" is the cylinder, whose meridians
  and whose verticals both draw straight the way a panorama head's do, and "Distortion" is the
  displaced eye, which leans a receding vertical as perspective leans it and, once the frame reaches
  far enough round the sphere, brings the sphere's far side into view at all: the whole of the Tiny
  Planet look. Because both readings start from the same window and the same stand-off they agree along
  the frame's axes and wherever the sphere's equator crosses it, and at Distortion 0 they are one lens,
  cutting exactly the angle FOV Control names. The two fitted constants this used to rest on, a reach
  growth of `1 + 1.4 x the control` and a tangent share of the longitude run, were standing in for that
  geometry on either side of it and are gone; what they bought is now a consequence of where the
  cylinder and the eye stand.
  All thirteen end-points agree to 0.42-1.31 grey levels of mean absolute difference over the whole
  picture, with the wall seam, near corner, doorway jamb and ceiling line each landing on the plugin's
  own pixel and the rise of its wall-floor junction repeated to within 0.4 degrees - so the Tiny Planet
  disc's size is no longer an open question either. The last of the thirteen to fall in line taught a
  rule rather than a number. Where its stand-off puts the eye outside the sphere, a ray further off the
  axis than `asin(1 / distance)` misses the sphere clean, and the plugin paints black there rather than
  clamping the pixel to the rim, so the frame closes into a circle of picture in a field of black: its
  own end-point at FOV 88, Distortion 1.8 is 39.6% black, ours 39.3%, at the same radius. Past that
  radius the cylinder's widened window has no solution across most of the frame, so the eye alone reads
  it whichever row the project holds - which is why the plugin greys its Projection row out above 1.2,
  having let it be edited up to there. We keep the row editable to the control's 1.8 and honour it while
  both readings still have a picture to show; that is the one visible difference left in this lens.
  Two differences stay open. #4931 names three looks beyond the four presets here (a crystal ball among
  them) that only the vendor's standalone app offers and nobody has pinned down yet, and the plugin's
  host makes one further derivation of the field once the eye stands outside, reaching it through the
  menu's own aspect and a second width limit - which lands, as far as we have measured, on the same
  circle of picture this law draws.
`cargo xtask
  parity --area effects|transitions` measures the shipped catalogue against a reference list too
  (presence and folder placement, [G7](gaps.md#g7-no-measured-parity-tool-in-ci)).
- **The installed app (file names and listings only, per [clean-room.md](https://github.com/storytold/craft-contrib/blob/main/standards/clean-room.md); nothing
  inside the bundle was opened or read).** `Contents/Resources/*.lproj`: de, en, es, fr, it, ja,
  ko, pt, ru, zh_CN (10 UI languages). `Contents/MediaIO/systempresets/` folder names are
  four-character exporter / codec codes: JPEG, QuickTime, MP3, PNG, Windows Media, AIFF, AVI,
  BMP, DPX, TIFF, Targa, WAV, HEVC, MPEG-2 / DVD / Blu-ray, MXF (JPEG 2000, DNx, P2, XDCAM HD,
  AS-10, AS-11), MP4 / AAC / H.264 / H.264 Blu-ray, FLV, uncompressed AVI, DCP, GIF, raw PCM,
  OpenEXR. `Contents/Frameworks` names show what it decodes natively: ARRIRAW (ARRI Image SDK),
  RED R3D, Sony RAW, Canon RAW (`CrmSdk`), Codex HDE, DNx SDK, JPEG XS, JPEG 2000 (Kakadu),
  DV100, MPEG-4 Part 2, OMF (`Pro4OMF`), AAF, LTC timecode, C2PA content credentials, and an ONNX
  runtime for its AI features. `PlugIns` lists OpenEXR, Radiance and RED / MXF XMP handlers.
- **Our side:** this repository on `origin/main` at `98ba9ac` (2026-10-10): code, crate READMEs,
  tests, `docs/performance.md` benchmarks, and the 188 open / 118 closed GitHub issues (user
  reports from releases 0.2–0.5).
- **Public documentation:** Adobe's "What's new" and release notes for 26.0–26.3 (Object Mask,
  redesigned mask tools, R3D NE, OpenTimelineIO, GPU thumbnails, 4:2:2 10-bit hardware decode on
  NVIDIA Blackwell), and Adobe's published lists of supported file formats and GPU / hardware
  acceleration.
- **Not done in this pass:** running Premiere side by side on shared projects. No rendering or
  behaviour of ours is compared with Premiere's output automatically yet ([G1](gaps.md#g1-nothing-compares-our-output-with-premieres)).

## Weights

Feature areas carry 70% of "ready for real work", cross-cutting qualities 30%. Weights reflect
what a working editor uses daily: the timeline first, then media, effects and panels.

| Group | Weight |
|---|---|
| Editing, timeline, trimming, multicam | 20% of features |
| Effects and transitions | 12% |
| Media import and codecs | 12% |
| Audio | 10% |
| Panels and UI fidelity | 10% |
| Colour | 8% |
| Graphics, titles, captions | 8% |
| Export and delivery | 8% |
| Project files and interchange | 8% |
| Preferences and project management | 4% |
| *Cross-cutting:* hardware and performance | 10% of overall |
| Stability | 8% |
| Platforms | 5% |
| Plugins and ecosystem | 5% |
| AI features | 2% |

Feature breadth weights the same ten feature areas only (cross-cutting qualities have no
"exists / doesn't" count).

## By feature area

Breadth = does it exist. Ready = depth, correctness, fidelity, robustness. Hours = Opus 5.5
agent-hours to close the area to Premiere, sequential.

| Area | Weight | Breadth | Ready | Hours | Evidence | Detail |
|---|---|---|---|---|---|---|
| Editing, timeline, trimming, multicam | 20% | ~90% | ~70% | 80–140 | Edit algebra, trim modes, Trim Monitor, multicam with audio sync, Premiere default keyboard (143 commands), Source playback and range dragging (10-08). Open: ripple-delete of a gap by column (#668), Backspace on gaps (#648), clip stretching (#653), deselect on empty space (#683), new tracks by dragging media (#483), Escape cancelling drags (#580 fixed), time remapping (#510), effects on a whole track (#623) | [ui-parity.md](ui-parity.md) |
| Effects and transitions | 12% | 100% (measured) | ~60% | 80–140 | Every effect exists; Warp Stabilizer is 2-D, Auto Reframe approximate, Morph Cut morphs with optical flow but without face tracking (#805); Optical Flow time interpolation is motion compensated on the CPU (#780). 34 effect ids run on the GPU against ~82 of Premiere's ~92 marked Accelerated. No Object Mask (26.0, AI). | [hardware-parity.md](hardware-parity.md) |
| Media import and codecs | 12% | ~75% | ~60% | 150–250 | Own bit-exact decoders for H.264, HEVC, VP9, AV1, ProRes, DNx, APV, MPEG-2, AAC, AC-3, Opus. But no interlaced or 4:4:4 H.264 and no HEVC 4:4:4 in software ([G3](gaps.md#g3-interlaced-and-444-camera-media-needs-hardware)); no camera RAW (R3D, ARRIRAW, BRAW, Sony RAW, Canon RAW, ProRes RAW, #345, #383); E-AC-3 plays its 5.1 core only (#647), no WMV, DV, XAVC / P2 metadata; Sony start timecode (#460) | [codec-parity.md](codec-parity.md), [file-format-parity.md](file-format-parity.md) |
| Audio | 10% | ~88% | ~65% | 50–90 | Mixer graph, automation, all 53 effects, Essential Sound, 5.1, voice-over, Remix, multi-stream container audio (#361). Device and playback reports: crackle / cut-outs (#336, #410, #602, #605, #617); Enhance Speech is DSP, not a model; ALSA fallback fixed (#254) | |
| Panels and UI fidelity | 10% | ~88% | ~60% | 120–200 | All main panels. Missing: on-screen transform handles in the Program monitor (#639), Effect Controls keyframe zoom / divider / row lines (#640–#645), docking rearrangement (#493), multi-monitor windows (#466), filmstrip thumbnails (#614), marquee in Project panel (#578) | [ui-parity.md](ui-parity.md) |
| Colour | 8% | ~90% | ~70% | 40–70 | Color Grading complete incl. scopes, LUTs, colour management, HDR export. Color Grading on the GPU covers basic, creative and vignette only; HDR-aware Color Grading maths, macOS EDR display, D-Log M; a Color Grading report (#628) | |
| Graphics, titles, captions | 8% | ~85% | ~65% | 50–90 | Text engine with shaping and bidi, shapes, gradients (#514), our `.fcgt` templates (`.mogrt` refused by design), rolls / crawls, all caption formats. Arabic titles reported broken (#395); no 608/708 embedding in the video stream | |
| Export and delivery | 8% | ~80% | ~65% | 60–110 | H.264 (own encoder), HEVC through hardware only, ProRes, DNxHR, APV, MXF OP1a / OP-Atom, image sequences, GIF, WAV / AIFF, presets, queue, GPU export rendering (#421). Missing: AV1, MPEG-2 / DVD / Blu-ray, DCP, JPEG 2000 / XS MXF, AS-10 / AS-11, XDCAM HD, EXR / DPX / Targa sequences, MP3, AAC-only audio, ProRes 4444 in the UI (#342), interlaced, smart render; bitrate target missed (#371) | [file-format-parity.md](file-format-parity.md) |
| Project files and interchange | 8% | ~70% | ~45% | 90–160 | `.fcproj` with migrations, auto-save, recovery; FCP7 XML, FCPXML, AAF, OMF, EDL, OTIO, ALE. **Premiere's own `.prproj` is import only** (the main beta blocker); AAF / OMF never validated in Media Composer / Pro Tools; XML import of a Premiere sequence took 97 s (#461) | [file-format-parity.md](file-format-parity.md) |
| Preferences and project management | 4% | ~80% | ~65% | 20–40 | 16 Settings categories, most wired; Project Manager, proxies, Link Media; Media Manager limits (#411); images as proxies (#451) | |
| **Features, weighted** | 100% | **~86%** | **~64%** | **740–1,290** | | |

## By dimension

| Dimension | Ready | Hours | Doc |
|---|---|---|---|
| Features (editing, effects, colour, audio, graphics, export settings, preferences) | ~66% | 350–620 | this file |
| UI / UX fidelity | ~60% | 120–200 | [ui-parity.md](ui-parity.md) |
| File formats (containers, project, interchange, captions, stills) | ~60% | 140–240 | [file-format-parity.md](file-format-parity.md) |
| Codecs (decode and encode, fidelity, camera media) | ~60% | 150–250 | [codec-parity.md](codec-parity.md) |
| Hardware acceleration (decode, encode, GPU effects, I/O devices) | ~45% | 120–200 | [hardware-parity.md](hardware-parity.md) |
| Localization (12 key languages) | ~35% of Premiere's set; 9 of 12 key languages near-complete | 150–230 | [localization-parity.md](localization-parity.md) |
| Performance (beyond hardware) | ~55% | 60–120 | [performance.md](performance.md) |
| Stability | ~45% | 60–120 | [gaps.md](gaps.md#g4-crashes-at-start-up-and-no-macos-test-ci-on-pull-requests) |
| Platforms | ~60% | 50–90 | [gaps.md](gaps.md#g9-windows-and-linux-at-run-time) |
| Plugins and ecosystem | ~5% | 200–400 | [gaps.md](gaps.md#g11-no-plugin-hosting) |
| AI features | ~25% | 150–300 | [gaps.md](gaps.md#g12-ai-features) |
| **Total** | **~56%** | **~1,550–2,750** | |

Dimension hours are disjoint (the feature row excludes UI, formats and codecs), so they add up.
Evidence for the cross-cutting rows:

- **Hardware ~45%.** Hardware decode exists on all three desktop OSs (VideoToolbox incl. VP9 and AV1; Media
  Foundation / D3D11 incl. VP9 and AV1; VA-API for H.264 / HEVC / VP8 / AV1 and NVDEC for H.264 / HEVC / VP8 on Linux). Hardware
  encode: VideoToolbox H.264 / HEVC 8-bit; NVENC H.264 (Windows, Linux) and HEVC incl. Main 10 HDR
  (Windows). Missing against Premiere: Intel Quick Sync and AMD encoders, 10-bit HEVC on macOS,
  ProRes hardware, zero-copy upload, ~48 of Premiere's accelerated effects, external video I/O,
  control surfaces. Detail: [hardware-parity.md](hardware-parity.md).
- **Performance ~55%.** 4K H.264 / HEVC play with no dropped frames with hardware decoding (M4
  Pro); GPU export is 2.4–3.2× faster on effects-heavy timelines; AV1 software decode is still
  slow and 8K is not real time. Users on 0.5.0 report constant lag and ~100% CPU (#523, #525) and
  a CPU fallback adapter rendering everything in software (#632).
- **Stability ~45%.** Never-crash rules enforced by lints; hostile-input fuzzing; a graphics
  start-up fallback on Windows and Linux, and on Windows a test start in a child process that moves
  past a hanging driver (#820, #4616, #4617). `cargo xtask ci` runs on Linux for every pull
  request, and Windows runs the tests of the crates with Windows-only code (#4649). But Windows 11
  start-up reports are still open (#380, #582), with a generic "keeps crashing" (#687), and **no
  pull-request workflow runs the tests on macOS**. The macOS 12 launch crash (missing VideoToolbox
  symbol, #468) is fixed in 0.6.0 (#673), awaiting the reporter.
- **Platforms ~60%.** Releases for macOS, Windows (x64, ARM64), Linux (AppImage, Flatpak, deb,
  tar) and FreeBSD; Linux is something Premiere doesn't run on at all. Runtime testing is still
  mostly macOS; Windows and Linux reports dominate the issue list. The web build runs but its shell
  is incomplete. No mobile.
- **Plugins ~5%.** No VST3 / Audio Units, no OpenFX, no Premiere / After Effects plug-in API, no
  UXP panels (#325). Needs an owner decision (FFI). MCP, CLI and the control channel are ahead of
  Premiere's scripting.
- **AI ~25%.** Speech to text (local Whisper, model downloaded on first use); text-to-speech
  narration with Kokoro-82M landed 10-10 (#278, beyond Premiere); scene edit detection; Enhance
  Speech and Auto Reframe are DSP / heuristics. Missing: Object Mask (#406, #694), Generative
  Extend, media-intelligence search, caption translation, auto colour.

## Three readiness numbers

| Audience | Ready % | Opus 5.5 agent wall-clock hours to ~95% | Work that dominates |
|---|---|---|---|
| Full target (ready for real work) | ~56% | ~1,450–2,600 (~70% parallelizes) | Plugin hosting, AI models, localization incl. RTL / Devanagari, camera RAW and delivery codecs, `.prproj`, hardware acceleration, UI fidelity |
| Mainstream practitioner | ~55% | ~500–850 (~65% parallelizes) | `.prproj` import (60–120), UI fidelity (120–200), stability and PR CI (40–80), interlaced and 4:4:4 camera decode (not estimated yet), playback / hardware (60–100), import and export gaps (60–100) |
| Essentials user | ~60% | ~180–350 (~60% parallelizes) | Launch crashes on Windows / Intel graphics and pull-request CI (40–80), discoverability and timeline friction (60–110), playback lag (30–60), common import gaps (20–40), audio devices (15–30) |

Hours per audience are calibrated like the rest (one hardware backend ~3–5 h, one encoder ~4–8 h, a
whole-interface language ~4–8 h, ~4–5 h per breadth point, depth work ~1.5–2× that). The
audiences nest, so essentials ≤ mainstream ≤ full: the essentials work is a subset of the
mainstream list, which is a subset of the full list. Needs a human: the plugin decision and AI
models (full only), native-speaker review (full only), Avid / Pro Tools validation (mainstream
and full), Windows / Intel test machines (all three).


All three use the depth ("Ready") estimates of the [feature areas](#by-feature-area); they differ in
which areas count and how they are discounted. The stage follows the first one and the
[core-workflow gate](roadmap.md#alpha-gate).

### Ready for real work (full target)

Written formula: 0.70 × (feature areas, weighted as in [Weights](#weights)) + the cross-cutting
rows, each weight × its percent.

- Feature areas: 0.20×70 + 0.12×60 + 0.12×60 + 0.10×65 + 0.10×60 + 0.08×70 + 0.08×65 + 0.08×65
  + 0.08×45 + 0.04×65 = **63.1%**, × 0.70 = 44.2 points.
- Cross-cutting: hardware and performance 10% × 45, stability 8% × 45, platforms 5% × 60,
  plugins 5% × 5, AI 2% × 25 = 4.5 + 3.6 + 3.0 + 0.25 + 0.5 = **11.9 points**.
- Total **56.0% ≈ ~56%** (range 51–61%). Earlier in this pass the
  headline said ~55% (range 50–60%): the same inputs, rounded down by judgement instead of
  computed. Nothing in the evidence changed; the number moved only because the arithmetic is now
  written out. The stage is unaffected (still alpha; beta needs ~75% and `.prproj`).

### Mainstream practitioner

A typical professional editor's week: cut, trim, colour, mix, title, caption and deliver, on
their own machine, exchanging projects with Premiere users. Excluded: plugins, generative and cloud
AI, Team Projects / Productions, control surfaces and external I/O, other interface languages.
Depth here is judged on what that editor actually uses inside each area, so it is higher than the
full-area depth (e.g. the ~20 common effects rather than all 93 and their approximations).

| Area | Weight | Depth | Why |
|---|---|---|---|
| Editing and trimming | 28% | 80% | Insert / overwrite, ripple / roll / slip / slide, razor, J/K/L, markers, multicam all work; gap deletion (#648, #668) and deselect (#683) are friction |
| Importing everyday footage | 14% | 65% | Phone and camera H.264 / HEVC (8- and 10-bit, 4:2:0 and 4:2:2, progressive), ProRes, DNx, MXF open; interlaced and 4:4:4 H.264 do not ([G3](gaps.md#g3-interlaced-and-444-camera-media-needs-hardware)); WMV and DV missing |
| Common effects and transitions | 9% | 75% | Color Grading, Transform, Crop, blurs, Cross Dissolve, keys exist; Warp Stabilizer is 2-D, Object Mask missing |
| Colour (Color Grading, scopes, LUTs) | 9% | 80% | Complete, parity-tested CPU / GPU; curves / wheels on CPU |
| Audio (levels, Essential Sound, loudness, ducking) | 11% | 75% | Complete; audio-device reports off macOS |
| Titles and captions | 7% | 75% | Text, shapes, templates, SRT / SCC / VTT; `.mogrt` not read by design |
| Export with presets | 9% | 75% | H.264, HEVC (hardware), ProRes, DNxHR, presets, queue; bitrate miss (#371) |
| Save, reopen, auto-save, relink, proxies | 4% | 80% | Atomic saves, migrations, recovery, Link Media |
| Playback speed on their machine | 9% | 65% | 4K H.264 / HEVC real time with hardware decode on macOS; lag / CPU reports (#523, #525); a source slower than real time drops frames instead of freezing the Program monitor (#2696) |
| **Weighted depth** | 100% | **74.8%** | |

Discounts for what still stops real work:

- **Interaction fidelity ×0.90:** about 40 open UI issues; no transform handles in the Program
  monitor (#639); Effect Controls keyframe zoom / divider (#640–#645); docking (#493).
- **Stability on real machines ×0.92:** current macOS on Apple silicon is solid, but Windows 11
  start-up reports (#380, #582) and crash reports such as #687 are still open, and pull requests run no tests on macOS and
  only part of the suite on Windows.
- **File exchange with Premiere users ×0.88:** `.prproj` does not open (colleagues send
  projects, not XML); AAF / OMF never validated in Avid / Pro Tools; FCP7 XML / OTIO do work.

74.8 × 0.90 × 0.92 × 0.88 = **54.5% ≈ ~55%.** It is not higher than the full number, unlike most
Craft apps: the parts the mainstream number leaves out (plugins, AI, localization) weigh only
~12% in the full number, while the three discounts hit exactly what a working editor meets every
week. Raising it means fixing [G2](gaps.md#g2-premieres-prproj-cannot-be-opened),
[G3](gaps.md#g3-interlaced-and-444-camera-media-needs-hardware),
[G4](gaps.md#g4-crashes-at-start-up-and-no-macos-test-ci-on-pull-requests) and
[G8](gaps.md#g8-ui-fidelity-monitor-handles-effect-controls-docking).

### Essentials user

Someone who imports phone or camera clips, puts them on a timeline, trims, adds a title, music and
a dissolve, and exports an MP4 with the default preset. Excluded: everything above that the
mainstream number excludes, plus advanced options, multicam, colour grading beyond presets,
interchange and pro formats.

| Feature | Weight | Depth | Why |
|---|---|---|---|
| New project, import clips | 15% | 80% | Drag-and-drop and Import work for phone MP4 / MOV (H.264, HEVC); MKV multi-audio (#601) fails |
| Put clips on the timeline, arrange | 15% | 85% | Drop to timeline (#517), snapping, tracks; new tracks by dropping missing (#483) |
| Trim, split, delete | 15% | 80% | Razor, trim, ripple delete; Backspace on gaps (#648) and deselect (#683) confuse |
| Undo / redo | 5% | 95% | Snapshot undo for every command; each History panel step shows its tool or command icon |
| Titles | 10% | 75% | Type tool, templates; Arabic text broken (#395) |
| Transitions (cross dissolve) | 5% | 85% | Drag on, resize (#503) |
| Music and volume | 10% | 75% | Clip volume, fades, meters; device issues off macOS |
| Playback | 10% | 70% | Smooth on current Macs; lag / CPU reports on 0.5.0 (#523, #525) |
| Export MP4 with the default preset | 10% | 80% | Own H.264 + AAC, Quick Export |
| Save and reopen | 5% | 85% | `.fcproj`, auto-save, recovery prompt |
| **Weighted depth** | 100% | **80.0%** | |

Discounts a beginner actually hits:

- **Launch and stability ×0.88:** the beginner's machine is often a Windows laptop with Intel
  graphics; Windows start-up reports are still open there (#380, #582). The older-Mac launch crash
  is fixed in 0.6.0 (#468, awaiting the reporter; #655 and #661 are closed), and the Intel UHD
  crash is fixed too (#512, by #2139).
- **Discoverability and UI clarity ×0.90:** a dense Premiere-style interface with no guided start;
  reports about deselecting, deleting gaps and transitions controls (#683, #648, #577).
- **Opening files people send them ×0.95:** phone and web video mostly opens; FLAC-in-MP4 (#603) and
  MKV multi-audio (#601) do not. (AVI #598, E-AC-3 #647 and WebM black #432 are closed.)

80.0 × 0.88 × 0.90 × 0.95 = **60.2% ≈ ~60%.**

### User evidence

Counted 2026-10-10 from all 323 GitHub issues and their 270 comments, excluding the four
repository collaborators (script in a private scratch folder; regex for praise and for "switched
from" phrases, then read by hand):

- **Praise:** 31 distinct non-maintainer people across 37 issues used praise words. About a dozen
  are explicit praise, e.g. "Great job making this go!" (#313), "I personally love everything done
  on it" (#227), "impressive otherwise" (#208), "Great project guys" (#451). Several of them pair
  the praise with a bug ("great project although it obviously has a lot of bugs", #455).
- **Switched from Premiere:** **0** reports of having switched. Two people describe testing it as
  an alternative or hoping to leave Adobe (#411 "testing FilmCraft as an alternative workflow to
  Adobe Premiere", #325 "finally moving away from adobe would be a god send").
- **Open issues:** 202 open from non-maintainers; by title, ~93 are bug reports, of which **~64
  are core-path** (launch, import, playback, timeline, audio, export) and ~29 niche; ~109 are
  feature requests or questions (Object Mask, plugin compatibility, languages, Android,
  collaboration, node-based colour).

This supports the discounts: people like the direction and use it, but core-path bugs outnumber
niche requests among the bug reports about two to one, and nobody reports having switched yet.

## Stage

**Alpha.** It passes the core-workflow gate ([roadmap.md](roadmap.md#alpha-gate): all six of Premiere's core daily workflows work end to end on macOS and the project saves and reopens). Core workflows run end to end (import, edit, trim, colour, mix, caption, deliver,
round-trip through XML / AAF), but ready-for-real-work is ~56%, below the ~75% beta bar, and the
beta condition "opens and saves the target's main format reliably" fails outright:
FilmCraft cannot open a `.prproj` (it reads Premiere's FCP7 XML / AAF / OTIO exports instead).
Distance to beta: ~19 points of ready-for-real-work plus `.prproj` import, ~400–700 agent-hours:

| To reach beta | Hours |
|---|---|
| `.prproj` import of mainstream projects (sequences, clips, effects' common parameters, markers) | 60–120 |
| Stability: launch crashes, PR CI running `cargo xtask ci` on all three OSs, crash triage | 40–80 |
| Interlaced and 4:4:4 camera media in software (H.264 High 10 / 4:2:2 and HEVC Main 4:2:2 10 are done) | not estimated yet |
| Real-world media corpus and scripted workflow acceptance tests | 40–70 |
| UI fidelity top issues (Program monitor handles, Effect Controls, docking, deselect) | 60–100 |
| Hardware: zero-copy, VideoToolbox Main 10, Quick Sync / AMF encode, more GPU effects | 60–100 |
| Windows / Linux runtime fixes, audio device issues | 30–60 |
| Container gaps users hit: multi-track audio, still formats | 30–50 |
| Interchange validation (AAF / OMF in Avid and Pro Tools, XML speed) | 20–40 |
| Performance: lag / CPU reports, AV1 speed | 30–60 |
| **Total** | **~370–680**, plus interlaced and 4:4:4 camera media (not estimated yet) |

## Calibration

Hours are Opus 5.5 agent wall-clock hours, calibrated against this repo's history (`git log`,
`gh pr view` timestamps):

- **Whole history.** First commit 2026-09-30; by 2026-10-10, 1,098 commits and 268 merged PRs
  (243 since 10-05, most from community contributors' agents) took breadth from 0 to ~86%. The
  2026-10-01/02 blocks measured **~4–5 agent-hours per checklist point** with five parallel
  agents (old ROADMAP).
- **A hardware decode backend** (one OS API, H.264 + HEVC, with parity tests): VideoToolbox #33
  (first commit 07:25, merged 11:26 the same day), VA-API #358 (+3,942 lines), NVDEC #549 (06:17 →
  11:04): **~3–5 h each**.
- **A hardware encoder per codec and OS:** NVENC HEVC #328 (+1,635 lines, 19:28 → 13:46 next day
  including review), Main 10 HDR #360 (02:38 → 14:05): **~4–8 h each**.
- **GPU export rendering plus four GPU effects** (#421, 15 commits over ~23 h): **~8–12 h**.
- **A whole-interface language** (~3,500 strings, tests): Japanese #449 in one commit:
  **~4–8 h**, plus native review (human). A menus-only language (Ukrainian #407, ~350 strings):
  ~1 h.
- **A clean-room decoder from spec, bit-exact**: AV1 (09-30 → 10-01 night, several agents): ~15–30 h.
- **Depth work costs more per point than breadth.** Each remaining point of ready-for-real-work
  is a bug class, a format edge or a fidelity comparison rather than a missing menu item; the
  estimates apply ~1.5–2× the breadth rate.

- **Wall-clock limits** (from the 2026-10-02 blocks): more than ~5 local agents slows everyone
  (each worktree build is 6–7 GB; a full `cargo xtask ci` takes 20–60 min under load; the disk
  filled twice), and one integrator merging and re-running CI is a bottleneck. With 4–5 parallel
  agents plus an integrator, wall-clock is ~¼–⅓ of the agent-hours; community PRs now add
  capacity beyond that.

What parallelizes: almost everything by area (~70%). Serial: `.prproj` import before beta,
fidelity harness before fidelity numbers. **Needs a human:** the plugin-hosting decision (FFI,
licences), native-speaker review of every language, licensed or trained models for AI features,
hardware we don't own (Intel Quick Sync, AMD encoders, Blackwell 4:2:2, DeckLink / AJA I/O,
control surfaces), and validation in Avid Media Composer / Pro Tools.

## Revision history

| Date | Change | Summary |
|---|---|---|
| 2026-10-12 | minor | Outdated entries corrected from merged work: AVI import (#650) and E-AC-3 decode (#647, via #788) removed from the failing lists; VP8 WebM decodes (#432, via #1064); localization "4 of 12" now 9 of 12 (localization-parity.md); scores and hours not re-measured |
| 2026-10-24 | minor | Performance: Program playback on a source slower than real time drops frames instead of freezing (#2696) |
| 2026-10-10 | minor | Readiness table: hours to ~95% for each audience (full ~1,450–2,600, mainstream ~500–850, essentials ~180–350); full number confirmed as an additive weighted sum (no change) |
| 2026-10-10 | minor | Added the three readiness numbers: full ready-for-real-work formula written out (~55% -> ~56%, same inputs, now computed rather than rounded down), mainstream practitioner ~55% and essentials user ~60% with written weights and discounts, and counted user evidence (31 people praising, 0 switch reports, ~64 core-path vs ~29 niche open bugs) |
| 2026-10-10 | minor | Stage checked against the new core-workflow gate (docs/roadmap.md#alpha-gate): passes, stays alpha |
| 2026-10-10 | major | Created from ROADMAP.md's scorecard and estimate; full re-measure against Premiere Pro 26.5.2 (menu label diff, installed-bundle listings, 188 open issues); breadth ~87 → ~86% (file formats counted), ready ~50–60% → ~55%, hours re-estimated to include plugins, AI, localization and `.prproj`; stage alpha |
| 2026-10-05 | major | Honest assessment added in ROADMAP.md (checklist ~87% vs ready ~50–60%) |
| 2026-10-02 | minor | Scorecard ~62% → ~72% → ~87% as the menu long tail, effects and codecs landed |
| 2026-12-05 | minor | Stability: pull-request CI on Linux (`ci.yml`) and Windows (#4649), the start-up fallbacks since 10-12 (#4616, #4617), and the macOS 12 launch crash fixed (#673); the beginner's launch discount cites only the open Windows reports; percentages, discounts and hours not re-measured |
| 2026-12-09 | minor | G3: H.264 High 10 / 4:2:2 (storytold/craft-libs#7041, #5761) and HEVC Main 4:2:2 10 (storytold/craft-libs#1087) decode in software, so the media-import and everyday-footage rows, the mainstream row and the beta table name interlaced and 4:4:4 camera decode, not estimated yet; the beta table's known total is ~370–680 h (the ~500–850 h mainstream figure and the ~400–700 h headline are not re-summed, and no score is re-measured) |
