# Graphics

FilmCraft's graphics work like Premiere's Essential Graphics: a **graphic clip** on a video track
holds **text** and **shape** layers. Text is set by the text engine in `crates/text`
([README](../crates/text/README.md)): bundled OFL fonts plus system fonts, OpenType shaping with
kerning and ligatures, bidi, line breaking, all drawn as vectors in linear light.

## Model

- A graphic clip's project item is an `ItemKind::Graphic { width, height, rate }`: a transparent
  canvas the size of the sequence frame, with unlimited duration. These items are internal and do
  not appear in the Project panel.
- Its **layers** are effect instances `graphic_text` / `graphic_shape` in the clip's effect list,
  in paint order (first = back). They are hidden from the Effects panel. Because they are effect
  instances they save with the project, take keyframes on every animatable property (Source Text
  keyframes hold by default; a Source Text track or key with a non-Hold curve interpolates the
  text character by character), appear in Effect Controls and copy with the clip. The Essential Graphics
  panel's number and point properties (Tracking, Leading, Font Size, Position, Opacity…) carry
  the same stopwatch as Effect Controls (`graphics.prop.<id>.stopwatch`, #2358): once a property
  animates, changing it in the panel adds or updates a keyframe at the playhead. Standard effects on a graphic
  clip apply to the composed graphic; Motion and Opacity apply last.
- `filmcraft_project::graphic::eval_layer` evaluates a layer at a time into a `LayerSpec`.
- Projects with graphics need no schema migration: everything is additive (new item kind, new
  effect ids). Builds older than this one refuse such files with a parse error.

### Layer properties

| Group | Properties (parameter ids) |
|---|---|
| Text | `text` (Source Text), `font`, `font_style`, `size` (px), `align` (Left/Center/Right/Justify), `tracking` (1/1000 em), `kerning`, `ligatures`, `leading` (px added to the natural line height), `baseline_shift`, `faux_bold`, `faux_italic`, `caps` (Normal/All Caps/Small Caps), `underline`, `strikethrough`, `box_width` (0 = point text, else paragraph text wrapped at that width), `box_height` (paragraph text: lines that do not fit are not shown; 0 = as tall as the text), `glyph_anim` (None/Cascade/Wave/Bounce/Spin), `glyph_progress` (0–100% animatable), `glyph_stagger` (0–100% delay spread across glyphs) |
| Shape | `shape` (Rectangle/Ellipse/Polygon/Path), `size` [w, h], `sides`, `corner_radius` (one radius for all four corners, at most half the shorter side; on the Program monitor, drag one of the four small circles just inside a selected rectangle's corners), `points` (path vertices relative to the layer origin) |
| Appearance | `fill`, `fill_color`; `stroke`, `stroke_color`, `stroke_width`, `stroke_type` (Outer/Center/Inner) and the same for `stroke2`; `background`, `background_color`, `background_opacity`, `background_size` (padding), `background_radius`; `shadow`, `shadow_color`, `shadow_opacity`, `shadow_angle` (135° = down-right), `shadow_distance`, `shadow_size`, `shadow_blur` |
| Blur | `blur` (Gaussian blur radius in layer pixels, animatable; the layer's fill, strokes, background and shadow blur together, and the blur turns and scales with the layer) |
| Reveal | `reveal` (0–100% wipe progress, animatable), `reveal_direction` (Left/Right/Top/Bottom: the side the layer is revealed from) |
| Transform | `position` (graphic canvas px), `anchor` (layer px), `scale`, `scale_width`, `uniform_scale`, `rotation`, `opacity` |

Point text's origin is its alignment point on the first baseline (the click point of the Type
tool); paragraph text's origin is the top-left corner of its box; a shape's origin is its centre.
Colours are `#rrggbb` (sRGB).

Text and shape layers also take masks on their layer effect (`masks.*`, Effect Controls mask
rows); each layer's masks clip its raster in graphic canvas pixels and animate through the mask
Path keyframes (`mask.<n>.path` in animation presets).

Selecting characters with the Type tool makes Fill colour and both Stroke rows apply only to
those characters. Stroke enablement, colour, width and Outer/Center/Inner placement can each
be overridden independently. Controls show the first selected character's override, inheriting
the corresponding layer value where none is set. `graphics.setCharStyle` accepts `stroke`,
`strokeColor`, `strokeWidth` (0..1000 px), `strokeType` (outer/center/inner or 0/1/2) and the same
properties prefixed `stroke2`; snake_case names are also accepted. Colours are hex strings or
`[r,g,b,a]`. Overrides persist in projects and follow text edits; `clear:true` removes them with
the other character styles. Without a character selection, the controls edit layer values.

With several graphic clips selected, the Properties panel shows the first one, and a layer
property changed there (Font, Font Size, Fill and the rest) is set on the same layer of every
selected graphic clip whose layer at that place is the same kind (text or shape), as one undo
step. The other selected clips on locked tracks keep their values. Character styles of a
Type-tool selection stay on the clip being edited.

### Point text and paragraph text

A text layer is one of two types, as in Premiere Pro (behaviour observed in Premiere Pro 26):

| | Point text | Paragraph text |
|---|---|---|
| Made with the Type tool by | a click | a drag: the dragged rectangle is the box |
| Lines | only where Return was typed | wrap at the box's width; lines below the box's bottom are not shown, and an overflow mark appears on the box |
| Selection box | fits the text | the box, whatever it holds |
| New layer's anchor point | the origin (left end of the first baseline) | the box's top-left corner |
| Dragging a handle | scales the layer about its anchor point: every handle scales both axes alike (Uniform Scale stays on), the font size is untouched | moves that side or corner of the box to the pointer, the opposite side stays; the text re-wraps at the same size and Scale is untouched |

- **Point-text scale.** Dragging a transform handle scales the text about its anchor point.
- **Paragraph box.** The transform box marks overflow when text extends beyond the box. A side
  dragged past its opposite stops at half the font size. When the top or
  left side moves, the layer's origin moves with the corner, so the anchor point is renumbered to
  stay on the same spot of the picture and Position does not change.
- **Anchor point.** Drag it with the Selection tool: the anchor moves, the layer stays (Position
  and Anchor Point change together). It is picked before anything under it: a shape dragged by
  its exact centre moves its anchor, not the shape, and the top-left handle of a new paragraph
  box is reached only after moving the anchor.
- **Several layers.** With the Selection tool, Shift-click adds a layer of the selected graphic
  to the selection or takes it out again, Cmd/Ctrl-click takes it out, and a plain click selects
  only it. Dragging any selected layer moves all of them together, snapping by their combined
  outline, as one undo step (`graphics.moveLayers`); Shift-dragging an unselected layer adds it
  first. Drawing a marquee to select layers is not supported yet. A selected layer that is
  hidden (eye off) stays selected but is not dragged: only shown layers move.
- **Switching type.** Properties ▸ Text ▸ wrench ▸ **Text Properties** ▸ Text Layer Type
  (`graphics.setTextType`). To point text: the wrapped lines become real lines (also those the
  box hid). To paragraph text: the box is fitted to the text. Either way the text stays where it
  is and Position is untouched; only Anchor Point is renumbered. Vertical text is always point
  text.

Known differences from Premiere: the first line of paragraph text sits one font ascent below the
box's top (Premiere places it higher, about one cap height below); Premiere's smallest box and
the box it fits when switching to paragraph text were not measured exactly; Text Properties has
no Hindi Digits option.

## Rendering

`crates/render/src/graphic_clip.rs` rasterises each layer straight to the output transform
(sequence Motion × layer transform), so text stays sharp at any scale or rotation. Fill coverage
comes from the text engine; strokes come from a Euclidean distance transform of that coverage
(outer strokes sit under the fill, centre and inner strokes over it); the shadow is the union of
all parts, spread by Size, offset and blurred. Each layer's raster is cached while it stays the same.
The GPU plan receives one tight image per graphic clip and places it with a translation. The
Timecode and Clip Name effects also draw with the text engine.

## Commands

| Command | Menu / shortcut | Params |
|---|---|---|
| `graphics.newText` | Graphics ▸ New Layer ▸ Text (⌘T) | `text`, `position`, `box` (`[w, h]`: paragraph text in a box, `position` is its top-left corner), `clip` (add to this graphic), `vertical`, `size`, `font`, `fontStyle`, `seconds` (5), `track`, `time` |
| `graphics.newVerticalText` | New Layer ▸ Vertical Text | as `graphics.newText`; characters stack top to bottom, paragraphs are columns right to left |
| `graphics.newRectangle`, `graphics.newEllipse`, `graphics.newPolygon` | New Layer ▸ Rectangle (⌥⌘R), Ellipse (⌥⌘E), Polygon | `position` (the shape's centre), `size`, `clip`, `seconds` (5), `track`, `time`; polygon `sides` (6) |
| `graphics.newFromFile` | New Layer ▸ From file… | `path` — imports the image or video and places it above the clips at the playhead (a separate clip; graphics have no media layers yet) |
| `graphics.newShape` | (agents) | `shape` (rectangle/ellipse/polygon/path), `position` (the shape's centre), `size`, `points`, polygon `sides` (6), `clip` (add to this graphic), `seconds` (5), `track`, `time` |
| `graphics.setTextType` | Text Properties ▸ Text Layer Type | `clip`, `layer`, `type` (`point` / `paragraph`); the text stays where it is |
| `graphics.setText` | typing on the monitor | `clip`, `layer`, `text`, `merge` (coalesce one typing session into one undo step) |
| `graphics.set` | Properties panel | `clip` or `clips` (the same props on that layer of each listed graphic clip, as one undo step; an error on any of them changes none), `layer`, `props` {parameter id or camelCase alias: value; choices by index or name}, `time`, `merge` + `begin` (a drag is one undo step: send `merge: true` on every change and `begin: true` on the first change of each press) |
| `graphics.selectLayer` | layer list / monitor click (Shift-click adds or removes) | `clip`, `layers` |
| `graphics.moveLayers` | dragging selected layers on the Program monitor | `clip`, `layers` (default: the selected layers), `delta` `[dx, dy]` in graphic pixels — one undo step; pinned layers keep following their targets (moved together with its target, a pinned layer moves once, with it) |
| `graphics.deleteLayer`, `graphics.arrangeLayer` | layer list | `clip`, `layer`, `to` (front/back/forward/backward/index) |
| `graphics.align` | Align and Transform | `align` (left/hcenter/right/top/vcenter/bottom), `to` (frame/group/selection), `layers` |
| `graphics.alignFrame.<how>` | Align to Video Frame ▸ Left / Center Horizontally / Right / Top / Center Vertically / Bottom | each selected layer to the frame |
| `graphics.alignGroup.<how>` | Align to Video Frame as Group ▸ … | the selected layers' union to the frame (2+ layers; relative positions kept) |
| `graphics.alignSelection.<how>` | Align to Selection ▸ … | each selected layer to the selection's union (2+ layers) |
| `graphics.distribute` | Align and Transform | `axis` (horizontal/vertical), `space` (equal gaps), `layers` (3+) |
| `graphics.distributeVertically`, `…SpaceVertically`, `…Horizontally`, `…SpaceHorizontally` | Distribute ▸ … | the selected layers (3+): equal centre spacing or equal gaps |
| `graphics.bringToFront`, `graphics.bringForward`, `graphics.sendBackward`, `graphics.sendToBack` | Arrange ▸ … (⇧⌘], ⌘], ⌘[, ⇧⌘[) | `clip`, `layer` |
| `graphics.selectNextGraphic`, `graphics.selectPreviousGraphic` | Select ▸ Select Next / Previous Graphic | selects the next / previous graphic clip in timeline order (moves the playhead onto it) |
| `graphics.selectNextLayer`, `graphics.selectPreviousLayer` | Select ▸ Select Next / Previous Layer (⌥⌘], ⌥⌘[) | cycles the selected layer |
| `graphics.resetAllParameters` | Reset All Parameters | `layers` (default: the selected layers, else all) — appearance, text formatting and transform back to defaults; text, shape and geometry kept |
| `graphics.resetDuration` | Reset Duration | `seconds` (5), limited by the next clip on the track |
| `graphics.list` | (query) | `clip` — layers with names, kinds, text, `textType` (point / paragraph), `box`, `overflow` (the box hides text), position, anchor, scale and on-canvas quads |
| `fonts.list` | (query) | `system` (scan system font folders, default true) — families and styles |

Without `clip`, commands use the selected graphic clip, else the topmost graphic clip under the
playhead. Without `layer`, they use the selected layer, else the front one. New graphic clips are
placed at the playhead on the first video track above the clips there that is free for the
duration (a track is added if needed).

## Program monitor

| Tool | On the Program monitor |
|---|---|
| Type (T) | Click empty picture: new point-text layer with a caret. Drag on empty picture: new paragraph-text layer with that box. Click a text layer: caret there. The box of the text being typed into uses the bad tone. Type; ←/→ (⌥ word, ⌘ line), ↑/↓, Home/End, Shift to select, ⌘A, ⌘C/⌘X/⌘V, Return = new line, Backspace/Delete, Esc = stop editing. Drag inside the edited text to select. |
| Selection (V) | Click a layer to select it (box with handles and anchor point; only selected layers have a box, and a layer whose visibility is off has none and cannot be clicked); drag to move; drag the anchor point to move it alone; drag a handle to scale point text about its anchor, resize a paragraph-text box (see *Point text and paragraph text*), or change a shape's Size: the dragged side or corner follows the pointer while the opposite one and the anchor point stay, Scale is untouched, and Shift on a corner keeps the proportions (a path, which has no Size, stretches instead); double-click a text layer to edit it with all its text selected, so typing replaces it; while text is edited, Select All (Cmd/Ctrl+A or Edit ▸ Select All) selects all of that text instead of the timeline clips. |
| Rectangle / Ellipse | Drag to draw a shape layer. |
| Pen (P) | Click to place corner points; click the first point (or Return) to close the path; Esc cancels. |

Moving a layer snaps its edges or centre to the frame edges, the frame centre and the guides
(View ▸ Snap in Program Monitor, on by default; hold ⌘/Ctrl to move freely). See
[monitors.md](monitors.md) for rulers and guides.

Automation ids: `program.layer.<clip>.<layer>.<part>` for the layer's parts, and
`program.textEdit` while editing.

## Properties / Essential Graphics panels

With a graphic clip selected, the Properties panel (and Essential Graphics) shows: **Layers**
(front first; new text / rectangle / ellipse, bring forward / send backward, delete, visibility),
**Align and Transform** (six align buttons, two distribute buttons, position, anchor, scale,
rotation, opacity), **Text** (Source Text field, font family and style, size, paragraph alignment,
tracking, leading, baseline shift, box width and height, faux bold / faux italic / all caps /
small caps / underline / strikethrough, kerning and ligatures; the wrench in the section's header opens **Text
Properties**: Text Layer Type and Ligatures), **Shape**, **Appearance** (fill, two strokes, background,
shadow), **Blur** (layer blur) and **Reveal** (reveal progress and direction). Automation ids: `graphics.layers.<n>`, `graphics.prop.<parameter id>`,
`graphics.align.<how>`, `graphics.distribute.<axis>`, `graphics.sourceText`, `graphics.NewTextLayer`,
`graphics.NewRectangle`, `graphics.NewEllipse`, `graphics.deleteLayer`, `graphics.section.<name>`,
`graphics.textProperties` (the wrench) and form keys `graphics.textProperties.type`,
`.type.point`, `.type.paragraph`, `.ligatures`, `.ok`, `.cancel`.

## Per-character styles

Select characters with the Type tool and change font, style, size, colour, faux bold / italic,
underline, strikethrough, tracking, baseline shift or caps in the Properties panel: the change applies to the
selection only (`graphics.setCharStyle`). Styles are stored on the layer as runs of characters
(`EffectInstance::layer.runs`, character offsets, sorted and non-overlapping) and follow the text
when it is edited (typed characters take the style of the character before them). The text engine
lays the runs out together (`filmcraft_text::layout_rich`): a run can change the font and size,
lines grow to fit the largest run, and each run can have its own fill colour.

| Command | Params |
|---|---|
| `graphics.setCharStyle` | `clip`, `layer`, `start`, `end` (characters; default the whole text), `style` {`font`, `fontStyle`, `size`, `color`, `bold`, `italic`, `underline`, `strikethrough`, `tracking`, `baselineShift`, `caps`}, `clear` (remove styles from the range) |

## Responsive design

**Position (pins).** A layer's edges can be pinned to another layer of the same graphic or to the
video frame (`graphics.pin {layer, to: "frame" | layer index | name | "none", edges}`). Each
pinned edge keeps its distance to the *same* edge of the target, measured when the pin is made:
a box pinned on all four edges to a text layer grows with the text; a shape pinned on two opposite
edges is resized, a text layer only moves. Pins resolve in dependency order (cycles are ignored).
Moving a pinned layer keeps the pin at its new distance. Layers get a stable `uid` for this.

**Time (intro / outro).** `graphics.setResponsiveTime {introFrames, outroFrames}` protects the
first and last part of a graphic: when the clip is trimmed or extended, keyframes inside the intro
keep their timing from the clip start, those inside the outro from the clip end, and the middle is
stretched or squeezed (`graphic_design::remap_time`). Trimming the head keeps the intro playing
from the new start.

*What the remap covers.* Responsive Design – Time remaps the keyframes of the graphic's **layers**
(text, shapes, their appearance and transforms). The clip's **own effects and masks** (Opacity,
Motion, a Gaussian Blur you add to the graphic clip, ...) are not remapped: like on any clip they
use media time, so a keyframe stays at its media time when the graphic is trimmed or extended (a
head trim advances the clip's source-in, so a keyframe at media 4 s sits 3 s from the new start
after a 1 s head trim). To make an animation follow the intro / outro, keyframe the layer (or the
graphic's own layer opacity), not the clip effect.

**Rolls and crawls.** `graphics.setRoll {mode: off | roll | crawlLeft | crawlRight,
startOffScreen, endOffScreen, prerollFrames, easeInFrames, easeOutFrames, postrollFrames}` (the
Roll options of Responsive Design – Time) moves the whole graphic: up for a roll, sideways for a
crawl. *Start Off Screen* starts with the content just outside the frame (below it / right of it /
left of it), otherwise where it was laid out; *End Off Screen* lets it leave completely, otherwise
it stops when its last edge reaches the frame edge. The speed is constant between the preroll and
the postroll, with linear acceleration over Ease In and deceleration over Ease Out
(`graphic_design::roll_progress`). The offset is exact maths on the union of the layers' bounds
(with background padding), at the clip-relative time.

These settings are `TrackItem::graphic` (`GraphicMeta`, schema v12).

## Graphics templates (`.fcgt`)

FilmCraft's equivalent of motion graphics templates is its **own** format: a `.fcgt` file is
documented, versioned JSON (`filmcraft_project::gtemplate`):

| Field | Meaning |
|---|---|
| `format`, `version` | `"filmcraft.graphicsTemplate"`, `2` (newer versions are refused; version 1 files are read and upgraded) |
| `id`, `name`, `category`, `description`, `author`, `license`, `tags` | library information |
| `canvas`, `duration` | frame size it was designed for, default clip length (ticks) |
| `layers` | the graphic's layers, exactly as in a project file, each with a `uid` |
| `graphic` | roll / crawl and responsive time |
| `controls` | editable properties: `{id, name, kind: text\|color\|slider\|checkbox\|font\|position\|choice, layer: uid, param, min, max, group?, options?: [{value, label}], default?}`; `param: "enabled"` is the layer's visibility. Controls with the same `group` are shown under a collapsible heading in **Template Properties**; `default` is the value Reset restores |
| `presets` | named variants: `{id, name, values: {control id or name: value}}`; values use the same shapes as `graphics.template.set` |
| `resources.fonts` | optional embedded font files (base64) with their licence; registered on install |

The reader checks that control ids and preset ids are unique, choice options exist on the layer's
choice parameter, defaults and preset values fit their controls' type (and choice options), and
slider ranges are ordered. Exported controls without an explicit `default` take the layer's
current value; choice controls without explicit `options` take the layer parameter's options.
Built-in templates (*Lower Third – Slab*, *Callout – Tag*) use groups, a choice control, defaults
and colour presets (Midnight / Ocean / Forest, Live / Alert / Info).

Placing a template on a sequence of another size scales and centres its layers (pin distances
scale too). Scale and Scale Width, including their keyframes, use the same fit factor. Layers
with Uniform Scale off therefore keep their authored proportions: a 3840×2160 template placed
on a 1920×1080 sequence scales both axes by 0.5. Keyframe times and interpolation stay unchanged.
Imported layers that omit either scale parameter use its definition default before fitting;
explicit values and keyframes are retained and scaled.

**FilmCraft never reads or imports Adobe `.mogrt` files** (or any other application's template
packages): Install refuses `.mogrt` paths without opening them, and the reader rejects ZIP
archives. Built-in templates are original designs made for FilmCraft in code (no image, font or
template files): lower thirds (Slab, Rule, Reveal, Ticker crawl), titles (Centered, Boxed, Reveal),
end credits (Roll), callouts (Pointer, Tag, Pop) and counters (Count Up), with the bundled Inter
font. **Lower Third – Reveal**, **Title – Reveal** and **Callout – Pop** carry entrance keyframes
(slide/fade/scale and a drawing accent rule) baked into their layers; the animations finish within
one second. **Counter – Count Up** holds a caption and accent rule over a percentage whose Source
Text counts from 0% to 100% over two seconds with Hold keyframes (one per 1/30 s); the count is
baked, so change or replace its keys in Effect Controls to use another range. **Title – Neon** adds
a stroke and a colour-matched glow to the title and pulses Shadow Blur / Shadow Opacity through a
five-second halo (presets Magenta, Cyan, Amber); **Title – Blur Backdrop** puts a slowly drifting,
breathing blurred shape backdrop behind a title that focuses in from blur, with presets Midnight,
Ocean and Forest. Its backdrop is a blurred shape layer, not a blur of the media underneath the
graphic. **Title – Cascade** animates each glyph of its title into place with staggered rise and
scale, over a drawing accent rule and a delayed subtitle (presets Midnight, Ocean, Forest). All
animations stay editable in Effect Controls. Thumbnails are rendered by the engine at runtime.

| Command | Menu | Params |
|---|---|---|
| `graphics.template.list` | (query) | `query`, `category`, `source` (builtin / user) |
| `graphics.template.apply` | Browse tab: drag or double-click | `template` (id, name or `.fcgt` path), `preset` (id or name), `values` {control: value}, `time`, `track` |
| `graphics.template.export` | Graphics ▸ Export As Motion Graphics Template… | `clip`, `name`, `category`, `description`, `controls` [{`layer`, `param`, `name`, `kind`, `min`, `max`, `id`, `group`, `options`, `default`}], `presets` [{`id`, `name`, `values`}], `path` (default: the user folder), `embedFonts` |
| `file.exportGraphicsTemplate` | File ▸ Export ▸ Motion Graphics Template… | as above |
| `graphics.template.install` | Graphics ▸ Install Motion Graphics Template… | `path` (a `.fcgt`) |
| `graphics.template.remove` | Browse tab | `template` (user templates) |
| `graphics.template.set` / `graphics.template.controls` | Essential Graphics ▸ Edit | `clip`, `control`, `value` / `values` (choice controls take an option's value or label); `controls` returns each control with its value, plus `presets` and the active `preset` |
| `graphics.template.applyPreset` | Essential Graphics ▸ Edit (Preset list) | `clip`, `preset` (id or name): sets the preset's controls in one undo step and records it as the active preset |
| `graphics.template.savePreset` | Essential Graphics ▸ Edit (Save Preset) | `clip`, `name`, `preset` (id or name, optional: update that preset), `values` (optional: control values to save; default: the graphic's current control values): adds or updates the placed template's preset and records it as active in one undo step |
| `graphics.template.reset` | Essential Graphics ▸ Edit (Reset) | `clip`, `control` (id or name, optional): restores the control's `default` (all controls with a default when omitted) in one undo step and clears the active preset |
| `graphics.template.thumbnail` | (query) | `template`, `width`, `path` (PNG) |
| `graphics.styles.list` | (query) | saved project styles |
| `graphics.styles.save` | Graphic Styles section (Save Style) | `clip`, `layer`, `name`, `params` (optional subset of styleable properties; default: the layer's style properties) |
| `graphics.styles.apply` | Graphic Styles section (Style) | `clip`, `layer` or `layers` (selected layers, same kind), `style` (id or name): applies the style to every target layer in one undo step, clears palette links on colour properties it sets |
| `graphics.styles.remove` | Graphic Styles section (Remove) | `style` (id or name) |
| `graphics.palettes.list` / `graphics.palettes.remove` | Linked Palette section | list palettes / `palette` (id or name) |
| `graphics.palettes.save` | Linked Palette section (colour pickers) | `palette` (existing id or name), `name`, `colors`: `[{id?, name?, color: "#rrggbb"}]`; linked layers follow in the same undo step |
| `graphics.palettes.link` | Linked Palette section (per-property list) | `clip`, `layer` or `layers` (selected layers with that colour property), `param` (a colour property), `palette`, `slot`; omit `palette` to unlink; all layers change in one undo step |
| `graphics.palettes.fromLayer` | Linked Palette section (New Palette from Layer) | `clip`, `layer`, `name`: makes a palette from the layer's colour properties and links them |

User templates live in `<data dir>/Graphics Templates/`.

**Essential Graphics panel.** *Browse* lists the built-in and user templates as cards with
engine-rendered thumbnails, a search field and a category filter; click selects, double-click or
Apply places the template at the playhead, dragging a card onto a video track places it there
(using the template's defaults), Install… picks a `.fcgt`, Remove deletes a user template. When
the selected template has presets, a Preset list beside Apply chooses the preset placing it uses
(Default keeps the template's own values). *Edit* is the graphic editor; for a graphic
made from a template it starts with **Template Properties**: a Preset list (Custom when a control
was edited by hand), Preset name + Save Preset (records the current control values as a new
preset, or updates an existing preset with the same name, and makes it active), a Reset button
for the defaults, and one editor per control (a drop-down for `choice` controls), grouped under
collapsible headings when controls share a `group`. Applying a preset, saving a preset and Reset
are each one undo step; editing a control by hand clears the active preset.
With a layer selected, **Graphic Styles** lists the project's saved styles for its kind (a
`Select` applies one to all selected same-kind layers, Style name + Save Style saves the first
selected layer's style properties, Remove deletes the selected style) and **Linked Palette**
chooses or creates a project palette, edits its colours (linked layers follow) and links each
colour property of the selected layers to a palette slot (or None to unlink).
With no layer
selected it shows **Responsive Design – Time** (intro / outro, Roll with its options); with a layer
selected, **Responsive Design – Position** (Pin To and the pinned edges). With characters selected
by the Type tool, the Text section's controls style just those characters. Export As Motion
Graphics Template… opens a dialog (name, category, description and a checklist of properties to
expose with editable names and groups); it captures each property's default and derives choices
for choice parameters. Re-exporting a graphic made from a template keeps that template's groups,
choice options, defaults and presets unless the export gives its own (`group: ""`, `default: null`
or `presets: []` clears them); presets can be saved on a placed graphic in **Template Properties**
(`graphics.template.savePreset`, Preset name + Save Preset) or defined through the `.fcgt` file
and `graphics.template.export`. Replace Fonts in Projects…
lists the fonts in use (missing ones flagged) and replaces one.
**Separate dockable panels.** The template library, graphic styles and linked palettes are also
standalone panels: Window ▸ Templates, Window ▸ Graphic Styles and Window ▸ Palettes open
`Templates`, `Graphic Styles` and `Palettes` (`window.panel.GraphicTemplates`,
`window.panel.GraphicStyles`, `window.panel.GraphicPalettes`; `ui.panel.show` also accepts the
panel titles). Like every FilmCraft panel they tab, split, float, dock and restore with a
workspace. The Templates panel shows Browse; the Graphic Styles and Palettes panels edit the
project's styles and palettes even without a selected layer (Remove works; Save Style, link and
New Palette from Layer are disabled until a graphic layer is selected). In the built-in
All Panels workspace Templates, Graphic Styles and Palettes share their own tab group below
Essential Graphics, so all three stay visible beside it; in the other workspaces the Window
menu opens them as tabs beside the Program monitor, ready to be dragged or docked anywhere.
Automation ids: `essentialGraphics.tab.browse|edit`, `gfxTemplates.search`, `gfxTemplates.category`,
`gfxTemplates.item.<id>`, `gfxTemplates.apply|install|remove`, `gfxTemplates.browsePreset`,
`gfxTemplates.control.<control id>`, `gfxTemplates.preset|presetName|savePreset|reset|group.<group slug>`,
`graphics.styles.select|name|save|remove`, `graphics.palettes.select|name|create|remove|slot.<param>`,
`graphics.palettes.color.<slot id>` (sections in Properties / Essential Graphics ▸ Edit).
The standalone panels use their own ids so both can be visible at once:
`graphicTemplates.search|category|item.<id>|apply|install|remove|browsePreset`,
`graphicStyles.select|name|save|remove`, and
`graphicPalettes.select|name|create|remove|slot.<param>|color.<slot id>`.
Other ids: `exportTemplate.*`, `replaceFonts.*`. Set the browser search with
`ui.set {"gfxTemplates": {"browser": {"filter": "..."}}}`. Set dialog fields with
`ui.dialog.set` using `"top"` or the dialog ID from `ui.inspect`, with `field` and `value`
or a `fields` list of `{field, value}` entries.
Type-tool selection offsets in `gfxEdit` are character offsets.

## Captions, source graphics and fonts

| Command | Menu | Params |
|---|---|---|
| `graphics.upgradeCaption` | Graphics ▸ Upgrade Caption to Graphic | `captions` (default: the selection, else the one under the playhead): each caption becomes a graphic clip on a video track with the track style (font and font style, size, colour, background, outline, alignment, position); `<i>`/`<b>`/`<u>` become character styles; one undo step |
| `graphics.upgradeToSourceGraphic` | Graphics ▸ Upgrade to Source Graphic | `clip`: the graphic gets its own project item (shown in the Project panel); every clip of that item shares its layers — editing one updates the others in the same undo step (`project.source_graphics`) |
| `file.replaceFonts` | Graphics ▸ Replace Fonts in Projects… | `from` (family or {family, style}), `to`, `toStyle`: graphic layers, character styles, source graphics and caption tracks |
| `graphics.fonts.used` | (query) | fonts in use with counts and whether they are missing |

## Gradient fills

Appearance › Fill Type › Linear Gradient paints the shape or the text with a ramp from Gradient
Start to Gradient End. Stops are blended in linear light. The angle is degrees clockwise on
screen. At 0° the ramp runs left to right across the layer's bounds. **Gradient Position**
slides the whole ramp along that direction as a percentage of its span. Positive values move
the ramp toward Gradient End. The ramp turns with the layer.

`graphics.set` accepts `fill_kind` (`solid` or `linear gradient`), `gradient_start`,
`gradient_end`, `gradient_angle` and `gradient_offset`. A per-character fill colour still paints those characters
as a solid; the rest of the text keeps the ramp. A singular layer transform falls back to the
solid fill colour.

## Text animations

Text layers get built-in animation presets in **Properties ▸ Text Animation** (Essential Graphics
shows the same Properties sections beside the canvas). Applying a preset writes keyframes on the
layer's existing parameters in one undo step: **Fade In** / **Fade Out** animate opacity,
**Slide In** / **Slide Out** animate position from or to the chosen side (25% of the frame),
**Pop In** scales and fades with a soft overshoot, **Zoom In** grows from 60%, **Tracking In**
tightens letter spacing from +200, **Typewriter** reveals Source Text character by character with
Hold keyframes, **Word Reveal** reveals it one word at a time, **Light Sweep** switches the layer
to a linear gradient (from its current fill colour to a warm highlight, angle 15°) and sweeps its
Gradient Position +100 → −100 → +100 so a light pass crosses the layer and returns to its fill
colour, **Neon Pulse** turns on a lightened stroke and a glow shadow in the layer's fill colour and
pulses Shadow Blur (24 → 58 → 24) and Shadow Opacity (65 → 100 → 65), **Zoom Blur In** zooms in
from 118% while a 28 px blur clears, **Glitch** jumps position horizontally and flickers opacity
with Hold keyframes like a brief signal glitch, the per-glyph presets **Cascade**, **Wave**,
**Bounce** and **Spin** set Glyph Animation and animate Glyph Progress from 0% to 100% (Cascade
raises and scales each glyph into place in sequence, Wave sends a vertical sine wave through the
glyphs and returns to rest, Bounce drops each glyph from below with a bounce, Spin rotates each
glyph around its centre from −180° to 0°), **Mask Reveal** wipes the layer in from the chosen
side by animating its Reveal parameter from 0% to 100% (with Reveal Direction set to the side it
comes from), **Shake** jitters position, **Bounce In** drops and bounces into place, **Pulse**
scales once and returns, and **Spin In** rotates −180° while fading in. The generated keyframes
appear in Effect Controls like any other animation and can be edited or removed; **Clear
Animation** removes every keyframe on the selected layer while keeping its value at the playhead.
Fade, Slide, Pop, Zoom, Light Sweep, Neon Pulse, Zoom Blur, Glitch, Mask Reveal, Shake, Bounce,
Pulse and Spin work on any graphic layer; Typewriter, Word Reveal, Tracking In and the per-glyph
presets require a text layer with text. Mask Reveal's Reveal Direction and layer Blur work in
layer space, so they turn and scale with the layer; the mask cuts the whole layer (fill, strokes,
background and shadow).

Per-glyph animation is rendered in the text layer's own geometry: every glyph gets a local
transform around its outline centre or baseline, applied to the fill, strokes, gradient fill,
background and shadow through the same coverage mask. Whitespace glyphs do not take a stagger
slot; `glyph_stagger` spreads the start times across the glyphs (with 40% and ten glyphs, the last
starts at 40% of the progress and every glyph animates over the remaining 60%). At
`glyph_progress` 100% all transforms are identity, so the text renders exactly as its static
layout. Underlines and strikethroughs stay static, and per-glyph opacity or colour animation
beyond Source Text/character styles is not implemented yet; use **Typewriter** / **Word Reveal**
for opacity-free content reveals or **Mask Reveal** for a wipe over the whole layer.

Every preset has a default duration (0.5–1.5 s); the UI and commands accept **Duration** (seconds),
**Delay** (seconds from the clip start for start-placed presets, or before the clip end for
end-placed presets), **Direction** for Slide and Mask Reveal presets (`left`, `right`, `top`,
`bottom`) and **Easing** (`linear`, `easeIn` = slow start, `easeOut` = slow end, `easeInOut` =
both; the default). Keyframes are placed relative to the clip's media start and clamped to its length; a
delay that leaves no room is refused. Typewriter uses at most one keyframe per frame, revealing
characters in chunks when the text is longer than the animation has frames.

| Command | Params |
|---|---|
| `graphics.animation.list` | (query) returns `[{id, name, description, placement, durationSeconds, delaySeconds, needsDirection, textOnly, defaultDirection, defaultEasing, custom, basedOn, keyframed, parameters, tracks}]`; `tracks` holds the saved keyframe tracks (empty for based presets) so a preset can be loaded, edited and saved back |
| `graphics.animation.apply` | `clip`, `layer` or `effect` (an effect index or id on the clip, e.g. `opacity`), `preset` (built-in or custom id or name), `duration`, `delay`, `direction`, `easing`: writes the preset's keyframes in one undo step and returns `{clip, layer, effect, preset, name, custom, basedOn, keyframed, placement, start, end, durationSeconds, startSeconds, direction, easing, properties, animatedProperties}`. Built-in/based presets still need a graphic text or shape layer; a clip video effect accepts keyframe presets whose tracks are all `mask.<n>.path` and animates the masks of that effect |
| `graphics.animation.clear` | `clip`, `layer` or `effect`: clears every animated parameter and mask of a graphic layer, or the masks of a clip effect (its own effect parameters keep their keys), keeping values at the playhead, in one undo step; returns `{clip, layer, effect, cleared}` |
| `graphics.animation.savePreset` | either `name`, `preset` (built-in id or name), `duration`, `delay`, `direction`, `easing`, or `name`, `tracks` (see below), `duration`, `delay`, `placement` (`start`/`end`), `easing`: saves a named custom preset in the data directory's `text-animation-presets.json` and returns `{preset, saved}`; saving an existing name (case-insensitive) replaces that preset and keeps its id |
| `graphics.animation.deletePreset` | `name`, `preset` or `id`: removes a custom preset and returns `{name, deleted}` |

Custom animation presets come in two forms. A **based** preset bundles a built-in animation with
its own duration, delay, direction and easing; **Apply Animation** writes its keyframes exactly
like the built-in it is based on and parameters can override duration, delay, direction or easing
for one apply. A **keyframe** preset carries free tracks: `tracks` is a list of up to 16 tracks
`{parameter, easing?, keys: [{time, value, easing?}]}` with 2–64 keys per track. `time` is in seconds from
the start of the preset (within its duration); `value` is a number for scalar/angle parameters, `[x, y]`
for points (`position`, `anchor`, shape `size`), `[[x, y], …]` for a curve (3–64 points: shape `points`), `{closed, vertices: [{p: [x, y], in?: [x, y], out?: [x, y]}, …]}` for a mask
path (2–128 vertices when open, 3–128 when closed, in clip pixels; `in`/`out` are optional Bézier tangents),
`[r, g, b, a]` in 0–1 for colours, a string for
Source Text (`text`) or a choice option name (`glyph_anim`, `fill_kind`, `align`, shape `shape`, …,
matched case-insensitively and stored in canonical form) or `true`/`false` for boolean parameters
(`underline`, `stroke`, `shadow`, `logical`…), matching the target layer parameter's type and
allowed range; Source Text strings are limited to 10,000 characters. Parameter ids are the
animatable text or shape layer parameters (`text`, `opacity`, `scale`, `rotation`, `position`,
`anchor`, `blur`, `reveal`, `shadow_*`, `gradient_*`, `tracking`, `glyph_anim`, `glyph_progress`,
`underline`, `fill_kind`, `size`, `points`, …; text `size` is the font size, shape `size` is a point, shape
`points` are the Path vertices; `mask.<n>.path` addresses mask `n` (0-based) of the target layer
effect or, with `effect`, of a clip video effect such as Opacity; it is refused with the mask named
when that effect has no such mask). Curve values interpolate point by point when both keys have the same
number of points (morphing shape Path Points); keys with different point counts hold the earlier curve.
Each track has an optional `easing` (`linear`, `easeIn`, `easeOut`,
`easeInOut`) applied to its keys; a preset-level `easing` is the fallback, and an explicit
`easing` on `apply` overrides every track's curve (including per-key curves) for that
application. A keyframe can carry its own `easing` (`linear`, `easeIn`, `easeOut`, `easeInOut` or
`hold`) for the segment leaving it; the last keyframe's curve has no effect. When a track has at
least one key curve, every segment uses its key's curve or falls back to the track curve, so
different keys can ease differently or hold; without key curves the track's whole-track curve
keeps its original behaviour (first key eases the start, last key eases the end). Boolean and
choice tracks are hold-only: every key keeps its value until the next key, their curves are ignored
and dropped, and an `easing` on `apply` does not change them. Source Text tracks hold by default
(older presets with no track or key curve keep holding); when the track or a key carries an
explicit curve, or `apply` passes an `easing`, the parameter stores optional
`textInterpolation: "characters"` and each non-Hold segment changes the text character by
character: appended/removed characters from the common prefix, or the differing suffix replaced
left to right, with the segment's easing. Hold keys still hold, and `clear` resets the parameter
to Hold. Applying a keyframe
preset with another `duration` scales the key times proportionally, and a clip shorter than the
animation compresses them to fit; a `delay` shifts the whole animation, and `placement` puts it at
the clip start or end. A keyframe preset never modifies layer style flags (fill, gradient, stroke,
shadow, glyph mode) beyond the parameters its tracks name; a track whose parameter is missing
or has a different type on the target layer is refused with the parameter named. `parameters`
and `textOnly` in `list` tell which tracks a keyframe preset writes and whether any of them is
unavailable on shape layers.

Both forms appear after the built-in presets in **Properties ▸ Text Animation** on text layers (and as
**Layer Animation** on shape layers, where text-only built-in presets are hidden); selecting one
loads its values, **Save Preset** stores a based preset under a name (main **Save Preset** is
disabled for a keyframe preset), **Load into Builder** loads a keyframe preset's tracks, timing,
placement, delay and name into the builder so editing and saving updates that same preset (same
id), and **Delete Preset** removes the selected custom preset. The **Keyframe Builder** section
under Text Animation builds keyframe presets: choose a parameter, its track curve and placement
(`start`/`end`), set the preset duration (`0` = end of the last keyframe), add/edit/remove keys
(time, value and optional curve fields for the parameter's type; Source Text uses a text field
and shows curve fields where a non-Hold curve interpolates characters, boolean parameters an
On/Off select and choice parameters an option select, both hold-only with no curve field; curve
parameters such as shape **Path Points** show one X/Y pair per control point
with **Remove** (disabled below 3 points) and **Add Point** (up to 64 points) buttons; mask path
parameters (`mask.<n>.path`, labelled **Mask n Path**) show a **Closed** checkbox, one X/Y pair
per vertex with **Remove** and **Add Vertex** buttons, and an **In** / **Out** row of X/Y fields
for each vertex's optional Bézier tangents (zero tangents are stored as corners; tangent values
interpolate vertex by vertex when keys have matching vertex counts)), add the track, repeat for
further tracks (each stored track has **Edit Track** and **Remove** buttons), type a preset name
above and click **Save Keyframe Preset**. In the Properties inspector of a video clip, the
**Mask Animation** section (`graphics.section.MaskAnimation`) chooses a maskable effect
(**Effect**, `graphics.animation.builder.effect`), lists the custom keyframe presets made only of
mask path tracks (**Preset**, `properties.maskAnimation.preset`), edits duration/delay/easing
(`properties.maskAnimation.duration|delay|easing`), applies or clears
(`properties.maskAnimation.apply|clear`), or loads the selected preset into the same keyframe
builder (which then offers only that effect's `Mask n Path` parameters; when the effect has no
mask yet it shows a hint instead). Applying a mask preset to a clip effect animates its masks and
leaves the effect's own parameters untouched; graphic layers keep their Text/Layer Animation
section for built-in and layer-parameter presets. Preset names are 1–100 characters, at most
100 presets are stored, persisted in `text-animation-presets.json` (format
`filmcraft.text-animation-presets` version 1, optional `base` or `tracks`/`placement` fields);
the custom preset's id is `custom-<slug>` (with `-2`, `-3`… on collision); an unreadable or
corrupt preset file is ignored and reported rather than blocking startup.

Automation ids: `graphics.section.TextAnimation`, `graphics.animation.preset|duration|delay|direction|easing|apply|clear|presetName|savePreset|deletePreset`;
keyframe builder: `graphics.section.TextAnimationBuilder`,
`graphics.animation.builder.parameter|easing|placement|duration|addKey|addTrack|editTrack.<i>|removeTrack.<i>|keyTime.<i>|keyValue.<i>[.x|.y|.r|.g|.b|.a]|keyCurve.<i>|removeKey.<i>|loadPreset|savePreset` and
`graphics.animation.builder.effect`; clip mask animation: `graphics.section.MaskAnimation`,
`properties.maskAnimation.preset|duration|delay|easing|apply|clear`;
curve keys add `graphics.animation.builder.keyValue.<i>.point.<j>.x|.y`, `.point.<j>.remove` and
`.addPoint`; mask path keys add `.closed`, `.vertex.<j>.x|.y|.remove`, `.vertex.<j>.in.x|.y`
and `.vertex.<j>.out.x|.y` (Bézier tangents) and `.addVertex`.
`keyValue.<i>` is a text field for Source Text, an On/Off select for boolean parameters and an
option select for choice parameters. The custom UI state is
`gfx_templates.animation_preset|animation_duration|animation_delay|animation_direction|animation_easing|animation_preset_name|animation_builder_parameter|animation_builder_easing|animation_builder_placement|animation_builder_duration|animation_builder_keys|animation_builder_tracks|animation_builder_effect|animation_mask_preset`.

## Graphic styles and linked palettes

A project can store reusable **graphic styles** (`graphic_styles`: `{id, name, kind, params}`,
where `kind` is `text` or `shape` and `params` maps a layer property to a value in the
`graphics.set` shape) and **colour palettes** (`palettes`: `{id, name, colors: [{id, name, color}]}`).
A style captures appearance, typography, corner styling and opacity/scale/rotation (not text,
name, position or pinning) and applies to a layer of the same kind; applying it to one or several
selected layers is one undo step and clears palette links on the colour properties it sets. A
layer colour parameter can link to a palette slot (stored in the layer's `paletteLinks` map),
and several selected layers can be linked in one undo step; editing the palette (`graphics.palettes.save`)
or creating one from a layer (`graphics.palettes.fromLayer`) updates every linked layer across all
sequences and source graphics in the same undo step. Removing a palette or unlinking a property
leaves the layer's current colours. Both project fields are optional; older builds ignore them.

## Not yet

Mask-with-text, per-layer blend modes, Bézier curves in the pen tool (paths are polygons) and
media layers inside graphics. Presets can be saved and updated on a placed graphic in Template
Properties, but there is no preset-delete control or template-wide preset editor for all future
placements yet (edit the `.fcgt` file or re-export to change the template itself). Text animation
presets apply keyframes on the layer parameters (per-glyph presets animate Glyph Progress); there
is no separate animation track, the keyframe builder animates existing layer parameters and
mask paths (shape Path Points, graphic-layer masks and, in a video clip's Properties, masks of
clip video effects such as Opacity; clip effects accept mask path tracks only, and Source Text
character interpolation switches
strings character by character rather than morphing glyph outlines), and per-glyph opacity or
colour animation beyond Source Text and character styles is not implemented yet.
