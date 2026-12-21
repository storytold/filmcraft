# FilmCraft linked playback on Windows, 16 December 2026 UTC

## Why change the queue?

When the clock moves from 10 to 14 and replies 11 and 12 are late, filling both free slots with 15 and 16 can leave 14 waiting even if already decoded. The two-slot path now gives 14 priority. If the due plan is missing, recovery keeps space for it. A single slot retains its existing catch-up policy.

The monitor can release both producer slots before presenting their finished views. Up to two independently owned RGBA8 textures wait for the presentation clock. This adds a budget allowance of 15.82 MiB at 1080p. Tight or unknown budgets keep one slot. Predictions expire on invalidation. The UI still presents frames and supplies plans. The change cannot guarantee smooth playback for arbitrarily slow compositions.

## Desktop workflow

Windows, Vulkan, RTX 5090, dev profile. These rows came from a [linked desktop](README.md) build with overrides to sibling PR checkouts. The current workflow builds with `cargo build --locked -p filmcraft`, which uses the Git revisions pinned in Cargo.lock, not sibling checkouts. Use the same synthetic mixed EC overlay over resident NV12 video at 1920 × 1080, 30 fps, two seconds. Set CRAFT_GPU_TRACE_MS=200, FILMCRAFT_MF_VULKAN=1 and FILMCRAFT_MF_DEFER_NV12=1. Start a new process and settings directory per row. Seek to 4, 45, 12, 45 and 0, play through the natural stop and read perf.stats. Inspect the Program meter at stop and gpu.linkedPreview.readyQueue. Capture process exit and graphics adapter.

- hold and buffer use 960 × 540 during playback. fullhold and fullbuffer use 1920 × 1080. The hold control sets FILMCRAFT_LINK_READY_QUEUE=0. Both modes use two slots with the same due-frame policy and memory admission.
- single uses FILMCRAFT_LINK_PREVIEW_SLOTS=1 at half resolution. export uses Full with buffering and then exports twice.
- Each non-export run checked frame 45 before the seeks, validated an edit and undo by image hash and rejected an invalid saved composition after playback.
- Shown counts exact Program positions out of 60. No refresh counts skipped clock positions, including any tail at natural stop. No exact counts positions with a refresh but no matching picture. Presented counts buffered views accepted by the monitor. None of these measures physical scanout.
- Reply p95 measures the playback reply path. Slot timing ends on release and excludes any subsequent wait in the ready queue. Paint gap is a session maximum. Neither is GPU execution time.

## With other activity on the machine

The 22:51:05 UTC hold control exited with code 101 before playback at the monitor wait. The worker reported one failure and 7.280 s of renderer host time. The cause was not captured. The same binary completed all following trials. The early series overlapped compilation and has no complete process-level load trace for playback. Retain the outliers and avoid speed conclusions.

| UTC | Mode | Shown | No refresh | No exact | Buffered | Presented | Peak | Retries | Reply p95 ms | Paint gap max ms | Audio underruns |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 225247 | hold | 2 | 30 | 28 | 0 | 0 | 0 | 8 | 575.732 | 611.14 | 0 |
| 225306 | buffer | 60 | 0 | 0 | 59 | 59 | 2 | 0 | 22.515 | 124.895 | 0 |
| 225322 | buffer | 12 | 2 | 46 | 9 | 9 | 2 | 16 | 238.139 | 133.099 | 0 |
| 225336 | hold | 53 | 7 | 0 | 0 | 0 | 0 | 0 | 36.672 | 152.83 | 0 |
| 225346 | single | 60 | 0 | 0 | 0 | 0 | 0 | 0 | 10.541 | 86.27 | 0 |
| 225357 | export | 60 | 0 | 0 | 59 | 59 | 2 | 0 | 13.223 | 122.105 | 0 |
| 225436 | fullhold | 60 | 0 | 0 | 0 | 0 | 0 | 0 | 14.205 | 133.134 | 0 |
| 225446 | fullbuffer | 60 | 0 | 0 | 59 | 59 | 2 | 0 | 21.4 | 131.707 | 0 |
| 225456 | fullbuffer | 60 | 0 | 0 | 59 | 59 | 2 | 0 | 41.86 | 131.382 | 0 |
| 225507 | fullhold | 48 | 2 | 10 | 0 | 0 | 0 | 6 | 97.758 | 135.377 | 0 |

## During the render pause

| UTC | Mode | Shown | No refresh | No exact | Buffered | Presented | Peak | Retries | Reply p95 ms | Paint gap max ms | Audio underruns |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 225809 | fullhold | 60 | 0 | 0 | 0 | 0 | 0 | 0 | 6.631 | 104.367 | 0 |
| 225818 | fullbuffer | 60 | 0 | 0 | 59 | 59 | 2 | 0 | 9.335 | 61.033 | 0 |
| 225827 | fullbuffer | 60 | 0 | 0 | 59 | 59 | 2 | 0 | 8.543 | 105.813 | 0 |
| 225836 | fullhold | 60 | 0 | 0 | 0 | 0 | 0 | 0 | 7.899 | 101.841 | 0 |
| 225845 | export | 60 | 0 | 0 | 59 | 59 | 2 | 0 | 9.07 | 100.217 | 0 |

All four comparison runs reached 60/60. Buffering released slots early and presented 59 parked views per run. The two unbuffered controls also reached 60/60. These short trials show no gain in delivered positions under light load. The slower shared-load trials do not isolate a causal effect.

Windows GPU engine counters covered each playback request through its first stopped sample and each export request through completion. Blender, 3ds Max, Premiere and monitored Adobe renderer groups accumulated zero observed engine time. No Cargo or rustc process was observed during playback. External time sums other processes across engines, including the desktop. Intersecting intervals count in full and concurrent engines can overlap. CPU is mean system activity across samples. Maximum sample gap was below 250 ms.

| UTC | Samples | Mean CPU % | External engine ms | Max gap ms |
| --- | ---: | ---: | ---: | ---: |
| 225809 | 15 | 9.8 | 158.492 | 179.8 |
| 225818 | 14 | 15.8 | 179.364 | 190.0 |
| 225827 | 16 | 8.7 | 172.586 | 178.0 |
| 225836 | 16 | 13.3 | 178.79 | 177.3 |
| 225845 | 16 | 16.9 | 68.348 | 182.0 |
| 225845 export 1 | 5 | 21.6 | 85.093 | 176.8 |
| 225845 export 2 | 4 | 27.7 | 92.263 | 179.5 |

## Output and provenance

All completed stop samples reported zero renderer image readbacks, zero image IPC bytes and zero host image uploads through the link. Asset uploads and explicit paused validation reads are separate. All four H.264 exports matched SHA-256 84c147812bbdb234ef3e958f13c08e3a24b9e0a1dc76689f9d9ec9715f32186a. Each used 60 device inputs, passed 60 reduced comparisons and four full-size checks, resumed preview and reported zero linked source readbacks or host uploads. Both invalid export attempts left no nonempty output.

| Series | Job seconds | Controller seconds |
| --- | --- | --- |
| Shared | 0.906, 1.010 | 1.228, 1.218 |
| Render pause | 0.464, 0.512 | 0.660, 0.653 |

The load changed between series. These times are functional observations only.

- FilmCraft fc88e0f84 with the playback changes in this patch, before the final extraction of finish_at_stop. The extracted helper passed the scoped checks. The measured executable predates that refactor.
- EffectCraft e93502644c17bb043d69e4b68cb40956ea2ae9d9 and craft-libs c6f06a03ec685f08c6323b8d64c292cfdfc8ef8f.
- Combined executable SHA-256 a2286a3e88e3050bad6401b9184b36ba6cbdd2d3c36736aa81a8c26576bb3126.
- FilmCraft project SHA-256 6405829dc38fcbd807b9ccb59dcde38e856da354f9b426ac9f78cdd223aea139.
- EffectCraft project SHA-256 87f2df7793b253f8cd1b6eeceeda6d34411ce47ce2f0b6b2816207aa3f283f77.

Scoped library tests passed for 13 platform and 20 UI cases. Strict Clippy passed for FilmCraft, UI and platform with all targets and no dependencies. The linked-preview checks used the sibling craft-gpu-link override. Full workspace CI remains dependent on the shared crate becoming available at the upstream pin.
