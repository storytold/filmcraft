# Architecture

> **Last reviewed:** 2026-10-10 · **Last updated:** 2026-12-10 · **Change:** trivial (AVI `vprp` added to the sources of the pixel aspect ratio, #5708) · **Target:** Adobe Premiere Pro 2026 (26.5.2)

FilmCraft is a Cargo workspace of small crates with strictly enforced layering. The engine is
headless: every feature can be reached without a window, and the egui UI is one client among the
CLI, the JSON control channel and the MCP server.

Design principles:

1. **Engine-first.** Project-changing actions go through `Session::execute(id, params)`.
2. **Everything is a command.** Stable id, label, menu path, shortcut, parameter doc, `enabled()`
   predicate with a human-readable reason, and `run()`.
3. **Exact time.** Integer ticks, rational frame rates. No `f64` seconds in edit math.
4. **Copy-on-write snapshots.** The project is an `Arc<Project>`. Undo is a stack of snapshots, and
   background readers (playback, export) hold a snapshot without locking.
5. **CPU reference, GPU fast path.** The CPU compositor is the oracle. The GPU path is tested
   against it.
6. **Pure Rust, clean-room.** Codecs and containers are written from public specifications
   (see [AGENTS.md](../AGENTS.md)).

## 1. Layers

```text
 L6  apps/filmcraft · apps/filmcraft-cli · apps/filmcraft-web
 L5  ui-egui · automation · platform
 L4  engine
 L3  render · gpu · export · golden (test-only)
 L2  edit · codecs · interchange · captions · speech · tts · tts-text
 L1  frame · media · project · audio-dsp · text
 L0  foundation: time · geom · color · bitstream · testkit (dev-dependency only)
     codecs/containers: isobmff · matroska · cfb · dnx · dng · craft-media (avi · mpegts · mxf · ogg) · craft-video (h264 decoder and encoder · hevc · vp9 · av1 · mpeg2 · apv · prores decoder and encoder) · craft-audio (aac · ac3 · mpa · opus · flac · mp3 encoder)
```

Crates are named `filmcraft-<dir>` (`crates/time` is `filmcraft-time`). The apps are `filmcraft`
and `filmcraft-cli`.

| Crate | Layer | Purpose |
|---|---|---|
| `time` | L0 | `Tick`, `FrameRate`, `TimeRange`, timecode parse/format (NDF/DF, frames, feet+frames, samples): a re-export of `craft_timeline::time` from [craft-libs](https://github.com/storytold/craft-libs/tree/main/crates/timeline), where its code and tests live |
| `geom` | L0 | `Vec2`, `Rect`, `Affine`, Motion-transform composition |
| `color` | L0 | colour spaces, transfer functions, YUV↔RGB matrices, LUTs |
| `bitstream` | L0 | bit reader/writer, Exp-Golomb, emulation prevention |
| `isobmff` | L0 | MP4/MOV demux and mux |
| `matroska` | L0 | MKV/WebM demux |
| `cfb` | L0 | Compatibility facade over shared `craft-cfb`; AAF container parsing/writing lives in craft-libs ([README](../crates/cfb/README.md)) |
| `dnx` | L0 | DNxHD / DNxHR (SMPTE ST 2019-1 VC-3) decoder and DNxHR encoder |
| `dng` | L0 | DNG / CinemaDNG camera RAW decoder: TIFF container, uncompressed and lossless JPEG raw data, DNG processing to linear Rec. 709 ([README](../crates/dng/README.md)) |
| `craft-audio` | shared | the audio codecs, from [craft-libs](https://github.com/storytold/craft-libs/tree/main/crates/audio): AAC-LC decoder and encoder, AC-3 / E-AC-3 decoder, MPEG-1/2 Audio Layer I and II decoder, Opus decoder, FLAC encoder, MPEG-1/2 Layer III (MP3) encoder. They moved there from this repository; fixes go to craft-libs |
| `craft-asr` | shared | speech-to-text, from [craft-libs](https://github.com/storytold/craft-libs/tree/main/crates/asr): the `Transcriber` trait, the Whisper model catalogue and its consent-gated downloader (feature `download`), pure-Rust Whisper inference on candle with word timestamps (feature `candle`), speaker labelling. It moved there from this repository's `speech` crate; the engine converts its transcripts to the project's `Transcript` ([transcripts.md](transcripts.md)) |
| `craft-media` | shared | containers from [craft-libs](https://github.com/storytold/craft-libs/tree/main/crates/media): ISO BMFF, Matroska, AVI / OpenDML, MPEG-2 transport and program streams, MXF (OP1a / OP-Atom demux and writer), and the Ogg demuxer with Ogg Opus timing and Vorbis headers |
| `craft-video` | shared | video codecs from [craft-libs](https://github.com/storytold/craft-libs/tree/main/crates/video): H.264, H.265 (Main / Main 10), VP9, AV1 and MPEG-2 / MPEG-1 decoders; APV decoder and encoder; ProRes decoder and encoder. They moved there from this repository; fixes, their READMEs and their conformance tests are in craft-libs |
| `testkit` | L0 | test-only helpers, used only as a dev-dependency: ffmpeg/ffprobe discovery, fixture dirs, golden images ([testing.md](testing.md)) |
| `frame` | L1 | `VideoFrame` (planar YUV / RGBA8 / linear RGBA f32, colour metadata), `AudioBuffer` |
| `media` | L1 | `MediaSource` trait, probing/openers, frame cache, generators, stills, image sequences, WAV / Broadcast WAV |
| `project` | L1 | document model, effect definitions, keyframes |
| `audio-dsp` | L1 | loudness metering (BS.1770 / R128), audio effects, channel layouts (BS.775 up/downmix, 5.1 panner), music remix analysis; no dependencies |
| `text` | L1 | text engine: font database (bundled OFL fonts + system fonts), shaping (harfrust), bidi, line breaking, paragraph layout, glyph/path rasteriser, strokes ([crates/text/README.md](../crates/text/README.md)) |
| `edit` | L2 | pure edit algebra (insert, overwrite, razor, ripple, roll, slip, slide, rate stretch…; text-based editing: `edit::transcript`) |
| `tts` | L2 | text to speech: `Voice` trait, voice catalogue, pause markers, built-in formant voices; Kokoro-82M natural voices on candle and their pinned package catalogue (feature `kokoro`) and its verified downloader (feature `download`). Same-layer edge to `tts-text` |
| `tts-text` | L2 | text front end for narration: normalizer (numbers, money, dates, acronyms, pauses) and English pronunciation (CMUdict + letter-to-sound) to Kokoro phonemes |
| `codecs` | L2 | container + codec hub: MP4/MOV, MKV, MXF, Ogg and MPEG TS / PS / video elementary stream sources, GOP-aware seeking, decoder registry, audio decoding |
| `interchange` | L2 | EDL, FCP7 XML, FCPXML, OTIO, AAF (on `cfb`) and OMF 2.0 import/export, `.prproj` import (craft-libs `craft-prproj`) (no file I/O; the engine supplies rendered audio essence) ([README](../crates/interchange/README.md)) |
| `render` | L3 | sequence evaluation, CPU compositor, video effects (`effects`, `vfx`; effects needing other frames or tracks read them through `vfx::FxEnv`), transitions, audio mix |
| `gpu` | L3 | wgpu compositor (WGSL) |
| `golden` | L3 | test-only: golden-image tests of the CPU renderer and GPU-vs-CPU parity; empty library, dev-dependencies only |
| `scopes` | L3 | video scope maths: waveform, parade, histogram, YUV / HLS vectorscopes, numeric summaries ([crates/scopes/README.md](../crates/scopes/README.md)) |
| `export` | L3 | render → encode → mux pipeline, progress/cancel |
| `engine` | L4 | `Session`, command registry, undo history, media pool, jobs, interchange glue |
| `ui-egui` | L5 | the egui frontend: docking, panels, timeline, monitors, playback, control-channel handlers |
| `automation` | L5 | MCP server (`rmcp`, stdio), headless or bridged to the running app |
| `platform` | L5 | OS media FFI only: hardware video decoding (VideoToolbox H.264 / HEVC / VP9 / AV1 on macOS; Media Foundation / Direct3D 11 H.264 / HEVC / VP8 / VP9 / AV1 on Windows; VA-API H.264 / HEVC / VP8 / VP9 / AV1 and NVDEC H.264 / HEVC / VP8 on Linux, with our own parsers and DPBs driving the stateless hardware; a no-op elsewhere) behind `codecs::VideoDecoder`, with transparent fallback to our decoders, and hardware H.264 encoding (VideoToolbox, opt-in) and H.265 encoding (VideoToolbox, the only H.265 encoder; the format exists only where a hardware encoder does) and NVIDIA NVENC H.264 (Windows and 64-bit Linux, opt-in), H.265 (Windows and 64-bit Linux, FilmCraft's only H.265 encoder there), and AV1 Main 8-bit / Main 10 HDR encoding (Windows only) behind `export::VideoEncoder`; H.264 declines to the built-in encoder for what the hardware does not take; AV1 and H.265 have no software fallback; lowers the priority of background job threads (macOS: default QoS at relative priority −15, [ADR 0002](adr/0002-background-thread-priority.md)). The one crate allowed `unsafe` ([ADR 0001](adr/0001-platform-ffi.md), [README](../crates/platform/README.md)) |
| `filmcraft` | L6 | desktop binary: eframe/wgpu window, cpal audio output, file dialogs, native macOS menu, TCP control server |
| `filmcraft-cli` | L6 | headless CLI: `exec`, `run`, `inspect`, `describe`, `commands`, `import`, `export`, `render`, `probe`, `mcp`; `--bridge` targets the running app |
| `filmcraft-web` | L6 | the browser app (wasm32): eframe web runner on WebGPU/WebGL2, Blob-backed services, OPFS recovery, WebAudio, WebCodecs, `window.filmcraft` API ([web.md](web.md)) |

### What `cargo xtask layers` enforces

The table of layers lives in `xtask/src/main.rs` (`LAYERS`). It also reserves names for planned
crates. The check reads `cargo metadata` and looks at normal and build dependencies (dev-dependencies
are exempt):

| Rule | Detail |
|---|---|
| Every crate has a layer | A new crate fails the check until it is added to `LAYERS`. |
| Only downward edges | A crate may not depend on a crate in a higher layer. |
| Same-layer edges are listed | From L1 up, a same-layer edge must be in `SAME_LAYER`: `media→frame`, `project→media`, `project→frame`, `gpu→render`, `export→render`, `cli→filmcraft`, plus a few reserved for planned crates. |
| L0 codecs stay standalone | L0 crates other than `time`, `geom`, `color`, `bitstream`, `testkit` may depend on no workspace crate except `filmcraft-bitstream`. External crates such as `thiserror` and `rayon` are allowed. |
| No UI/OS crates below L5 | `egui`, `eframe`, `egui-wgpu`, `winit`, `rfd`, `cpal`, `muda` are allowed only in L5 and L6. |

`cargo xtask wasm` runs `cargo check --target wasm32-unknown-unknown` on every L0–L4 crate, the
egui UI and the web app, so everything up to the engine stays web-portable and the web app builds
([web.md](web.md)). `unsafe_code = "forbid"` applies workspace-wide, except in `platform`
(`deny`, allowed only on its FFI modules; [ADR 0001](adr/0001-platform-ffi.md)).

## 2. Time base

All time is `filmcraft_time::Tick(i64)` at `TICKS_PER_SECOND = 254_016_000_000`.

That number divides evenly into the frame duration of every broadcast rate (23.976, 24, 25, 29.97,
30, 48, 50, 59.94, 60, 120…) and the sample duration of every common audio rate (8 kHz to 192 kHz,
including the 44.1 kHz family). So frame and sample positions are exact integers, edits never drift
at 29.97, and audio and video line up to the sample.

| Type | Use |
|---|---|
| `Tick` | timeline and media positions and durations |
| `FrameRate { num, den }` | `frame_duration()`, `tick_of(frame)`, `frame_at(tick)`, `snap(tick)` |
| `TimeRange` | half-open `start + duration` |
| Timecode | display only (SMPTE NDF/DF, frames, feet+frames, samples); `parse_timecode` and `format_time` |

Commands take time as `time` (ticks), `frame`, `seconds` or `timecode`; the engine converts once at
the boundary.

## 3. Data model (`filmcraft-project`)

```text
Project
├─ root: Bin                         tree of bins
├─ items: map ItemId → ProjectItem   flat
│    kind: Media(MediaClip) | Sequence(Sequence) | Subclip{..} | AdjustmentLayer{..} | Graphic{..}
└─ next_id

Sequence
├─ settings: frame rate, size, sample rate, …
├─ video_tracks / audio_tracks: Vec<Track>
├─ markers, mark_in / mark_out
Track
├─ locked, sync lock, targeting, mute/solo/visibility
├─ items: Vec<TrackItem>             sorted, never overlapping
├─ transitions: Vec<Transition>
└─ audio: volume_db, pan, effects (mixer inserts), mixer: MixerStrip
     (automation mode + lanes, sends, output, record arm, solo safe, input map)
Sequence (audio) ─ submix_tracks: Vec<Track>, master_volume_db / master_effects / master_mixer
TrackItem (a clip instance)
├─ item: ItemId, start (timeline ticks), source_in (media ticks), duration, speed
├─ link group, label, enabled
└─ effects: Vec<EffectInstance>      intrinsic Motion/Opacity/Volume… first, then standard effects
EffectInstance
├─ effect id, enabled, params: id → constant value or keyframe track
└─ masks: Vec<Mask>                  path (keyframable Bézier), feather, opacity, expansion, inverted, mode
```

- **Graphic clips** ([graphics.md](graphics.md)) reference a `Graphic` canvas item; their text and
  shape layers are hidden `graphic_text` / `graphic_shape` effect instances on the track item.
- Everything is plain serde data. `Sequence::check()` validates the invariants (no overlaps, unique
  ids), and the engine runs it after every sequence edit.
- Timeline positions are sequence ticks; `source_in` and keyframes are in media time, so trims and
  splits never move keyframes.
- **Effect definitions are data.** `project::effect::effect_defs()` lists every video effect,
  audio effect and transition with its parameter schema. The Effects panel tree, the Effect
  Controls rows and the parameter docs agents see are all generated from it.
- **Project files** (`.fcproj`) are the project serialised as JSON. Saves are atomic: write a
  temporary sibling file, then rename it over the target.

## 4. Command system (`filmcraft-engine`)

```rust
pub struct CommandSpec {
    pub id: &'static str,                 // "sequence.addEdit"
    pub label: &'static str,              // "Add Edit"
    pub menu: &'static [&'static str],    // ["Sequence"]; empty = not in menus
    pub shortcut: Option<&'static str>,   // "Cmd+K" (Cmd = ⌘ on macOS, Ctrl elsewhere)
    pub params: &'static str,             // r#"{"time":ticks?}"#, shown to agents
    pub enabled: fn(&Session) -> Result<(), String>,  // Err carries the reason
    pub run: fn(&mut Session, &Value) -> Result<Value>,
    pub journal: bool,                    // false for read-only queries
}
```

- All commands are in `crates/engine/src/commands.rs` (`cmd!` for actions, `query!` for read-only
  queries such as `project.inspect`, `sequence.inspect`, `effects.list`, `jobs.list`). Ids follow
  the menu structure: `file.*`, `edit.*`, `clip.*`, `sequence.*`, `markers.*`, `timeline.*`,
  `effects.*`…
- `Session::execute(id, params)` finds the spec, checks `enabled`, runs it and appends it to the
  journal.
- **Undo.** Edits go through `Session::edit(label, |project, state| …)` or
  `Session::edit_sequence(label, |seq, ctx, state| …)`. These clone the project, apply the closure,
  and on success push the old `Arc<Project>` with the label onto the undo stack (200 entries).
  On error nothing changes. `edit.undo` and `edit.redo` swap snapshots. Thanks to structural sharing
  a snapshot costs little.
- **Editor state** (`EditorState`: active sequence, playheads, selection, targeting, edit points…)
  is serde, so agents can read it with `state.inspect`.
- **Events** (`ProjectChanged`, `Toast`, `OpenSequence`, `OpenSource`) are drained by frontends
  each frame.
- **Event log** (`Session::log`, `engine::panels`): every failed top-level command (an error; a
  disabled one is a warning), messages and error toasts, auto-save errors, and background jobs
  starting, finishing, failing or being cancelled. Repeats of the newest entry bump its count. The
  Events panel shows it; `events.list {level?, since?}` and `events.clear` reach it headless.
- **UI-only commands** (tools, playback, zoom, panels, workspaces) live in
  `crates/ui-egui/src/menus.rs` (`UI_COMMANDS`). The menu bar is built from the engine registry plus
  this table, and `menus::invoke` is the single entry point for menus, shortcuts and the control
  channel.

## 5. Media, render and playback pipeline

```text
file ──► codecs (MP4/MOV, MKV, audio)        demux + decode, GOP-aware seek
          │   decoder registry: h264, hevc, vp9, av1, prores, dnx, mjpeg (+ any registered first:
          │   platform's VideoToolbox (macOS) or Media Foundation (Windows) H.264 / HEVC / VP9 / AV1, falling back to ours)
          ▼
        media::MediaSource ──► frame cache (byte-budgeted LRU, shared)
          ▼
        render::render_sequence(project, seq, t, scale)        CPU reference
          per track bottom→top: map timeline t → media t (speed), fetch frame,
          standard effects → Motion → Opacity/blend, transitions, composite
          in linear-light premultiplied f32
          │
          └─ render::plan::plan_frame → gpu::GpuCompositor     GPU path
               layers = decoded YUV/RGBA frames + matrix + opacity + blend mode;
               anything the shaders don't cover is pre-rendered on the CPU
          ▼
        ui-egui frames.rs worker pool ──► monitors (program/source), thumbnails, prefetch
```

- **Sources.** `media::MediaSource` yields `video_frame(FrameRequest)` and
  `audio(start, frames, rate)` in media time. Sources are `Send + Sync` and shared by monitors,
  thumbnails, playback and export. The engine's `MediaPool` creates one per project item, lazily,
  through registered openers (`codecs::openers()`: MP4/MOV, MKV/WebM, audio files).
  New MXF imports expose each PCM track at the first track's sample rate as an independent
  `audio_stream`, keeping stereo channels together. Older projects that stored one combined
  stream retain its channel order and stop at the shortest track, including on proxy fallback.
  Timeline documents (XML, AAF, …) number channels across a file's tracks, so the media they link
  is read that way too, as is an item with one stream that is relinked to a file whose first track
  holds fewer channels. Read that way for a document, and by the items Breakout to Mono makes,
  each track keeps its own length, and the stream's codec name ends in `(all tracks)`; a saved
  project keeps that, while an older one, without it, still stops at the shortest track.
  Modify ▸ Audio Channels numbers such a file's channels through all its tracks. A project item's
  map of one clip per track changes nothing; any other map reads the item as one stream, and the
  clips already made from it keep the channels they play. On timeline clips a pick that one track
  holds moves the clip to that track's stream, and a pick across tracks reads the item as one
  stream too. Panels show the channels of all the tracks, and Get Media File Properties also
  lists each stream (`audioStreams`). XML,
  FCPXML and OTIO exports write such a file as one stream with the summed channel count and
  number each clip's channels through the whole file, so a re-import
  plays the same track. OTIO carries an MXF clip's channels in FilmCraft's clip metadata. Where
  FCPXML (no channel choice) or FCP7 XML (one channel per clip) cannot hold them, the export puts
  them in a `FilmCraft Source Channels` audio filter: FilmCraft reads it back, and the export
  report says that other applications do not. A linked AAF source names one channel of the file,
  so unless audio is broken out to mono a later track that plays two or more channels needs
  embedded or separate audio. OMF needs one of those for every later track.
- **Pixel aspect ratio.** Demuxers report it in `VideoStreamInfo::par` (MP4/MOV `pasp`, Matroska
  display size, MXF aspect ratio, AVI OpenDML `vprp`, MPEG sequence header / VUI); Interpret Footage's
  `Interpretation::par` overrides it (`clip.interpretFootage {pixelAspect}`), and
  `SequenceSettings::par` is the sequence's. Both go through `project::checked_par` (a zero term
  or more than 8:1 either way = square). `render::motion_matrix` works in square display units,
  so a 1440 x 1080 clip with 4:3 pixels fills a 1920 x 1080 square-pixel sequence at 100 %
  (Scale to Frame Size, Set to Frame Size and Fit / Fill use `Project::conformed_source_size`);
  graphics and adjustment layers are in sequence pixels. New Sequence From Clip copies the clip's
  ratio, and the Source and Program monitors draw the picture at its display aspect. The
  renderer does not read decoded frames' own `VideoFrame::par`.
- **Offline media and proxies.** The pool caches each item's source per reference (path, offline
  flag), so relinking and undo take effect at once. Media that can't be opened renders the offline
  slate (`render::offline`) instead of failing. With proxies enabled, an item with a proxy reads
  it through `ProxySource`, which reports the original's size. The project holds two records of
  a file (`FileRecord`: the file, its stamp and its identity, all from one read of it): each
  item's record of its original (`MediaClip::last_read`), taken by the open that reads the file
  (import, the media watcher, a relink, and the job an opened project starts for the files its
  proxies' records need, `Session::read_anew`), and
  what its proxy was made from (`MediaClip::proxy_made_from`). A proxy is current only where the
  two prove it was made from the item's file, by identity and by stamp wherever the files are,
  and stale otherwise (`MediaClip::proxy_is_stale`, decided from the project alone): the item then
  reads the original, as it does when the proxy is missing or won't open. Every read is also kept
  as the latest at the path its item names, beside the watcher's stamp of that path
  (`Session::media_stamps`); every item on the path takes a read of the watcher's at once, a
  read anew once it lands, the newest asked for at the path or a proxy job's own copy of the same
  file opened since (`Session::land_reads`), and any read at a history change
  (`Session::take_latest_reads`): what was read of a file is a fact
  about the file, not an edit. At a history change the media info that read found comes along
  too, from an item of the project open before it that records the read of the same path and has
  its identity (an image sequence only from a sequence at the same rate; a sequence's and a still's
  own rate stays), and Motion anchors keep their spot in a picture of another size, as at a relink.
  The identity comes along only from the item itself: Make Offline deletes by it, and another
  item's read may have opened a replacement the item was never linked to. Where the item itself
  doesn't hold it in the project before, the media info comes from what the session kept of that
  read (`Seen::found`): the info of any item that held the read with its identity, kept as an
  import, a link or the watcher gave it the read and, at each history change, from the items of
  both projects, one for each way of reading the file (a sequence at each rate, and the file read
  as no sequence). So it comes though every item that held it was deleted by an edit, or is only
  in the project brought back, and again at every later history change. The start timecode does not come along: the clips brought back
  were placed against their own, which Align Timecode compares with a linked file's. It keeps its
  label, recounted if the file's rate or drop-frame counting changed. Where no item holds what
  the read found, only the record comes; a later history change brings the rest once an item
  holds it. A brought-back item whose details never came from a file (media an EDL names) takes
  only the record. So does one made offline in the project brought back: it keeps its details and
  the identity Make Offline may delete by, until a later history change brings it back online. An
  item whose record or details change so lets go of the sources opened under the old ones, its
  proxy's included.
  Export
  always uses `MediaPool::full_res_provider`. Background jobs open their own copy of a file, so
  they never take turns with the monitors on one decoder. Exports and Render Previews open one of
  each file they can stream (`MediaPool::own_source`, `PoolProvider::own_sources`). Proxy and transcode jobs open one of every file, and each output
  records what its copy read, taken through its own reader (`ByteReader::modified`,
  `relink::identity_of_reader`; `MediaPool::open_copy`). See
  [project-files.md](project-files.md#media-offline-relinking-proxies-ingest).
- **Opens racing changes.** The pool opens files outside its lock, so an item can change while
  one opens: the watcher reads the file replaced on disk, the item is removed, the pool is
  cleared. Each item has a generation that every such change advances. An open caches its source,
  and changes the item's offline reason, only if the item's generation is still the one it read
  before it began; otherwise it is dropped and the item resolved again from what is cached now.
  So an open that began before a file was replaced never caches the old file over the new one,
  while opens that overlap only each other are all cached, the last one kept.
- **Seeking.** `codecs::Mp4Source` seeks to the preceding sync sample and decodes forward, caching
  every frame of the GOP. Sequential playback reuses the decoder. Decoders implement
  `codecs::VideoDecoder`. `register_video_decoder` puts a factory in front of the built-in ones, so a
  hardware decoder can take precedence. The GOP cache never holds its lock while decoding.
- **Exact pictures for what is written.** A factory registered with
  `register_video_decoder_with_tolerance` makes decoders whose pictures may differ from ours by the
  rounding their format leaves to decoders (#6446). The monitors use them like any registered
  decoder. An export, a proxy, a render preview and an exported frame read their sources through
  `filmcraft_render::ExactSources`, which marks each picture request
  (`filmcraft_media::cancel::with_exact`): the GOP cache then decodes with `exact_video_decoder`,
  and first drops such a decoder and every picture it cached when the source is the one a monitor
  has open. The monitor gets its decoder back at its next decode. No factory is registered with a
  tolerance today. The rule is about registered decoders: the web build's WebCodecs sources decode
  outside the registry, as before.
- **Hardware decoding.** The apps (desktop, CLI / headless MCP, bench) call
  `filmcraft_platform::register()` at startup, which on macOS registers a VideoToolbox factory for
  `avcC` / `hvcC` / `vpcC` / `av1C` streams (8 / 10-bit, 4:2:0 and 4:2:2; elsewhere it does nothing),
  and on Windows a Media Foundation one (below). The factory
  declines (our decoder is used) when Settings ▸ Playback ▸ Hardware decoding is Off
  (`codecs::hw::set_hardware_decoding`, applied by the engine whenever preferences change), for
  formats it does not take, and when the OS cannot create a *hardware* session for the stream
  (VideoToolbox VP9 makes its session at the first key frame, so a rejected session surfaces
  there and falls back instead).
  Its decoder is a `platform::HybridDecoder`: VideoToolbox decodes asynchronously (two access
  units in flight), a reorder buffer restores presentation order (the stream's own depth,
  `max_num_reorder_frames` / `sps_max_num_reorder_pics`, from `codecs::hw::NalStreamInfo`, for
  H.264 / HEVC; none for VP9 / AV1, whose shown pictures come out in presentation order), and
  the decoded biplanar `CVPixelBuffer` is copied into planar `Yuv8` / `Yuv16`. Colour, pixel
  aspect, random-access and disposable answers come from the same helpers as the software
  decoders (`video::vui_color`, `sar_par`, `h264_disposable`, `hevc_disposable`), so the two are
  interchangeable (bit-exact in the parity tests). If the hardware fails mid-stream (decode error,
  session lost to a GPU change or sleep, changed in-band parameter sets), the hybrid builds
  `codecs::software_video_decoder` (built-in factories only), replays the samples since the last
  restart point and continues in software for that instance; it is logged and counted. A source
  already open keeps its decoder when the setting changes, until it is reopened. `perf.stats`
  `decode.hardware` reports hardware vs software frames, sessions, declines and fallbacks, the
  registered `backend`, and in `reasons` why streams were decoded in software: the reason each
  decoder gave when it turned a stream down or failed part-way, tallied by decoder, codec and
  picture size (a bounded list; `reasonsOmitted` counts what did not fit) (#6449).
  On Windows the decoder (`platform::media_foundation`) is a Direct3D-aware decoder MFT driven at
  the level of single access units (no Source Reader: the demuxer above already delivers the
  samples): the `avcC` / `hvcC` sample becomes Annex B, the MFT is given the process's Direct3D 11
  video device through an `IMFDXGIDeviceManager` so it decodes with DXVA, and its NV12 (8-bit) /
  P010 (10-bit) texture is read back through a staging texture (the one GPU to CPU copy) into
  planar `Yuv8` / `Yuv16`. H.264 Baseline / Main / High, HEVC Main / Main 10, VP8, VP9 profiles 0 / 2
  and AV1 main (8- and 10-bit), 4:2:0, progressive (VP8 / VP9 / AV1 samples go in as they are, not
  as Annex B);
  everything else, and any stream the GPU's DXVA decoder does not list, is declined. A decoder that
  would hand back system-memory pictures (Microsoft's decoder MFTs do that when DXVA is not
  available) fails the stream, so the hybrid continues with our decoder and Windows' software
  decoding is never used in its place. Zero-copy (the texture straight to wgpu) is not done yet.
  Decoders run slices on rayon, so an export worker waiting inside a decode can pick up another
  frame of the same source. A request that finds the shared decoder busy decodes with a private
  decoder.
- **Hardware encoding.** On Windows and 64-bit Linux, `platform::nvenc::export::factory` is registered with
  `filmcraft_export::register_encoder` (`register()` does this once), in front of the software H.264
  encoder. It takes an export only when Export ▸ Hardware encoding (`ExportSettings.hardwareEncoding`,
  `HardwareEncoding::Auto`) is Auto, which is off by default: hardware streams differ from ours, and
  exports are otherwise byte-identical from run to run. NVENC (`platform::nvenc`, the driver's
  `nvEncodeAPI64.dll` / `libnvidia-encode.so.1` loaded at run time) then takes RGBA frames (from host memory; on 64-bit Linux an SDR frame the GPU renderer finished on the same NVIDIA GPU is copied from GPU memory instead, `FILMCRAFT_NVENC_GPU_INPUT=off` turns that off), converted to 4:2:0 by the software
  encoder's own conversion, and produces the H.264 samples and `avcC` of an MP4 / MOV. It declines
  (the software encoder runs, counted in `export.hardware.declined`, and the export's `Report` names
  the encoder in `encoder` and says why in `warnings`) two-pass VBR, HDR, MXF,
  interlaced output, sizes outside NVENC's limits, and systems without an NVIDIA GPU or driver.
  A failure during an export ends it with an error: the software encoder cannot take over a hardware
  stream. The same NVENC session also encodes H.265 (HEVC Main 8-bit 4:2:0 SDR, or Main 10 HDR: PQ / HLG,
  BT.2020, limited range, from the float R'G'B' pictures through `rgbf_to_yuv420_10` into P010 input
  buffers, with the HDR10 static metadata as SEI on every IDR for PQ; the `hvcC` is built from the SPS
  the encoder wrote). An HDR sequence exports as HDR H.265 only where a registered probe says so
  (`filmcraft_export::register_hdr_probe`, `hdr_available`; NVENC with 10-bit support), otherwise it is
  tone-mapped to SDR as on macOS: `register()` hands `platform::nvenc::hevc_available` to
  `filmcraft_export::register_format_probe`, so the H.265 format exists where an HEVC encoder does,
  and choosing it is the opt-in (the Hardware encoding toggle governs H.264 only). With no software
  H.265 encoder, what NVENC declines is counted and ends the export with an error that says why.
  On macOS, `platform::hardware_encode` (VideoToolbox H.264, opt-in the same way, and H.265) is
  registered likewise. It too takes the RGBA pictures as they are (`32BGRA` buffers tagged BT.709)
  and VideoToolbox converts them to 4:2:0, so the encode thread only copies: converting on the CPU
  there competed with the render of the next frames for the thread pool and cost more than the
  hardware encode (20 ms a 1080p frame). A VideoToolbox that refuses RGB input on the first picture
  gets the CPU's conversion into NV12 instead, and the export goes on.
- **Compositor.** `render` is the reference for monitors, thumbnails and export. `render::plan`
  turns a frame into GPU layers, each with its opacity and blend mode. All 27 blend modes run on the
  GPU (`filmcraft-gpu`): Normal and Dissolve with fixed-function "over" blending, the others by
  copying the accumulator under the layer into a backdrop texture and compositing in the fragment
  shader with the CPU reference's formulas. The common standard effects run on the GPU too
  (`render::gpufx`, `gpu::fx`): Brightness & Contrast, ProcAmp, Tint, Black & White, Color
  Balance, Leave Color, Change to Color, Color Pass, Color Replace, Channel Mix, ASC CDL, Gamma
  Correction, Levels, Extract, Invert, Posterize, Alpha Adjust, Gaussian Blur and Directional Blur
  (and their legacy aliases), Camera Blur, Sharpen, Unsharp Mask, Crop, Edge Feather, Transform,
  Horizontal / Vertical Flip, Mirror, Offset, Vignette and Video Limiter. When every enabled effect of a media clip is in
  that set (unmasked, with finite parameters, and no Transform shrinking the picture below half
  size, which the CPU pre-filters), the plan hands the GPU the clip's source with
  the effects' parameters evaluated at that time: the source is drawn into an `Rgba32Float`
  working image at the size the CPU decodes it, each effect runs as compute passes with the CPU
  reference's math (effects, then Motion, then Opacity / blend, as on the CPU), and the result is
  placed like any layer. An adjustment layer that covers the whole frame at 100 % opacity in
  Normal, unmasked and with only effects from that set, is a step of the plan: its effects run the
  same way on the composite of the tracks below it, and the result replaces it before the tracks
  above are drawn. The plan is made for the device that composites it (`plan::DeviceCaps`, part
  of the monitor's frame key and of the export's renderer pool): on one without an effect stage,
  or for a frame larger than its textures, the adjustment layer sends the frame to the CPU
  renderer on the thread that plans it, not on the UI thread or inside a renderer. Other standard
  effects, effect and opacity masks, the other adjustment layers,
  nested sequences (except a plain one, whose own layers go into the plan: same frame size and
  colour settings as its parent, nothing on the clip that changes the picture, every layer inside
  blended normally) and non-dissolve transitions are rendered on the CPU for that layer or frame
  and handed to the GPU as an image (a layer image keeps its clip's blend mode), so both paths
  give the same picture. Setting `FILMCRAFT_CPU_COMPOSITE=1`
  forces the CPU path in the desktop app.
- **CPU compositor shortcuts.** The CPU compositor, which is what export runs, works on
  premultiplied linear `f32` images, 33 MB at 1080p, so what it does not allocate, convert or mix
  is time saved. Three shortcuts, each of which gives the general path's bits (compared bit for
  bit, with every blend mode, in `render/src/region_tests.rs`): the canvas stays unallocated
  until a layer needs it, and an opaque bottom layer (an 8-bit or 16-bit Y'CbCr frame without an
  alpha plane, opacity 100 %, Normal) simply becomes the canvas; a plain media frame with an alpha
  plane (a ProRes 4444 banner) is converted and mixed only inside the rectangle where its alpha is
  not zero (`VideoFrame::alpha_region`, `to_linear_f32_region`, `blend::composite_at`), the rest
  being transparent anyway; and working images are recycled through `filmcraft_frame::pool`
  (`take_f32_overwritten` / `recycle_f32`: the buffer comes back with its old contents, so there is
  no zero-fill) by the export pipeline once a frame is converted to 8 bits; a standalone export's
  pipeline frees the idle float images (`pool::trim_f32`) when it goes away, so a finished export
  leaves none behind (parts of a batch, such as render-preview segments, keep them for the next part). A clip
  with effects, opacity masks, frame blending, colour management, or a picture that is not placed
  one to one on the output takes the general path.
- **Frame scheduling.** `crates/ui-egui/src/frames.rs` runs a small pool of worker threads with
  prioritised jobs: the frame on screen first, then playback prefetch, then thumbnails. The UI never
  decodes. It shows the exact frame when it is ready and holds the nearest cached frame meanwhile.
  Play waits for the first frames (`PREROLL_FRAMES`) before starting the clock and sound. Settings limit that wait to 0.5 s by default; 0.1 s is available for a faster start.
  Every refresh, `schedule_playback` asks for the next frames and drops (or cancels, through
  `filmcraft_media::cancel`) jobs for frames the playhead has passed; a new on-screen frame
  replaces the one asked for before (scrubbing); Stop cancels the prefetch. When frames cost more
  than the workers can render in real time (CPU effects), it starts only frames that can still be
  on time and spaces them evenly (`playback_plan`). When one decoder cannot produce the frame rate (a
  slow 4K source; `source_cannot_keep_up`, estimated from the source time of the recent jobs that
  fetched from the source being played), playback
  asks for only the next `SOURCE_BOUND_AHEAD` (3) frames, because the decoder is the serialized
  stage and a longer queue only adds latency, and the monitor shows the newest picture the source
  has (`plan_lookback`: behind the playhead in the play direction by the measured picture latency,
  at most one second) instead of
  freezing on one. When decoding is what falls behind, each job
  tells its sources which frames are already late (`filmcraft_media::cancel::with_catch_up`: the
  playhead's distance, two seconds for a scrubbed-to frame), and the GOP cache skips
  non-reference pictures of late frames on the way (`VideoDecoder::is_disposable`, H.264
  `nal_ref_idc` 0 and HEVC sub-layer non-reference pictures; the wanted frame decodes exactly as
  before). With Settings ▸ Playback ▸ Draft decoding (off by default), frames played at 1/2
  resolution or lower are requested as draft frames (`FrameKey::draft`,
  `filmcraft_media::cancel::with_draft`): the H.264 decoder skips deblocking of non-reference
  pictures (`VideoDecoder::set_draft`), the GOP cache serves those draft frames to draft
  requests only (a paused frame, render or export decodes them again exactly), and draft plans
  hand the GPU box-decimated Y'CbCr planes at the drawn size. `perf.stats` reports the counters.
  GPU plans carry their texels already converted for upload (`filmcraft_gpu::prepare`), so the UI
  thread only copies them. Where the adapter has 16-bit normalized textures (Vulkan, Metal,
  DX12; `filmcraft_gpu::optional_features`), 10- and 12-bit planes are left as their codes
  (`prepare_with`) and upload as `R16Unorm`; elsewhere (WebGPU) they are converted to half floats.
- **Audio clock.** The desktop app passes a cpal output (`apps/filmcraft/src/audio.rs`) to the UI as
  `AudioOut`. While playing, the samples played by the sound card drive the playhead and video follows.
  Without an audio device, playback falls back to the wall clock. `PlaybackMeter` counts timeline
  frames: shown when the exact picture was on screen while due, dropped otherwise (including frames
  passed over without a refresh, not while the window is hidden). `cargo xtask bench-playback`
  measures the whole path headlessly ([testing.md](testing.md) §5).
  Sequence audio goes through the mixer graph (`render::mixer`, §5.1); clip audio effects run on
  `audio-dsp` via `render::audio_fx`.

### 5.1 Audio mixer

```text
clip: gain → clip effects → Volume / Channel Volume / Panner (clip keyframes, media time)
      → audio transitions → summed per track                           render::audio::track_input
track / submix strip:  input map, mono fold → pre-fader inserts → pre-fader sends → mute
      → fader (volume) → meter → post-fader inserts → post-fader sends → pan / balance → output
Mix:  bus sum → pre-fader inserts → fader → meter → post-fader inserts → out    render::mixer
```

- **Model** (`project::mixer`). Every audio track, submix and the Mix has a `MixerStrip`. Static
  values stay in `Track::volume_db`, `pan`, `muted` and the send/effect parameters; automation is
  keyframes in sequence ticks: lanes `volume`, `pan`, `mute` (hold), `send.<i>.level` in
  `MixerStrip::lanes`, and insert parameters (`fx.<slot>.<param>`) in the effect's own keyframes.
  Up to 5 inserts (`EffectInstance::post_fader` picks the side) and 5 sends per strip. Submixes feed
  the Mix or a submix after them (no feedback). All fields have serde defaults, so older projects
  load unchanged.
- **Graph** (`render::mixer::mix_graph`). Lanes are evaluated per sample; effect parameters update
  on an absolute 64-sample grid, so the output does not depend on how callers cut the timeline into
  requests (export batches and device callbacks give identical samples). Inserts that report
  latency delay their strip; each route into a bus gets a compensation delay and the graph is read
  ahead by its total latency. Graph state (DSP, delay lines) is cached per structure and continued by
  sequential readers; other requests start fresh with a pre-roll (effect tails, ≤ 3 s). Tracks run
  in parallel (rayon), buses in order. Mono tracks pan with the −3 dB constant-power law; stereo
  tracks and sends use balance. Solo keeps soloed and solo-safe strips plus everything feeding them
  or fed by them. 24 tracks × (EQ + Dynamics + Studio Reverb) + a compressed submix renders at
  ~6× realtime on one core (release).
- **Automation modes** (Premiere semantics). Off ignores lanes; Read plays them; Latch records from
  the first touch and holds the last value until playback stops; Touch records while held and ramps
  back to the existing automation over the **automatch time** (Preferences ▸ Audio, 1 s); Write
  records every control from playback start (then switches to Touch unless "Switch to Touch after
  Write" is off).
- **Recording** (`engine::mixer`). Playback start runs `mixer.recordStart`, stop runs
  `mixer.recordStop`. Fader and knob drags send `mixer.touch` (value, playhead) while held and
  `mixer.release` when let go. Held values go to `render::mixer::LiveMix`, which the playing mix
  reads, so moves are heard at once. At stop each gesture stream is thinned (linear keyframe
  thinning, optional minimum time interval) and written over its time range as one undo step,
  with boundary keyframes that keep the automation outside the range unchanged.
- **Live state.** `PreviewStore::live` (`LiveMix`) also carries per-strip meter peaks posted by the
  mix (one per channel; Track Mixer and Audio Meters read them), the voice-over input level (Meter
  Input(s) Only) and the newest project snapshot, which the audio callback uses, so edits made
  during playback are heard.
- **Audio Clip Mixer automation.** Each audio track has a Clip Mixer mode (`clipMixer.setMode`,
  session state `EditorState::clip_mixer_modes`, Read by default). During a pass the Clip Mixer's
  fader and pan knob are gestures on the track's `clip.volume` / `clip.pan` lanes
  (`clipMixer.touch` / `clipMixer.release`): the clip under the playhead plays the held value at
  once (`render::audio::track_input_live`), and Latch / Touch / Write follow the track rules. At
  `mixer.recordStop` each stream is thinned and written as **clip keyframes** (Volume `level`,
  Panner `balance`, in media time) into every clip it covers, with boundary keyframes that keep the
  clip's values outside the range; one undo step for the whole pass.
- **Track Mixer view.** The panel's dock panel menu has Show/Hide Tracks (`mixer.showHideTracks`)
  and Meter Input(s) Only (`mixer.meterInputOnly`, a toggle command: record-armed tracks meter the
  voice-over input). The transport's record button runs `voiceover.recordToggle`.

### 5.1.1 Multichannel and 5.1

```text
5.1 track (6 ch: L R C LFE Ls Rs) ─┐                         ┌─► 5.1 Mix ─► 6-ch export / 5.1 device
stereo / mono track ──5.1 panner───┼─► 5.1 submix / 5.1 Mix ─┤
5.1 strip ──BS.775 downmix─────────┴─► stereo bus            └─► stereo device: 5.1 Mixdown Type fold
```

- **Model.** `Track::channels` (Standard = Stereo, Mono, 5.1, Adaptive) and
  `SequenceSettings::audio_master` (the Mix: Stereo, Mono, 5.1, Adaptive) existed already;
  `file.newSequence {mix, trackType}` and `sequence.settings {mix}` set them, `mixer.setStrip
  {channels}` / `mixer.addSubmix {channels}` per strip. The 5.1 panner is four lanes in
  `MixerStrip::lanes` (`pan51.x`, `pan51.y` −100…100, `pan51.center` 0…100 %, `pan51.lfe` dB): a
  lane without keyframes stores the static value, so no new project fields were needed and the
  puck is automatable like any lane.
- **Maths** (`audio_dsp::channels`). 5.1 order is L, R, C, LFE, Ls, Rs everywhere inside FilmCraft.
  Downmix is ITU-R BS.775 (`Lo = L + k·C + k·Ls`, `Ro = R + k·C + k·Rs`, mono
  `M = k·L + k·R + C + ½·Ls + ½·Rs`, `k = 1/√2`, LFE omitted); upmix puts mono on C and stereo on
  L/R. The panner splits a point source front/rear and left/right with the sine/cosine
  constant-power law and gives the centre speaker `center·(1 − |x|)` of the front power (Σg² = 1).
  Stereo sources sit at the puck ± 1 in x; 5.1 sources keep their layout moved by the puck's offset
  from front-centre (the default puck is the identity). LFE gets the source LFE (5.1) or the mean of
  the source channels (mono/stereo, default −∞) times the LFE level.
- **Graph.** Buses are 2 or 6 channels wide (`render::mixer::width_of`); inserts are built for the
  strip's width; routes convert between widths (5.1 panner into 5.1 buses, BS.775 into stereo
  buses); meters have one value per channel. `mix_graph` returns the Mix's width;
  `audio::mix_sequence` always returns stereo, `mix_sequence_layout` any layout and mixdown. Clips
  on 5.1 tracks play the source's first six channels (or the six picked with Modify ▸ Audio
  Channels), mono/stereo sources upmixed; clip effects run on all six channels.
- **Playback.** On a device with ≥ 6 output channels a 5.1 Mix plays as six channels; on a stereo
  device it is folded with Preferences ▸ Audio ▸ 5.1 Mixdown Type (Front Only, Front + Rear
  Surround = BS.775, Front + LFE, Front + Rear Surround + LFE; `PreviewStore::mix_layout`).
- **Export.** Audio Channels Mono / Stereo / 5.1: WAV writes `WAVE_FORMAT_EXTENSIBLE` with channel
  mask `0x3F`; QuickTime PCM (ProRes, DNxHR, MJPEG) adds a `chan` atom
  (`kAudioChannelLayoutTag_MPEG_5_1_A`); AAC uses channel configuration 6 (our encoder already
  supported 1–8 channels; the exporter reorders to AAC's C, L, R, Ls, Rs, LFE). A stereo export of a
  5.1 Mix is the BS.775 downmix.

### 5.1.2 Voice-over recording

**Voice-over recording** (`engine::voiceover`, `audio.voiceover.*`). The record point R is the playhead, or the In point when In/Out are set (punch-in; punch-out P at the end of the Out frame, one frame after the Out mark). Playback starts the pre-roll before it (C = max(0, R − pre-roll)) and the input is captured from C. When the UI's audio clock really starts, `audio.voiceover.sync` restarts the capture there. `audio.voiceover.stop` keeps the audio from R to min(stop, P), writes a mono 32-bit float WAV `<Name> <n>.wav` (Scratch Disks ▸ Captured, else next to the project, else the data or temporary directory), imports it and overwrites it onto the record track at R as one undo step. The record track is the given one, else the record-armed one, else the first targeted one. Input goes through the `AudioInput` trait: cpal in the desktop app (`apps/filmcraft/src/audio_in.rs`, on its own thread), and `SyntheticInput` headless, which produces exactly the samples the timeline asks for so recordings land sample-accurately. Voice-Over Record Settings (Source, Input channel, Name, Countdown Sound Cues, Pre-/Post-roll) are preferences (`voiceOver`). The track header's microphone records or stops, and a right-click opens the settings dialog. Countdown beeps (1 kHz, 100 ms, each whole second of pre-roll and at R) are mixed into playback, an overlay counts down, and playback stops at P + post-roll. A take records anywhere, also on the empty timeline past the end of the sequence: starting it never returns the playhead to the beginning, and playback keeps going past the end until the take is stopped.

### 5.1.2a Text to Speech (narrations)

**Narrations** (`engine::narration`, `tts.*`; voices in `filmcraft-tts`). The Text to Speech panel (Window ▸ Text to Speech) writes a script with pause markers (`[pause 1s]`), a voice, a vocal pitch and a pace; `tts.create` synthesizes it, writes `Narration <n>.wav` (mono 32-bit float, 24 kHz, where voice-over recordings go), imports it and places it at the playhead on the first free targeted audio track, else the first free audio track, else a new one, as one undo step. The settings are kept per generated item in `Project::narrations` (schema v14). Selecting a narration clip loads it into the panel; `tts.edit` writes a new file (beside the previous one) and swaps the clip to it, keeping the clip's start, duration and speed: longer speech is kept whole in the file but plays only to the clip's end; shorter speech is padded with silence to the clip's length. The old item and narration stay, so undo is exact. `tts.preview` synthesizes without changing the project and the UI plays `Session::tts_preview` on the audio output. Built-in voices are an original formant synthesizer (robotic, no download). The natural voices (feature `neural-voices` of the desktop app, off by default) are Kokoro-82M on candle (`filmcraft-tts`) fed by `filmcraft-tts-text` (normalizer, CMUdict + letter-to-sound); their 336 MB package is downloaded once after the user confirms (`tts.downloadVoices`, a job). The UI synthesizes with `tts.render` (a job filling `Session::tts_cache`) and then runs create / edit / preview, which use the cache.

### 5.1.3 Remix

```text
clip media (source In … +duration) ─► audio_dsp::remix::analyze: spectral-flux onsets → tempo (autocorrelation, 50–200 BPM)
  → DP beat tracker → per-beat chroma + mel cepstra → beat self-similarity
  ─► plan(target, Segments, Variations): intro … joints at beat boundaries … outro, length within one beat
  ─► hidden clip effect `remix` (target, sliders, original duration, plan in ticks) ─► render::remix::read (20 ms equal-power crossfades)
```

Clip ▸ Remix ▸ Enable Remix / Remix Properties… / Revert Remix (`clip.remix.*`; agents can use `clip.remix {duration|seconds…}`) and the Remix tool in the Rate Stretch group (drag a music clip's Out edge) retime a music clip to a target duration. The analysis finds the beat and compares every pair of beats by harmony (chroma) and timbre (cepstra). Each joint leaves the music at one beat boundary and continues at the beat boundary whose four beats on either side sound most alike. The intro and outro are kept, and the result lands within one beat of the target. Segments (0–100) sets the number of joints (1–3, more for long extensions). Variations (0–100) sets how far a joint may move from its evenly spaced position (±1–8 beats). The state is a hidden effect instance with no definition, so panels, the effect chain and Paste Attributes ignore it. The plan is stored in ticks, so playback and export read it without re-analysing. A remix never moves other clips: one that would overlap the next clip is refused, and Revert restores the original duration. Results are deterministic and the analysis is cached per media range.

### 5.2 Essential Sound

```text
clip.essential (type + settings)  ──apply()──►  clip effects marked `essential`, clip gain, Volume, Panner
essentialSound.autoMatch   BS.1770 integrated loudness of render::audio::clip_signal (mono clips as one channel) → match gain (clip gain)
essentialSound.generateDucking   trigger clips' summed level (10 ms hops) → activity regions → Volume keyframes
```

- **Model** (`project::essential`). A clip's `essential: Option<EssentialSound>` holds its audio type
  (Dialogue / Music / SFX / Ambience) and per-type sections: Loudness (match gain, measured and target
  LUFS), Repair (Reduce Noise, Reduce Rumble, DeHum 50/60 Hz, DeEss, Reduce Reverb), Clarity
  (Dynamics, EQ preset + amount, Enhance Speech), Creative (Reverb preset + amount, Stereo Width for
  Ambience), Ducking (against types, sensitivity, reduce by, fades), Pan, Clip Volume and Mute.
- **Effects under the hood.** `essential::apply(item, old, t)` turns the settings into ordinary clip
  effects (Highpass, DeNoise, DeHummer, DeEsser, DeReverb, Dynamics Processing, Parametric Equalizer,
  Enhance Speech, Stereo Width, Studio Reverb) flagged `EffectInstance::essential`, in that order, ahead
  of the user's own effects. Only parameters whose derived value changed are written (at the playhead),
  so keyframes added in Effect Controls survive. A section switch bypasses its effects, a slot switch
  removes its effect, clearing the type removes them all. Auto-match gain, Clip Volume (an offset on
  the Volume level or on all its keyframes) and Pan are applied as deltas, so clearing restores the
  clip. Because these are normal effects, playback, the mixer and export need nothing special.
- **Loudness.** The clip signal (clip gain + effects, before Volume) is measured with the BS.1770
  meter; the gain is linear after the effects, so one measurement hits the target exactly. Targets are
  preferences (`audio.dialogueTargetLufs` −23, `musicTargetLufs` −25, `sfxTargetLufs` −21,
  `ambienceTargetLufs` −30).
- **Ducking.** Sensitivity 0…10 maps to a threshold −20 − 4·s dBFS on the summed trigger signal (50 ms
  window); regions shorter than 100 ms are dropped and pauses under 250 ms bridged; each region gets a
  fade-down before it and a fade-up after it (`audio_dsp::ducking::duck_keyframes`), written as Volume
  level keyframes that replace earlier ones.
- **Presets** (our own names and values) per type; user presets are saved in preferences
  (`essentialSound.userPresets`). Music remixing to a duration is Clip ▸ Remix (§5.1.3).
- **Enhance Speech** is a DSP chain (high-pass, de-mud, presence and air EQ, expander, compressor), not a
  model: no speech-enhancement model with an open licence that we could ship and verify is bundled.
  DeepFilterNet (MIT/Apache-2.0, Rust inference via tract) is the candidate for a future optional
  integration behind a trait.

### 5.3 Masks

Every video effect and the intrinsic Opacity carry `EffectInstance::masks` (`project::mask`).
A mask is a closed cubic Bézier `MaskPath` in clip pixels (ellipse = four smooth vertices with
circular tangents, 4-point polygon = corner vertices, the pen draws arbitrary vertices), stored as a
`ParamValue::Path` so the ordinary keyframe engine animates it (vertex-wise interpolation; paths
with different vertex counts hold). Feather, Opacity and Expansion are ordinary float parameters.

- **Coverage** (`render::mask`): the path is flattened (≤ 0.05 working px chord error); the
  signed distance to the polygon (nonzero winding) plus Expansion goes through a falloff of width
  max(Feather, 1) centred on the edge (linear = exact box-filtered antialiasing at Feather 0,
  blending into smoothstep as Feather grows). Masks combine top to bottom with Add / Subtract /
  Intersect / Lighten / Darken / Difference; Inverted and Opacity apply per mask.
- **Semantics.** A masked effect is `lerp(original, effected, coverage)` per premultiplied channel
  (the effect only applies inside); Opacity masks scale the clip's layer before Motion, so they
  follow the clip's transform. Adjustment-layer masks are in sequence pixels.
- **GPU.** `filmcraft-gpu::GpuMask` evaluates the same coverage and mix in WGSL (compute), tested
  to agree with the CPU within 3·10⁻⁶. Layers with masks are CPU-rendered images in frame plans.
- **Editing.** `masks.*` commands (add / remove / set / moveVertex / translate / addVertex /
  removeVertex / toggleVertexSmooth / roundCorners / select / list; `masks.add` takes a
  `cornerRadius` for a rounded rectangle); keyframe commands take `"mask": n`. The
  Program monitor overlay drags vertices, Bézier handles, the whole mask and the feather /
  expansion handles; a marquee from outside the shape or Shift-click selects several vertices,
  which move together (`masks.moveVertex` `vertices`); drags merge into one undo step.
- **Tracking** (`render::track`, `masks.track`): Shi–Tomasi features inside the mask, pyramidal
  Lucas–Kanade (4 levels, 15×15 window) with a forward–backward check, then RANSAC + least squares
  for Position / Position & Rotation / Position, Scale & Rotation (2D Procrustes). Each frame's
  transform moves the path, written as Mask Path keyframes while the background job runs (one undo
  step per run; `jobs.cancel` stops and keeps what was tracked). Frames are tracked at ≤ 960 px
  wide. On synthetic footage with known similarity motion the path stays within 0.3 px over 20 frames.

### 5.4 Colour management

```text
frame (Y'CbCr/RGB + metadata) ─► source colour space: Interpret Footage override, else colr/MKV Colour, VUI,
     or the base layer a Dolby Vision record names
  ─► decode table (sRGB/BT.709, PQ, HLG scene light, camera log) ─► HLG OOTF (γ = 1.2 into HDR,
     or the SDR display's ≈ 0.846 straight to SDR light — the `hlgSdr` choice)
  ─► BT.2446 A (HLG into SDR, Auto Tone Map Media, broadcast choice) ─► 3×3 to working gamut
  ─► BT.2390 (PQ into SDR, Auto Tone Map Media) ─► gamut mapping
  ─► effects + compositing in working linear (1.0 = reference white = SDR white = 203 cd/m²)
  ─► monitors: working → SDR BT.709 (tone map from HDR, gamut map from BT.2020)
  ─► HDR export: working → PQ/HLG BT.2020 R'G'B' → Y'CbCr (BT.2020 NCL) + VUI/colr/mdcv/clli/SEI
```

- **Model.** `SequenceSettings::color` (`ColorPipeline`: working space Rec. 709 / Rec. 2100 PQ /
  Rec. 2100 HLG, wide gamut, auto tone map) and `Interpretation::color_space` (per media item;
  `None` = from metadata). Commands: `sequence.colorSettings`, `clip.interpretFootage`,
  `color.spaces`, `media.colorInfo`. Where no tag in a file gives the matrix, transfer or
  primaries, a Dolby Vision record does when its base layer is HDR (`codecs::base_layer_color`);
  else the metadata holds a default (BT.709 transfer and primaries, the matrix by frame
  size). Where the reader tracks the source of each value, `media.colorInfo`'s `assumed`
  and `probe`'s `video.color_assumed` flag defaults and approximations. FilmCraft reads
  matrix code 10 (BT.2020 constant luminance) as BT.2020 non-constant luminance and
  marks that approximation as assumed. Code 9 specifies it explicitly and leaves the
  flag clear. The MPEG transport stream reader reports neither flag for H.264 or HEVC.
  Both fields are `null` for those streams, even with code 10.
- **Maths** in `filmcraft-color` (`transform`, `log`, `spaces`; formulas and sources in
  [crates/color/README.md](../crates/color/README.md)), with the HLG OOTF and its system gamma
  from craft-libs' `craft_color_transform::hlg`; the renderer side is `render::colorman`.
- **Fast path.** A Rec. 709 sequence without wide gamut and media whose metadata says Rec. 709 /
  sRGB decodes exactly as before, and its layers stay on the GPU. Display-referred HDR/wide-gamut
  Y'CbCr on a plain Rec. 709 sequence also stays on the GPU: `GpuInputParams` carries the curve,
  HLG OOTF, tone-map method, gamut matrix and desaturation. BT.2446 A runs in BT.2020 before the
  matrix; BT.2390 retains its post-matrix stage. Log and HDR/wide-gamut sequences are converted
  on the CPU and drawn as pre-rendered images.
- **HLG → SDR.** Sequence colour settings pick the conversion (`hlgSdr`): the default
  re-runs the BT.2100 OOTF at the SDR display's system gamma (≈ 0.846 at 100 cd/m², matching
  phones and Apple's own conversion, no second tone map); `bt2446` keeps the 1000-nit OOTF
  plus BT.2446-1 Method A (the broadcast convention). Either way the same conversion is
  shared by Source, automatic HLG input into an SDR sequence, HLG sequence monitoring
  (with the default OOTF conversion, the output transform runs the reference display's
  inverse OOTF, then the SDR display's) and SDR export.
  SDR output is relative linear BT.709 before sRGB display encoding. The HDR working
  scale remains 203 cd/m² = 1, and HDR export bypasses SDR conversion. Projects without
  the setting default to the OOTF conversion.
- **Outputs.** `RenderOptions::working_output` returns working-space pixels (HDR exports,
  scopes); otherwise the top-level render is converted for an SDR monitor. The other colour
  effects work on display-encoded values clamped to 0..1 (they clip HDR highlights above
  reference white).
- **HDR grading (Color Grading).** `FxCtx::working` carries the sequence's working space. In a PQ or HLG
  sequence Color Grading grades the working space's own signal normalised to **HDR White** (cd/m²,
  Basic Correction; the curves, wheels, looks and HSL Secondary use the Curves section's **HDR
  Range**): `filmcraft_color::GradeSpace` (PQ: `PQ⁻¹(nits/10000) / PQ⁻¹(white/10000)`; HLG: the
  BT.2100 inverse OOTF of a display with that peak, then the OETF). So the sliders and curves span
  0 … HDR White like black … white in SDR, exposure is stops of light, and highlights above HDR
  White continue above it (contrast keeps their distance from HDR White, so positive contrast
  leaves them alone and negative contrast moves them with white, without a step; **HDR Specular**
  scales their distance from the graded white). Rec. 709 sequences grade exactly as before. HSL
  Secondary ▸ Refine: **Denoise** (median of the key, radius 1–3 px) and **Blur** (Gaussian of the
  key, σ ≤ 20 px), both scaled with the playback resolution.
- **HDR metadata.** `VideoStreamInfo::hdr` (`HdrMetadata`: ST 2086 mastering luminance, MaxCLL,
  MaxFALL) is read from `mdcv` / `clli` (MP4 / MOV) and Matroska `MasteringMetadata` / `MaxCLL` /
  `MaxFALL`. PQ media tone mapped into an SDR working space uses it as the BT.2390 source peak
  (MaxCLL, else the mastering peak; 1000 cd/m² without metadata), so a 4000-nit master keeps its
  highlight detail instead of clipping at 1000. `media.colorInfo` reports it (`hdrMetadata`,
  `toneMapPeakNits`). The field is optional and serde-defaulted (no schema change).
- **HDR export.** H.264 and ProRes exports of a PQ/HLG sequence encode BT.2020 PQ/HLG (ProRes
  10-bit; our H.264 encoder is 8-bit, so H.264 HDR is 8-bit) and signal it in the VUI / ProRes
  frame header, `colr`, and for PQ `mdcv` (BT.2020 / D65, 1000 / 0.0001 cd/m²) and `clli`
  (MaxCLL/MaxFALL 0 = unknown, they are not measured) plus the matching H.264 SEI. `sdr: true`
  exports the tone-mapped SDR picture instead; render previews always do.
- **SDR export depth.** Encoders that code more than 8 bits (ProRes, APV, DNxHR HQX, on their own or
  in MXF) get the composited picture as sRGB-encoded floats, so a 10-bit source keeps its codes in
  the file. All other encoders get RGBA8. ProRes 4444 with alpha keeps an 8-bit alpha.
- **Monitors / display colour management.** The monitors are SDR (sRGB-encoded RGBA8 textures):
  HDR sequences are shown tone mapped. macOS EDR (extended-range `CAMetalLayer` output) is not
  wired up: HDR values above SDR white are never sent to the display. Dolby Vision per-frame
  metadata is not processed, so HLG SDR conversion need not match QuickTime HDR playback. A Dolby
  Vision MP4, MOV or Matroska file plays as its base layer. One whose base layer needs that
  metadata to show (profile 5) is refused at import and relink, and as a proxy; a clip that already
  has such a file shows the unreadable slate in place of its picture, says why, and keeps its sound
  (`filmcraft_engine::dolby_vision`). The clip's information names the configuration, e.g.
  `Dolby Vision: 8.4 (HLG base layer)`.
  On a GPU compositor, Video Scopes uses the Program picture selected in the same dock pass
  for all five traces. Floating scopes that run before Program in that pass use its last picture,
  and the app repaints if Program then changes it. While waiting for a requested picture, the
  traces last drawn for that panel stay (the plot is empty only when it has none yet, or after
  a document change) and are replaced when the exact picture arrives. A separately parked Reference or a hidden monitor can need its own signal.
  Rec. 2100 scopes of an HDR sequence use a separate working-space render (PQ levels in cd/m² and a BT.2020 vectorscope),
  started at most every 100 ms during playback. These separate signals are uploaded once per
  panel and shared by its traces. Until the next separate signal is ready, its traces stay, also
  when they were last drawn from Program's picture (a parked Reference, a hidden Program). The compositor never reads the Program texture back.
  A GPU without scope compute support shows an unavailable status. The software renderer
  computes counts on the scope worker (`crates/ui-egui/src/scope_worker.rs`), where the
  newest request per scope wins; the last counts stay until the next are ready, paused or
  playing. The app drops a failed device before laying out panels, including when Program is
  hidden.
- **LUTs.** Color Grading Input LUT and Creative Look reference `lib:<id>` (the project's LUT library,
  `Project::luts`, embedded `.cube`/`.3dl` text) or `builtin:<id>` (code-generated camera
  conversions and looks). `filmcraft-gpu::GpuLut` is the WGSL tetrahedral counterpart, tested for
  parity.

### 5.4 Multi-camera and synchronisation

```text
clips ──sync (in | out | timecode[±hours] | marker | audio)──► anchors (media time ↔ common instant)
  ├─ clip.synchronize        moves selected timeline clips (link groups together) onto the reference
  ├─ clip.mergeClips         video + ≤16 audio clips → a merged-clip sequence
  └─ clip.createMulticam     cameras → a multi-camera source sequence (one video track per angle)
multi-camera clip = nested source + TrackItem::multicam {enabled, angle}
  render: only the angle's video track · audio: camera 1 | all | the angle (Switch Audio)
```

- **Model** (`project::multicam`). `Sequence::multicam` (`MulticamSource`: cameras with their video
  track, audio tracks, name, shown flag and source item; audio mode) marks a multi-camera source;
  `Sequence::merged` a merged clip. `TrackItem::multicam` (`MulticamSel`) makes a nested clip a
  multi-camera clip; any nest can be one (its video tracks are then the angles,
  `Sequence::cameras()`). Editing a multi-camera source into a sequence gives an enabled clip on the
  first angle (`Project::make_track_item`). Project schema v7.
- **Sync** (`engine::sync`). Each method reduces a clip to an *anchor* (the media time that lines up
  with the common instant). Audio uses `audio_dsp::sync::find_offset`: DC removal, windowed-sinc
  decimation to ≤ 8 kHz, GCC-PHAT-β (β = 0.75) via one packed complex FFT for the coarse lag, then
  the same at the full rate on the loudest common window (≤ 2.7 s) and parabolic interpolation.
  Recordings with different gains, microphones (filtered), 0 dB SNR noise or a strong echo are
  aligned to the sample; two 10-minute recordings take ~2.4 s (release). Clips are placed on frame
  boundaries with the sub-frame remainder taken from their source In, so video stays on frames
  while audio keeps sample accuracy. `clip.synchronize` leaves a clip whose audio match is not
  reliable where it is and lists it in `skipped` (`moveUnreliable` moves it anyway); a sync that
  would overwrite such a clip is refused as a whole.
- **Render.** `render::item_layer` renders a multi-camera clip's angle track only
  (`render_seq_tracks`); `render::audio` mixes the nested source with only the audible tracks
  (`Sequence::with_angle_audio`). Nested audio now plays at all (it was skipped when the nest had
  no media source) and is limited to the clip's range. `render::multicam::render_grid_page` renders
  one page of the shown angles at the cell scale in parallel (rayon) and tiles them: the
  Multi-Camera view is one frame job (`frames::Target::MulticamGrid(source, layout, page)`),
  prefetched while playing like the program. Only the page's angles are decoded.
- **Multi-Camera view settings** (`EditorState::multicam_view`, Program ▸ wrench menu): grid
  layout (automatic = smallest square up to 4×4, or fixed 2×2 / 3×3 / 4×4) with pages when the
  angles don't fit (`render::multicam::page_layout`; `multicam.gridLayout`, `multicam.page`,
  page arrows; keys 1–9 pick cameras on the shown page, `multicam.cut {camera}` stays absolute);
  Multi-Camera Selection Top Down (stacked multi-camera clips: topmost instead of lowest);
  Show Multi-Camera Preview Monitor (off: the grid fills the monitor); Auto-Adjust Multi-Camera
  Playback Quality (`grid_cell_scale`: ½ / ¼ of the cell scale while playing); Transmit
  Multi-Camera View (stored; there is no transmit device yet). `multicam.grid` returns the page.
  Edit Cameras… shows a thumbnail per angle (`frames::Target::MulticamAngle`).
- **Editing** (`edit::multicam`, `engine::multicam`). `multicam.switchAngle` (click an angle,
  Ctrl/⌘-click for video only), `multicam.selectCamera1…9` (keys 1–9) and `cutToCamera1…9`
  (Ctrl+1–9), Enable/Flatten, Edit Cameras, Audio Follows Video (`EditorState`). Live switching:
  playback in the Multi-Camera view runs `multicam.recordStart`; each key/click is a
  `multicam.cut` that is applied at once (the program shows it) by re-applying the whole pass to
  the project from before the pass (`edit_merged`), so a pass is one undo step; Stop runs
  `multicam.recordStop`, which ends the last angle at the stop point. When playback stops by
  itself (its end or a stop point), the UI runs it with `hold` first: a slow frame can carry the
  clock there while camera keys pressed before the stop showed are still on their way in, so
  the pass stays open until the stopping frame's own keys and any automation-injected input
  have run (a later frame, nothing injected left queued; at most 60 frames), and those keys cut
  at the stop, in the same undo step; any other editing command, Play or an explicit stop ends
  it first. Through edits inside the
  recorded range are healed, so pressing the angle already showing adds no edit. Flatten replaces
  a clip by the clip(s) its angle shows (outer effects carried over; linked pairs stay linked).
  When the sound comes from several audio tracks of the source, the first takes the clip's track
  and each further one goes to a track below that is free there (unlocked, muted and soloed like the
  clip's track), or to a new track, so the further tracks overwrite nothing.

## 6. Export jobs (`filmcraft-export`)

```text
file.exportMedia {path, preset?, settings?, format?, range?, …}     export.quick {preset?, path?}
  → engine::export_tools: preset ⊕ settings JSON ⊕ flat overrides → ExportSettings; range resolved
  → a Job {id, label, progress, result} on a background thread (export.queue.* runs them in order)
  → export: per output frame render (output rate) → fit into the output frame → overlays → limiter
            → encode in order → mux; audio mixed at the output rate, folded to mono/stereo,
            loudness-normalized (measuring pass + gain + true-peak limiter) per batch
  → jobs.list shows progress; jobs.cancel sets the shared cancel flag
```

| Format | Encoder | Container |
|---|---|---|
| `h264` | `craft_video::h264::Encoder` (profile, level, CBR / VBR 1-pass / VBR 2-pass, keyframe distance) + `craft_audio::aac` | MP4 or QuickTime (`isobmff`, the Multiplexer setting) |
| `prores` | `craft_video::prores` (Proxy / LT / 422 / HQ) | MOV |
| `dnxhr` | `craft-video` `dnx` (LB / SQ / HQ / HQX) | MOV (`AVdh`) |
| `mjpeg` | built in | MOV |
| `uncompressed` | built in (8-bit 4:2:2 `2vuy`, 10-bit 4:2:2 `v210`, 24-bit RGB `raw `), one sample a frame | MOV (`colr` signals limited-range BT.709 for `2vuy` and `v210`, and full-range sRGB with an identity matrix for RGB24) |
| `aac` | `craft_audio::aac` (AAC-LC, the audio settings' bitrate) | audio only: MPEG-4 audio `.m4a` (`isobmff`, priming in an edit list), or raw ADTS when the path ends in `.aac` |
| `mp3` | `craft_audio::mp3` (Layer III CBR, the audio settings' bitrate snapped to a Layer III one; 16-48 kHz, mono or stereo) | audio only: a plain `.mp3` stream of frames (no ID3 or gapless tag) |
| `mxf-op1a` | DNxHR (default), ProRes or H.264 (Annex B, long GOP), `mxfVideoCodec`; PCM 16/24/32-bit integer | MXF OP1a (`craft_media::mxf` writer: frame-wrapped, index with temporal offsets, start timecode) |
| `mxf-opatom` | as `mxf-op1a` | Avid-style MXF OP-Atom: clip-wrapped picture at `path`, one mono PCM file per channel (`<stem>_A1.mxf` …, `Report::extra_files`) |
| `png`, `tiff`, `bmp`, `jpg` | `image` | numbered stills `<name>000.<ext>`, `<name>001.<ext>` … |
| `tga`, `dpx`, `exr` | built in (`raster.rs`: uncompressed Targa 24/32-bit; DPX 10-bit RGB, SMPTE ST 268; OpenEXR half-float linear RGB(A), uncompressed scan lines) | numbered stills, as above |
| `gif`, `wav`, `aiff` | built in / `image` | GIF / RIFF WAVE (`WAVE_FORMAT_EXTENSIBLE` for 5.1; `WAVE_FORMAT_IEEE_FLOAT` + `fact` for float) / AIFF (16-, 24- or 32-bit PCM; 32-bit float as AIFF-C `fl32`) |

- **Reproducible.** The same project and settings give the same file on every machine. Frames render
  in batches of one per core, but the muxer gets them in fixed groups of 16 output frames
  (`INTERLEAVE` in `crates/export/src/job.rs`), each followed by its audio, and H.264 uses one slice
  per four macroblock rows instead of one per core. MXF files are the exception: their UMIDs and
  modification date come from the clock, as SMPTE ST 330 / ST 377 expect.
- **Settings.** `ExportSettings` (serde, camelCase, every field optional) holds Video (frame size or
  Match Source, frame rate, Scale to Fit / Fill / Stretch, pixel aspect, field order — progressive
  only, profile / level, bitrate encoding, target / maximum / adaptive bitrate, keyframe distance,
  maximum render quality), Audio (codec, sample rate, channels, AAC bitrate, PCM / FLAC sample size: `bits` 16, 24 or 32
  and `float` for 32-bit float PCM in WAV, AIFF and QuickTime — `supports_sample_format` says
  which a codec and container store, and Export mode greys out the rest),
  Multiplexer (audio channels: mono, stereo or 5.1, §5.1.1), Captions (burn-in or SRT / WebVTT sidecar), Effects (image / name / timecode
  overlays, video limiter, loudness normalization), Metadata (`udta` `©nam`, `©ART`, `©cpy`, `©des`,
  `©cmt`). `settings.summary()` / `estimate_bytes()` feed Export mode's Summary.
- **Presets.** `export::presets::builtin_presets()` are our own definitions (Match Source adaptive
  H.264 at 0.2 / 0.1 / 0.05 bits per pixel, 1080p / 2160p delivery, vertical 1080×1920 and its
  TikTok / Instagram Reels / YouTube Shorts variants with loudness normalized to −14 LUFS, ProRes,
  DNxHR, uncompressed QuickTime, MXF OP1a (DNxHR HQ / ProRes 422 HQ / H.264) and OP-Atom (DNxHR, Avid), image sequences, GIF, WAV / AIFF). User presets and favourites persist in
  `<data dir>/export-presets.json` (`export.presets.*`). A `bitrateKbps` in `settings` turns the
  adaptive bitrate off, as the flat parameter does, unless `adaptiveBitrate` comes with it.
- **Queue.** `export.queue.add` snapshots the project and the resolved settings (several sequences
  or ranges add several items). `export.queue.addBin` adds one item for each media clip, subclip
  or nonempty sequence in a Project bin, each under its own name in the output folder; these
  items create their files exclusively and keep other queue exports off their names. A media
  clip or subclip is wrapped in a source-matched sequence that exists only in the item's snapshot
  of the project; a sequence queues as itself. A bin item that fails or is cancelled removes the
  caption sidecar it wrote, and its retry picks another name when the old one is now occupied.
  `export.queue.start` encodes ready items one after another as
  ordinary jobs, advanced by `Session::poll_persistence` / `pump_jobs` (or synchronously with
  `wait`). Cancel, retry, reorder, remove and clear work per item. The queue is session state, not
  part of the project file.

Video encoders implement `export::VideoEncoder`. Codec crates plug in with `register_encoder` and
`register_audio_encoder`.

Timelines can be exchanged as EDL, FCP7 XML, FCPXML, OTIO, AAF or OMF, and Premiere Pro projects
(`.prproj`, found by their extension) can be imported, not written. `file.import` detects these
formats and merges the result into the project as one undoable step (AAF / OMF embedded audio is
written next to the document first). `file.import {replace: true}` starts from an empty project
with the same name (`file.newProject`) so a headless import→export round-trip contains only the
imported timeline. `file.exportInterchange`, `file.exportEdl`,
`file.exportFcpxml`, `file.exportOtio`, `file.exportAaf` and `file.exportOmf` write them.
`file.exportInterchange {format}` takes `edl`, `xml` (the default), `fcpxml`, `otio`, `aaf` or `omf`;
any other value is a parameter error and nothing is written. For AAF and
OMF the engine (`engine::aaf_omf`) first prepares the audio the document references: it lists the
used ranges (`interchange::essence::audio_needs`), decodes or renders them (clip effects through the
export audio pipeline), embeds them or writes WAV / AIFF files, and optionally renders a video
mixdown. A nested sequence is exported the way Premiere Pro does it: a composition of its own in
AAF (the media of the clips inside it is prepared with the rest), its sound mixed into the document
in OMF, a nested sequence in FCP7 XML, FCPXML and OTIO, and one `AX` event in an EDL (table in the
[interchange README](../crates/interchange/README.md)).

## 7. Automation surfaces

All of these dispatch the same command ids.

| Surface | Where | Scope |
|---|---|---|
| UI | `ui-egui` menus, shortcuts, panels | `menus::invoke` → engine or UI command |
| CLI | `filmcraft-cli` | `exec <id> key=value…`, `run script.jsonl` (one `{"id","params"}` per line), `inspect`, `import`, `export`, `render`, `probe`; `--save`, `--bridge` |
| Control channel | `filmcraft --control <port>` | JSON lines on loopback TCP: engine commands plus synthetic input, inspection and screenshots of the live UI |
| MCP | `filmcraft-cli mcp` | stdio MCP server: headless in-process session, or `--bridge` to the control channel |

- **Automation ids.** Every interactive component carries an automation key
  (`Props::automation_key`), which the window's access tree reports as the node's author id.
  Agents list keys with `ui.elements {prefix}` and click by key, e.g. `tools.Razor`,
  `timeline.clip.<id>`, `effects.item.gaussian_blur`, `panel.Timeline`; the control channel
  (`craft::automation::ControlChannel`) resolves a key in the access tree of the last presented
  frame.
- **UI state** that is not project data (tool, workspace, dock layout, zoom, scroll, monitor
  settings) is in `crates/ui-egui/src/state.rs` as serde structs, so `ui.inspect` and `ui.set` can
  read and write it.

- **Panels with engine data** (M8.9 / M12.6): Video Scopes (`scopes.read` returns the same
  scopes as numbers), Metadata (`metadata.get` / `metadata.set`, one undo step per edit, stored in
  `ProjectItem::metadata`), Events (`events.list` / `events.clear`), Progress (`jobs.list` /
  `jobs.cancel`), Project Notes (`project.notes` / `project.setNotes`, plain text in
  `Project::notes`, schema v15; one typing session is one undo step). Timecode and Reference Monitor are frontend-only views. Their settings are
  `UiState::panels` (`ui.set {"panels": {...}}`).
- **Project panel and Media Browser** (M12.7). View settings (List / Icon / Freeform, thumbnail
  and font size, Preview Area, Hover Scrub), the List view's columns, widths and sort, and ten view
  presets are preferences (`Preferences::project_panel`; `project.view.*`, `project.columns.*`,
  `project.sort`, `project.viewPreset.*`). Freeform positions, Clip Size, stacks and saved
  arrangements are item metadata (`Freeform Position`, `Freeform Stack`,
  `Freeform Arrangement: <name>`; `project.freeform.*`), so they are undoable and saved with the
  project without a schema change. The Media Browser lists directories through
  `Services::list_entries` / `volumes` / `home_dir` (native: `std::fs`; web: the virtual file
  table; tests: a fake filesystem): `engine::media_browser` keeps navigation history and the
  selection in `Session::browser`, Favorites / recent directories / file types / columns in
  `Preferences::media_browser` (`mediaBrowser.*`). The Project panel and every opened bin are
  `MediaBin` panels on the window's dock (`Panel::Main` and `Bin(n)`; a bin opened in a window
  floats there), and their dialogs open on the window's dialog host. The inline rename and the
  hover-scrubbed card are `ProjectPanelUi`, UI state that is never saved and has no `ui.set` key
  (the `projectPanel` key is retired; drive the panel through its `projectPanel.*` commands). The
  browser's tree state is `UiState::media_browser` (`ui.set {"mediaBrowser": …}`).

Protocol reference: [control-protocol.md](control-protocol.md). Agent guide: [agents.md](agents.md).

## 8. Not built yet

The layer table reserves names for crates that don't exist yet: `riff`, `mjpeg`,
`keyframe`, `effects`, `audio` and `playback`. (`platform` exists but holds only OS media FFI;
other OS integration stays in `apps/filmcraft`.)
Until they exist, that work lives elsewhere: keyframes and effect definitions in `project`, effects
and the audio mix in `render`, playback in `ui-egui`, and OS integration (cpal, rfd,
native menus) in `apps/filmcraft`. [roadmap.md](roadmap.md) has the milestone status and [gaps.md](gaps.md) what is missing.

## Revision history

| Date | Change | Summary |
|---|---|---|
| 2026-10-10 | trivial | Status line and revision history added; milestone link points at docs/roadmap.md |
| 2026-12-10 | trivial | §5 Pixel aspect ratio: AVI files report the frame aspect of their OpenDML video properties header (`vprp`) (#5708) |
