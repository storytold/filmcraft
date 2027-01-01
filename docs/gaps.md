# Where FilmCraft falls short of Premiere Pro

> **Last reviewed:** 2026-10-12 · **Last updated:** 2027-01-01 · **Change:** minor (G8: transition A/B previews with Show Actual Sources, Start / End percentage sliders and animated preview with Play the Transition; earlier G2: Premiere projects open through File ▸ Open, save in place or as `.prproj`, and export a selection; captions, text graphics with styles, character ranges and transform keyframes, Opacity and blend modes, and common built-in effects round-trip; shape layers, masks, effects outside the supported list and measurement remain left) · **Target:** Adobe Premiere Pro 2026 (26.5.2)

> **Naming update (2026-11-08):** First-party feature labels now follow the selected ArtCraft naming scheme in [PR #1880](https://github.com/storytold/filmcraft/pull/1880). Capabilities, estimates and parity scores were not re-measured.

Every known shortfall, one entry each, ranked by what most stops an editor using FilmCraft for real
work. This is the work list: agents should prefer it over adding checklist items. Numbers are in
[target-app-parity.md](target-app-parity.md); estimates are Opus 5.5 agent-hours, calibrated there.
When you close or shrink a gap, update its entry, its parity doc and the revision history.

Summary by kind: **feature gaps** G1, G2, G12, G13, G18; **UI / UX** G8; **file formats**
G2, G10, G13, G15; **codecs** G3, G10; **hardware** G5; **localization** G14; **stability and
platforms** G4, G9, G17; **performance** G16; **ecosystem** G11; **measurement** G1, G6, G7;
**web** G20.

| # | Gap | Kind | Blocks beta | Estimate |
|---|---|---|---|---|
| G1 | Nothing compares our output with Premiere's | measurement | no, but every ready number depends on it | 40–70 h |
| G2 | Premiere `.prproj` round trip has limits | file format | **yes** | 60–120 h |
| G3 | Interlaced and 4:4:4 camera media needs hardware | codec | yes | not estimated yet |
| G4 | Crashes at start-up, and no macOS test CI on pull requests | stability | yes | 40–80 h |
| G5 | Hardware acceleration is partial | hardware | partly | 120–200 h |
| G6 | No real-world media corpus or workflow acceptance tests | measurement | yes | 40–70 h |
| G7 | No measured parity tool in CI | measurement | no | 10–20 h |
| G8 | UI fidelity: monitor handles, Effect Controls, docking | UI / UX | partly | 120–200 h |
| G9 | Windows and Linux at run time | platforms | partly | 50–90 h |
| G10 | Container and codec gaps on import | file format, codec | partly | 120–200 h |
| G11 | No plugin hosting | ecosystem | no | 200–400 h |
| G12 | AI features | AI | no | 150–300 h |
| G13 | Delivery formats | file format | no | 60–110 h |
| G14 | Localization: 3 of the 12 key languages missing | localization | no | 150–230 h |
| G15 | Interchange never validated in Avid / Pro Tools | file format | partly | 20–40 h |
| G16 | Performance reports on 0.5.0 | performance | partly | 30–60 h |
| G17 | Audio device and playback reliability | stability | partly | 20–40 h |
| G18 | Effects depth: approximations and missing behaviour | feature | no | 60–110 h |
| G19 | ~~Speech to text off in release builds~~ (closed: on in releases, download notice) | feature, AI | no | 0 h |
| G20 | The web app shell | platforms | no | 40–80 h |

## G1. Nothing compares our output with Premiere's

- **Missing:** a fidelity harness. Every effect, transition, Color Grading control, blend mode, keyframe
  interpolation and audio effect counts once it exists; nothing renders the same project in
  Premiere and FilmCraft and compares frames or samples. Effects described as approximations
  count the same as exact ones.
- **Evidence:** catalogue tests check names and folders only. EffectCraft's live After Effects
  comparison (its gaps.md G1) found real bugs in features marked done on its first run.
- **Impact:** "ready for real work" stays an estimate; colour and effect differences surface only
  when a user notices.
- **Done when:** a corpus of original test projects (our own media), opened in Premiere through
  FCP7 XML / OTIO, rendered by both, with per-effect PSNR / ΔE and audio-sample scores reproducible
  from one command; Premiere output stays local in `plan/premiere/` (gitignored). Owner runs
  Premiere (installed). **40–70 h.** Doc: [target-app-parity.md](target-app-parity.md).

## G2. Premiere's `.prproj` cannot be opened

- **Have:** import through File ▸ Import, the Media Browser and `file.import`, on craft-libs'
  `craft-prproj`: sequences, bins, media, subclips, clips with speed and links, nested sequences,
  transitions, markers with their colours, Motion, audio levels and basic Color Grading. File ▸
  Open opens a `.prproj` as a FilmCraft project with its media probed and linked; Save / Save As /
  Save a Copy write `.prproj` when the path ends in `.prproj`; File ▸ Export ▸ Selection as Premiere
  Project and `file.exportInterchange {format: "prproj"}` write Premiere projects. Caption tracks
  are carried from `craft-prproj`'s document, text layers become graphic clips with their layers
  and keep their Source Text styling (font, font style, size, colours with alpha, fills and
  gradients, strokes, background, shadow, alignment, tracking, baseline shift, caps, underline,
  strikethrough, box layout and vertical text), per-character style ranges, and their Position,
  Scale, Horizontal Scale, Uniform Scale, Rotation, Opacity and Anchor Point parameters with
  keyframes. Source Text and the 22-parameter `AE.ADBE Text` table live in `prproj_text`/`prproj`
  and are read back by `prproj_extra`. Opacity and blend modes plus the common built-in effects
  (Transform, Crop, Gaussian Blur, Directional Blur, Tint, Basic 3D, Drop Shadow, Mirror, Lens
  Distortion, Wave Warp, Mosaic, Posterize Time, Linear Wipe, Circle, Ultra Key, Black & White)
  are read and written by the supplementary `prproj_extra` XML reader/writer using the ids known
  from `.prfpset` presets. The writer is clean-room from the reader's format notes; what it cannot
  carry is named in the export report. A folder import leaves Premiere projects out, so a job's
  auto-saves don't all import.
- **Missing:** shape layers, effects outside the supported list, masks, custom label colours, clip
  markers and reversed speed; animated Source Text is exported as its first text and animated
  styling as its first value (transform keyframes are carried); text gradient fills, the second
  stroke and colour alpha and font style travel in extra Source Text fields Premiere ignores, and
  responsive pins are not exported. Measurement against real projects in Premiere (G6) and
  confirmation that Premiere reads the supplementary components (only Opacity's Normal blend
  value is observed in existing presets; the other blend-mode numbers, point normalisation and
  the text transform parameter table are inferred).
- **Impact:** the beta bar requires opening the target's main format; every switching editor's
  existing work is behind this.
- **Approach:** `.prproj` is gzip-compressed XML. Keep extending the clean-room reader/writer from
  projects we author ourselves in Premiere (the owner has
  `plan/premiere/fixtures/filmcraft_ref.prproj`): add captions, graphics, Opacity, blend modes and
  the remaining common effects, then measure round trips against real projects. **60–120 h.**
  Doc: [file-format-parity.md](file-format-parity.md).

## G3. Interlaced and 4:4:4 camera media needs hardware

- **Have:** HEVC Main 4:2:2 10 in software on every platform (craft-libs
  `crates/video/src/hevc/decode/README.md`, storytold/craft-libs#1087): 8-, 10- and 12-bit 4:2:2,
  bit-exact against ffmpeg on the 8- and 10-bit libx265 fixtures and a Fujifilm X-S20 clip (12-bit
  has no fixture yet). FilmCraft opens these as YUV 4:2:2 10-bit from MP4 and MKV. H.264 High 10
  and High 4:2:2 in software on every platform (storytold/craft-libs#7041, #5761): 4:2:0 and 4:2:2
  at 8 to 10 bits, CABAC and CAVLC, from MP4 / MOV, Matroska, MPEG-TS / PS, AVI and MXF. Equal to
  ffmpeg's decode on 18 libx264 files in MP4, MOV, Matroska, MPEG-TS, MXF and AVI
  (`crates/codecs/tests/it/h264_high_oracle.rs`; MPEG-PS is not in that test).
- **Missing:** our H.264 decoder still refuses interlaced coding (field pictures, MBAFF), 4:4:4,
  monochrome, more than 10 bits and lossless (craft-libs `crates/video/src/h264/decode/README.md`),
  so interlaced camera modes still need hardware. HEVC 4:4:4 and the other range extension tools
  are still refused. Most mirrorless and cinema cameras can record H.264 10-bit or 4:2:2 (Sony
  XAVC S-I, Panasonic, Canon XF-AVC, Fujifilm); their progressive H.264 and HEVC 4:2:2 10-bit
  modes now decode.
- **Evidence:** #626 (Panasonic Lumix 4K 10-bit 4:2:2 MOV), fixed in software by #5761. #4834 and
  #2578 (Sony XAVC S 4:2:2 10-bit), #1439 (S-Log3 4:2:2 10-bit) and #5621 (Canon AVC-Intra 4:2:2
  in MXF) report the same formats; they are not yet checked with those cameras' files. A stream
  in a format we still refuse opens only where a hardware decoder takes it and shows the
  unreadable slate elsewhere. Premiere decodes them everywhere.
- **Impact:** interlaced and 4:4:4 H.264 and HEVC 4:4:4 camera originals do not open where the
  hardware declines them.
- **Estimate:** H.264 High 10 + High 4:2:2 is done (storytold/craft-libs#7041, #5761). What is
  left (interlaced H.264, 4:4:4) is not estimated yet. Doc: [codec-parity.md](codec-parity.md).

## G4. Crashes at start-up, and no macOS test CI on pull requests

- **Have:** a graphics start-up fallback (#820): after two starts in a row that died within 15 s
  of launch without painting (a driver crash in wgpu instance / device creation; hangs, later
  crashes and concurrent instances don't count), the next launch moves on to DirectX 12 only
  (Windows) or the integrated GPU (Linux, #2553). On 64-bit Windows, FilmCraft then tries
  hardware OpenGL (#525). The last fallback is a software adapter (WARP, lavapipe,
  llvmpipe) with CPU compositing. FilmCraft keeps the mode that works. A start-up error wgpu reports
  moves on in the same process, and a wgpu panic before the app exists saves the next mode and
  starts FilmCraft again in it, once. A saved fallback that no longer works goes back to the
  default, and when every mode fails the message lists each one with its error (#4616, #2581). On
  Windows, each mode is first tested in a child process with a time limit, so a driver that hangs
  moves on instead of leaving FilmCraft with no window (#4617, #1061), and Intel Gen 9 to Gen 11
  graphics draw through DirectX 12 by default (#2139, #512). A fallback mode shows a notice with
  Use Default Graphics. `--graphics default|dx12|opengl|low-power|software` picks a mode by hand
  where supported. Use `--graphics default` to retry hardware after a saved software fallback. An
  explicit `WGPU_BACKEND` stays in charge. On Windows, a GPU that Vulkan lists through two
  installed versions of one driver (GPUs on different driver packages) draws with the newer one
  instead of dying inside the stale one (`filmcraft_gpu::adapter`). On macOS, the one OS symbol
  newer than macOS 11 that was linked directly (`kVTCompressionPropertyKey_ConstantBitRate`) is
  looked up at run time (#673, #661). Pull-request CI: `cargo xtask ci` on Linux for every pull
  request (`ci.yml`), clippy and the tests of the crates with Windows-only code on Windows for pull
  requests that touch them (`ci-windows.yml`, #4649), and with the `full-ci` label the unsigned
  Nightly built and checked on all three platforms (`nightly-build.yml`) and the tests of the crates
  with macOS-only code on macOS (`ci-macos.yml`, #5543), which `main` also runs after merges.
- **Missing:** a launch that never fails; tests on macOS for pull requests without the label, and on
  Windows beyond the crates with Windows-only code.
- **Evidence:** open reports: Windows 11 does not run or fails after setup (#380, #582), Intel HD
  graphics (#2205), crash on new project + import (#439), "it just keeps crashing" (#687); the
  Windows start-up reports date from before the fallbacks above, and several are waiting on their
  reporters to retry. The macOS 12 VideoToolbox crash (#468) is fixed in 0.6.0, awaiting the
  reporter. macOS code (VideoToolbox in `crates/platform`, AppKit and Metal through winit and wgpu)
  is tested only on contributors' machines, and only the Linux gate runs every test.
- **Impact:** a user who cannot start the app gets zero value; macOS-only regressions land
  unnoticed.
- **Done when:** ~~weak-linked or runtime-loaded OS symbols on old macOS~~ (done, #673), ~~a
  software / safe-mode start when the GPU adapter fails~~ (done, #820), a PR workflow running the
  tests on macOS, Windows and Linux (Linux done; Windows for the crates with Windows-only code,
  #4649), and a crash-report triage pass. **40–80 h.**

## G5. Hardware acceleration is partial

- **Have:** hardware decode on macOS (VideoToolbox H.264 / HEVC / VP9 / AV1), Windows (Media Foundation /
  D3D11: H.264, HEVC, VP8, VP9, AV1) and Linux (VA-API: H.264, HEVC, VP8, VP9, AV1; NVDEC: H.264, HEVC, VP8); hardware encode
  VideoToolbox H.264 / HEVC 8-bit, NVENC H.264 (Windows, Linux) and HEVC incl. Main 10 HDR
  (Windows and Linux), and AV1 Main 8-bit / Main 10 HDR (Windows only); AMD AMF H.264 / HEVC and
  Intel Quick Sync H.264 / HEVC / AV1 (Windows); GPU compositing, blend modes, 34 effect ids incl. Color Grading basic / creative / vignette,
  GPU export rendering (#421).
- **Missing:** zero-copy decoded frames into wgpu (every frame is read back to the CPU and
  re-uploaded); VideoToolbox Main 10 / HDR HEVC encode and B-frames; ProRes hardware decode /
  encode on Apple silicon; Intel Quick Sync and AMD 4:2:2 decode;
  VA-API encode; ~48 of Premiere's
  ~82 accelerated effects (keys, masks, Color Grading curves / wheels / HSL, distortions, transitions);
  external video I/O (DeckLink / AJA, Mercury Transmit), control surfaces (EUCON / Mackie);
  a CPU fallback adapter renders everything on the CPU (#632).
- **Estimate:** 120–200 h (hardware we don't own needs a human). Doc:
  [hardware-parity.md](hardware-parity.md).

## G6. No real-world media corpus or workflow acceptance tests

- **Done:** first scripted MCP workflows (#835, `apps/filmcraft-cli/tests/it/workflows.rs`): the
  `filmcraft-cli mcp` binary imports ffmpeg-made phone-like VFR H.264 + AAC MP4 and long-GOP
  H.264 Matroska with two audio tracks (AAC, AC-3), edits (extract, audio gain, title; ripple
  trims, colour matte, cross dissolve), exports H.264 MP4, and saves a project that a new process
  exports as ProRes; ffprobe / ffmpeg check streams, frame count, duration, frame placement, A/V
  sync, title pixels, dissolve mix and audio levels. Skipped without ffmpeg.
- **Missing:** a pinned corpus of phone, camera and screen recordings (variable frame rate,
  damaged files, long GOP, odd containers, multi-track audio), each with an import → edit → export
  round trip checked against an ffprobe / ffmpeg oracle; scripted MCP sessions that do real jobs
  end to end.
- **Evidence:** export stopped producing frames with iPhone HEVC clips on Linux (#480); WebM shows
  black (#432); only the first audio track imported (#397, #416, #601; multi-stream support landed
  in #361, reporters not yet confirmed); bitrate target produced 6.1 Mb/s for 40 (#371).
- **Done when:** corpus fetched pinned and sha256-verified (as PhotoCraft's `cargo xtask corpus`), runs nightly, ≥ 50 files. **40–70 h.**

## G7. No measured parity tool in CI

- **Done:** `cargo xtask parity` measures menus (#781): our shipped menu bar (the tree the app
  builds, `examples/menu_tree.rs`) against a reference list of menu paths, by default the local
  `plan/premiere/menus.json`; presence and placement reported separately (same path, elsewhere,
  missing), app / Help / recent / account / macOS items out of scope, a markdown checklist, and
  `--min` to fail below a presence threshold. Without a reference it prints our inventory only.
  `--area effects` and `--area transitions` (#831) measure the Effects panel the same way: the
  effects and transitions the engine's effect definitions list (`examples/effect_catalog.rs` in
  `filmcraft-project`) against a reference of folder paths or bare names (default the local
  `plan/premiere/effects.json` / `transitions.json`), placement by folder, Presets and the other
  area out of scope.
- **Missing:** the other areas (commands, panels, preferences, formats), fidelity tiers (exact,
  approximate, stub), a CI job, and a committed `docs/parity-checklist.md`.
- **Evidence:** the 92% menu figure in this pass came from an ad hoc label-matching script; it has
  not yet been re-measured with the tool.
- **Estimate:** 8–17 h left (the menu snapshot is local-only, so CI needs a committed, Adobe-free
  list of menu paths for `--reference`, or the check runs only where `plan/` exists).

## G8. UI fidelity: monitor handles, Effect Controls, docking

- **Missing:** on-screen transform handles for Motion / Transform in the Program monitor (#639);
  Effect Controls draggable divider, row lines (#640–#643); panel docking
  rearrangement (#493); filmstrip thumbnails (#614);
  Freeform bins and middle-mouse pan (#579);
  Program monitor Button Editor (+) (#431); keyframe curves for Position (#448); transition
  editing controls (#577: Effect Controls has the transition's own timeline, drag to slide or resize,
  drag the cut to move it with the transition, A/B previews with Show Actual Sources, Start / End
  sliders and an animated video-transition preview with Play the Transition); track renaming (#654); window controls on macOS (#637); UI scale on X11 (#457).
- **Estimate:** 120–200 h. Doc: [ui-parity.md](ui-parity.md).

## G9. Windows and Linux at run time

- **Have:** files given at launch (terminal, Open With, file associations) open whatever the case
  of `.fcproj` and are made absolute, and arguments that are not Unicode no longer stop the start;
  `filmcraft-cli import` stores no Windows `\\?\` paths (#850).
- **Missing:** routine runtime testing off macOS. Linux playback stutter (#617), Wayland title
  bar (#433), case-sensitive extensions (#593), "Report an issue" link (#642), Windows bins cannot
  be left (#587), Sequence Settings won't open on Windows (#586, #351), old hardware (#491).
- **Estimate:** 50–90 h (overlaps G4's CI work).

## G10. Container and codec gaps on import

- **Have:** E-AC-3 (Dolby Digital Plus) in MP4, MOV, Matroska and MPEG-TS (#647): independent
  substream, 1–6 blocks per syncframe, spectral extension. MP1 / MP2 (MPEG audio Layer I / II):
  own decoder (#809) in raw files, MP4 and MOV (#800), MPEG-TS / PS and Matroska (`A_MPEG/L1` and `L2`, #1402), including the
  bit rate / mode combinations ISO/IEC 11172-3 disallows but ffmpeg writes (its mono default is
  384 kbit/s). Radiance HDR (`.hdr`) stills and image sequences (#1407): RGBE as linear float, flat
  and run-length scan lines, any axis order. OpenEXR stills and image
  sequences (#828): scan-line, uncompressed / RLE / ZIPS / ZIP, half / float / uint, RGB(A) or
  luminance, decoded to linear float frames and bit-exact against ffmpeg; PXR24 (lossy 24-bit
  float, 16 lines per chunk) decodes too, bit-exact against OpenEXR (via OpenImageIO, #828). PSD stills and
  image sequences as their flattened composite (Premiere's Merge All Layers): Grayscale and RGB,
  8 or 16 bits (kept at 8), uncompressed or PackBits, with the merged transparency unblended
  from white.
- **Missing:** free-format MPEG audio, E-AC-3 adaptive hybrid
  transform, enhanced coupling and the extra channels of 7.1 dependent substreams (played as the
  5.1 core), WMV / ASF, DV / DVCPRO / DV100, MPEG-4 Part 2, camera RAW (R3D
  incl. R3D NE, ARRIRAW, Sony RAW / X-OCN, Canon RAW, BRAW, ProRes RAW; #345, #383), JPEG 2000 /
  JPEG XS MXF, the rest of CinemaDNG (lossy / JPEG XL DNG, opcode lists, highlight
  recovery; DNG frames, folders and CinemaDNG MXF import, with Source Settings, since
  #1065); stills: PSD layers (Merged Layers, Individual Layers, layers as a sequence) and PSB / CMYK / Lab / indexed / 32-bit / ZIP-compressed documents, EXR beyond scan-line RLE / ZIP / PXR24 (PIZ, B44, DWA,
  tiled, multi-part, deep), HEIF / HEIC,
  AI / EPS, and the rarer DPX layout, run-length encoding (Targa and DPX stills and sequences import
  since #821, packed 10/12-bit and Y'CbCr DPX since #841, deeper than 8 bits kept at 8); transparent
  video (#402); Sony start timecode in `rtmd` (#460); stereo 3D flag (#500); MKV multi-audio (#601);
  EXIF Orientation on DNG stills (the export image overlay, which may be a PNG, JPEG, WebP, TIFF,
  GIF or BMP, applies the one a PNG, JPEG, WebP or TIFF carries, except a WebP or PNG whose EXIF
  chunk starts with an `Exif\0\0` prefix, decoded unturned); JPEG, PNG, WebP and other TIFF stills
  apply it since #1583, except a WebP or PNG whose EXIF chunk starts with an `Exif\0\0` prefix
  (decoded unturned). Projects saved before #1583 kept the stored size of a portrait still, so
  one already placed in a sequence showed upright but scaled up by the photo's aspect ratio
  (4/3 for a 4:3 shot) and off-centre; opening such a project now swaps the stored size to the
  oriented one and turns the placed clips' Motion anchor points with it (#4613). A still that
  was rotated by hand back then is still turned twice; reset its Motion.
- **Estimate:** 120–200 h (camera RAW alone 60–100 h, and some SDKs have licences we cannot use:
  clean-room from public specs only where specs exist). Docs: [codec-parity.md](codec-parity.md),
  [file-format-parity.md](file-format-parity.md).
- **Have:** Matroska AAC / MP3 / AC-3 / E-AC-3 sample-aligned with the signal the encoder was
  given (the exact `CodecDelay` is trimmed, not the 1 ms-rounded one; #790).
- **Have:** AVI / OpenDML import (#598; Motion JPEG, H.264, HEVC, uncompressed video; PCM, MP3,
  MP2, AC-3 audio) and FLAC audio in MP4 / MOV (#603; the decoder gets its STREAMINFO from `dfLa`).

## G11. No plugin hosting

- **Missing:** VST3 / Audio Units, OpenFX, Premiere / After Effects plug-in APIs, UXP panels
  (#325).
- **Impact:** many professional editors depend on third-party effects and audio plug-ins.
- **Needs:** an owner decision (FFI under the `unsafe` rule, AGENTS.md rule 13, `unsafe`). **200–400 h.**

## G12. AI features

- **Missing:** Object Mask (Premiere 26.0, #406, #694), Generative Extend (needs a large video
  model; not reachable locally), media-intelligence search, caption translation, model-based
  Enhance Speech, Auto Reframe beyond heuristics, auto colour, Auto-Tag Audio Types.
- **Have:** project-wide source transcript phrase search with context and source-time navigation (Text → Search;
  `docs/transcripts.md`), local Whisper transcription (in releases since G19), Kokoro-82M text-to-speech
  narration (#278), scene edit detection, colour match.
- **Needs:** openly licensed models we can ship. **150–300 h.**

## G13. Delivery formats

- **Missing:** MPEG-2 / DVD / Blu-ray, DCP, JPEG 2000 MXF,
  AS-10 / AS-11, XDCAM HD MXF, P2, compressed (ZIP / PIZ / DWA) OpenEXR, interlaced encoding,
  smart render, HEVC software encoder (HEVC exists only where a hardware encoder does); MP3
  beyond CBR long blocks (block switching, VBR, Xing / LAME gapless tag, ID3 metadata).
- **Have:** PNG, TIFF, BMP, JPEG, Targa and DPX (10-bit) image sequences (#779); OpenEXR
  sequences (half float, linear, uncompressed; #806); AAC Audio (audio-only `.m4a`, or ADTS
  `.aac`; #814); MP3 (`.mp3`, our own Layer III encoder, CBR 32-320 kbit/s, 16-48 kHz, mono /
  joint stereo; #977); ProRes 4444 / 4444 XQ in the export UI (#342); AV1 Main 8-bit and Main 10 HDR
  hardware export through NVIDIA NVENC or Intel Quick Sync on Windows only.
  AS-10 / AS-11, XDCAM HD MXF, P2, PIZ / PXR24 / B44 / DWA OpenEXR compression, MP3 audio,
  interlaced encoding, smart render, HEVC software encoder (HEVC exists only where a hardware
  encoder does).
- **Have:** PNG, TIFF, BMP, JPEG, Targa and DPX (10-bit) image sequences (#779); OpenEXR
  sequences (half float, linear; uncompressed, RLE, ZIPS or ZIP; #806, #874); AAC Audio
  (audio-only `.m4a`, or ADTS `.aac`; #814); ProRes 4444 / 4444 XQ in the export UI (#342); H.264
  High 10 and High 10 Intra from the built-in encoder in MP4, MOV and MXF OP1a (10-bit SDR and HDR,
  #1221; High 4:2:2, High 4:4:4 Predictive and lossless H.264 are still missing).
- **GIF transparency:** Include Alpha Channel preserves binary transparency (#3396), with an
  explicit 128/255 alpha threshold; decoded synthetic animation tests cover moving transparent
  regions and clearing prior frames. Partial transparency remains a GIF limitation. See the
  [export README](../crates/export/README.md). No readiness estimate changes.
- **Uncompressed QuickTime:** written as 8-bit 4:2:2 `2vuy`, 10-bit 4:2:2 `v210` or 24-bit RGB
  `raw `. Export tone-maps HDR sequences to SDR. The `v210` writer packs 10-bit samples from an
  8-bit SDR render, so it cannot preserve 10-bit source precision. Reading landed in #2415.
- **Estimate:** 60–110 h. Doc: [file-format-parity.md](file-format-parity.md).

## G14. Localization: 2 of the 12 key languages missing (Arabic, Vietnamese)

- **Have:** Spanish, Japanese, Simplified Chinese, French (#498, #804), Portuguese (Brazil) (#859,
  #866), Indonesian (#867, #878), Korean (#508), Italian, German (#630), Russian, Czech, Polish,
  Swedish, Turkish, Bosnian and Hindi catalogs cover the whole interface (about 99–100% of the cataloged
  strings); Ukrainian is menus only (~10%).
- **Missing:** Arabic (no RTL interface layout or catalog; the interface has Arabic and Hebrew
  fallback fonts and shows captions in reading order, but other names and fields keep egui's
  left-to-right run order; Arabic titles reported broken, #395),
  Vietnamese (no catalog on main). These two are the languages with no catalog at all, which
  is what the heading counts. Engine errors,
  CLI and MCP stay English. Apart from the German menus (#630), no language has a recorded
  native-speaker review.
- **Done:** Indonesian (#867): `id.tsv` covers 3,562 of 3,610 strings (98.7%), in Edit ▸
  Language, Settings ▸ General and the native macOS menu; System Language picks it for `id-*` (and
  legacy `in-*`) locales. Native-speaker review welcome.
- **Done:** Italian: `it.tsv` has every entry of the Spanish catalog (~100%), in Edit ▸ Language,
  Settings ▸ General and the native macOS menu; System Language picks it for `it-*` locales.
  Native-speaker review welcome.
- **Done:** German: `de.tsv` has every entry of the Spanish catalog (~100%), beyond the menus of
  #630 (panels, dialogs, effects and their parameters, settings, status messages). The menus are
  native-reviewed; review of the rest welcome.
- **Done:** Russian: `ru.tsv` has every entry of the Spanish catalog (100% of the reference
  catalog), translated from the English sources with Premiere-style Russian vocabulary
  (последовательность, корзина, дорожка, визуализация); Edit ▸ Language, Settings ▸ General and
  System Language (`ru-*`) reach it, a font test covers
  the Russian alphabet including «ё». Native-speaker review welcome.
- **Done:** Turkish: `tr.tsv` has every entry of the Spanish catalog (~100%), in Edit ▸ Language,
  Settings ▸ General and the native macOS menu; System Language picks it for `tr-*` locales.
  Native-speaker review welcome.
- **Estimate:** 150–230 h. Doc: [localization-parity.md](localization-parity.md).

## G15. Interchange never validated in Avid / Pro Tools

- **Missing:** AAF and OMF exports have never been opened in Media Composer or Pro Tools; `file.import`
  merges into existing project content in headless round trips unless `replace:true` is passed (#592).
- **Done:** FCP7 XML / OTIO / EDL / AAF import links media through the streaming reader instead of
  reading each file whole into memory (#461).
- **Estimate:** 20–40 h (needs a human with Avid / Pro Tools, both installed on the owner's Mac).

## G16. Performance reports on 0.5.0

- **Missing:** steady UI under load. Constant lag after 0.4 → 0.5 (#525), ~100% CPU (#523). AV1
  software decode of a single-tile stream is bound by its serial tile decode (65–80 % of a
  frame; no row-level frame threading, references are waited for as whole frames); 8K is not
  real time.
- **Done:** Render (Effects) In to Out renders only the frames between In and Out, as partial
  previews named by segment hash and relative frames, instead of every segment In/Out touches
  (#424); Render Audio still renders whole audio segments. AV1 software decode runs deblocking,
  CDEF and loop restoration in parallel 64-row bands, bit-exact (#847; 1080p GOP 1.16–1.30×,
  low delay 1.28×, 2160p 1.14× at 16 threads). VP9 software decode loop-filters a frame as a
  wavefront over superblock rows on the decoder's pool instead of on one thread, bit-identical,
  1.2–1.5× faster with 16 threads (#980). A source that decodes slower than real time (4K50 HEVC at
  26–28 ms a picture) no longer freezes the Program monitor: playback keeps a three-frame queue
  while one decoder cannot make the frame rate and shows the newest picture the source has, so it
  drops frames instead and a click on the timeline is not stuck behind queued jobs (#2696).
- **Estimate:** 30–60 h. Doc: [performance.md](performance.md).

## G17. Audio device and playback reliability

- **Evidence:** Asus Xonar DX output broken (#605), no audio (#602), audio cuts out with
  overlapping clips (#336), buggy audio (#410), Linux stutter (#617). No ASIO; cpal only.
- **Have:** a stream the device drops while playing (an ALSA xrun cpal reports as `POLLERR`, an
  unplugged device) is restarted with the same rate, channels, clock and mixer position, so sound
  resumes instead of playback going silent (at most 3 restarts in 10 s); a panicking mixer plays
  silence (#840).
- **Estimate:** 20–40 h.

## G18. Effects depth: approximations and missing behaviour

- **Missing:** Warp Stabilizer is 2-D (Premiere's is 3-D subspace), Morph Cut has no face tracking
  (and occlusion edges are soft), Color Grading HDR-aware maths,
  redesigned 26.0 mask tools (a stored, re-editable
  corner radius: rounding bakes fillets into the path, so a rounded corner cannot be re-rounded later).
- **Have:** multicam sources with more than 16 angles are paged 4 × 4 in the Multi-Camera view;
  Optical Flow time interpolation synthesises motion-compensated in-between frames (dense
  coarse-to-fine Lucas–Kanade, CPU; #780); Morph Cut morphs the subject along that optical flow
  instead of cross-dissolving (CPU; #805); Transform shutter angle motion blur (#415); Ultra Key
  Setting applied as a parameter preset (#458); rectangle and polygon masks round their corners
  with circular fillets (`masks.add` `cornerRadius`, `masks.roundCorners`, every path keyframe;
  #813), from an on-monitor corner-roundness handle with a live preview (one undo step per drag;
  #844); Shift snaps pen mask segments and dragged-out Bézier handles to 45° steps (#853), and
  Shift constrains vertex and whole-mask drags to 45° steps from the press point (#1408); a
  marquee or Shift-click selects several vertices on the Program monitor, and dragging any of
  them moves them all in one undo step (#3150).
- **Estimate:** 60–110 h.

## G19. Speech to text off in release builds (closed)

- **Done:** `whisper` is a default feature of the `filmcraft` and `filmcraft-cli` apps, so
  release builds transcribe. Transcribe without the model asks first (size, source, licence, the
  audio stays local), downloads it as a cancellable background job and then transcribes. Settings
  ▸ Media Analysis & Transcription removes a downloaded model. The licences are disclosed, not
  cleared: see [transcripts.md](transcripts.md#models).
- **Limits:** the release configuration was only built on macOS arm64 (riscv64, FreeBSD and
  Windows-ARM now compile candle too). Measured on an Apple M1 Ultra (clean
  `cargo build --release -p filmcraft -p filmcraft-cli`, #2507, with FilmCraft's own engine before
  craft-asr): Whisper added about 7 s (4%) to the build, 2.8 MB (5.5%) to `filmcraft` and 2.8 MB
  (7.5%) to `filmcraft-cli`. craft-asr also builds `tokenizers` with Oniguruma (C); not
  remeasured. The catalogue and the guarded downloader are craft-asr's; the licence labels stay a
  FilmCraft table until craft-asr carries them.
- **Estimate:** 0 h.

## G20. The web app shell

- **Missing:** file access, WebCodecs decode, audio in the browser build beyond what exists.
- **Estimate:** 40–80 h. Doc: [web.md](web.md).

## Revision history

| Date | Change | Summary |
|---|---|---|
| 2026-12-30 | minor | G2: `.prproj` opens, saves and exports a selection; captions, text graphics with their styles, character ranges and transform keyframes, Opacity/blend modes and common built-in effects round-trip; shape layers, masks and other effects remain left |
| 2026-12-09 | minor | G2: Premiere projects import (`craft-prproj`); opening and saving them, and most effects, are left |
| 2026-12-09 | minor | G14: Hindi catalog (#5745) covers the whole interface; two key languages have no catalog (Arabic, Vietnamese) |
| 2026-10-30 | minor | G14: three key languages have no catalog (Hindi, Arabic, Vietnamese); Korean, Italian, German and Russian are near-complete; Ukrainian is menus only; G13 GIF transparency retained |
| 2026-10-12 | minor | Removed shipped items: AVI import (#598), FLAC in MP4 (#603), multicam paging, deselect on empty space (#683), Project marquee (#578), image-sequence downloads in Chrome (#378), slow interchange import (#461) |
| 2026-10-10 | major | Created from ROADMAP.md's "Where we are lacking" (2026-10-05); re-ranked against Premiere 26.5.2 and the 188 open issues; added `.prproj`, 10-bit / 4:2:2 camera decode, launch crashes and missing PR CI, localization, delivery formats |
| 2026-10-12 | minor | G10: MP1 (`A_MPEG/L1`) in Matroska imports (#1402) |
| 2026-10-12 | minor | G10: OpenEXR PXR24 import |
| 2026-10-21 | minor | G10: PSD stills import the flattened composite, 8/16-bit grayscale and RGB (#2116) |
| 2026-10-24 | minor | G8: dragging the cut on a transition's timeline in Effect Controls moves the cut, and the transition moves with it (#577) |
| 2027-01-01 | minor | G8: transition A/B previews with Show Actual Sources, Start / End percentage sliders and animated preview with Play the Transition (#577) |
| 2026-10-26 | minor | G13: optional GIF binary transparency, threshold and frame-disposal regression coverage (#3396); estimates unchanged |
| 2026-11-09 | minor | G10: uncompressed and PackBits YCbCr TIFF stills turn upright by their Orientation tag |
| 2026-10-24 | minor | G16: Program playback on a source slower than real time drops frames instead of freezing (#2696) |
| 2026-12-05 | minor | G4: start-up fallbacks since 10-12 (#2139, #4616, #4617, #673) and pull-request CI on Linux (`ci.yml`) and Windows (#4649); what is left: tests on macOS for pull requests, Windows tests beyond the crates with Windows-only code, and the crash-report triage pass; estimate unchanged |
| 2026-12-05 | minor | G19 closed: speech-to-text on in release builds, with a model download notice and the licence check (from #2507) |
| 2026-12-07 | minor | G3: HEVC Main 4:2:2 10 decodes in software since storytold/craft-libs#1087, so the gap is H.264 High 10 / High 4:2:2 only (storytold/craft-libs#1567 in review); estimate 30–50 h to 15–25 h |
| 2026-12-07 | minor | G10: the export image overlay turns upright by its EXIF Orientation (#5327) |
| 2026-12-09 | minor | G3: H.264 High 10 and High 4:2:2 (4:2:0 and 4:2:2, 8 to 10 bits) decode in software (storytold/craft-libs#7041, #5761); left: interlaced, 4:4:4 and lossless H.264 and HEVC 4:4:4; renamed from "10-bit and 4:2:2 camera media needs hardware" (links updated); the 15–25 h estimate is spent and what is left is not estimated yet |
| 2026-12-09 | minor | G5: VP8 hardware decode on Windows (Media Foundation) listed |
