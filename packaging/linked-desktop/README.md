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
- A session can relinquish its compiled pipelines to a single idle cache entry. A later open verifies device and queue identity, acquires a fresh scene and cannot reuse stale source pixels.
- Export takes precedence over preview. A requested composition that cannot render must fail explicitly. The encoder and decoder may have independent transfer requirements.
- The display still requires an application refresh. A linked session requires this one process and a compatible Vulkan device. Starting two standalone processes does not share their GPU storage.

## Diagnostics

Use the FilmCraft control channel and inspect `perf.stats`. For a live link, check `gpu.linkedPreview.active`, `transport` (`shared-device`), `transfers`, `shownRevision` and `failures`. Inspect `export.gpu` separately. GPU timestamps cover the recorded passes only. Transfer counters describe logical image payloads.

This source package is independent of nightly and installer distribution. Keep the application manifests on their existing upstream pins until the shared dependency is available upstream.
