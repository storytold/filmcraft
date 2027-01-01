# filmcraft-insta360

A clean-room reader for the Insta360 INSV metadata trailer, written from camera files
observed with hex tooling and the published `insv-conversion` / `insvtools` descriptions of
the trailer layout. Layer L0: no dependencies beyond `std`, no `unsafe`, builds for
`wasm32-unknown-unknown`. No Insta360 binary was disassembled (AGENTS.md §2); ffmpeg and
ffprobe are used only as external **test oracles**.

## What an INSV file is

An `.insv` (Insta360 X-series and similar) is an ordinary MP4 — `ftyp`/`mdat`/`moov`,
usually two HEVC fisheye video tracks (one per lens) plus AAC audio — followed by a
proprietary *trailer*:

| Part | |
|---|---|
| Trailer header | 72 bytes at end-of-file: `i32` metadata size at +32, `i32` version (3) at +36, the 32-byte ASCII signature `8db42d694ccc418790edff439fe026bf` at +40 |
| Frame chain | metadata frames packed back-to-back in front of the header, each ending with a 6-byte footer: `u8` version, `u8` type, `i32` payload size (the payload lies before the footer) |
| INFO frame (type 1, version 1) | a protobuf: field 1 serial, 2 model, 3 firmware, 22 colour profile, 26 first part of a spanned recording, 54 `OffsetV3` |
| INDEX frame (type 0) | entries `[u8 type][u8 ver][i32 size][i32 offset]`, offsets relative to the trailer region's start — the fallback when the chain is damaged |
| Motion records | 20-byte records lying in the trailer region itself rather than in any frame: `u64` microseconds of camera uptime, then accelerometer x,y,z and gyroscope x,y,z as `u16` counts written offset-binary, so `0x8000` is what a sensor at rest reports |

`OffsetV3` is `2_` followed by 19 `_`-separated tokens per lens: `xi fx fy cx cy yaw pitch
roll` (degrees), three ignored, `k1 k2 k3 p1 p2` (Brown distortion), `sensor_w sensor_h`,
two ignored. That is the factory MEI (unified) calibration of the two fisheye lenses, in
full-sensor pixels with the circles side by side; `Lens::scale_to_circle` re-expresses it
for the decoded video.

## API

```rust
use filmcraft_insta360::{ACCEL_FULL_SCALE_G, GYRO_FULL_SCALE_DPS, parse, sniff};

if sniff(&bytes) {
    if let Some(meta) = parse(&bytes)? {
        println!("{:?} {:?}", meta.model, meta.lenses.map(|[a, _]| a.xi));
        for sample in meta.samples().longest().into_iter().flat_map(|run| run.samples()) {
            println!("{} µs: {} g, {} dps", sample.timestamp_us, sample.accel_norm_g(ACCEL_FULL_SCALE_G), sample.gyro_dps(2, GYRO_FULL_SCALE_DPS));
        }
    }
}
```

The motion records say nothing about where they start, so a stream is recognised by
the shape of its timestamps — records 20 bytes apart whose times step by about a
millisecond. `Meta::samples` hands over every stream the trailer holds in file order
(`SampleStream::runs`), with `SampleStream::longest` naming the take's own: a camera
keeps a rolling buffer, so a short stale stretch can sit beside a long one, and a photo
carries only the seconds of motion its camera had buffered when the shutter went. The
paired proxy of an original holds the same stream, which is what the gated footage test
checks. The counts become g and degrees a second through `Sample::accel_g` and
`Sample::gyro_dps`, given the ranges the chip was set to: `ACCEL_FULL_SCALE_G` (32) and
`GYRO_FULL_SCALE_DPS` (2000) are the ones on the footage this was checked against, an
IMU40609-class part. A range is worth `full scale / 32 768` per count, so that chip is
1024 counts a g and 16.384 counts a degree-per-second at 2000 dps — a 65.536
counts-per-dps figure is the same part ranged to 500 dps, which a caller passes to
`gyro_dps` as its own number.
Which way each axis points inside a camera is the chip's and is not claimed here.
Reading them costs one bounded read of the trailer region per `parse`, and
`SampleStream::is_truncated` says when the search stopped at its bound rather than at
the end of the file.

`filmcraft-codecs` maps the two video tracks onto decoders and stitches them to
equirectangular with the calibration (`InsvSource`, `stitch`), or stacks them side by side when
a file has no usable calibration.

## Tests

`cargo test -p filmcraft-insta360`: hand-built trailers for the chain walk, the INDEX
fallback, unknown versions, damaged `OffsetV3`, hand-built motion records for the 20-byte
layout, the ranges, the run that ends at the region's edge and the junk that holds no
stream, plus every single-byte mutation and every truncation of a good file under
`catch_unwind` (no panics, no wild allocations). Real camera footage is checked by
`cargo test -p filmcraft-codecs --test insta360_insv` when `FILMCRAFT_INSV` points at an
`.insv`, and by `cargo test -p filmcraft-insta360 --test insta360_gyro` when
`FILMCRAFT_INSTA360_SAMPLES` points at a directory of camera files (the folder of
`FILMCRAFT_INSV` is used if only that is set): streams that advance a millisecond at a
time, an original and its proxy carrying one stream, and agreement with the
`*_gyro.csv` extracts printed beside them by a scan sharing no code with this crate.
