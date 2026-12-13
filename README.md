<p align="center">
  <img src="assets/app-icon/filmcraft-1024.png" width="160" height="160" alt="FilmCraft's owl icon: an engraved owl on a purple tile">
</p>

<h1 align="center">SlopCraft</h1>

<p align="center">
  <b>An experimental iPad video editor: FilmCraft's open-source Rust engine, ported to iPadOS with a lot of AI-written slop.</b><br>
  Native SwiftUI interface with the iPadOS 26 glass design, on top of FilmCraft's unchanged editing engine.
</p>

<p align="center">
  <img alt="License: MIT OR Apache-2.0" src="https://img.shields.io/badge/license-MIT%20%7C%20Apache--2.0-8b5cf6?style=flat-square">
  <img alt="iPadOS 26" src="https://img.shields.io/badge/iPadOS-26-6a3fd6?style=flat-square&logo=apple&logoColor=white">
  <img alt="M1 or newer iPad Pro" src="https://img.shields.io/badge/iPad%20Pro-M1%20and%20newer-8b5cf6?style=flat-square">
  <img alt="Status: slop" src="https://img.shields.io/badge/status-slop-6a3fd6?style=flat-square">
</p>

---

SlopCraft is an unofficial fork. It is based on [FilmCraft](https://github.com/storytold/filmcraft)
by the ArtCraft team, and is not made, endorsed or supported by them. Please don't report SlopCraft
bugs to FilmCraft. The desktop app, its documentation and the engine's full feature list live in the
original repository.

## About the slop

The name is honest. This port was written in about a day, almost entirely by an AI (Claude), steered
from a phone.

- The Swift app was written before it was ever compiled. It first built on a real Mac afterwards, and
  errors were fixed as they turned up.
- The Rust side (`apps/filmcraft-ios` and the small engine changes) has tests and passes the
  project's lint checks. The Swift app has no tests.
- Nobody has reviewed the code line by line.
- It builds, installs and runs on an M1 iPad Pro 12.9". Most features haven't been tried on a real
  project yet.

Expect bugs, and keep backups of anything you open with it. The engine underneath is FilmCraft's,
which is the part that actually knows how to edit video.

## What it does

FilmCraft's engine is a complete non-linear editor: the project, every edit as an undoable command,
the codecs, the GPU compositor, proxies and export. This port keeps all of that and adds an iPad
interface, a Metal frame pipeline and audio playback.

**Editing**
- Bins with thumbnails, search, sub-bins and drag to the timeline
- Source and Program monitors with mark in/out, insert and overwrite
- Timeline with selection, ripple, roll, rate stretch, razor, slip and slide tools, snapping,
  waveforms, pinch zoom and trackpad scrolling
- Magic Keyboard shortcuts: Space, J/K/L shuttle, I/O, arrow keys, ⌘K, ⌘Z, Delete and the tool keys

**Effects, color and sound**
- Effect browser and Effect Controls with keyframes
- Color grading: basic correction, creative looks, curves, color wheels, a secondary and a vignette,
  with waveform, parade, vectorscope and histogram scopes
- Track mixer with fader, pan, mute and solo, live meters and loudness (LUFS) readings

**Titles and captions**
- Text titles and graphic templates
- Caption tracks, with import and export as SRT, WebVTT, TTML or SCC

**Music videos**
- Multi-camera editing: pick the camera clips and the song, and they are synced by sound with the
  song as the soundtrack. Tap a camera, or press 1–9, while it plays to cut.
- Sync selected clips by sound
- Beat markers: put a marker on every beat, every other beat or every bar of a song, then cut a bin
  selection onto them
- Adjustment layers over a selection, stabilization, speed changes with optical flow, reverse and
  frame hold

**Proxies**
- Made automatically on import for footage bigger than the iPad plays smoothly, with hardware
  H.264 or ProRes encoding
- Switch between proxies and originals at any time; badges show which clips have a proxy and which
  are out of date
- Attach, detach and reconnect to full resolution

**Export**
- H.264, ProRes and other presets, with hardware encoding; always renders from the original files
- Keeps exporting when you leave the app, with progress in the system UI (iPadOS 26)

**Projects**
- FilmCraft projects (`.fcproj`) in the Files app, with auto-save and crash recovery
- Premiere Pro project (`.prproj`) import, experimental: third-party plugins don't come across,
  and the media has to be imported and relinked on the iPad

### Tuned per iPad

The engine reads the chip, the memory, the temperature and Low Power Mode, and sizes itself to the
iPad. A hot iPad or a memory warning steps it down until things recover.

| | 8 GB (M1, M2, M4 with 256 or 512 GB) | 12 GB (M5 with 256 or 512 GB) | 16 GB (1 TB and 2 TB models) |
|---|---|---|---|
| Frame cache | 320 MB | 640 MB | 1280 MB |
| Render threads | 2 | 3 | 4 |
| Read-ahead | 6 frames | 12 frames | 24 frames |
| Full-quality playback | up to HD | up to 4K | up to 4K |
| Proxies made on import | above HD | above 4K | above 1.25× 4K |
| Multi-camera angles shown | 4 | 9 | 16 |

## Requirements

- An iPad Pro with an M1 chip or newer, on iPadOS 26
- A Mac with Xcode 26. Intel Macs work: Xcode 26.0 to 26.3 run on macOS Sequoia 15.6 or later.
- [Rust](https://rustup.rs) and [XcodeGen](https://github.com/yonaskolb/XcodeGen)

## Build it

1. Install Rust and the iPad target:
   ```sh
   curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
   source ~/.cargo/env
   rustup target add aarch64-apple-ios
   ```
2. Install XcodeGen. On Apple silicon: `brew install xcodegen`. Homebrew no longer supports Intel
   Macs, so there, build it from source:
   ```sh
   git clone --depth 1 https://github.com/yonaskolb/XcodeGen
   cd XcodeGen && sudo make install
   sudo cp -R SettingPresets /usr/local/share/xcodegen/
   cd ..
   ```
3. Get the code and generate the Xcode project:
   ```sh
   git clone -b claude/ipad-app https://github.com/doge32830-bit/filmcraftiPAD-OS
   cd filmcraftiPAD-OS/ios
   xcodegen
   ```
4. Then either:
   - **Run from Xcode:** `open FilmCraftPad.xcodeproj`, pick your Apple ID as the team in Signing &
     Capabilities, choose your iPad and press ⌘R. Turn on Developer Mode on the iPad first.
   - **Make an `.ipa` for SideStore or LiveContainer** (handy with a free Apple ID, which allows only
     three sideloaded apps):
     ```sh
     xcodebuild -project FilmCraftPad.xcodeproj -target FilmCraftPad -sdk iphoneos -configuration Debug CODE_SIGNING_ALLOWED=NO build
     rm -rf Payload ~/Desktop/SlopCraft.ipa && mkdir Payload
     cp -R build/Debug-iphoneos/FilmCraftPad.app Payload/
     zip -qry ~/Desktop/SlopCraft.ipa Payload && rm -rf Payload
     ```

The first build compiles the whole engine and can take 20 minutes or more on an older Mac. After you
change `ios/project.yml` or pull new code, run `xcodegen` again.

More detail, including signing notes for free Apple IDs, is in [ios/README.md](ios/README.md).

## What this fork changes

Everything FilmCraft already had stays as it was. This fork adds the iPad app and makes a few small
changes to the shared code.

**New**

| Path | What |
|---|---|
| `apps/filmcraft-ios/` | Rust static library: the engine behind a C ABI (`include/filmcraft_ios.h`), device profiles, frame server, playback clock and mixer, scopes and waveforms. It has its own tests. |
| `ios/FilmCraftPad/` | The SwiftUI app: bins, monitors (Metal), timeline (UIKit canvas), effect, color, audio, titles and multicam panels, proxies and export |
| `ios/project.yml`, `ios/scripts/build-rust.sh` | XcodeGen project and the script Xcode runs to build the engine |

**Changed in FilmCraft's own code**

| Path | Change |
|---|---|
| `crates/platform/` | VideoToolbox hardware decoding and encoding are turned on for iPadOS, not only macOS |
| `crates/engine/src/remix.rs` | New command `markers.addBeats`: puts unnamed markers on a song's beats in one undo step, using the beat tracking FilmCraft already had for Remix. With tests. |
| `crates/engine/src/proxies.rs` | Proxies can be encoded with hardware H.264 |
| `xtask/`, `docs/architecture.md` | The new library is added to the dependency-layer check and the architecture notes |

**Fixed after the first build on a real iPad**
- Signing with a free Apple ID (one memory capability it can't use was removed)
- Swift compile errors in the timeline
- Importing from Files and Photos did nothing
- Imported projects can be relinked to media copied onto the iPad

Everything the app does goes through FilmCraft's engine commands, the same ones the desktop app and
its automation interface use.

## License and credits

FilmCraft and SlopCraft are licensed under either of [MIT](LICENSE-MIT) or
[Apache-2.0](LICENSE-APACHE), at your option. Third-party notices are in [NOTICE](NOTICE) and
[ATTRIBUTION.md](ATTRIBUTION.md).

Based on FilmCraft by the ArtCraft team. The FilmCraft owl icon is by Brandon Thomas and is licensed
like the rest of FilmCraft (`assets/app-icon/LICENSE.txt`). The ArtCraft name and logos are
trademarks of the ArtCraft Team and are not used by this port.
