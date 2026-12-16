# Independent builds and linked GPU verification

17 December 2026 in Berlin, 16 December UTC. FilmCraft PR #6643.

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
