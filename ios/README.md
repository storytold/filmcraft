# FilmCraft for iPad

A native SwiftUI app for iPad Pro (M1 and newer, iPadOS 26) on top of the FilmCraft engine. The
Rust engine (`apps/filmcraft-ios`, a static library behind a C ABI) does the editing, decoding,
rendering, mixing and export; the app draws the iPadOS 26 glass interface, plays frames through
Metal and sound through AVAudioEngine.

## Build on a Mac

Needs Xcode 26, Rust (rustup) and XcodeGen.

1. Install the tools:
   ```sh
   curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
   rustup target add aarch64-apple-ios aarch64-apple-ios-sim
   brew install xcodegen
   ```
2. Generate the Xcode project:
   ```sh
   cd ios
   xcodegen
   open FilmCraftPad.xcodeproj
   ```
3. In Xcode, select the FilmCraftPad target, then Signing & Capabilities, and pick your team.
4. Build and run on your iPad. The first build compiles the engine (several minutes); the
   pre-build phase runs `scripts/build-rust.sh`, which builds `libfilmcraft_ios.a` for the device
   or the simulator.

Free Personal Teams can't use the extended virtual addressing capability, so the project leaves
it out. If Xcode also refuses `increased-memory-limit`, remove that line from `project.yml` and run
`xcodegen` again: the app still runs, with the smaller memory budget iPadOS then gives it.

## What adapts to the iPad

The engine reads the chip, the memory, the thermal state and Low Power Mode, and picks a profile:

| | 8 GB (M1, M2, M4 with 256 or 512 GB) | 12 GB (M5 with 256 or 512 GB) | 16 GB (1 TB or 2 TB models) |
|---|---|---|---|
| Frame cache | 320 MB | 640 MB | 1280 MB |
| Decoder cache | 512 MB | 1 GB | 2 GB |
| Render threads | 2 | 3 | 4 |
| Read-ahead | 6 frames | 12 frames | 24 frames |
| Full-resolution playback | up to HD | up to UHD | up to UHD |
| Auto proxies on import | over HD (H.264 half) | over UHD (ProRes Proxy half) | over 1.25× UHD |
| Multi-camera cells | 4 | 9 | 16 |

A hot iPad, Low Power Mode or a memory warning drops the profile a step until conditions recover.
Settings shows the profile in use.

## Proxies

Import makes proxies for footage larger than the iPad plays smoothly (hardware H.264 or ProRes,
in Files › FilmCraft › Proxies). The bin shows a P badge for a proxy and P! for one that no longer
matches its original. The View menu and the Proxies tab switch between proxies and originals;
clips can get a proxy, have one attached or detached, or be reconnected to their full-resolution
file. Export always renders from the originals.

## Music videos

- **Multi-camera by sound:** select the camera clips and the song in the bin, choose Multicam. The
  song is the sync reference and the soundtrack; the cameras' own sound is muted. In the Multicam
  workspace tap a camera (or press 1–9) while playing to record cuts.
- **Sync by sound:** select clips in the timeline, Music Video › Sync Selected Clips by Sound.
- **Beat markers:** select the song clip, Music Video › Beat markers (every beat, every other beat,
  every bar). Then select shots in the bin and Cut Bin Selection to Markers: each shot lands on a
  beat and the song stays untouched.
- **Adjustment layers:** Music Video › Adjustment Layer over Selection puts one on a new top track
  over the selected clips; grade it in the Color workspace to grade everything under it.
- **Stabilize:** Music Video › Stabilize Selection analyzes and smooths shaky shots.
- Speed changes with optical flow, reverse and frame hold are in the clip's context menu.

## Layout

- `FilmCraftPad/App`: app entry, model, Home, editor, keyboard commands.
- `FilmCraftPad/Engine`: Swift wrapper of the C ABI, JSON, device probe, audio output.
- `FilmCraftPad/Monitors`, `Timeline`, `Panels`: monitors, timeline canvas, bins, effect
  controls, color and scopes, mixer, titles and captions, multicam, proxies, export.
- `../apps/filmcraft-ios`: the Rust side (`include/filmcraft_ios.h` is the ABI).

## Not yet on iPad

The desktop app's other panels (project manager, interchange import and export, the text-based
editor, masks drawn on the monitor and others) are reachable only through the engine's commands,
not through iPad screens yet.
