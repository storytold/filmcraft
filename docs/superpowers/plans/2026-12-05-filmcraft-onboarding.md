# FilmCraft Interactive Onboarding Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add saved text styles, variable-font sliders, an in-app tour engine with a Learn panel, and the "Le Basic" and "Le Everything" onboarding sessions to FilmCraft.

**Architecture:** Two text features go into the project model (`crates/project`), engine commands (`crates/engine`), the text renderer (`crates/text`) and the UI (`crates/ui-egui`). The tour is a generic engine in `crates/ui-egui/src/learn/`. It reads lesson files (TOML, bundled with `include_str!`), spotlights widgets through the existing automation `Registry`, and completes steps by watching executed engine commands and UI state. The lessons run in a demo project built in code, extending `crates/engine/src/demo.rs`.

**Tech Stack:** Rust (workspace edition), egui, skrifa (font axes), serde + toml, existing FilmCraft crates.

**Spec:** `2026-12-05-filmcraft-onboarding-design.md`, which travels with this plan. Put both in `docs/superpowers/specs/` and `docs/superpowers/plans/` in the repo.

**Repo:** `https://github.com/storytold/filmcraft`. This is the FilmCraft repo, not `storytold/artcraft`. Read `AGENTS.md` / `CLAUDE.md` first.

## Global Constraints

- Every crate you change passes: `cargo fmt --check`; `cargo clippy -p <crate> --all-targets -- -D warnings`; `cargo nextest run -p <crate>`. Run `cargo xtask layers` after dependency changes, `cargo xtask assets` after asset changes, and `cargo xtask wasm` for changes to L0–L4 crates or `filmcraft-ui-egui`.
- Layering: nothing below L5 depends on egui/eframe/winit/rfd/cpal (`docs/architecture.md` §1).
- Every bundled asset gets an `X.attribution` sidecar and a row in `ATTRIBUTION.md`.
- Every user action is an engine command (undoable, journaled, listed by `engine.commands`). New features add commands; they never mutate `Project` directly from UI code.
- New user-facing strings go through `tl!` and are added to the i18n catalogs as untranslated source rows (no translations are required).
- The tour **never performs actions for the user**. It only observes and highlights.
- The tour **never modifies** the user's projects, `preferences.json` or `workspaces.json`. Progress goes in `<data dir>/learn/progress.json` (browser storage on wasm).
- Project schema changes bump the schema version and add serde defaults so older files still load.
- Lesson cards: one idea per step, 1–3 short sentences.

## Review Focus

1. **A target panel is closed or floating when a step needs it.** The tour should reveal it (open the panel or switch workspace) or offer "Skip step". It must never get stuck. Tested in Task 6.
2. **Unsaved user project when a tour starts.** The Save / Don't Save / Cancel prompt appears, and Cancel aborts the tour with no state changed. Tested in Task 8.
3. **A deleted text style that is still in use.** Linked texts keep their resolved look and become unlinked, and undo restores the link. Tested in Task 1.
4. **A non-variable font, or an axis value outside the font's range.** No sliders are shown, and values are clamped to the font's range (no panic, no NaN). Tested in Task 3.
5. **The user does the step a different way** (shortcut, menu or button). Completion checks the command id, not how it was triggered. Tested in Task 6.

---

## Part A — Saved text styles (spec §7.9a)

### Task 1: Text style model and engine commands

**Files:**
- Create: `crates/project/src/text_style.rs` (+ `mod`/re-export in `crates/project/src/lib.rs`)
- Modify: `crates/project/src/lib.rs` (`Project` gets `text_styles`; bump schema version)
- Modify: `crates/project/src/graphic_design.rs` (graphic text layer gets `style: Option<TextStyleId>`), `crates/project/src/caption.rs` (`CaptionStyle` gets `style: Option<TextStyleId>`)
- Create: `crates/engine/src/text_styles.rs`, registered in `crates/engine/src/commands.rs`
- Test: `crates/engine/src/text_styles_tests.rs`

**Interfaces:**
- Produces:
  - `pub struct TextStyleId(pub u64)`, which is serde-transparent.
  - `pub struct TextStyle { id: TextStyleId, name: String, look: CharStyle, align: Option<u32>, tracking: Option<f32>, leading: Option<f32>, axes: BTreeMap<String, f32> }`. `axes` is filled by Task 3 and empty until then.
  - `Project::text_styles: Vec<TextStyle>` (`#[serde(default, skip_serializing_if = "Vec::is_empty")]`).
  - Commands (id → params → result):
    - `textStyle.create` `{name, from: {clip}|{captionTrack}}` → `{id}`
    - `textStyle.apply` `{id, clip?|captionTrack?}`
    - `textStyle.update` `{id, look…}`: updates every linked use.
    - `textStyle.redefine` `{id, from}`
    - `textStyle.reset` `{clip?|captionTrack?}`: drops local overrides.
    - `textStyle.unlink` `{clip?|captionTrack?}`
    - `textStyle.rename` `{id, name}`
    - `textStyle.duplicate` `{id}` → `{id}`
    - `textStyle.delete` `{id}`
    - `textStyle.export` `{ids, path}`
    - `textStyle.import` `{path}`. The file format is JSON `{"version":1,"styles":[TextStyle…]}`.
  - `pub fn resolved_look(project: &Project, own: &CharStyle, style: Option<TextStyleId>) -> CharStyle`: the style's look with the text's own overrides on top.
  - `pub fn is_modified(project: &Project, own: &CharStyle, style: Option<TextStyleId>) -> bool`

- [ ] **Step 1: Write the failing tests** in `text_styles_tests.rs`, using the existing test session helpers from `crates/engine/src/*_tests.rs`:
  - `create_from_title_copies_look`: after `textStyle.create` from a title clip with font "Inter", size 64 and yellow fill, the style's look has those values.
  - `update_propagates_to_title_and_caption_track`: apply the style to a title and a caption track, then `textStyle.update {size: 80}`. `resolved_look` gives 80 for both.
  - `local_override_marks_modified_and_reset_clears`
  - `delete_in_use_unlinks_and_keeps_look_then_undo_relinks` (Review Focus 3): after delete, the title's resolved size is still 80 and `style` is `None`. After `edit.undo`, the style and the link are back.
  - `project_without_text_styles_loads`: an old-schema JSON fixture deserializes, and `text_styles` is empty.
  - `export_import_roundtrip`
- [ ] **Step 2:** Run `cargo nextest run -p filmcraft-engine text_styles`. Expected: compile FAIL (missing types).
- [ ] **Step 3:** Implement the model, `resolved_look`, `is_modified` and the commands, using the existing `CommandSpec` pattern with `journal: true`. Delete writes the resolved look into each linked text before unlinking it.
- [ ] **Step 4:** Make the renderer and export use `resolved_look` wherever titles and captions read `CharStyle`/`CaptionStyle`. Add a test `render_uses_style_size`, with the same assertion style as the existing graphics render tests in `crates/render`.
- [ ] **Step 5:** Run the tests for `filmcraft-project`, `filmcraft-engine` and `filmcraft-render`, then `cargo xtask wasm`. Expected: PASS.
- [ ] **Step 6:** Commit: `feat(text): saved text styles model and commands`.

### Task 2: Text styles UI

**Files:**
- Create: `crates/ui-egui/src/panels/text_styles.rs` (picker widget + manage menu)
- Modify: `crates/ui-egui/src/panels/graphics/properties.rs` (picker above the font controls), `crates/ui-egui/src/panels/text.rs` (picker in the caption track style row, next to Copy/Paste Track Style)
- Modify: `crates/ui-egui/src/i18n/*.tsv` (new source strings)

**Interfaces:**
- Consumes: Task 1 commands, `is_modified`.
- Produces these automation ids for the lessons:
  - `text.style.picker`
  - `text.style.save` ("Create Style from Selection…")
  - `text.style.reset`
  - `text.style.redefine`
  - `text.style.manage`
  - `graphics.style.picker`
  - `graphics.style.save`
  - `graphics.style.reset`
  - `graphics.style.redefine`

- [ ] **Step 1: Write a failing UI test** with the existing ui-egui harness (see the tests next to `panels/text.rs`): `style_picker_applies_style`. Select a title, click `graphics.style.picker`, choose "YouTube Yellow", and the journal's last entry is `textStyle.apply`.
- [ ] **Step 2:** Run it. Expected: FAIL.
- [ ] **Step 3:** Build the picker as a dropdown listing the styles, with "Modified" in italics when `is_modified`. Its menu has Create Style from Selection…, Reset to Style, Redefine Style from This, and Manage Styles…. The Manage Styles dialog offers rename, duplicate, delete, import and export. Register every control with `app.auto.add_response(id, …)`.
- [ ] **Step 4:** Run the tests and clippy. Expected: PASS.
- [ ] **Step 5:** Commit: `feat(ui): text style picker for titles and captions`.

## Part B — Variable-font sliders (spec §7.9b)

### Task 3: Font axes in `crates/text`

**Files:**
- Modify: `crates/text/src/fonts.rs`, `crates/text/src/render.rs`, `crates/text/src/layout*` (wherever `LocationRef::default()` is used)
- Create: `assets/fonts/<variable font>.ttf` + `.attribution` + an `ATTRIBUTION.md` row. Use an OFL variable font with `wght` and `wdth` axes, such as Roboto Flex or Inter (variable). Pick the smallest file that fits.
- Test: `crates/text/src/axes_tests.rs`

**Interfaces:**
- Produces:
  - `pub struct FontAxis { tag: String, name: String, min: f32, default: f32, max: f32, hidden: bool }`
  - `pub struct NamedInstance { name: String, coords: BTreeMap<String, f32> }`
  - `pub fn axes(family: &str, style: &str) -> Vec<FontAxis>`: empty for static fonts.
  - `pub fn named_instances(family: &str) -> Vec<NamedInstance>`
  - `pub fn clamp_axes(family: &str, style: &str, values: &BTreeMap<String, f32>) -> BTreeMap<String, f32>`
  - Layout/render entry points take `axes: &BTreeMap<String, f32>`. Build a skrifa `Location` from them (applying `avar`) instead of `LocationRef::default()`. Shaping uses the same coordinates.

- [ ] **Step 1: Write the failing tests:**
  - `bundled_variable_font_reports_wght_axis`: an axis with tag `wght`, `min < default < max`.
  - `static_font_has_no_axes` (Review Focus 4)
  - `clamp_out_of_range`: `wght` 5000 is clamped to the max, and NaN becomes the default.
  - `heavier_weight_draws_more_ink`: render "Hi" at `wght` min and max and count the non-zero mask pixels. The max is strictly greater.
  - `named_instance_matches_coords`: the "Bold" instance has `wght` 700.
- [ ] **Step 2:** Run `cargo nextest run -p filmcraft-text axes`. Expected: FAIL.
- [ ] **Step 3:** Implement. The glyph cache key must include the axis coordinates.
- [ ] **Step 4:** Run the tests, `cargo xtask assets` and `cargo xtask wasm`. Expected: PASS.
- [ ] **Step 5:** Commit: `feat(text): variable font axes`.

### Task 4: Axis values in project, keyframes and UI

**Files:**
- Modify: `crates/project/src/graphic_design.rs` (`CharStyle` gets `axes: Option<BTreeMap<String, f32>>`), `crates/project/src/caption.rs` (the same on `CaptionStyle`), `crates/project/src/text_style.rs` (`TextStyle.axes` is used)
- Modify: the graphics text layer's animatable parameters: add one keyframeable param per axis, named `font.axis.<tag>`, following how Scale/Opacity keyframes are stored in `crates/project/src/keyframe.rs`
- Modify: `crates/ui-egui/src/panels/graphics/properties.rs`, `crates/ui-egui/src/panels/text.rs`, `crates/ui-egui/src/panels/effect_controls.rs`
- Test: `crates/engine/src/font_axes_tests.rs`

**Interfaces:**
- Consumes: Task 3 `axes`, `named_instances`, `clamp_axes`; Task 1 `resolved_look`.
- Produces:
  - Command `graphics.setFontAxis {clip, tag, value}`, clamped through `clamp_axes`.
  - Command `captions.setFontAxis {track, tag, value}`.
  - Automation ids `graphics.font.axis.<tag>` and `text.captions.font.axis.<tag>` (the sliders).
  - Effect Controls rows `font.axis.<tag>` with stopwatches.

- [ ] **Step 1: Write the failing tests:**
  - `set_axis_clamps`
  - `axis_keyframes_interpolate`: `wght` is 100 at 0 s and 900 at 1 s, and the value at 0.5 s with linear interpolation is 500.
  - `text_style_carries_axes`
  - `static_font_ignores_axis_commands`: the command returns a "Disabled" error with a reason, not a panic.
- [ ] **Step 2:** Run. Expected: FAIL.
- [ ] **Step 3:** Implement. In the UI, a variable font shows one slider per non-hidden axis with its real range. Choosing a named instance from the existing style dropdown sets the sliders to that instance's coordinates.
- [ ] **Step 4:** Run the tests for project, engine, render, ui-egui and wasm. Expected: PASS.
- [ ] **Step 5:** Commit: `feat(text): variable font sliders and axis keyframes`.

## Part C — Tour engine

### Task 5: Lesson format and loader

**Files:**
- Create: `crates/ui-egui/src/learn/mod.rs`, `learn/lesson.rs`, `learn/lessons/` (TOML files, bundled through `include_str!` in a `LESSONS: &[(&str, &str)]` table)
- Modify: `crates/ui-egui/Cargo.toml` (add `toml` if it isn't already in the workspace; check `Cargo.lock`)
- Test: `crates/ui-egui/src/learn/lesson_tests.rs`

**Interfaces:**
- Produces:
  - `pub enum Session { Basic, Everything }`
  - `pub struct Lesson { id: String, session: Session, title: String, order: u32, workspace: Option<String>, checkpoint: Option<String>, steps: Vec<Step> }`
  - `pub struct Step { target: Option<String>, reveal: Option<Reveal>, text: String, hint: Option<String>, shortcut: Option<String>, done: Done }`
  - `pub enum Reveal { Panel(String), Workspace(String) }`
  - `pub enum Done { Next, Command { id: String, params: Option<serde_json::Value> }, Tool(String), Workspace(String), PanelVisible(String), SelectionNonEmpty, Any(Vec<Done>) }`. Here `params` is a subset match.
  - `pub fn load_all() -> Result<Vec<Lesson>, String>`: sorted by (session, order).

  TOML shape (matches spec §7.1):

  ```toml
  id = "basic.cutting"
  session = "basic"
  order = 4
  title = "Cutting clips"
  workspace = "Learning"
  checkpoint = "basic/cut"
  [[step]]
  target = "timeline.razor"
  text = "This is the Razor tool. Press C or click it."
  shortcut = "C"
  done = { tool = "razor" }
  ```

- [ ] **Step 1: Write the failing tests:**
  - `all_bundled_lessons_parse`
  - `lesson_ids_unique`
  - `every_target_is_a_known_automation_id`: collect the ids by running one headless frame of each workspace with the demo project (`ui.inspect` element list). Dynamic ids are matched by pattern (`*`).
  - `every_command_in_done_exists`: checked against `filmcraft_engine::commands::find` and the `uic!` table.
- [ ] **Step 2:** Run. Expected: FAIL.
- [ ] **Step 3:** Implement with serde. Write one sample lesson, `basic.welcome`, so the tests have something to check.
- [ ] **Step 4:** Run. Expected: PASS.
- [ ] **Step 5:** Commit: `feat(learn): lesson format and loader`.

### Task 6: Tour runtime: overlay, cards, completion

**Files:**
- Create: `crates/ui-egui/src/learn/tour.rs` (state machine), `learn/overlay.rs` (drawing)
- Modify: `crates/engine/src/lib.rs`: add `pub executed: Vec<(String, Value)>` on `Session`. Every top-level `execute` that succeeds pushes onto it, journaled or not. Bound it at 256 entries and drain it with `pub fn take_executed(&mut self) -> Vec<(String, Value)>`.
- Modify: `crates/ui-egui/src/lib.rs` (the app holds `learn: Option<learn::Tour>`; call `tour.frame(ctx, app)` after the panels draw so the registry is current)
- Test: `crates/ui-egui/src/learn/tour_tests.rs`

**Interfaces:**
- Consumes: Task 5 types; `automation::Registry` (`elements`, `previous`, `Element.window`); `Session::take_executed`; UI state as in `ui.inspect`.
- Produces:
  - `pub struct Tour`
  - `Tour::start(lesson: &Lesson) -> Tour`
  - `fn frame(&mut self, ctx: &egui::Context, app: &mut App) -> TourEvent`
  - `pub enum TourEvent { None, StepDone, LessonDone, Exited }`
  - Methods `back()`, `skip()`, `exit()`
  - Automation ids `learn.card.next`, `learn.card.back`, `learn.card.skip`, `learn.card.exit`

Behaviour that is fixed:
- Dim everything except the target rect, plus 6 px padding. The dimming is visual only, and all input passes through.
- The card sits next to the rect and flips sides to stay on screen. Without a target, it's centered.
- Target lookup checks `elements`, then `previous`. If the target is missing, apply `reveal` once. If it's still missing after 30 frames, the card says "Can't find this control." and shows Skip.
- A step completes when any drained `(id, params)` matches `Done::Command`, or the UI-state predicate is true.
- The hint appears after 20 s idle on a step.

- [ ] **Step 1: Write the failing tests** with the ui-egui headless harness:
  - `razor_step_completes_by_shortcut_and_by_menu` (Review Focus 5): pressing `C`, or invoking the command through `ui.menu.invoke`, both advance the step.
  - `closed_panel_is_revealed` (Review Focus 1): close Effect Controls, start a step that targets an id in it, and the panel is visible within 2 frames.
  - `missing_target_offers_skip_and_never_blocks`: the target is `nope.nope`. After 30 frames `learn.card.skip` is registered, and clicking it advances.
  - `tour_does_not_execute_commands`: `executed` is empty after a full step cycle driven only by Next.
  - `target_in_floating_window_is_found`
- [ ] **Step 2:** Run. Expected: FAIL.
- [ ] **Step 3:** Implement. Style it with `theme.rs` tokens.
- [ ] **Step 4:** Run the tests and clippy. Expected: PASS.
- [ ] **Step 5:** Commit: `feat(learn): tour runtime with spotlight and auto-advance`.

### Task 7: Demo project and checkpoints

**Files:**
- Create: `crates/engine/src/learn_demo.rs`, next to the existing `demo.rs`, which already builds a synthetic project with generators
- Test: `crates/engine/src/learn_demo_tests.rs`

**Interfaces:**
- Produces:
  - `pub fn learn_demo(pool: &MediaPool, checkpoint: &str) -> Result<Project, String>`
  - The checkpoints are `basic/start`, `basic/cut`, `basic/audio`, `basic/overlay`, `basic/captions`, `basic/speed`, `basic/keyframes` and `everything/full`. Each later checkpoint includes the earlier ones' results, built by running engine commands on a fresh session (not by editing the struct by hand).
  - The media is generated in code. It includes:
    - A 20 s video clip with spoken audio from `crates/tts` (2–3 sentences, so captions have speech).
    - A 60 s music bed and three short sound effects (whoosh, pop, ding), synthesized with the generators in `filmcraft_media::generators` or new generators next to them.
    - One 1280×720 PNG overlay with alpha.
  - Files are written under `<data dir>/learn/demo/<checkpoint>/`, never next to user projects.

- [ ] **Step 1: Write the failing tests:**
  - `each_checkpoint_builds`
  - `captions_checkpoint_has_speech_track`
  - `keyframes_checkpoint_has_title_and_clips_on_timeline`
  - `demo_files_live_under_learn_dir`
  - `checkpoint_is_deterministic`: the same checkpoint built twice gives byte-identical project JSON.
- [ ] **Step 2:** Run. Expected: FAIL.
- [ ] **Step 3:** Implement. If the TTS voice data isn't available on a platform (wasm, for example), fall back to a pre-written caption file and say so in the captions lesson's first card.
- [ ] **Step 4:** Run. Expected: PASS.
- [ ] **Step 5:** Commit: `feat(learn): generated demo project with checkpoints`.

### Task 8: Learn panel, entry points, start/exit flow, progress

**Files:**
- Modify: `crates/ui-egui/src/dock.rs` (new `PanelKind::Learn`, added to the Learning layout as a tab in the Properties group; titles in `panels.rs`)
- Create: `crates/ui-egui/src/learn/panel.rs`, `learn/progress.rs`
- Modify: `crates/ui-egui/src/menus.rs` (`uic!("help.learn", "Learn FilmCraft…", ["Help"], None)` at the top of Help), `crates/ui-egui/src/notices.rs` (first-launch notice)
- Test: `crates/ui-egui/src/learn/panel_tests.rs`

**Interfaces:**
- Consumes: Tasks 5–7.
- Produces:
  - `pub struct Progress { done: BTreeSet<String>, current: Option<(String, usize)>, first_run_dismissed: bool }`
  - `Progress::load() -> Progress` and `Progress::save(&self)`, which use `<data dir>/learn/progress.json`, or browser localStorage key `filmcraft.learn.progress` on wasm. A corrupt file loads as default.
  - Automation ids `learn.session.basic`, `learn.session.everything`, `learn.lesson.<id>`, `learn.continue`, `learn.restart`, `learn.reset_demo`

Fixed start/exit flow (spec §7.8):
1. If there are unsaved changes, show the app's existing save prompt with Save / Don't Save / Cancel. Cancel stops here and nothing changes.
2. Remember the current project path and workspace name.
3. Add Learn to the Learning layout **in memory only**. Switch to Learning without saving any layout.
4. Open the lesson's checkpoint.
5. On exit: close the demo, reopen the remembered project and workspace, and don't save layout changes made during the tour.

- [ ] **Step 1: Write the failing tests:**
  - `cancel_on_unsaved_prompt_aborts` (Review Focus 2): the project path, workspace and dirty flag are all unchanged.
  - `exit_restores_project_and_workspace`
  - `workspaces_json_untouched_by_tour`: the file bytes are equal before and after.
  - `progress_persists_and_resumes_at_step`
  - `corrupt_progress_file_loads_default`
  - `help_menu_opens_learn_panel`
- [ ] **Step 2:** Run. Expected: FAIL.
- [ ] **Step 3:** Implement. The first-launch notice is non-modal ("New to FilmCraft? Take the basics tour."), with Start and Don't show again.
- [ ] **Step 4:** Run the tests, clippy and wasm. Expected: PASS.
- [ ] **Step 5:** Commit: `feat(learn): Learn panel, Help entry and safe start/exit`.

## Part D — "Le Basic" lessons

### Task 9: Write the 14 "Le Basic" lessons

**Files:**
- Create: `crates/ui-egui/src/learn/lessons/basic/*.toml`, in the order of spec §7.5 (1–13, plus 8b text styles and variable fonts)
- Modify: the `LESSONS` table, and the i18n catalogs (source rows for every `text`/`hint`)
- Test: `crates/ui-egui/src/learn/basic_run_tests.rs`

**Interfaces:**
- Consumes: Task 2/4 automation ids; the real command ids. Look each one up with `engine.commands` / the `uic!` tables, never guess. Examples to verify: the Razor tool, `sequence.addEdit`, ripple delete, `file.import`, Speed/Duration, the `pitch_shifter` effect application, the captions create commands, `textStyle.*`, `graphics.setFontAxis`, export, keyframe toggle/add, and the interpolation menu commands.
- Content that is fixed:
  - Lesson 10 uses the existing Pitch Shifter (Effects ▸ Audio Effects ▸ Time and Pitch; Semi-tones/Cents). It contrasts that with Speed/Duration's Maintain Audio Pitch.
  - Lesson 8b saves the caption look as "YouTube Yellow", applies it to a title, updates it once, and moves the `wght` slider.
  - Lesson 13 (last) covers adding Position/Scale/Opacity keyframes and moving between keyframes. It then sets Linear → Bezier → Ease In/Ease Out and plays back to compare.

- [ ] **Step 1: Write the failing test** `every_basic_lesson_completes_when_driven`. For each lesson, load its checkpoint, then perform each step's `Done` through `engine.execute` or the UI-state setter (a test-only driver, as in spec §7.8). Assert `TourEvent::LessonDone` with no skipped steps.
- [ ] **Step 2:** Run. Expected: FAIL (lessons missing).
- [ ] **Step 3:** Write the lessons. Keep cards to 1–3 sentences and include `shortcut` wherever one exists.
- [ ] **Step 4:** Run it with Task 5's tests. Expected: PASS.
- [ ] **Step 5: Manual check**, recorded in the PR description: run Le Basic end to end on Windows. Mid-tour, resize and float a panel and close a target panel. Exit midway and confirm your own project comes back.
- [ ] **Step 6:** Commit: `feat(learn): Le Basic session`.

## Part E — "Le Everything"

### Task 10: Coverage inventory and test

**Files:**
- Create: `crates/ui-egui/src/learn/coverage.rs`, `learn/lessons/everything/EXCLUDED.toml` (`[[excluded]] id = "...", reason = "..."`)
- Test: `crates/ui-egui/src/learn/coverage_tests.rs`

**Interfaces:**
- Produces `pub fn inventory() -> BTreeSet<String>`. It contains every `PanelKind` (`panel:<Name>`), every engine command with a menu placement (`cmd:<id>`), every `uic!` id (`ui:<id>`) and every tool (`tool:<name>`).

- [ ] **Step 1: Write the failing test** `everything_covers_inventory`. Every inventory entry is referenced by some Everything lesson (a step `target`, `done` or `covers = [...]` list) or appears in `EXCLUDED.toml`. The failure message lists the missing ids.
- [ ] **Step 2:** Run it and save the list of missing ids. That list is the work queue for Task 11.
- [ ] **Step 3:** Add `covers: Vec<String>` to `Lesson` (default empty). Commit the test and inventory: `test(learn): Le Everything coverage inventory`. Mark the test `#[ignore]` until Task 11 finishes, and say so in the commit message.

### Task 11: Write the "Le Everything" lessons (multiple PRs)

**Files:** `crates/ui-egui/src/learn/lessons/everything/<workspace>/*.toml`, grouped by workspace: Editing, Assembly, Color, Effects, Audio, Captions and Graphics, Lined Script, Vertical and Review, plus `hidden_gems/`.

- [ ] For each workspace, one PR at a time:
  1. Write its lessons. They must include the spec §7.6 deeper text lesson (style library management, every axis including custom ones, styles vs `.fcgt` templates).
  2. Run `every_everything_lesson_completes_when_driven`, which uses the same driver as Task 9.
  3. Run `everything_covers_inventory` and watch its missing list shrink.
  4. Commit: `feat(learn): Le Everything — <workspace>`.
- [ ] Last PR: remove `#[ignore]` from `everything_covers_inventory`. Run `cargo xtask ci`. Expected: PASS.

---

**Ship order:** Part A → Part B → Part C (it can start in parallel with A/B) → Part D → Part E. Every task leaves the app working and the checks passing.
