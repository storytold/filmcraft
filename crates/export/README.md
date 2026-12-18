# FilmCraft export

The export pipeline renders sequence frames, encodes them and writes the selected container.
See [architecture](../../docs/architecture.md) for formats, settings, presets and queue behavior.

## Set a manual video bitrate (#5115)

In Export mode, select a preset for the format you want to use. Applying a preset sets its format
and settings, so check the selected Format before continuing. Then choose a target-based Bitrate
Encoding mode, such as CBR or an available VBR mode. CRF and CQP show Quality or Quantizer
controls instead of target bitrate controls. Match Source presets use an adaptive target based on
the sequence dimensions and frame rate. In Video settings, the Target Bitrate row shows the
adaptive rate and a **Set** button. Choose **Set** to use a fixed target instead. Enter the target
in Mbps in the Target Bitrate field. VBR modes also show a Maximum Bitrate field, while CBR uses
the target without a separate maximum. For the software H.264 encoder, a maximum below the target
is replaced by 1.5 times the target; hardware encoders may handle their bitrate controls
differently.

To return to adaptive bitrate, choose a Match Source adaptive preset again. The H.264 presets are
named **Match Source – Adaptive High Bitrate**, **Match Source – Adaptive Medium Bitrate** and
**Match Source – Adaptive Low Bitrate**. After applying one, review the selected Format and the
remaining settings because the preset replaces the current format and settings. Presets vary, and
some use adaptive bitrate or CRF instead of a fixed target.

## MP4 upload compatibility (#3459)

MP4 video exports finalize with the existing ISO BMFF muxer's fast-start layout: `ftyp`, then
`moov` metadata before `mdat` media data. This lets progressive players and upload services read
the track metadata before downloading the media. The choice follows the container, so it applies
to H.264, HEVC and AV1 MP4 exports with software or hardware encoders. QuickTime MOV and
audio-only export layouts are unchanged.

The muxer shifts media in place with a bounded copy buffer and updates sample offsets; it does
not load the entire disk export into memory. Disk outputs therefore need read and write access.
Callers supplying `ExportSettings::output_file` for MP4 video must reserve a readable, writable
file. Buffered writes are flushed before reads through that same handle. In-memory download
sinks use their existing seekable byte buffer. Read, write and seek failures propagate as export
errors.

## Threads

`export` renders on the rayon pool it is called in, so the determinism tests can run it on pools
of any size and get the same file. Background jobs (exports, the export queue, Render Previews and
proxies) call it through `on_own_threads`, which runs them on the background pool: one thread per
core, shared by every background job, so an export and Render Previews at once split the cores
rather than each taking them all. A job capped below the cores (`max_threads`) gets a pool of
that many threads of its own. From a plain thread they would otherwise render on the global pool,
where the monitors render their frames, and those frames would queue behind the export's work
for as long as it ran.

## Animated GIF transparency

Animated GIF supports the existing `ExportSettings::alpha` option (#3396). In Export mode,
choose Animated GIF and enable Video ▸ Include Alpha Channel. Engine and MCP exports use
`file.exportMedia` with `"format": "gif", "alpha": true`; queue entries and presets use the
same settings. The default remains off, flattening the picture over black.

GIF has binary transparency, not partial alpha. After rendering and scaling, RGBA8 alpha
0–127 becomes transparent and 128–255 becomes opaque. Visible pixels retain their straight
RGB color before palette quantization; transparent pixels share a cleared color. This avoids
darkening partially transparent edges, but cannot preserve smooth translucent edges or shadows.
The UI displays the threshold alongside the checkbox.

The existing `image` GIF encoder writes the animation; no codec implementation is added.
Format reference: [GIF89a, 31 July 1990, §23 Graphic Control Extension](https://www.w3.org/Graphics/GIF/spec-gif89a.txt).

`settings_tests::gif_alpha_threshold_and_disposal_roundtrip` exports synthetic moving stripes
with alpha 0, 127, 128 and 255, followed by an empty frame. Decoding verifies transparency,
color, frame timing and removal of previous-frame pixels, with alpha both enabled and disabled.
When FFmpeg is installed, its independent decode must agree on every pixel's alpha and opaque color.
`settings_tests::gif_palette_quantization_preserves_isolated_transparency_and_dark_pixels`
checks two frames with more than 256 distinct post-conversion RGBA colors, forcing palette
reduction. A single transparent pixel moves between frames, surrounded by opaque black and
near-black pixels. Decoded alpha must match exactly; opaque RGB channels allow at most 16/255
quantization error. This test uses the Rust decoder and needs no FFmpeg installation.

Run the GIF export tests with `cargo test -p filmcraft-export --lib gif_ -- --nocapture`.
Run all export unit tests with `cargo test -p filmcraft-export --lib`.

`filmcraft-ui-egui`'s `export_ui::gif_export_exposes_binary_alpha_option` uses the control
channel to select GIF, toggle alpha and inspect the explanatory label. Set
`FILMCRAFT_UI_SNAPSHOT_DIR` to render its Export-mode screenshot.

## Which encoder wrote the file (#3952, #4339)

The export result says which encoder wrote the stream, and why a hardware encoder did not.
Two fields, both absent from the JSON when they are empty:

```json
"encoder":    "NVENC"            // the encoder that ran: "NVENC", "VideoToolbox", or "software"
"encoder_id": "nvenc"            // stable identifier
```

and when a hardware encoder declined and the software one ran instead:

```json
"encoder":    "software"
"encoder_id": "software"
"warnings":   ["hardware encoding declined (NVENC: two-pass VBR); the software H.264 encoder ran"]
```

`encoder` is for people: it is `VideoEncoder::hardware`'s name, or `software` when the encoder
reports none, and it may be reworded. `encoder_id` is for programs, and its vocabulary is
fixed: `software`, `nvenc`, `videotoolbox`, `media_foundation`. `VideoEncoder::id` supplies it and
defaults to `software`, so an encoder that overrides `hardware` must override `id` too, or its
hardware export would report the identifier of a software one. The Media Foundation encoder is not in
this tree; it lives on #2488's branch.

A hardware encoder that declines is not an error for a format the software encoder can also write:
the software encoder runs instead, and the reason is a warning. H.265 is the exception - there is no
software H.265 encoder - so an H.265 decline fails the export with the factory's own message. The
warnings belong to the export that produced them, and a later decline replaces an earlier one, so the
reason a report carries belongs to the hardware attempt that was most recently refused. No warning is
written when nothing was declined, including when Hardware encoding is **Off**, where nothing was
asked - but H.264 with Hardware encoding **Auto** on a machine with no hardware encoder does warn,
because something was asked for and not found.

An image sequence writes stills, and so does every report that is not an export (masks, narration,
previews, proxies, scene detection): they name no encoder and leave the encoder fields out.

`encoder_name_tests` covers the part main does not: that `VideoEncoder::id` defaults to `software`,
that an empty `Report` serialises without the fields, and that `note_hw_encode_declined_by` / `take_hw_encode_decline` belong to one export and
that a later decline replaces an earlier one.

