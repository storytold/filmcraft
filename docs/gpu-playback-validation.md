# Docked playback and timeline composition validation

19 December 2026 · FilmCraft #6643 · EffectCraft #4954 · craft-libs #9446

## Docked Program playback

**1.94× as many matching pictures per second in the editor** with the same executable, from 79.625 to 154.25. This comparison isolates reuse of editor drawing during playback. Both settings include the updated GPU predictor. It does not measure a gain over main or the monitor's physical refresh rate.

Windows, RTX 5090, Vulkan, driver 617.14. The synthetic four-second, 1920 × 1080, 240 fps timeline cuts between two 480-frame moving grid clips on separate tracks. Each source contains 480 distinct frames. The Editing workspace remained visible with the Timeline, bins and Program monitor docked. No export or other render overlapped the runs. CPU load samples ranged from 11.03 to 11.88 percent.

The source revisions are FilmCraft `2a6c64c2d`, EffectCraft `5601d5bd3` and craft-libs `51807a2add`. The combined desktop used Cargo's optimized development profile. Formatting of a Rust initializer followed compilation.

- Binary SHA-256 `5e9968072c889397741263d351028972b2a562e774347a5fd53e16d75ff8090d`
- Project SHA-256 `65f39e45026cb18035cd324d1b83bf61b2d4205f9f4beb6a12565dfbdc3a825b`

Start fresh processes in the order full, reuse, reuse, full. Use `FILMCRAFT_PLAYBACK_BENCH=unlimited` throughout. Set `FILMCRAFT_FULL_EDITOR_PLAYBACK=1` for full layout and remove it for reuse. Keep the audio clock active. Inspect `perf.stats` after playback stops. Divide `playback.excludingEndFrames.shown` by four. The final scheduled position is excluded from all three picture counts, leaving 959 positions per run. A missed refresh means that playback advanced past a position between updates. An unavailable picture means that an update occurred but the exact image was missing.

| Run | Matched | Matched/s | Missed refresh | Unavailable | Reused passes | Worker draws | Discarded draws |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 full | 313 | 78.25 | 646 | 0 | 0 | 510 | 199 |
| 1 reuse | 620 | 155.00 | 339 | 0 | 582 | 965 | 346 |
| 2 reuse | 614 | 153.50 | 345 | 0 | 573 | 967 | 354 |
| 2 full | 324 | 81.00 | 635 | 0 | 0 | 424 | 101 |

No GPU failures or CPU Program texture uploads were reported in these four runs. Reuse allowed more updates and the worker returned to dense prediction. It also discarded more draws in absolute terms. Improving that tradeoff is still useful. The window remains on one surface. Full layout still occupies the editor thread during its own updates.

A separate desktop interaction check found the Program panel in the accessibility tree during playback, resized the viewport, verified an advancing picture, stopped with Space and sought to the exact requested frame with no GPU failure.

## Two EffectCraft items over a FilmCraft edit

Three 60-frame 1080p SDR H.264 exports used two linked sources on V2 and V3 over video on V1. Each linked project had two same-named compositions. Item 194 had visible layers and item 195 was transparent. The test switched one item between exports. Each export reported 120 composition GPU renders, 60 device encoder inputs, zero composition CPU fallbacks and zero FilmCraft readback bytes.

| V2 | V3 | EffectCraft input upload bytes | Decoded picture check |
| --- | --- | ---: | --- |
| Visible | Transparent | 88,482,240 | Matches the earlier single visible source |
| Visible | Visible | 176,964,480 | Changes the output |
| Transparent | Visible | 88,482,240 | Matches the first run |

These are logical source input bytes. They do not measure physical PCIe traffic. The cache can keep two renderers while memory permits. No isolated speedup or upload reduction is claimed for that change. EffectCraft supplies video and alpha only. The standalone app lacks the combined renderer. No AMD or Intel run was performed.

## Linux playback on 19 December 2026

Linux Wayland, RTX 5090, Vulkan 620.85.02, Editing workspace at 1600 × 980,
Full resolution, audio enabled. Each run used a fresh profile and
`FILMCRAFT_NVDEC_VULKAN=1`. The combined optimized development build used
FilmCraft `4fa550883`, EffectCraft `5601d5bd3` and craft-libs `51807a2add`.

### Linked playback

Play a 60-frame, 1080p30 edit with two visible EffectCraft compositions
over H.264. Subtract the paused counters at frame zero from the final
`perf.stats.gpu` counters. Keep the default presentation policy.
All runs matched 59 of 59 positions before the endpoint.

| FilmCraft | GPU composition renders | CPU fallbacks | Plane uploads | Composition input bytes |
| --- | ---: | ---: | ---: | ---: |
| `05e8d20bd` | 0 | 118 | 118 | 0 |
| `4fa550883` | 120 | 0 | 0 | 149,908,704 |
| `4fa550883` | 120 | 0 | 0 | 149,908,704 |
| `05e8d20bd` | 4 | 116 | 116 | 18,037,184 |

The paused renderer held a reservation against the unmeasured allowance.
Sampling the active adapter let the playback worker admit both compositions.
FilmCraft recorded zero readback bytes throughout. EffectCraft still uploaded
source data. This measures the render path, with no export or pixel comparison.

### Docked playback

Repeat the Windows full/reuse procedure above. The Linux project retains the
original media with relative paths. Mailbox was active in all 42 playback
samples. Both settings averaged 59.625 matching pictures/s. The Windows
throughput gain did not reproduce here. Physical scan-out remains unmeasured.

| Pass | Matched | Missed refresh | Unavailable | Reuses | Worker draws | Discarded |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Full | 238 | 721 | 0 | 0 | 969 | 732 |
| Reuse | 239 | 720 | 0 | 129 | 975 | 737 |
| Reuse | 238 | 721 | 0 | 133 | 986 | 749 |
| Full | 239 | 720 | 0 | 0 | 961 | 723 |

In the two reuse runs, 262 replays took 37.45 ms total and 219 full
workspace passes took 1,530.71 ms. The two paths still saw similar gaps
per pass. Check presentation pacing and speculative draws together.

- Combined binary SHA-256 `0df359517d39030964f9c86f639d2b91a9a4739555756db74af499dbf608974c`
- Linked project SHA-256 `f82b0d473d63547b4817b7518863eabb4c66f059bf73da65a2264bd9b3e2c83b`
- Cut project SHA-256 `586bf5eb425f184c002667312e26f54552f2d72ae1e9f14de7c30d6eb4e68d2c`

## Follow-up

- Keep the measured frame counts alongside GPU work counts. Evaluate the 339 and 345 missed refreshes with the editor visible.
- Exercise active selection, overlays, multiple windows, low memory and a device reset before expanding the reuse conditions.
- Compare linked export waits under matched load. Successful image checks alone cannot quantify the savings from shorter lane holds.
