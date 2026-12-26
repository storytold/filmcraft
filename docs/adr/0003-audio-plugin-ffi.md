# ADR 0003: `unsafe` audio plug-in FFI in `crates/plugin-host`

- **Status:** proposed (needs the project owner's decision; [gaps.md G11](../gaps.md#g11-plugin-hosting-is-audio-effects-only))
- **Issues:** #1699 (VST3), #5411 (LV2)

## Context

Editors who work on sound rely on third-party audio effects: denoisers, de-essers, EQs,
compressors, saturation. They ship as plug-ins in a few standard formats: VST3 (Windows, macOS,
Linux), CLAP (the same three) and LV2 (mostly Linux), plus Audio Units on macOS. FilmCraft had
none of them (G11).

Every format is a C ABI (VST3 a COM-style one) that the host calls into a shared library it loads
at run time. That is FFI: `unsafe` Rust. [ADR 0001](0001-platform-ffi.md) allows `unsafe` only in
`crates/platform`, for OS media FFI, and says other OS integration does not go there. Plug-in
hosting is neither OS media nor OS integration: it loads code written by third parties.

The bindings used are permissively licensed: the `vst3` crate (MIT OR Apache-2.0, generated from
Steinberg's VST 3 SDK headers, which are MIT since SDK 3.8), `clap-sys` (MIT OR Apache-2.0, from the
MIT CLAP headers), our own declarations of the LV2 ABI (from the ISC-licensed LV2
specification), and hand-written AudioToolbox / CoreFoundation declarations for Audio Units,
ported from SoundCraft's `au-host` (MIT OR Apache-2.0; no Apple SDK is needed to build them).
`libloading` (ISC) loads the libraries. Nothing GPL / LGPL is linked or read. The VST2 SDK is not
licensable any more, so VST2 is not hosted.

## Decision

Allow `unsafe` in a second crate, `crates/plugin-host` (`filmcraft-plugin-host`, layer L5), for one
job: hosting third-party audio effect plug-ins. The containment rules are ADR 0001's:

1. The crate does not use `lints.workspace = true`. Its `[lints]` table copies the workspace lints
   except `unsafe_code = "deny"` (not `forbid`), and adds `clippy::undocumented_unsafe_blocks =
   "deny"`. Only the FFI modules opt in with `#[allow(unsafe_code)]`: `vst3`, `clap`,
   `lv2::ffi` and (macOS only) `au`. Scanning the folders (`folders`), reading LV2's Turtle descriptions (`lv2::ttl`)
   and turning them into parameters (`lv2`) keep `unsafe` denied.
2. Every `unsafe` block has a `// SAFETY:` comment.
3. The public API is safe: `Host` implements `filmcraft_render::plugins::PluginHost` (descriptors
   in, `Result`s and boxed `PluginInstance`s out), and `register()` installs it. No raw pointers
   or FFI types in public signatures.
4. No panic crosses the FFI boundary: the host's callbacks (VST3 `IHostApplication`,
   `IMessage`, `IAttributeList`, `IParameterChanges`; CLAP's event lists; LV2's `urid:map`; the
   Audio Unit input render callback) do not panic, and `urid:map` and the render callback run
   inside `catch_unwind`. Scanning and starting a plug-in run in
   `catch_unwind` too, so a panic in our own code is a failed plug-in, not a crash.
5. The crate compiles on every target: the bindings are dependencies only off `wasm32`, where
   `register()` does nothing and the Effects panel shows no plug-in folder.

The tests' fixture plug-in, `crates/plugin-host/tests/fixture`, is not covered by these rules: it
is a test-only `cdylib` outside the workspace (its own `[workspace]`), never shipped, whose whole
job is to export the three C ABIs. The host's tests build it and load it.

The renderer reaches plug-ins only through the `PluginHost` trait in `filmcraft-render` (L3); the
apps call `filmcraft_plugin_host::register()` at start-up, as they call
`filmcraft_platform::register()`. So nothing below L5 depends on the FFI, and the engine and the
renderer stay web-portable.

## Consequences

- Plug-ins run in FilmCraft's process. A plug-in that crashes, hangs or corrupts memory takes
  FilmCraft with it; scanning loads every plug-in found, so a broken one can crash a scan. Running
  plug-ins (or at least the scan) in a separate process is the known remedy and is left for later.
- Libraries are never unloaded once loaded (unloading while an instance of any plug-in from it
  may still run is a common source of host crashes).
- Only effects with audio in and out are listed; instruments are skipped. Effect Controls shows
  their parameters as ordinary controls, and they can be keyframed like any effect parameter.
- A plug-in's own editor window opens on Linux with X11 (CLAP, VST3, LV2). It runs on its own
  instance (CLAP, VST3) or on none (LV2), on the format's UI thread, and only exchanges parameter
  values with the project, so processing instances are never shared with a UI. The FFI it needs
  (Xlib loaded at run time, the formats' GUI interfaces) stays in the crate's existing FFI modules.
  Windows and macOS editor windows are not implemented.
- Audio Units are hosted on macOS (`#[cfg(target_os = "macos")]`), found through the component
  registry rather than in folders. Where this was written they could only be compile-checked
  (`cargo check` and `clippy` for `aarch64-apple-darwin` and `x86_64-apple-darwin`); the layouts of
  the C structs are checked at compile time, but no Audio Unit has been run yet. The same holds for
  the macOS paths of VST3 and CLAP (bundle binaries), and for Windows.
- SoundCraft (storytold/soundcraft) hosts the same formats; parts of its VST3 module loading and
  its Audio Unit declarations, scan and render path were ported here (see ATTRIBUTION.md). Moving one shared host into craft-libs, used by both apps, is
  the natural follow-up (AGENTS.md rule 9).
