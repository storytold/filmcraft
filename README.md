<p align="center">
  <img src="docs/images/botanical-logo.png" alt="Botanical logo" width="160" height="160">
</p>

<h1 align="center">Botanical</h1>

<p align="center">
  <strong>An open-source video editor for editing by hand and working with AI agents.</strong>
</p>

<p align="center">
  <a href="#build-from-source">Build from source</a> ·
  <a href="#what-you-can-do">Features</a> ·
  <a href="#editing-with-agents">Editing with agents</a> ·
  <a href="#documentation">Documentation</a>
</p>

Botanical is a Rust video editor forked from FilmCraft. It brings a multitrack timeline, color grading, audio mixing, titles, and captions into one desktop app.

<p align="center">
  <img src="docs/images/filmcraft-hero.png" alt="Color grading workspace with an Apollo 11 launch in the program monitor and a multitrack timeline below" width="100%">
</p>

<p align="center"><sub><i>Apollo 11 – Tranquility</i>, an edit shown in the upstream FilmCraft color workspace. See <a href="ATTRIBUTION.md">image and footage credits</a>.</sub></p>

## What you can do

- **Cut and trim.** Organize footage in bins and assemble it on a multitrack timeline with source and program monitors, three-point editing, and ripple, roll, slip, and slide tools. Split at the playhead with `⌘B` or split across all tracks with `⇧⌘B`.
- **Grade and animate.** Adjust color with curves, wheels, and video scopes. Keyframe motion and effects on individual clips.
- **Mix audio.** Set clip gain, mix tracks and submixes, apply audio effects, and monitor loudness and true peak.
- **Add titles and captions.** Build graphics with text and shapes, edit caption tracks, and import or export SRT and WebVTT.
- **Deliver or hand off an edit.** Export H.264 MP4, ProRes, WAV, or PNG sequences. Exchange timelines with OpenTimelineIO, FCPXML, AAF, or EDL.

## Editing with agents

The desktop editor and automation interfaces share a command-driven engine. Agents can inspect a project and run editing commands through the existing control protocol. See the [control protocol and command reference](docs/control-protocol.md).

Botanical’s planned parallel editing workflow would let you keep cutting your timeline while an agent assembles selects or tries a different opening in an isolated project version. You could then review the result in context and bring the changes you want into your editable timeline.

## Build from source

Install Rust 1.95 or newer and the [build prerequisites for your platform](docs/contributing.md#1-setup).

```sh
cargo run --release -p botanical                           # the desktop app, opens Projects by default
cargo run --release -p botanical -- --demo                 # open the demo project
cargo run --release -p botanical -- --control 9886         # plus the JSON-lines control server
cargo run --release -p botanical-cli -- commands           # list every engine command
cargo run --release -p botanical-cli -- mcp                # MCP server (headless)
```

Botanical packages the desktop app and CLI for macOS. See the [local packaging guide](docs/releasing.md) to build a DMG and CLI ZIP. Linux and Windows source builds are still possible. See the [browser build guide](docs/web.md) to run the web editor locally. The Cargo packages are named `botanical` and `botanical-cli`.

```sh
cargo run --release -p botanical-cli -- commands
```

For a first edit, try the [video fades and audio keyframes walkthrough](docs/getting-started-fades.md).

## Documentation

- [Keyboard shortcuts](docs/keyboard.md), [titles and graphics](docs/graphics.md), and [captions](docs/captions.md)
- [Project files, autosave, and crash recovery](docs/project-files.md)
- [Engine and workspace architecture](docs/architecture.md)
- [Contributing](CONTRIBUTING.md) and [development setup](docs/contributing.md)

## License and credits

Botanical builds on [FilmCraft](https://github.com/storytold/filmcraft) by the ArtCraft Team and FilmCraft contributors. The code is available under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE). See [NOTICE](NOTICE) for required notices and [ATTRIBUTION.md](ATTRIBUTION.md) for asset credits.
