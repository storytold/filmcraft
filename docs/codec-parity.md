# Codec parity

> **Last reviewed:** 2026-10-10 · **Last updated:** 2026-12-12 · **Change:** minor (VA-API HEVC encode on Linux: H.265 exports on AMD and Intel GPUs, not only NVIDIA) · **Target:** Adobe Premiere Pro 2026 (26.5.2) and Media Encoder 2026

Video and audio codecs, decode and encode, with fidelity and how each is tested. Containers,
project and interchange files are in [file-format-parity.md](file-format-parity.md); hardware
paths per platform in [hardware-parity.md](hardware-parity.md). All our codecs are clean-room
pure Rust from public specifications ([clean-room.md](https://github.com/storytold/craft-contrib/blob/main/standards/clean-room.md)); ffmpeg is a test oracle only.

Premiere's list comes from Adobe's published supported-formats pages and the names of the
installed bundle's `MediaIO/systempresets` and `Frameworks` entries (listings only, never their
contents). Percent is ready-for-real-work for that codec: depth, profiles, speed.

## Video

| Codec | Premiere | Our decode | Our encode | Fidelity and tests | % | Est. |
|---|---|---|---|---|---|---|
| H.264 / AVC | decode all common profiles incl. High 10, 4:2:2 (XAVC S-I, AVC-Intra); encode 8/10-bit | own decoder, 4:2:0 and 4:2:2 at 8 to 10 bits (Baseline / Main / High / High 10 / High 4:2:2, CABAC / CAVLC; storytold/craft-libs#7041, #5761); **no interlaced field / MBAFF**, 4:4:4 or lossless | own encoder (High / Main / Baseline 8-bit, High 10 and High 10 Intra 10-bit, B-frames, CBR / VBR / 2-pass / CRF); 4:2:0 only, no 4:2:2 / 4:4:4 / lossless (#1221); hardware VideoToolbox / NVENC / VA-API (8-bit) | decode bit-exact on 37+ conformance streams, 500–600 fps 1080p; High 10 / High 4:2:2 equal to ffmpeg's decode on 18 libx264 files; encode ffprobe-checked, byte-identical across machines | 65% | 20–35 h |
| HEVC / H.265 | decode Main, Main 10, 4:2:2 10 (XAVC HS); encode 8/10-bit, HDR | own decoder Main / Main 10 / Main Still Picture and Main 4:2:2 10 (8–12-bit 4:2:2, storytold/craft-libs#1087), bit-exact on 41 fixtures plus the 4:2:2 ones, ~225 fps 1080p; **no 4:4:4 or other range extension tools**. Dolby Vision in MP4 / MOV (`dvh1` / `dvhe`, or a configuration on `hvc1` / `hev1`) and Matroska (a `dvcC` / `dvvC` / `dvwC` block addition mapping) plays as its base layer, the Dolby Vision metadata **not applied**; profile 5, whose base layer needs it, is refused at import, and a clip that has one shows the unreadable slate and keeps its sound (#5735) | **hardware only** (VideoToolbox 8-bit; NVENC 8-bit and Main 10 HDR on Windows and Linux; VA-API HEVC Main / Main 10 on Linux, AMD and Intel); no software encoder | NVENC round trip 48.9 dB (8-bit), 71.1 dB (10-bit); VA-API exports verified on an RX 6800 XT and an Intel iGPU (ffprobe, ffmpeg and our decoder; `crates/platform/tests/vaapi_encode.rs`) | 60% | 30–60 h |
| ProRes 422 family / 4444 / XQ | decode + encode all | own decode + encode, all six profiles, alpha | yes (export UI exposes 422 flavours; 4444 / XQ request #342) | ±1 LSB, 318 fps; alpha final-run conformance and native macOS HD decode checked ([details](../crates/prores/README.md#alpha-bitstream-conformance)) | 85% | 3–6 h |
| ProRes RAW | decode | none (#345) | — | — | 0% | 30–50 h (spec availability uncertain) |
| DNxHD / DNxHR | decode + encode, MXF / MOV | own decode (all SMPTE ST 2019-1 CIDs, 8/10/12-bit, 4:2:2 / 4:4:4, interlaced, alpha) and encode LB / SQ / HQ / HQX / 444 | yes, MOV + MXF | within IDCT precision of ffmpeg on 22 fixtures | 90% | 2–4 h |
| AV1 | decode (hardware on Windows); export through Media Encoder plug-ins / recent versions | own decoder Main 8/10-bit, all tools, film grain, bit-exact vs libdav1d on 41 vectors; hardware on Windows | none | slow in software (~4 fps 1080p single-thread) | 55% | 30–50 h (encoder + speed) |
| VP9 | not a Premiere import format on all versions | own decoder profiles 0–3, 8/10/12-bit, bit-exact on 50+ fixtures, frame threading | none | conformance | ahead | — |
| APV (RFC 9924) | — (Samsung's pro codec; not in Premiere) | own decode | own encode | spec tests | ahead | — |
| MPEG-2 / MPEG-1 | decode incl. 4:2:2 (IMX, XDCAM); encode DVD / Blu-ray / MXF | own decoder (4:2:2, interlaced, field pictures, IEEE 1180 IDCT) | **none** | conformance fixtures | 60% | 20–35 h (encoder) |
| Motion JPEG | decode + encode | yes | yes (MOV) | — | 90% | — |
| JPEG 2000 (MXF, DCP) | decode + encode (Kakadu) | none | none | — | 0% | 40–70 h |
| JPEG XS | decode (`libjpegxs`) | none | none | — | 0% | 20–40 h |
| DV / DVCPRO / DV100 | decode + encode | none | none | — | 0% | 15–25 h |
| MPEG-4 Part 2 | decode | none | none | — | 0% | 10–20 h |
| Apple Intermediate Codec (`icod`, iMovie / Final Cut) | not in Adobe's supported-formats list | none (#3646): Apple publishes no specification, so a clean-room decoder needs a maintainer ruling ([clean-room.md](https://github.com/storytold/craft-contrib/blob/main/standards/clean-room.md)); import names the codec and the Project panel's Unreadable badge shows "no decoder for Apple Intermediate Codec video" on hover | none | — | 0% | — (no estimate without a specification) |
| WMV / VC-1 | decode, encode on Windows | none | none | — | 0% | 20–35 h |
| CinemaDNG / DNG | decode | own decoder (#1065): uncompressed and lossless JPEG raw, Bayer and LinearRaw, DNG colour model to linear Rec. 709 floats; folders of `.dng` frames as one clip with the CinemaDNG frame rate and time code; CinemaDNG in MXF (frame-wrapped DNG, the specification's provisional labels; synthetic files only, no camera file tested); Clip ▸ Source Settings… (white balance as shot or temperature / tint, exposure, demosaic quality; output scene-linear Rec. 709), reduced-resolution development for ½–⅛ playback; **no** lossy / JPEG XL DNG, opcode lists or highlight recovery | — | raw samples bit-exact (and identical to LibRaw's on our synthetic files), processing against hand-computed values; MXF frames and Source Settings checked against the synthetic DNGs' known values | 70% | 10–20 h |
| Camera RAW: R3D (incl. R3D NE), ARRIRAW, Sony RAW / X-OCN, Canon RAW, BRAW (plug-in) | decode (vendor SDKs) | none (#383) | — | — | 0% | 50–90 h for the ones with public specs; vendor-SDK-only formats need an owner decision |
| GIF (animated) | encode | decode as still | encode | — | 80% | — |
| Uncompressed / v210 / RGB | decode + encode (AVI, MOV) | own decoder (AVI) | yes (MOV: `2vuy`, `v210`, 24-bit RGB; PCM) | v210 and 2vuy bit-exact against ffmpeg, RGB24 exact | 70% | — |

## Audio

| Codec | Premiere | Our decode | Our encode | Fidelity and tests | % | Est. |
|---|---|---|---|---|---|---|
| PCM (WAV, BWF, AIFF, MOV, MXF, Blu-ray / DVD LPCM) | yes | yes, BWF timecode | WAV, AIFF, MOV, MXF | sample-exact | 95% | — |
| AAC (LC, HE, LATM) | decode + encode | own decoder (LC, HE core), LATM | own LC encoder | loudness oracle vs ffmpeg | 90% | 3–5 h |
| AC-3 | decode (licensed) | own decoder (ATSC A/52) | none | conformance | 80% | — |
| E-AC-3 (Dolby Digital Plus) | decode | own decoder (ATSC A/52 Annex E, #647): independent substream, 1–6 blocks, spectral extension; **no** adaptive hybrid transform, enhanced coupling or 7.1 dependent substreams (plays the 5.1 core) | none | SNR vs ffmpeg 65–91 dB (raw, MP4, MOV, Matroska, TS) | 75% | 10–20 h |
| MP3 / MP2 | decode + MP3 encode | MP3: symphonia (MPL-2.0); MP1 / MP2: own decoder (ISO/IEC 11172-3 / 13818-3, #809), also the bit rate / mode combinations ffmpeg writes by default (mono 384 kbit/s); in raw, MP4, MOV (#800), Matroska, TS, PS | **none** | MP1 / MP2: SNR vs ffmpeg 73–84 dB; MP2 in MP4 / MOV within 1e-4 of ffmpeg, also after a seek (#800) | 65% | 10–20 h (MP3 encoder) |
| Opus | — (not a Premiere import format) | own decoder, RFC 8251 range-exact | none | conformance vectors | ahead | — |
| FLAC, ALAC, Vorbis | partial | decode (symphonia), also FLAC in MP4 / MOV (#603) | none | — | 70% | 3–6 h |
| WMA | decode on Windows | none | none | — | 0% | 10–20 h |

## Summary

- **Ahead of Premiere:** VP9, Opus, APV decode / encode; bit-exact software decoders everywhere,
  including Linux and FreeBSD, where Premiere does not run.
- **Behind, by user impact:** interlaced and 4:4:4 H.264 in software ([G3](gaps.md#g3-interlaced-and-444-camera-media-needs-hardware)),
  E-AC-3, camera RAW, HEVC and AV1 software encoding, MPEG-2 / JPEG 2000 encoding for broadcast
  and DCP, DV, WMV.
- **Codec dimension: ~60%, 150–250 h** ([target-app-parity.md](target-app-parity.md#by-dimension)).

## Revision history

| Date | Change | Summary |
|---|---|---|
| 2026-12-12 | minor | HEVC encode on Linux through VA-API (`platform::vaapi::encode`): Main and Main 10 (HDR) on AMD and Intel GPUs, behind NVENC where present; the parity score is not re-measured |
| 2026-12-09 | minor | HEVC: Dolby Vision plays as its base layer and the clip's information names the configuration; profile 5 is refused at import, and a clip that has one shows the unreadable slate and keeps its sound (#5735) |
| 2026-12-09 | minor | H.264: High 10 and High 4:2:2 (4:2:0 and 4:2:2, 8 to 10 bits) decode in software (storytold/craft-libs#7041, #5761); interlaced, 4:4:4 and lossless are still refused; the parity score is not re-measured |
| 2026-12-07 | minor | HEVC: Main 4:2:2 10 decodes in software (storytold/craft-libs#1087); the parity score is not re-measured |
| 2026-11-05 | minor | H.264 High 10 and High 10 Intra in the built-in encoder (#1221) |
| 2026-11-05 | minor | CinemaDNG in MXF and camera raw Source Settings (#1065) |
| 2026-11-02 | minor | Apple Intermediate Codec row: named on import and in the no-decoder error, no decoder (#3646) |
| 2026-10-22 | minor | ProRes alpha final-run syntax regression tests and native macOS HD decode validation |
| 2026-10-11 | minor | CinemaDNG / DNG decode (#1065) |
| 2026-10-10 | major | Created: codec-by-codec comparison with Premiere 26.5.2 from the codec crates' READMEs, the export format registry and the installed bundle's listings |
