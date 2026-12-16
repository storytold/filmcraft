# Linked composition desktop for Windows

This binary starts FilmCraft with a built-in EffectCraft composition renderer. The two applications retain independent workspaces. This packaging workspace is the only one that links both. It builds from source while the shared library and application changes are in review.

## Build and run

Use the Windows prerequisites of both apps. Place the matching checkouts side by side as `filmcraft`, `effectcraft` and `craft-libs`. The library checkout must provide `crates/gpu-link`. Build from the FilmCraft repository root.

```powershell
cargo build --locked --manifest-path packaging/linked-desktop/Cargo.toml
.\packaging\linked-desktop\target\debug\craft-combined-desktop.exe --linked-composition "C:\Projects\title.ecproj" "C:\Projects\cut.fcproj"
```

With a custom Cargo target directory, run the executable from its `debug` folder. Choose a saved project with one root composition. For multiple roots, set `EC_LINK_COMP_ID` to the numeric composition item ID before starting the process. The overlay applies to this session. It is not an editable timeline clip. Omitting the option starts the ordinary FilmCraft desktop.

## Ownership and memory

- FilmCraft creates the device and queue. A registered callback opens the selected project with those exact handles. Project files cannot load a renderer or choose a program.
- EffectCraft evaluates its own composition on a render thread. It writes one finished premultiplied linear RGBA32F picture to a host-owned storage buffer. The host composites it over video on the same queue. Decoded sources may require uploads.
- When the device budget allows, two preview slots share one ordered renderer. Each slot reserves distinct source, foreground and output buffers. A second cached video plan can run before the first reply reaches the monitor. Tight or unknown budgets retain one slot. Set `FILMCRAFT_LINK_PREVIEW_SLOTS=1` for the single-slot control. This setting leaves export admission unchanged.
- A session can relinquish its compiled pipelines to a single idle cache entry. A later open verifies device and queue identity, acquires a fresh scene and cannot reuse stale source pixels.
- Export takes precedence over preview. A requested composition that cannot render must fail explicitly. The encoder and decoder may have independent transfer requirements.
- The display still requires an application refresh. A linked session requires this one process and a compatible Vulkan device. Starting two standalone processes does not share their GPU storage.

## Playback submission

Once the current revision is visible, eligible two-slot playback queues the video input, composition and display conversion on the same render thread. The UI supplies plans and presents finished views. It still needs to refresh to refill the slots. Resident NV12 and 8-bit planar YUV are eligible. Each plan can reserve at most one quarter of available headroom for source uploads, charged at four full planes. Paused, single-slot, over-budget, effect and destination-dependent plans retain foreground submission.

Set `FILMCRAFT_LINK_UI_SUBMIT=1` before launch to run the foreground control. In `gpu.linkedPreview.worker`, compare `inputs` and `outputs` with `inputSubmitNs` and `displaySubmitNs`. These cumulative host times include submission overhead. GPU execution and display latency require separate measurements. The worker transfer counters also contribute to FilmCraft totals. Do not add them twice.

## Diagnostics

Use the FilmCraft control channel and inspect `perf.stats`. For a live link, check `gpu.linkedPreview.active`, `transport` (`shared-device`), `transfers`, `shownRevision` and `failures`. Inspect `export.gpu` separately. GPU timestamps cover the recorded passes only. Transfer counters describe logical image payloads.

Under `gpu.linkedPreview`, `previewSlots` counts admitted slots. `overlapSubmissions` counts new requests sent while another useful request occupied a slot. `pairedReady` counts presentations where both replies were already available at polling time. A reply indicates queue submission, not physical GPU completion. `cancelledRequests` counts requests marked obsolete before notification. A running render can finish after cancellation, but its result cannot reach the monitor. Preview counters for requests span reopens. Transfer totals belong to the current session.

This source package is independent of nightly and installer distribution. Keep the application manifests on their existing upstream pins until the shared dependency is available upstream.
