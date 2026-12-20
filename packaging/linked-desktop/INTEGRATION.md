> Historical measurements for the earlier packaging workspace. For current desktop builds, use [the desktop instructions](README.md).

# Independent builds and linked GPU verification

FilmCraft PR #6643. All dates in UTC.

## Linked playback and export · 18 December 2026

### Reading handoff delays

A preview may still own its buffers when an export starts. The reverse can happen when playback resumes. A background request can retry admission if retiring those resources could make it fit. Startup and permanently oversized requests do not wait. Each retry samples the actual budget again. The worker checks cancellation and limits retries to 100 within a one-second retry window.

Read deltas in `perf.stats.videoTransfers` after the transition. `gpuLinkWaits` counts completed waits, including cancellations. `gpuLinkRecoveries` counts waits that ended with a reservation. `gpuLinkWaitNs` sums elapsed host time from first refusal. These counters were added after the following runs.

### Binding reuse

FilmCraft now reuses the GPU bindings for both scratch textures that alternate during composition. Each 60-frame export created eight binding pairs and reused 52. All six MP4 files had the same SHA-256 digest. The checks below establish reuse and output consistency. Build load varied too much to attribute a speed change to this fix.

### Method

Use the combined development build on Windows, GeForce RTX 5090, Vulkan. Open the mixed EffectCraft foreground over video on the shared device. Use Full resolution at 1920 × 1080 and 30 fps. Seek to frames 4, 45, 12, 45 and 0, play to the end and export H.264 twice. Attempt a third export with an invalid composition. Each launch used a separate profile.

Read `playback.excludingEndFrames` to avoid counting the stop at the endpoint as a missed presentation. Count resolve and conversion bindings together using `yuv420BindingBuilds` and `yuv420BindingReuses`. These count recorded draws. Separately check the encoder input count, decoded frame order and the foreground against CPU reference images over decoded source video.

### Recorded runs

| FilmCraft | System CPU during playback | Shown | No refresh | No exact picture | Builds / reuses per export | Export times (s) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `959ec005f` | 27.74% | 59/59 | 0 | 0 | 60 / 0 | 0.548, 0.596 |
| `5f15b7a95` | 91.31% | 51/59 | 7 | 1 | 8 / 52 | 1.154, 1.038 |
| `5f15b7a95` | 32.87% | 59/59 | 0 | 0 | 8 / 52 | 0.756, 0.757 |

- Every export used 60 GPU encoder inputs. Across all six jobs the linked foreground recorded zero EC download bytes and zero FC handoff upload bytes. Source images still required uploads. These are logical payload counters.
- All six jobs passed the foreground and frame-order checks. Each invalid export was rejected without leaving a nonempty video. The three playback runs recorded zero audio underruns.
- The first implementation cached only the most recent binding. Compositing swaps the accumulator and backdrop every frame. The replacement keeps bindings only while the matching scratch view and output still belong to the compositor. Replacing a texture at the same size invalidates its binding.
- A focused test reproduced the missed reuse before the fix. All three targeted tests passed afterward. The GPU library suite passed 87 tests with four existing ignores before the two-view fix. The UI library passed 395 tests. The combined launcher test and strict Clippy passed.

This check used craft-libs `51dcd2a10b`. The host charges each live renderer once and keeps its reservation through teardown, GPU completion and the last reader. The earlier 17 December checks below describe the budget policy.

Standalone release builds were cancelled during optimization because the workstation was busy. No standalone release timing is available from this session. Earlier standalone results use development builds. AMD and Intel validation remains open.

## Shared GPU budget and native desktop handoff · 17 December 2026

FilmCraft now uses the same composition host for native desktop preview and export. The launcher asks `craft_gpu_link::budget` how many images and renderers will fit. The platform layer samples memory and keeps reservations alive for all readers. Only the optional Windows sampler and video interfaces need native handles. A host without a sampler restricts tracked work to one slot and 512 MiB. The launcher test holds an HD viewer reference, observes an export refusal, releases it, admits one HD renderer and declines an oversized UHD job.

### Windows verification

Same development executable, RTX 5090, Vulkan, mixed EC overlay, 1920 × 1080 at 30 fps, Full. These are functional observations during concurrent compilation. Neither run qualifies as a speed comparison. Follow the linked workflow below. Seek to 4, 45, 12, 45 and 0, then play to natural stop. The second run also checked the image against a CPU reference, changed the foreground, undid the edit and rejected invalid input.

| Start UTC | Native video import requested | Shown before endpoint | Raw shown | EC GPU frames through stop | Source upload bytes | EC readback bytes | FC handoff upload bytes |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 13:12:48 | yes | 59/59 | 60/60 | 65 | 84506224 | 0 | 0 |
| 13:13:09 | no | 59/59 | 60/60 | 68 | 98034112 | 0 | 0 |

EC frame counts include setup, seeks and edits. They do not measure display rate. Both runs retained 199,065,600 shared bytes and 82,944,000 working bytes at stop. The Windows budget sampler remained active in both runs. Missing telemetry was tested separately in process. There was no Linux or macOS build or runtime check, and no AMD or Intel run.

### Hardware H.264 export from the first session

| Job | Seconds | EC GPU frames | Resident encoder inputs | Device counter | Intermediate readback bytes | EC source upload bytes |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 0.526 | 60 | 60 | 60 | 0 | 78536304 |
| 2 | 0.558 | 60 | 60 | 60 | 0 | 78536304 |

Both files matched the earlier reference byte for byte. All 60 reduced comparisons and four full-size overlay checks per file passed. Both jobs restored frame 59. Invalid input left no nonempty output. Intermediate image IPC and FilmCraft host image uploads were zero. The source upload column is distinct from the composited handoff.

- Executable SHA-256 `53bfb0cc4693ab5c7741500a3341d67c9368fa054fac834771a9b0603a479666`
- H.264 SHA-256 `84c147812bbdb234ef3e958f13c08e3a24b9e0a1dc76689f9d9ec9715f32186a`

Local checks passed for 1,019 FilmCraft library tests in five packages, four additional GPU lifecycle tests, the combined launcher's memory test, and 19 shared library tests with the host feature. Strict Clippy passed for eight FilmCraft packages with and without the linked feature. The FilmCraft workspace and the combined package passed separate formatting checks. The combined build used the locked manifest. Full CI is separate.

## Shared export accounting · 17 December 2026, 12:48:57 UTC

This draft incorporates FilmCraft main at `0b5bcb0c6` and pairs with EffectCraft main at `4f9764be5` plus the EC draft. The integration keeps the new resident RGBA8 export API and the existing 4:2:0 route. We updated both drafts together to reconcile overlapping changes to export routing, telemetry, viewer eligibility and preview cache eviction.

FilmCraft selects an input the encoder accepts. A required linked composition must return a marked composited picture or the export fails. Successful direct GPU submissions contribute to `export.hardware.residentFrames` for both resident RGBA8 and device NV12. Host planes and declined submissions do not. Reading a declined RGBA8 texture now records the map wait separately from screenshots.

The upstream 64-bit Linux H.264 path can pass an RGBA texture to the encoder. The Windows test used GPU conversion to NV12 before encoding. The file format does not mandate either internal handoff. EffectCraft supplies a finished image through wgpu. At the time of this earlier run the combined desktop relied on Windows adapter selection, memory reservation and shared-device setup. This run establishes no Linux or other adapter result.

### Windows verification

RTX 5090, Vulkan, development profile, concurrent compilation. Open the mixed EffectCraft overlay from the functional workflow below. Use Full at 1920 × 1080, 30 fps. Seek to 4, 45, 12, 45 and 0, play to natural stop, then export twice with automatic GPU rendering and hardware encoding. Difference the counters around each job. Verify resumed preview and reject an invalid linked composition. Playback showed 59/59 before the final position and 60/60 raw, with zero audio underruns. Job durations are functional observations under shared load.

| Job | Seconds | EC GPU frames | Resident encoder inputs | Device counter | Intermediate readback bytes | EC source upload bytes |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 0.522 | 60 | 60 | 60 | 0 | 78536304 |
| 2 | 0.555 | 60 | 60 | 60 | 0 | 78536304 |

Both files matched the earlier reference byte for byte. All 60 reduced comparisons and four full-size overlay checks per file passed. Both jobs restored frame 59. Invalid input left no nonempty output. Intermediate image IPC and FilmCraft host image uploads were zero. The source upload column is distinct from the composited handoff.

- Executable SHA-256 `8a540307e5cf23eb3ec37aa9fe54e85415d3ec6f6b3c5b6575d78e4762ee4f61`
- H.264 SHA-256 `84c147812bbdb234ef3e958f13c08e3a24b9e0a1dc76689f9d9ec9715f32186a`

FilmCraft local checks covered formatting, locked package resolution, strict Clippy for eight packages and 1,007 library tests across five packages. Four additional GPU lifecycle tests passed separately. The export and GPU suites ran again after the counter change. Full CI is separate.

## Playback before the final frame · 17 December UTC

Read `perf.stats.playback.excludingEndFrames` at natural stop. For this two-second clip, compare positions 0–58. Position 59 may also be painted as a paused still. The raw counters include it. Earlier captures below lack the split, so their totals alone cannot identify the missed position. Do not infer a visible stall or correct old results by subtracting one drop.

Two independent Windows desktop sessions used the same projects and seek sequence as the edit and undo workflow below, with the RTX 5090, Vulkan and the development profile. Both tested the mixed EffectCraft overlay at 1080p30, undo and rejection of an invalid project. The final paused picture was frame 59 in both sessions. These checks cover accounting under shared workstation load. They do not measure display scanout or a speed change.

| Start UTC | Before final frame | No refresh before end | No exact before end | Raw shown | Audio underruns |
| --- | ---: | ---: | ---: | ---: | ---: |
| 102305 | 59/59 | 0 | 0 | 60/60 | 0 |
| 102314 | 59/59 | 0 | 0 | 60/60 | 0 |

Both sessions included the final picture in active playback. The unit test covers a stop before that refresh, an inexact final picture, earlier gaps and repeated passes. All 372 UI library tests, formatting and strict UI Clippy passed locally.

Executable SHA-256 `91a7dd27ac08967e0fec83d9611ad1873426c8628c4dcbded2459922ad1f6bb0`

## Dependency boundary

Cargo resolved an optional package absent from the pinned upstream revision. The Linux and Windows gates and the Git dependency check all failed during dependency resolution. The 34-member FilmCraft workspace now resolves with the original upstream pin, including the host interface. All path packages are inside the repository. The only consumer of craft-gpu-link in the combined workspace is craft-combined-desktop. There is no local patch for that crate in either workspace.

The launcher registers a connection factory with FilmCraft. FilmCraft passes its device and queue, operation, adapter budget and cancellation predicate. The factory supplies lanes for preview, ordinary export or foreground export. The concrete EC provider and the shared GPU transport remain in the packaging workspace. The adapter forwards the GPU buffers and counters. FilmCraft can build without a renderer and refuses explicit linked CLI requests if none is registered.

## Functional workflow

Windows, RTX 5090 Vulkan, dev build. Repeat the two full-size cases from [linked playback](PLAYBACK.md) with the same mixed EC overlay, 1920 × 1080 at 30 fps. Seek to 4, 45, 12, 45 and 0, play through the natural stop and read the counters. The first run checked edit and undo at frame 45 and invalid input rejection. The second exported twice and verified resumed preview. Both exited cleanly. The buffered-view count includes late pictures. Shown counts exact Program positions.

| UTC | Mode | Shown | No refresh | No exact | Buffered | Presented | Peak | Retries | Reply p95 ms | Paint gap max ms | Audio underruns |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 233621 | finalbuffer | 59 | 1 | 0 | 59 | 59 | 2 | 0 | 10.163 | 162.946 | 0 |
| 233631 | finalexport | 59 | 1 | 0 | 59 | 59 | 2 | 0 | 10.76 | 106.953 | 0 |

Both exports received 60 device inputs and produced byte-identical H.264 files matching the earlier reference. Each passed all 60 reduced comparisons and four full-size checks. No neighboring frame matched better. No intermediate renderer image downloads, image IPC or FilmCraft host image uploads were reported. Source uploads and paused validation reads remain separate. The invalid export left no nonempty output.

Job durations were 0.520 and 0.607 seconds. Controller durations were 0.741 and 0.803 seconds. Windows GPU engine samples covered both playback and export windows. The monitored external renderer groups registered zero engine time. Compilation overlapped both trials. Mean system CPU was 27.2% and 30.7% in playback, 43.8% and 52.2% in export. Use these runs for functional verification only.

- Executable SHA-256 713ab03e4ebe7ae0b06d95ffb3f7552ef295f07c9c0600bfc30304c835b81d87
- FilmCraft project SHA-256 6405829dc38fcbd807b9ccb59dcde38e856da354f9b426ac9f78cdd223aea139
- EffectCraft project SHA-256 87f2df7793b253f8cd1b6eeceeda6d34411ce47ce2f0b6b2816207aa3f283f77
- H.264 SHA-256 84c147812bbdb234ef3e958f13c08e3a24b9e0a1dc76689f9d9ec9715f32186a
- EffectCraft e93502644c17bb043d69e4b68cb40956ea2ae9d9
- craft-libs c6f06a03ec685f08c6323b8d64c292cfdfc8ef8f

## Checks

Locked Cargo metadata for both workspaces, formatting, cargo xtask layers, strict scoped Clippy with and without linked-preview, a locked offline combined build and 66 focused tests passed (5 desktop, 13 platform and 48 UI). The first combined build exposed a missing Arc for the EC device cache. The measurements use the corrected executable. Full workspace CI and other adapters were not tested locally.
