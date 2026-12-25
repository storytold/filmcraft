# EffectCraft compositions in FilmCraft

The native FilmCraft desktop includes the composition renderer by default. Launch FilmCraft normally. No extra executable, project option or environment variable is needed for timeline footage. A build with default features disabled omits the renderer unless the builder enables `linked-preview`.

The desktop registers its provider before opening the window. It retains the renderer cache while the event loop runs. FilmCraft selects the device, limits the number of lanes and schedules them. The adapter passes the original queue, storage buffers, timing and cancellation callbacks through to the shared client. No project selects a binary. Only the legacy parameter mode accepts a worker configured explicitly through both `FILMCRAFT_LINK_PROJECT` and `FILMCRAFT_LINK_WORKER`. An explicit composition argument always selects the built-in renderer.

## Import a composition as footage

Use **File → Import** and select a saved `.ecproj`, or drop the file into a Project bin. **Import Compositions** lists the project folder, name, item ID, root or nested status, dimensions, frame rate and duration. Search by name, folder or ID (for example `#194`). Selected items stay visible as you filter. Select one or more compositions and choose **Import**. Each selection creates its own reusable video source with alpha. Place it on a track like other footage. No separate render or startup option is required.

Dropping a single `.ecproj` on the timeline opens the same picker and uses the drop position. When dropping a mix of projects and other files, place the selected compositions from the Project panel after import.

Right-click a linked item in the Project panel and choose **Replace Footage…**. Select another composition in the current project, or choose **Browse…** to load another project and select one of its compositions. **Replace** updates all timeline instances of that bin item, preserving their placement and trims. Other bin items keep their original selection. Cancel leaves the link unchanged. Undo restores the previous link.

FilmCraft saves the file reference and numeric composition ID together. Names and the current EffectCraft tab never determine identity. A detected save invalidates the affected footage. A missing composition requires relinking. The file watcher uses size and modification time. Reopen the project if an external tool preserved both when replacing the file.

In a stable desktop profile, the first import asks whether you trust this saved version. **Yes** lets the embedded EffectCraft renderer resolve external media and effect files, evaluate expressions, run installed effects and mix stereo audio. FilmCraft keeps the pixel aspect ratio and alpha. **No** uses a restricted renderer for square-pixel video, built-in effects and media under the project folder. Unsupported projects report an error. A Nightly session uses the restricted renderer.

FilmCraft remembers the canonical path and exact content by digest in your profile under `trusted-compositions`. Opening another FilmCraft project cannot grant access. After moving or editing the EffectCraft file, use **Replace Footage…** to approve its new version. To revoke approvals, close FilmCraft and remove the corresponding grants from that profile.

EffectCraft discovers installed WebAssembly effects and Plug-in Library packages in its own settings folder. Native helpers run separately under EffectCraft's existing policy. FilmCraft honors `EFFECTCRAFT_HELPERS=1` for approved projects and otherwise offers a local scan. Helper discovery includes the host application's `helpers` directory, the EffectCraft settings folder's `helpers` directory and `EFFECTCRAFT_HELPER_PATH`. Missing effects are reported. This uses the pinned render engine, without running editor startup scripts.

Each timeline instance requests its own source time. Compatible compositions render to a shared GPU buffer. If an effect requires a CPU pass that prevents shared rendering, the CPU renderer supplies that composition as a linear RGBA frame for upload. In `perf.stats`, inspect `compositionGpuFrames`, `compositionSourceUploadBytes` and `compositionCpuFallbacks` under `gpu` and `export.gpu`. They exclude direct CPU-only requests.

For automation, run `media.listCompositions` with `path`, pass selected IDs to `media.importCompositions` as `compositions` together with the same `path` and optional destination `bin`. To switch a linked item, run `media.replaceFootage` with the FilmCraft `item`, EffectCraft project `path` and EffectCraft `composition` ID.

## Native device support

FilmCraft uses the monitor's wgpu device and queue for both preview and export. The native host accepts a compatible Vulkan or Metal device. This revision was exercised on Windows with Vulkan. Linux and macOS builds and runtime behavior still need verification.

The shared library plans GPU work from byte counts. FilmCraft owns the live reservations, decoder charges and platform sampling. Windows supplies an optional DXGI reading. Without a reading, tracked decoder buffers, shared images and working reservations share a conservative 512 MiB allowance. Only one slot can open. A job too large for that allowance fails before allocating shared images. This limit covers the tracked resources, not total process VRAM. A second independent renderer also requires sufficient physical RAM.

The linked image stays on the shared queue independently of how input footage arrives. The final video encoder has a separate capability check. A compatible device input can keep the output resident. Other encoders may need mapped NV12 or host I420. A requested composition must produce a marked composited frame on every platform. The ordinary standalone export can still use its existing RGBA8 route.

When a linked composition is required, FilmCraft rejects animated GIF, numbered image sequences and Program monitor stills before opening the output. These writers cannot verify the composition on each frame. Audio-only exports remain available. Source monitor stills, proxies, ingest transcodes, Project Manager source trims and bin exports of clips or subclips use the selected source without the Program foreground. Bin exports of sequences still require the composition.

Linked MP4, MOV, MKV and MXF exports to ordinary desktop paths write to temporary files until muxing succeeds. New files use exclusive publication. To preserve ownership and access rules on an existing movie, FilmCraft locks and rechecks the original, saves a recovery copy in the temporary directory and writes through the original file handle. This requires read and write access to the existing movie. For a write-only destination, choose an unused filename. Allow space for both the staged movie and the previous version. On write failure FilmCraft tries to restore the previous version and reports the recovery path if restoration fails. Unix locks are advisory. A process interruption during the final copy can leave a partial movie. Check the temporary directory for a matching `filmcraft-recovery-*.previous` before retrying.

Linked MXF OP-Atom with audio needs unused picture and audio paths. FilmCraft checks the set, publishes sound first and picture last, and attempts to remove its unchanged audio files if publication fails. If cleanup fails, the error reports incomplete cleanup. Inspect remaining files before retrying. An interruption during cleanup can leave a file in a `.filmcraft-recovery-*` subdirectory of the output folder.

Linked movies with a caption sidecar also need unused paths. FilmCraft writes the sidecar only after the movie succeeds. If the caption write fails, the job reports the error and the delivered movie remains available. Multi-file delivery is not atomic. Use a separate output directory for each concurrent publisher so an unrelated file cannot claim a matching name. Check the job result before importing a delivery. Caller-owned handles, exclusive outputs and memory sinks have separate output policies.

## Build and run on Windows

Use the standard Windows prerequisites and run these commands from the FilmCraft repository root. Cargo fetches the pinned GPU protocol and EffectCraft renderer. The two engines share the workspace's FilmCraft media types and codecs.

```powershell
cargo build --locked -p filmcraft
.\target\debug\filmcraft.exe
```

With a custom Cargo target directory, run `filmcraft.exe` from its `debug` folder.

### Optional session foreground

The `--linked-composition` flag puts one saved composition over the Program picture for this session. It does not create an editable clip or save the link in the FilmCraft project. Use **File → Import** for a persistent timeline source.

By default the renderer uses the only composition that no other composition references as a layer. The active EffectCraft tab has no influence. For example, if Title contains Logo and these are the only compositions, Title is selected. If the project also has an independent Credits composition, automatic selection fails. Choose an item ID explicitly to resolve the ambiguity or to select a nested composition.

List the compositions with EffectCraft's CLI, then replace the example ID with the desired item's ID. Use a fresh PowerShell session so the override does not affect later launches.

```powershell
$project = effectcraft-cli exec project.summary "C:\Projects\title.ecproj" --json | ConvertFrom-Json
$project.items | Where-Object type -eq Composition | Select-Object id,name,parent,size,duration,frameRate
$env:EC_LINK_COMP_ID = "194"
.\target\debug\filmcraft.exe --linked-composition "C:\Projects\title.ecproj" "C:\Projects\cut.fcproj"
Remove-Item Env:EC_LINK_COMP_ID
```

## Checking a linked build

Record the FilmCraft revision with each result. The root lockfile identifies both linked dependencies.

```powershell
git rev-parse HEAD
cargo test --locked -p filmcraft --bin filmcraft
cargo test --locked -p filmcraft --lib linked_export::
cargo test --locked -p filmcraft-platform gpu_budget::
```

These tests cover admission, cancellation, ownership and memory accounting. For a required hardware check, set `FILMCRAFT_REQUIRE_GPU=1` for `cargo test --locked -p filmcraft-gpu nv12_device_handoff_defers_staging_until_first_readback`. It checks device copy and mapped recovery on a real adapter. The test does not exercise a native encoder or measure playback speed.

For end-to-end verification, compare exported frames against the same composition rendered separately. Include a shot where the foreground is visible. Check an invalid project, a mid-export edit and a cancellation with a disposable output. Verify the job reports failure or cancellation and preserves any previous movie. Record backend, driver, transfer counters and output comparison alongside the revisions.

Keep the Windows interop paths separate in the report. The Media Foundation split rejects a timed-out producer without publishing views. Decoder sample reuse after a late fence still needs driver-level validation. The Vulkan encoder bridge uses host completion waits around external ownership transfers. Verify visibility in both directions on each driver.

## Ownership and memory

- FilmCraft creates the device and queue. A registered callback opens the selected project with those exact handles. Project files cannot load a renderer or choose a program.
- EffectCraft evaluates its own composition on a render thread. It writes one finished premultiplied linear RGBA32F picture to a host-owned storage buffer. The host composites it over video on the same queue. Decoded sources may require uploads.
- When the device budget allows, two preview slots share one ordered renderer. Each slot reserves distinct source, foreground and output buffers. A second cached video plan can run before the first reply reaches the monitor. Tight or unknown budgets retain one slot. Set `FILMCRAFT_LINK_PREVIEW_SLOTS=1` for the single-slot control. This setting leaves export admission unchanged.
- A session can return its compiled pipelines to one idle cache entry per configured renderer. A later open verifies device and queue identity, acquires a fresh scene and cannot reuse stale source pixels.
- Export takes precedence over preview. A requested composition that cannot render must fail explicitly. The encoder and decoder may have independent transfer requirements.
- The display still requires an application refresh. A linked session requires this one process and a compatible Vulkan or Metal device. Starting two standalone processes does not share their GPU storage.

The video transfer counters in `perf.stats` report live shared bytes (`gpuSharedBufferBytes`) and estimated working memory (`gpuWorkingReserveBytes`). `gpuUnmeasuredReservations` counts successful claims without a sample. `gpuLinkAdmissionHeadroomBytes` retains the last successful admission's remaining measured allowance, or zero when unknown. It is not a continuous measurement. `gpuWorkerHeadroomBytes` is a legacy zero placeholder.

## Playback submission

Once the current revision is visible, eligible two-slot playback queues the video input, composition and display conversion on the same render thread. The UI supplies plans and presents finished views. It still needs to refresh to refill the slots. Resident NV12 and 8-bit planar YUV are eligible. Each plan can reserve at most one quarter of available headroom for source uploads, charged at four full planes. Paused, single-slot, over-budget, effect and destination-dependent plans retain foreground submission.

Set `FILMCRAFT_LINK_UI_SUBMIT=1` before launch to run the foreground control. In `gpu.linkedPreview.worker`, compare `inputs` and `outputs` with `inputSubmitNs` and `displaySubmitNs`. These cumulative host times include submission overhead. GPU execution and display latency require separate measurements. The worker transfer counters also contribute to FilmCraft totals. Do not add them twice.

### Finished preview frames

The Program monitor prioritizes the due plan when recovering after a jump. With two slots it can keep up to two finished display textures while the producer reuses its slots. Only independently owned RGBA8 views qualify. Their allowance is two full-size RGBA8 images, about 15.82 MiB at 1080p. A single slot never buffers views. A seek, edit, direction change or export retires obsolete predictions. Audio remains the clock. Slow compositions can finish after their target interval.

Use `FILMCRAFT_LINK_READY_QUEUE=0` to hold each result in its original slot. Both modes use the same two-slot admission budget and due-frame priority. Inspect `gpu.linkedPreview.readyQueue` for cumulative buffered and presented counts, peak occupancy and retries of a due frame during recovery. The buffered count includes views that may later become obsolete. The playback timing intervals end when the link releases a slot. A buffered view can wait longer for actual presentation.

Use `playback.shown` and `playback.dropped` for exact timeline positions. The Program meter includes missed intervals between the last refresh and a normal playback boundary. A paused final picture cannot turn a missed interval into a hit. Monitor statistics count accepted replies separately, including seeks and late pictures.

## Export handoff

For a resident composition, FilmCraft retains its own video texture. EffectCraft submits the finished full-resolution foreground into one shared RGBA32F buffer per lane. FilmCraft samples that buffer over the video in linear light and keeps the result for output conversion. The foreground submission, host blend and later reuse of the lane are ordered on the same queue. FilmCraft releases the lane only after it submits the blend. The link rejects mismatched dimensions, cancelled jobs and changed compositions.

The GPU evaluates premultiplied alpha in 32-bit floating point before writing a half-float result. The host reuses its backdrop as the next accumulator. Admission budgets a second half-float target for each of up to four export renderers. Each lane needs one shared foreground instead of a source, picture and output. A known budget can admit two lanes. A constrained or unknown budget permits at most one. A job that cannot fit one lane must fail explicitly.

Use `FILMCRAFT_LINK_SLOTS=1` for the one-lane control. Set `FILMCRAFT_LINK_VIDEO_ROUNDTRIP=1` to reproduce the earlier path that copies video into the shared GPU stage. The separate parameter worker always takes video input. Both controls are process settings. Preview is unaffected.

The device encoder path allocates a host-readable staging buffer only on demand. A device handoff that declines before consuming the commands can map the conversion already recorded for that frame. A late failure cannot replay the linked render.

### Parallel foreground export

Set `FILMCRAFT_LINK_RENDERERS=2` to request an independent EffectCraft renderer for each of two export slots. The default retains one renderer for both slots. Compare using the same build with `FILMCRAFT_LINK_SLOTS=2` and `FILMCRAFT_LINK_RENDERERS=1`. The two-renderer option only changes the direct foreground path. A single slot always uses one renderer. Preview still uses one renderer.

Each independent worker opens the saved project on its own thread. The paired cache can keep two idle GPU contexts to reuse pipelines between exports. Returning a healthy context clears uploaded media, temporary targets and particle state. Failed renders do not return their contexts. Both submit to the same device queue. Each writes only its own output. The host checks both extents and its project snapshot before accepting frames. The first free worker takes the next job. A failed lane retires the session. Use immutable source media throughout the export. An edit to an external asset is outside the saved project snapshot.

FilmCraft checks available RAM at parallel export setup. Each resident renderer reserves an estimated 1 GiB media allowance plus two full-size RGBA32F images. Two lanes sharing one renderer count once. A second independent renderer is allowed only if both estimates and all outstanding renderer claims fit half the free physical memory. This conservative policy leaves room for caches to grow even if some pages are already resident. The first renderer opens to report its dimensions before admission. This policy limits additional workers and does not cap total process memory.

Each worker also needs a full GPU working allowance plus one shared output. A missing reading or insufficient room for a pair keeps one worker when it fits. A GPU downgrade immediately releases the unused RAM estimate. The remaining RAM and GPU reservations stay active until the last reader, GPU queue completion and renderer teardown have all finished. This includes a preview closing while export starts. With two renderers FilmCraft partitions EffectCraft's upload cache between two contexts, subject to the existing minimum per context. This partition also applies to the preview and to a single-worker fallback within that process. The default single renderer retains its usual allowance.

With `FILMCRAFT_LINK_EXPORT_TIMING` set to an absolute file path such as `C:\Temp\export-worker.jsonl`, the second worker writes a sibling `export-worker.parallel.jsonl`. A second export uses `export-worker.2.jsonl` and `export-worker.parallel.2.jsonl`. Match their final records to lanes 0 and 1 of the handoff CSV. With one worker both lanes use the same trace. Worker queue time starts after the host obtains a slot. The renderer interval includes host submission. Summing overlapping intervals can exceed wall time.

### Counters

In `export.gpu`, `linkedForegroundFrames` and `linkedForegroundBytes` describe direct foreground draws. `linkedBytesPerDirection` counts the logical video span in each direction on the round-trip path. All three are logical payloads on one GPU. Use the separate upload, readback and IPC counters for transfers involving the CPU. Input assets can still require uploads.

`linkedForegroundBatches` counts foreground frames where FilmCraft submitted its video draw and the blend together. The draw still precedes the blend. The producer fence and the encoder handoff remain separate. Transitions, layer effects and multi-layer plans continue to submit video early.

With GPU tracing enabled on a timestamp-capable device, `gpuForegroundNs` sums measured FilmCraft blend passes. Compare `gpuForegroundPasses` with `linkedForegroundFrames` and check `gpuForegroundSkipped`, `gpuForegroundPending` and `gpuForegroundFailed` before using totals. The direct path has no link-owned blend pass. Its worker trace therefore reports no GPU timestamp for that stage. Neither timestamp measures the entire composition or encoder.

## Diagnostics

Use the FilmCraft control channel and inspect `perf.stats`. For a live link, check `gpu.linkedPreview.active`, `transport` (`shared-device`), `transfers`, `shownRevision` and `failures`. Inspect `export.gpu` separately. GPU timestamps cover the recorded passes only. Transfer counters describe logical image payloads.

Under `gpu.linkedPreview`, `previewSlots` counts admitted slots. `overlapSubmissions` counts new requests sent while another useful request occupied a slot. `pairedReady` counts presentations where both replies were already available at polling time. A reply indicates queue submission, not physical GPU completion. `cancelledRequests` counts requests marked obsolete before notification. A running render can finish after cancellation, but its result cannot reach the monitor. Preview counters for requests span reopens. Transfer totals belong to the current session.

The native entry point is in [main.rs](../../apps/filmcraft/src/main.rs). [composition.rs](../../apps/filmcraft/src/composition.rs) registers the GPU connection and the [footage provider](../../apps/filmcraft/src/composition/footage.rs). The standard and nightly packaging scripts build the same desktop target.
