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

## Follow-up

- Keep the measured frame counts alongside GPU work counts. Evaluate the 339 and 345 missed refreshes with the editor visible.
- Exercise active selection, overlays, multiple windows, low memory and a device reset before expanding the reuse conditions.
- Compare linked export waits under matched load. Successful image checks alone cannot quantify the savings from shorter lane holds.
