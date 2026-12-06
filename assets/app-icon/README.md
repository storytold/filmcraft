# Botanical app icon

`botanical.png` and `botanical.svg` carry the original Night Garden background used by the Windows
`.ico`, Linux hicolor assets, and browser favicon.

## Botanical macOS artwork

The Mac icon uses the five petal layers from Botanical's `Night Garden centered.icon`
with the original plum gradient softened. In the background layer, each 8-bit RGB
channel is scaled by 0.80, then offset by (2, 1, 5) to retain a deep plum base.
[Botanical.icon](Botanical.icon) is the editable Icon Composer document. Each petal uses
inside specular highlights, 50% refraction strength, 48% height and 35% translucency.
Specular highlights are off on the plum group. Export the macOS Default appearance
at 1024 pt, 1× with Design Generation 27 effects enabled.
After conversion to sRGB, the 1024 px export is scaled to 824 px and centered on a
transparent 1024 px canvas before generating the runtime PNG and the 16–1024 px
representations packed with `iconutil`. Stable and Nightly share these assets.

The README illustration uses the earlier full-bleed Night Garden export,
`Botanical 2 - Icon Composer 4K.png` (SHA-256
`a616ab6eb81b838ba7fd36b54716a5b579a6fbe5c312462ebcc64513c749a93d`).
License is MIT OR Apache-2.0.

## Upstream FilmCraft artwork

**Creature:** an owl with ear tufts, in a frontal head-and-shoulders portrait. It is the template the
other Crafting App icons follow.

## Palette

Exactly three colours:

| Colour | Hex | Used for |
|---|---|---|
| Ink | `#0b0b0c` | line work and the figure's contour |
| Paper | `#efe9dc` | the figure (the owl) |
| FilmCraft violet (app colour) | `#8b5cf6` | the full-bleed field behind the figure |

## Geometry and style

- A 512-unit viewBox tile, rounded square `rx=112`, with the app colour full bleed (no frame or border).
- An engraving-style portrait in the owl-template framing: the top of the head near y 80–100, the
  eyes at about 40 % of the height, and the shoulders running off the bottom edge.
- macOS renders (`filmcraft.icns`, `filmcraft-macos-512.png`) put the tile in Apple's grid (824 of
  1024 px, transparent margin). Windows, Linux and the web use the full-bleed tile.

## Provenance

The owner drew it in ArtCraft as a 2880 px engraving-style image, vectorised with potrace, which keys
the drawing to the three-colour palette and traces the ink. Licence: [LICENSE.txt](LICENSE.txt) (MIT OR Apache-2.0).

## Files

| File | What |
|---|---|
| `filmcraft.svg` | canonical artwork, traced at 2048 px (about 1 MB) |
| `filmcraft-small.svg` | lighter trace at 1024 px (about 450 KB), for when size matters |
| `filmcraft-1024.png` | 1024 px render |
| `filmcraft-macos-512.png` | runtime Dock icon on macOS (embedded by `apps/filmcraft/src/main.rs`) |
| `filmcraft.icns` | macOS bundle icon (`CFBundleIconFile`) |
| `filmcraft.ico` | Windows icon, 16–256 px (embedded in `filmcraft.exe` by `apps/filmcraft/build.rs`) |
| `hicolor/<size>/apps/ai.storyteller.filmcraft.png`, `hicolor/scalable/…svg` | Linux icon theme, used by the source-build desktop entry |

## How the icon reaches each OS

- **macOS:** the window icon set at startup (`ViewportBuilder::with_icon`) is the Dock and app-switcher
  icon when the app runs unbundled. A future `.app` bundle points `CFBundleIconFile` at `filmcraft.icns`.
- **Windows:** `build.rs` embeds `filmcraft.ico` as the exe's resource icon (Explorer, Start menu,
  pinned taskbar), and the runtime icon covers the window, taskbar and Alt-Tab.
- **Linux:** the runtime icon plus `with_app_id("ai.storyteller.filmcraft")`, which Wayland matches to
  the `.desktop` file. Install the `hicolor/` tree under `/usr/share/icons/hicolor/` and the desktop
  file under `/usr/share/applications/`.

## Regenerate

`packaging/icons.sh` (needs `resvg`; `iconutil` on macOS for the `.icns`; the `.ico` is packed by
`cargo xtask ico`). To change the artwork, replace `filmcraft.svg` and `filmcraft-small.svg`, then run the script. Every derived file needs its `.attribution` sidecar
and a row in `ATTRIBUTION.md`.

## Nightly channel

The nightly derivatives keep the foreground artwork, alpha and macOS padding unchanged. Only the
background contribution changes, from the FilmCraft violet (`#8b5cf6`) to the deeper Nightly field
(`#3c2a63`). There is no letter badge or crescent; the app and the Launcher also say the channel in
text.

| File | What |
|---|---|
| `filmcraft-nightly.png` | 256 px native icon: the Linux tar member and the runtime icon on Windows/Linux |
| `filmcraft-nightly.ico` | Windows icon, 16–256 px, embedded in `filmcraft.exe` by `build.rs` for the nightly channel only |
| `filmcraft-nightly-1024.png` | 1024 px master for the `.icns` slots |
| `filmcraft-nightly.icns` | macOS bundle icon (`CFBundleIconFile`) of `FilmCraft Nightly.app` |
| `filmcraft-nightly-macos-512.png` | Runtime Dock icon on macOS |

Input/output hashes and the palette recipe are recorded in
[`nightly-provenance.json`](nightly-provenance.json). FilmCraft used these files for its nightly builds.
