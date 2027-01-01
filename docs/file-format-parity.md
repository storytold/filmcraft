# File format parity

> **Last reviewed:** 2026-10-12 · **Last updated:** 2026-12-30 · **Change:** minor (Premiere `.prproj` opens, saves in place or as `.prproj`, and exports a selection; common sequences, bins, media, clips, transitions, markers, Motion, audio levels and scalar Color Grading controls round-trip; captions, text graphics with their styles, character ranges and transform keyframes, Opacity, blend modes and common built-in effects round-trip; shape layers, masks and other effects are left) · **Target:** Adobe Premiere Pro 2026 (26.5.2) and Media Encoder 2026

Containers, stills, audio files, project and interchange files, captions and presets. Codecs inside
the containers are in [codec-parity.md](codec-parity.md). Our import list is
`filmcraft_media::{VIDEO,AUDIO,STILL}_EXTENSIONS` plus the openers in `filmcraft_codecs::openers()`;
our export list is `filmcraft_export::Format`. Premiere's list is from Adobe's supported-formats
documentation and the exporter folders in the installed bundle's `MediaIO/systempresets` (names
only). "Tested" names the evidence.

## Project and interchange

| Format | Premiere | Read | Write | Tested | % |
|---|---|---|---|---|---|
| **Premiere project `.prproj`** | native | yes (sequences, bins, media, subclips, clips, transitions, markers, Motion, Opacity/blend modes, audio levels, scalar Color Grading, adjustment layers, captions, text graphics with styles, per-character ranges, transforms and keyframes, and common built-in effects via the supplementary XML reader) | yes (common project data, captions, text graphics with styles, per-character ranges, transforms and keyframes, Opacity/blend modes and common built-in effects; shape layers, masks and other effects left, with a report) | round-trip through craft-prproj and `prproj_extra`; not opened in Premiere yet ([G2](gaps.md#g2-premieres-prproj-cannot-be-opened)) | not measured |
| Our project `.fcproj` | — | yes, schema migrations | yes, atomic, auto-save, recovery journal | migration tests | — |
| FCP7 XML (`xmeml`) | read + write | yes | yes | round-trip tests; Premiere-exported XML slow (#461) | 75% |
| FCPXML | read (via XtoCC) | yes | yes | round-trip tests | 80% |
| AAF (Edit Protocol) | read + write | yes | yes (embedded / linked / consolidated) | own CFB; **never opened in Media Composer / Pro Tools** | 55% |
| OMF 2.0 | write | no | yes | never opened in Pro Tools | 50% |
| EDL (CMX 3600) | read + write | yes | yes | tests | 85% |
| OpenTimelineIO | read + write (26.0) | yes | yes | tests | 80% |
| Avid Log Exchange (ALE) | write | no | yes | — | 70% |
| Marker CSV / text | write | — | yes (#454) | — | 80% |
| Selection as project | Premiere project | — | `.fcproj` and `.prproj` | round-trip through craft-prproj | 60% |
| Templates (`.prproj` templates) | yes | — | our templates | — | 70% |
| Motion Graphics templates `.mogrt` | read + write | **refused by design** (clean-room, standards/clean-room.md); our `.fcgt` instead | `.fcgt` | — | n/a |
| Effect presets `.prfpset` | read + write | yes (plain XML and gzip `.prfpset`, bin folders, keyframes, Bezier easing, Motion / Opacity / Transform / Crop / Blur / Color / Keying / Distort / Stylize / Time / Transition / Audio effects, `<data dir>/Effect Presets` drop folder) | our JSON presets | unit tests | 80% |
| Keyboard shortcuts `.kys` | read + write | no | our presets incl. a Premiere layout | — | 60% |
| Export presets `.epr` | read + write | no | our presets (import / export) | — | 50% |
| LUTs `.cube`, `.3dl` | read | yes (1D / 3D / shaper) | — | tetrahedral CPU = WGSL | 95% |

FilmCraft round-trips its own extension fields (transition Start/End progress, Source Text
character interpolation, effect masks, track mix settings, project palettes, custom labels,
marker details and standalone composition documents with their background and duration) through FCP7 XML, FCPXML, EDL and `.prproj` by embedding a bounded base64 JSON
snapshot (an XML comment `filmcraft-ext`, `* FILMCRAFT-EXT` comment lines in an EDL, a root
stream in AAF, or a private property on the OMF composition mob) that other applications ignore;
OTIO stores those fields natively in `metadata.filmcraft`. AAF and OMF restore those fields where
the format imports the base object (OMF still writes no markers or video, which its report says).

## Video containers

| Container | Premiere | Read | Write | Tested | % |
|---|---|---|---|---|---|
| MP4 / M4V / 3GP | read + write | yes | yes (H.264, HEVC + AAC) | ffprobe, round trips | 90% |
| QuickTime MOV | read + write | yes, including uncompressed 24-bit RGB and 32-bit ARGB with alpha | yes (H.264, HEVC, ProRes, DNxHR, APV, MJPEG, uncompressed `2vuy` / `v210` / RGB, PCM) | ffprobe | 90% |
| MXF OP1a / OP-Atom | read + write (XDCAM, AVC-Intra, P2, AS-10 / AS-11, JPEG 2000, DNx) | yes (AVC, DNx, ProRes, MPEG-2, PCM / AES3, timecode) | OP1a (DNxHR, ProRes, H.264), OP-Atom | index-table seeking tests | 70% |
| MPEG TS / PS (AVCHD `.mts`, `.m2ts`, `.ts`, `.mpg`, `.vob`, `.mod`) | read; write MPEG-2 / Blu-ray / DVD | yes | **no** | fixtures | 65% |
| Matroska / WebM | read (limited) | yes (H.264, HEVC, VP8 (#1064, fixes the black WebM of #432), VP9, AV1, ProRes, MJPEG + AAC, Opus, FLAC, MP3, Vorbis, PCM); MKV multi-audio (#601) | no | fixtures; audio sample-aligned with the encoded signal (#790) | 75% |
| AVI | read + write | yes: AVI 1.0 and OpenDML (`craft_media::avi`, #650); Motion JPEG, H.264, HEVC, uncompressed RGB / YUV with PCM, MP3, MP2 or AC-3; no DivX / Xvid or DV | no | craft-libs `cargo test -p craft-media --features avi` (hand-built index paths, truncation, mutation; MJPEG, H.264 B-frames, BGR24, YUY2, PCM, MP3 vs ffprobe) | read only |
| WMV / ASF | read; write on Windows | no | no | — | 0% |
| FLV / F4V | read + write | no | no | — | 0% |
| DCP | write (Wraptor) | no | no | — | 0% |
| APV raw / Y4M | — | yes | APV in MOV | — | ahead |
| Ogg (Opus / Vorbis) | — | yes | no | granule-seek tests | ahead |
| Camera folder structures (XDCAM, P2, AVCHD, Canon XF, RED) | Media Browser reads them | AVCHD files yes; spanned clips and metadata no | — | — | 30% |

## Stills and image sequences

### Import an image sequence

On desktop, numbered AVIF files such as `render_0001.avif` and `render_0002.avif` use the same
import options as WebP. FilmCraft converts them to 8-bit sRGB with straight alpha. A single
animated AVIF file is outside this workflow.

1. Put the frames in a single folder with a consistent name and number, such as `shot_0001.png`,
   `shot_0002.png` and `shot_0003.png`.
2. Set **Edit ▸ Preferences ▸ Media ▸ Indeterminate Media Timebase** to the frame rate you want.
3. Choose **File ▸ Import Image Sequence…** and select the first numbered frame you want. In the
   **Media Browser**, you can instead right-click that frame and choose **Import as Image Sequence**.
4. FilmCraft adds one clip to the Project panel. Drag it to the Timeline as you would a video clip.

The selected image sets the starting frame. If the numbering has a gap later in the sequence,
FilmCraft holds the previous frame through that gap.

For CinemaDNG, a valid frame-rate tag on the first imported frame takes precedence. For example,
frames tagged at 23.976 fps import at that rate with a 25 fps preference. Check the imported clip's
frame rate in the Project panel.

For EffectCraft, see its [image sequence import guide](https://github.com/storytold/effectcraft/blob/main/docs/user/guides/import-footage.md#import-an-image-sequence).

| Format | Premiere | Read | Write (frame / sequence) | % |
|---|---|---|---|---|
| PNG, JPEG, TIFF, BMP, GIF | read + write | yes; EXIF Orientation 1–8 applied to JPEG, PNG (`eXIf`) and TIFF (#1583), including uncompressed / PackBits YCbCr TIFF; not yet to DNG | PNG / TIFF / BMP / JPEG sequences; GIF with optional binary transparency (alpha 0–127 transparent, 128–255 opaque, #3396) | 90% |
| WebP | — | yes, EXIF Orientation applied (#1583) | no | ahead |
| AVIF | — | desktop stills and numbered sequences, including alpha (#4740) | no | animated AVIF and web import unsupported |
| **PSD** (layers as sequence) | read (layered) | the flattened composite (Merge All Layers): Grayscale / RGB, 8 / 16-bit (kept at 8), raw or PackBits, merged transparency (unblended from white); files saved without Maximize Compatibility refused; no layers, PSB, CMYK, Lab, indexed, 32-bit or ZIP | — | 30% |
| **PhotoCraft** (`.pcraft`) | — | ZIP projects with a saved full-size composite import as one flattened sRGB still. For projects without a full-size composite, export a PNG from PhotoCraft. A later save in PhotoCraft is reopened by the file watcher (`media.refreshChanged` / Automatically refresh growing files) and updates the media item without re-importing. | — | — |
| **VectorCraft** (`.vectorcraft`, `.drawcraft`) | — | Plain or gzip JSON documents (preview image only): the embedded first-artboard preview imports as a flattened sRGB still, and a later save is reopened by the same file watcher. Documents without an embedded preview are refused with a message to save with Preview enabled or export a PNG; the embedded PDF is not rasterized yet and layers are not editable. | — | — |
| **OpenEXR** | read + write | stills and sequences: scan-line, none / RLE / ZIPS / ZIP / PXR24, half / float / uint, RGB(A) or Y, kept as linear float (#828); no PIZ, B44, DWA, tiled, multi-part or deep | sequences (half float, linear RGB / premultiplied RGBA; uncompressed, RLE, ZIPS or ZIP; #806, #874) | 70% |
| **DPX** | read + write | yes: luma / RGB / RGBA, 8–16-bit, filled 10/12-bit, either byte order (#821); packed 10/12-bit, Y'CbCr 4:2:2 / 4:4:4 with or without alpha (#841); no RLE | sequences (10-bit RGB, BT.709; #779) | 90% |
| Targa | read + write | yes: every image type, RLE, colour maps, 15–32-bit (#821) | sequences (24-bit, 32-bit with alpha; #779) | 95% |
| HEIF / HEIC | read | no | — | 0% |
| **Radiance HDR** | read | yes: RGBE, flat, old and new run-length scan lines, every axis order, kept as linear float (#1407); no XYZE, EXPOSURE / PRIMARIES lines ignored | — | 70% |
| AI / EPS, ICO, PTL | read | no | — | 0% |

## Audio files

| Format | Premiere | Read | Write | % |
|---|---|---|---|---|
| WAV / BWF (timecode, iXML partial) | read + write | yes | yes | 90% |
| AIFF / AIFC | read + write | yes | yes | 95% |
| MP3 | read + write | read | yes (MP3 format: CBR 32-320 kbit/s, 16-48 kHz, mono / joint stereo, own encoder, #977; no VBR, gapless tag or ID3) | 85% |
| AAC / M4A | read + write | yes | yes (in MP4 / MOV, and AAC Audio: `.m4a` or ADTS `.aac`, #814) | 95% |
| FLAC, Ogg, Opus | partial | yes | no | ahead on read |
| WMA | read (Windows) | no | no | 0% |

## Captions and subtitles

| Format | Premiere | Read | Write | Tested | % |
|---|---|---|---|---|---|
| SRT, WebVTT, SCC | read + write | yes | yes | frame-exact, property-tested | 95% |
| MCC (608 + 708), EBU STL, TTML / IMSC1, DFXP | read + write | yes | yes | frame-exact | 90% |
| 608 / 708 embedded in the video stream | write (MXF, H.264 SEI) | no | **no** | — | 0% |
| Burn-in | yes | — | yes | golden tests | 95% |

## Summary

**File formats dimension: ~60%, 140–240 h** (codecs counted separately). The beta blocker is
`.prproj`. After it, by user impact: WMV import, AVI export and DivX / Xvid / DV, EXR / PSD stills, AAF / OMF
validation in Avid and Pro Tools, DVD / Blu-ray / DCP / broadcast MXF delivery.

## Revision history

| Date | Change | Summary |
|---|---|---|
| 2026-12-30 | minor | Premiere projects (`.prproj`): File ▸ Open, Save/Save As, Selection as Premiere Project and `file.exportInterchange`; captions, text graphics with styles, character ranges and transform keyframes, Opacity/blend modes and common built-in effects round-trip; shape layers, masks and other effects remain left; estimates not re-measured |
| 2026-12-09 | minor | Premiere projects (`.prproj`) import through craft-libs' `craft-prproj`; the row's percentage and the dimension's estimate not yet re-measured |
| 2026-10-13 | minor | Stills: EXIF Orientation applied to JPEG, PNG, WebP and TIFF (#1583); YCbCr TIFF and DNG not yet |
| 2026-10-12 | minor | VP8 WebM decodes (#1064, closes #432): Matroska row no longer lists the black-picture report. AVI import ships (#650, merged 2026-10-12): row changed from "no demuxer" to read via `crates/avi`; summary no longer lists AVI import as missing; the row's percentage and the dimension figure (~60%, 140-240 h) were not re-measured |
| 2026-10-10 | major | Created: format-by-format comparison with Premiere 26.5.2 from the import / export registries, crate READMEs, the installed bundle's exporter listings and open issues |
| 2026-10-21 | minor | PSD stills: 8/16-bit grayscale and RGB import of the flattened composite, merged transparency unblended from white (#2116) |
| 2026-10-26 | minor | GIF exports preserve binary transparency when requested; synthetic decode tests cover alpha threshold and animation disposal (#3396); estimates unchanged |
| 2026-11-09 | minor | Stills: uncompressed and PackBits YCbCr TIFF apply their Orientation tag; DNG not yet |
