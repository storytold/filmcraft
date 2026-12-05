# FilmCraft Interactive Onboarding: Design

Status: design. Hand this file to Claude Code in a clone of `github.com/storytold/filmcraft`,
then plan from it (superpowers:writing-plans) and build.

## 1. Intent and the why

FilmCraft's features, panels and shortcuts copy Adobe Premiere Pro's. A user who has never used
Premiere can't tell what features exist, where they are or how to use them. Today the app teaches
nothing. It has a **Learning** workspace (`dock.rs` `WORKSPACES`, Alt+Shift+7) whose layout is identical to
Editing; Premiere's version of that workspace holds a Learn panel of tutorials, and FilmCraft never built one.

We build that missing piece: an **interactive, in-app onboarding**. The real buttons are spotlighted,
short cards explain what each one does and why you'd use it, and the tour moves on by itself when the
user actually does the step.

The user makes typical YouTube videos: background music (BGM), sound effects, animated captions,
image overlays. The first session teaches that workflow. The second covers everything.

## 2. Goals

- A **Learn panel**, shown in the Learning workspace and openable from **Help ▸ Learn FilmCraft…**,
  listing two sessions with per-lesson progress:
  - **"Le Basic"**: the YouTube workflow. Import files; place clips; add BGM and sound effects;
    cut (Razor, ripple delete, trim); captions; speed up (Speed/Duration); pitch up/down; essential
    keyboard shortcuts; and as the final, most advanced lesson, **keyframes and interpolation**
    (adding keyframes in Effect Controls, linear vs. Bezier/ease in/ease out).
  - **"Le Everything"**: every feature, panel by panel and workspace by workspace, including
    obscure but useful tools (e.g. multicam, Lined Script, scopes, Lumetri, Essential Sound,
    masks, motion path, slip/slide/roll, markers, interchange export, text-to-speech, transcripts).
- Every lesson runs on a **demo project that is separate from the user's projects**: starting a
  session creates a fresh copy in its own folder; the user's projects are never opened or modified.
  "Reset demo project" restores it.
- **Spotlight on the real widget**, following it as panels move, resize or float.
- **Steps complete themselves** when the user performs the action (by watching executed commands /
  UI state), with a manual "Next" as a fallback for read-only "look here" steps.
- Skip step, go back, quit, and **resume later** where the user left off.
- Lesson text is translatable through the app's existing i18n catalogs.

## 3. Non-goals

- Not a video course or help manual outside the app; no web content.
- No changes to how existing features work. The tour only observes and highlights. Exceptions: the two
  new features in 7.9, which add capability without altering existing behaviour.
- No AI chat or agent features in the tours.
- Translations of lesson text beyond English are not required for v1 (the plumbing must exist).
- The ArtCraft (image/AI) app is out of scope; it may reuse this later.

## 4. Anti-goals (failure even if it technically works)

- The tour clicks or performs actions **for** the user. They must do it themselves to learn where it is.
- Anything touches, opens or alters the user's real projects, preferences or workspaces
  (exiting a tour must restore the workspace the user was in).
- A lesson breaks hard when FilmCraft's UI changes (a renamed/missing widget must degrade to a
  "can't find this control — skip" step, never a crash or stuck tour).
- The overlay blocks the user from working (it must let clicks through to the spotlighted widget
  and stay dismissable).
- Wall-of-text cards. One idea per step, about 1–3 short sentences.

## 5. Constraints (from the codebase)

- Pure Rust; UI is egui in `crates/ui-egui`. Follow `AGENTS.md`/`CLAUDE.md`: layer rules
  (`docs/architecture.md` §1, `cargo xtask layers`), `cargo fmt`, clippy `-D warnings`, tests,
  `cargo xtask wasm` (the UI crate also builds for the web).
- **Widget targeting**: `crates/ui-egui/src/automation.rs` `Registry`. Every interactive element
  registers a stable id and screen rect each frame (`add`, `add_response`), including floating
  windows (`window`) and the previous frame's list (`previous`). Example ids: `timeline.razor`,
  `timeline.trim`, `project.select`. The tour reads this registry and never invents coordinates.
- **Action detection**: every action is a command run through `engine.execute(id, params)`
  (`crates/engine/src/lib.rs`) or a UI command/menu id (`uic!` entries, e.g. in
  `panels/keyboard.rs`, `menus.rs`). `ui.inspect` exposes UI state (tool, workspace, dock,
  playback…). Completion conditions are built on these, not on pixel/mouse heuristics.
- **i18n**: TSV catalogs in `crates/ui-egui/src/i18n/*.tsv` (`context <TAB> source <TAB> translation`).
- **Assets**: every bundled asset needs a sidecar `.attribution` and an `ATTRIBUTION.md` row
  (`cargo xtask assets`). Keep the installer from growing noticeably.
- Workspaces and prefs live in the data directory (`workspaces.json`, `preferences.json`).

## 6. Approaches considered

| | Approach | Trade-off |
|---|---|---|
| **A (chosen)** | A generic **tour engine** in the app (overlay, cards, Learn panel, progress) plus **lessons as data files** listing steps: target widget id, text, completion condition. | More upfront work on the engine; after that, lessons are cheap to add and fix, and they degrade gracefully when the UI changes. Fits "Le Everything"'s ~70 panels. |
| B | Each lesson hand-coded in Rust. | Faster to the first lesson; "Le Everything" balloons, and every wording fix needs a rebuild. |
| C | External script driving the app over the control protocol (`docs/control-protocol.md`). | No UI changes, but it can't draw in-app spotlights, and it would click *for* the user, which is an anti-goal. |

The user picked **A**.

## 7. Decided design

### 7.1 Lesson file format
Lessons are text files (format: builder's call, see §8; TOML or RON suggested) bundled into the binary
(`include_str!`, so they also work on wasm). Shape:

```toml
id = "basic.cutting"
session = "basic"          # basic | everything
title = "Cutting clips"
workspace = "Learning"     # workspace to switch to at lesson start
demo_state = "basic/02"    # which demo-project checkpoint to load (see 7.4)

[[step]]
target = "timeline.razor"              # automation registry id (optional: no target = centered card)
text = "This is the Razor tool. Press C or click it."
done = { tool = "razor" }              # completion: UI state

[[step]]
target = "timeline.clip.V1.0"
text = "Click the clip where the playhead is to cut it in two."
done = { command = "sequence.razor" }  # completion: a command ran (id illustrative)

[[step]]
text = "Nice. Shift+Delete removes a piece and closes the gap (ripple delete)."
done = "next"                          # manual Next button
```

Completion kinds (minimum): command executed (with optional param match), UI-state predicate
(tool / workspace / panel visible / selection non-empty / playhead in range), and manual `next`.
Optional per-step `hint` (shown after ~20 s idle) and `shortcut` (rendered as a key cap).

### 7.2 Tour engine
- Lives in `crates/ui-egui` (or a small new crate if layering requires, which is the builder's call).
- Each frame: look up `target` in the automation registry (current, then previous frame); draw a dimmed
  overlay with a cut-out around the rect, plus a card anchored next to it (auto-flips to stay on
  screen). Clicks inside the cut-out pass through; the rest of the screen stays usable (dimming is
  visual only; tour controls never block input).
- If the target isn't registered (panel closed): first try to reveal it (open/focus the panel,
  switch workspace), then show "Can't find this control — Skip step". Never stall.
- Card controls: Back, Skip, Exit tour, step counter ("3 / 9").
- Subscribes to executed commands and UI state to evaluate `done`.
- Works on targets inside floating native windows (`Element.window`).

### 7.3 Learn panel and entry points
- New `PanelKind` "Learn", placed in the Learning workspace layout (replacing its current
  Editing-copy layout only by adding this panel; keep the rest Premiere-like).
- **Help ▸ Learn FilmCraft…** opens it (switching to the Learning workspace).
- Lists both sessions → their lessons, with check marks, "Continue", "Restart lesson",
  "Reset demo project".
- On first launch: one non-modal notice offering "Take the basics tour", dismissible forever.
- Exiting a tour restores the user's previous workspace and project.

### 7.4 Demo project
- Starting any session opens a **copy** of the demo project in its own folder under the app's data
  directory (e.g. `<data dir>/learn/demo/`), never in the user's project locations.
- Each lesson declares a **checkpoint** (`demo_state`) so it can start from a known state even if the
  user skipped earlier lessons (e.g. the keyframes lesson starts with clips already on the timeline).
- The demo media must include a short video clip with speech (for captions), a BGM track, two or three
  sound effects and a PNG image for overlays. **Source: builder's call** within the asset rules: either
  code-generated at first use with FilmCraft's own encoders and TTS (`crates/tts`, no installer size or
  licensing cost), or small public-domain/CC0 files with attribution sidecars. Generated media is preferred.

### 7.5 "Le Basic" lesson list (order is decided; exact steps are the builder's)
1. Tour of the screen: Project, Source, Program, Timeline, Tools, Properties, Effect Controls.
2. Import files (File ▸ Import / drag in), bins.
3. Put clips on the timeline; play, scrub, zoom.
4. Cutting: Razor, select, ripple delete, trimming edges.
5. BGM: add a music track, set volume, fade in/out.
6. Sound effects: place on a separate audio track, line up with the action.
7. Image overlay: place a PNG on V2, scale/position.
8. Captions: create captions (auto from speech if available, else manual), style, animate.
8b. **Text styles and variable fonts** (new, see 7.9): save the caption look as a named text style,
    apply it to a title and another caption track, edit the style once to update both, and use
    the weight/width sliders of a variable font.
9. Speed up / slow down: Speed/Duration.
10. Pitch up / down with the existing **Pitch Shifter** audio effect (see 7.7), and how it differs from
    changing speed (Speed/Duration's maintain-pitch option).
11. Essential keyboard shortcuts (and where the Keyboard Shortcuts editor is).
12. Export a video for YouTube.
13. **Keyframes and interpolation** (final): toggle animation, add keyframes for Position/Scale/Opacity,
    move between keyframes, linear vs. Bezier/ease in/ease out, and seeing the difference in playback.

### 7.6 "Le Everything"
- Organised by workspace (Editing, Assembly, Color, Effects, Audio, Captions and Graphics,
  Lined Script, Vertical, Review) and then by panel, plus a section of "hidden gems".
- Built from an **inventory**: the builder generates the full list of panels (`PanelKind`), menu
  commands (`uic!` / `engine.commands`) and tools, and every one must appear in at least one lesson or
  be explicitly listed as excluded with a reason. Add a test that fails when a new panel/command is
  added without coverage or exclusion.
- Includes a deeper text lesson: managing the style library (rename, duplicate, delete, unlink one use
  from its style, import/export styles), every axis of a variable font (incl. custom axes), and how
  styles interact with graphics templates (`.fcgt`).
- Lessons may be shorter "look here, this does X, try it" steps.
- Ship "Le Basic" first; "Le Everything" can follow in later PRs, lesson by lesson.

### 7.7 Pitch Shifter (already exists, no build needed)
Correction from an earlier review: FilmCraft already has a user-facing **Pitch Shifter** audio effect
(Effects ▸ Audio Effects ▸ Time and Pitch; id `pitch_shifter`, params Semi-tones ±12 and Cents ±100;
`crates/project/src/effect/audio.rs`, rendered via `crates/render/src/audio_fx.rs`). The lesson teaches it as-is.

### 7.9 Prerequisite features: saved text styles and variable-font sliders
Neither exists today. The current state: caption tracks have one *track style* with Copy/Paste Track Style
(`panels/text.rs`); titles use per-character styles (`panels/graphics/properties.rs`, `CharStyle`);
fonts are picked by family + named style only; `crates/text` reads no variable-font axes;
graphics templates (`.fcgt`, `panels/graphics_templates.rs`) save whole graphics, not text styles.

**a) Saved text styles** (like Premiere's Master Styles / track styles):
- Name and save a text style from a selected title text or caption track (font, style, size,
  fill, stroke, shadow, background, alignment, tracking/leading and the variable-axis values).
- Styles are stored in the project, so they travel with it, and appear in a style picker in Essential
  Graphics/Properties and in the captions Text panel.
- Applying a style links the text to it; editing the style updates every linked use. A local edit
  shows the style as modified, with "Reset to style" and "Redefine style from this".
- Applied through engine commands (undoable, drivable by agents), like the rest of the app.

**b) Variable-font sliders:**
- `crates/text` reads a variable font's axes and named instances (`fvar`, plus `avar` if present) and
  renders arbitrary axis values; export renders the same.
- In the font controls of titles and captions, a variable font shows one slider per axis (Weight,
  Width, Slant, Optical size and custom axes, with their real ranges), and the named-style
  dropdown snaps the sliders to the named instances.
- Axis values are keyframeable on titles (so weight can animate, which suits animated captions).
- A bundled variable font is needed for the lessons. It can be OFL-licensed, with an attribution sidecar.

Ship order: text styles → variable fonts → tour engine + "Le Basic" (the engine can be
built in parallel, but the lessons that teach these features land after them).

### 7.8 Starting and leaving a tour
- If a project is open with unsaved changes when a tour starts, show the app's normal
  "Save changes?" prompt with **Save / Don't Save / Cancel**. Cancel aborts the tour start. Never auto-save.
- Exiting the tour closes the demo project and reopens the project the user had open, in the
  workspace they were using.
- **Workspaces:** the Learn panel is added to the Learning layout **only for the tour session**. The
  user's saved layouts in `workspaces.json` are never rewritten, and any layout changes made during a
  tour are not saved. *(Designer's call.)*
- **Progress and the first-launch "don't show again" flag** are stored in their own file,
  `<data dir>/learn/progress.json` (browser storage on the web build), not in `preferences.json`.
  *(Designer's call.)*
- **Testing:** the automated lesson run (§9) may execute commands directly as a test-only driver.
  The tour engine only observes and never performs actions. *(Designer's call.)*

## 8. Left to the builder
- Lesson file syntax (TOML/RON/other) and exact schema field names.
- Crate placement for the engine, within layer rules.
- Exact step wording and step count per lesson (keep cards short).
- Visual styling of the spotlight/cards (use the existing `theme.rs` tokens).
- How checkpoints are stored (saved project files vs. scripted setup via commands).
- Demo media source (§7.4).
- Real command ids (the ids in examples above are illustrative; verify them in the code).

## 9. Testing
- Unit tests: lesson files parse; every `target` id and `command` id referenced by a lesson exists
  in the registry/command list (catches UI drift in CI).
- An automated run of each "Le Basic" lesson through the control protocol (perform each step's action,
  assert the tour advances) using the existing test harness.
- Coverage test for "Le Everything" (§7.6).
- Manual check: resize/float panels mid-tour; close a target panel; exit mid-lesson and confirm the
  user's workspace and projects are untouched.
