# Lined Script

A lined script shows which takes cover each line of dialogue or action. Use it to find an actor’s reading, compare it with another take, or see where a character is offscreen.

Open **Window → Lined Script**. The built-in **Help** tab is a practice script with FilmCraft’s sample footage. The opening exchange has two takes to compare. Each step has its own setup. Desert Dunes shows partial coverage. Its first candle covers USER’s question, and the second includes HELP’s reply. Misty Forest continues to the last line, with marks for both speakers in the final exchange. Neon Loop shows three resets from one source, each cued to a different point in the clip. Double-click a mark beside the opening dialogue, then press **Space** in Source to play. Try the same line on the other candle to compare takes. You can edit Help and add marks while you practice. Those edits reset when you leave the tab or reopen the project.

## Open and organize scripts

- Choose **Import Text…** to open a UTF-8 plain-text screenplay (`.txt`) or a simple Markdown social-media script (`.md` / `.markdown`). Each hard line break becomes a script row. Five empty rows above the text leave room for setup thumbnails. Long rows wrap when the panel narrows and keep their marks.
- Choose **Blank** to type or paste a script. Edit mode turns on and the caret starts on row 5, below four empty rows. With Edit on, press **F2** on a focused row to edit its text.
- Double-click a script in **Project** to open its tab. Drag tabs to reorder them. With a tab focused, use Left or Right to switch tabs and Shift+Left or Shift+Right to move the tab. Escape cancels a drag. FilmCraft remembers the tabs, their order and the active script when you save the project.
- Click the **×** beside the active tab’s name to close it. You can reopen the script from Project. Help returns when the last script closes, or you can choose **? → Show Help script** at any time.

## Add takes and read their numbers

Click the first row a take covers, then Shift-click the last. Drag a clip or group from **Project** onto those rows. A thumbnail identifies the setup. Beneath it, a numbered box identifies the take, and a vertical line called a *candle* spans its coverage. To add another take to the same setup, select its rows and drop the clip directly on the shared thumbnail. To start another setup, drop beside the thumbnail.

For setup 07B, enter 1, 2, and 3 in the **Take** column for the three clips so each candle’s box shows its take number. To fill in Take, select the source clip in **Project**, open **Window → Metadata**, and enter the number in **Clip → Take**. To see the column in Project **List** view, right-click a column heading, choose **Metadata Display…**, and enable **Take**.

Each candle reads Take from its linked Project item, including audio clips, subclips and multicamera groups. If two candles use the same clip or group, both show its logged take number. Each box displays the first two characters. Hover over it to read the full value. When Take is blank, the box shows the candle’s position in the setup.

Click a take number or candle to show that take in the shared thumbnail. With the take selected, press Left or Right to change the thumbnail frame. Hold the key to shuttle faster. Each take remembers its own frame. Double-click the thumbnail to cue that frame in Source.

Hold Cmd on macOS or Ctrl on Windows/Linux and drag a thumbnail to move its setup and candles together. Use the same modifier to drag a take number horizontally and reorder candles within the setup. You can also right-click the number and choose **Move Left** or **Move Right**.

## Mark a line and compare readings

1. Double-click the candle at the row you want to mark to open that take in **Source**. Find the frame where the line begins.
2. Click **Add script mark** (the split-circle button). Two half-circles appear beside the candle on that row.
3. Mark the same line on another take. Double-click either mark and press **Space** to hear that reading. A single click cues Source and keeps keyboard focus in Lined Script.

To mark as you watch, select a candle and use the joined **Play | Record** control. **Play** auditions the take in Source. **Record** plays it and lets you click the candle beside each line as you hear it. Each click saves the current Source frame. Clicking a marked row again updates its timing. You can switch between Play and Record mid-take. Click the active half again or press **Space** in Lined Script to stop. To see the picture while marking, dock Source beside Lined Script.

By default, Source cues **half a second before** the marked frame. Open the wrench, **Lined Script Display Settings**, and adjust **Pre-Roll Playback** from 0 to 5 seconds in 0.1-second steps. Choose 0 to cue the marked frame exactly. The lead-in stops at the linked source’s start. Double-clicking between marks cues an estimated position with the same lead-in. A candle without marks cues the start of the source.

Select candle rows and click **Mark offscreen** to toggle the zigzag for that passage. Click the **Color candle** swatch to color the selected rows. Right-click the swatch, or focus it and press Shift+F10, to pick a color. To use the current swatch by keyboard, assign **Apply Candle Color** in **Edit → Keyboard Shortcuts**.

To identify a whole setup by color, right-click its shared thumbnail and choose **Tree Outline Color**. This colors the thumbnail border, take-number boxes, connectors, candle outlines and end caps. Each candle keeps its fill and individual row colors. Choose **Theme Default** to restore the theme outline.

## Navigate and adjust the display

Use **Sc:** and **Pg:** to jump to a labeled row. To assign or edit a label, select the row and click the **+** next to the corresponding dropdown. Scene labels can include letters, such as `BB29`. **Search script** finds text across the active script. Use the attached arrows or press Enter and Shift+Enter to step through matches.

Open the **Lined Script Display Settings** wrench to change how the script reads.

| Control | Effect |
| --- | --- |
| Text size and Row spacing | Change the type size or adjust the extra space per row from 0 to 12 pt. Reduce row spacing to fit more lines at the same type size. |
| Left margin and Wrap margin | Set where text begins and wraps. You can also drag the two markers on the ruler. |
| Thumbnail size | Scale the setup picture while preserving its proportions. |
| Candle width | Adjust the candle stroke and the size of its half-circle marks. Wider marks automatically move neighboring take columns apart. |
| Candle distance | Set the gap between the outer edges of marks on adjacent takes in one setup. The default is **3 pt**, adjustable from **2 to 10 pt**. |
| Keep setup thumbnails visible while scrolling | Keep the thumbnail and take numbers in view as you scroll through a long candle. |
| Show row colors and Show line numbers | Toggle alternating row shading and the row numbers in the left gutter. |
| Show page controls and Hide page numbers in the right margin | Show the **Pg:** toolbar control or hide printed page labels independently. The toolbar control starts hidden. |

## Edit, copy and recover

Turn on **Edit** (the pencil) to change screenplay text or headings. Click a row to type. Pasting inside a row edits its text. Pasting on the canvas inserts new rows after the selection, or appends them when nothing is selected. Scene and page labels, takes, marks and candle colors can also be changed with Edit off.

To copy a passage with its takes, hold Option on macOS or Alt on Windows/Linux and drag across the rows and trees. Copy, switch to the destination tab, select the insertion row, turn on **Edit** and paste. The copied passage includes the intersecting coverage, marks, offscreen passages and row colors.

Shortening a candle hides annotations outside its coverage. Extend it again to reveal them. Deleting a script row removes its annotations. To remove a mark, candle or entire setup, select it and press Delete or Backspace. Select the thumbnail to delete the whole setup. **Edit → Undo** restores a deletion.

To delete a whole script, select it in **Project** and press Delete or choose **Clear** from its context menu. Use **Edit → Undo** to recover it while the deletion is in the project history. The built-in Help tab can be closed and reopened from **?**.

If a candle’s source goes offline or is deleted, drop the replacement clip on its candle or thumbnail, or choose **Rebind to Selected Project Clip**. FilmCraft uses source identity or a footage fingerprint to reconnect matching candles across scripts. Review the replacement if it changes the footage or excludes existing marks.


## Social Media Script

**Window ▸ Workspaces ▸ Social Media Script** (`window.workspace.socialmediascript`) is a built-in
script-led layout for talking-head and short-form videos: the **Script** panel is on the left,
**Program** and **Source** beside it, **Project** / **Media Browser** and **Text** (Transcript,
Captions, Graphics, Search), **Essential Graphics** and **Audio Meters** on the right, with the
**Timeline**, **Tools** and meters below. It uses the same Script panel and document as Lined Script.

- Turn **Social media** on in the script toolbar (`script.mode`, engine command
  `script.setMode {item, mode: "lined"|"socialMedia"}`) to show a line's **role** where Lined Script
  shows its Scene label. The role is free text (up to 64 bytes), shown before the line and editable
  by double-clicking it. The toolbar selector (`script.role`) applies the presets **Hook**, **Intro**,
  **Chapter**, **Key point**, **B-roll**, **CTA**, **Outro** or **No role** to the selected rows
  (`script.setRole {item, line, endLine?, role}`).
- **Import Text…** with a `.md` / `.markdown` file (or `script.importText {name, text, format:
  "markdown"}`) parses simple Markdown: `#` headings become **Chapter**, `- ` / `* ` bullets
  **B-roll**, `> ` quotes **Key point**, an explicit `[Hook] …` or other `[Role]` prefix sets that
  role, and the document opens in Social Media mode. Plain `.txt` import stays in Lined mode until
  switched.
- **Target durations (pacing):** each line can carry its own target in seconds
  (`script.setLineDuration {item, line, endLine?, seconds}`; `null` clears the override). A role can
  carry a default (`script.setPacing {item, roleSeconds: {role: seconds|null}}`), and the document
  has a default line duration (`script.setPacing {item, defaultSeconds}`; five seconds initially).
  The resolved line duration is the line override, else its role duration, else the default. The
  toolbar shows the selected line's **Target duration** (`script.lineDuration`, with **Use pacing
  default** to clear an override), the selected role's **Role target** (`script.roleDuration`), the
  estimated total runtime (`script.runtime`) and **Default line duration** in Script settings
  (`script.settings.defaultDuration`).
- **Create markers** (`script.createMarkers {item, sequence?, secondsPerLine?, onConflict?}`)
  creates or updates one timeline marker per non-empty line on the active or named sequence in one
  undo step, named from the role and line text. Each marker starts where the previous one ends and
  spans its line's target duration; `secondsPerLine` (0.1–3600) optionally overrides the pacing
  with one uniform duration. Script markers carry a `script` link and change stamp; re-running
  upserts them by line without duplicates, retimes and renames them after script edits and removes
  markers for deleted lines. Manual markers (without a script link, or without one for this
  script) are never changed or adopted as script markers. `onConflict` (`overwrite` default,
  `skip`, `error`) applies to hand-edited or untracked linked markers; the response reports
  `updated`/`added`/`removed`, `skipped` and `conflicts`.
- **Create captions** (`script.createCaptions {item, sequence?, track?, format?, name?, replace?,
  secondsPerLine?}`) creates or reuses the **Script Captions** caption track (name configurable)
  and inserts one caption per non-empty line at the same cumulative target timings, snapped to the
  sequence frame rate. Re-running replaces that track's captions by default (`replace: false`
  appends instead); target a specific track by id or `"C1"`/name; one undo step.
- **Create text clips** (`script.createClips {item, sequence?, secondsPerLine?}`) places one
  wrapped text graphic clip per non-empty line on the active or named sequence at the cumulative
  target timings and durations (one undo step, all created clips selected, up to 1000 clips per
  run). It creates text graphics, not media or B-roll clips.
- **Generated-output stamps and hand-edit detection:** generated markers, captions and text clips
  carry `script` (`script` item and `line`) plus an optional `generated` stamp
  (`fingerprint`, `start`, `duration`) of the text and timing written by the script. On sync,
  outputs whose text/timing still match their stamp are retimed and retexted from the script;
  outputs a user edited by hand are conflicts (`edited`), and outputs from older versions without
  a stamp or markers created before a link are untracked. Untracked outputs whose content still
  matches the script are claimed with a stamp; mismatching untracked outputs are conflicts.
  Caption style/settings/speakers, marker colour/kind/URL/author and text graphic design (box,
  size, effects, other layers, character styles) are preserved and do not count as hand edits.
- **Sync generated** (`script.syncGenerated {item, sequence?, targets?: "active"|"all", dryRun?:
  bool, onConflict?: "overwrite"|"skip"|"error"}`) updates markers, captions and text clips
  generated from the script in place, in one undo step. Without `sequence` it targets the active
  sequence; `targets: "all"` targets every sequence that holds generated outputs for the script
  (and cannot be combined with `sequence`). Only output kinds already present for the script are
  updated; each kind keeps its generated IDs and gains outputs for new lines, loses outputs for
  deleted lines, and follows line order, text and target-duration changes. Caption settings and
  text graphic design are preserved. Manual outputs (without a script link) are never changed.
  `dryRun: true` computes and returns the changes and conflicts without touching the project.
  `onConflict` defaults to `"overwrite"` (backward-compatible); `"skip"` preserves hand-edited or
  untracked conflicting outputs while syncing the rest, and `"error"` refuses without changing
  anything. Sync refuses when the target has no generated outputs for the script, when a track
  holding affected outputs is locked, or when retiming would overlap another item on that track
  (nothing changes then). The response reports `markers`, `captions` and `clips` each with
  `updated`/`added`/`removed` (plus `skipped` and `ids` when relevant), `conflicts`
  (`{kind, id, line, reason: "edited"|"untracked"}`), `totalSeconds`, `dryRun`, `sequence` or
  `targets: "all"` and a `sequences` array with per-sequence `{sequence, name, status, markers,
  captions, clips, conflicts}`.
- **Generated status** (`script.generatedStatus {item, sequence?, targets?}`) reports without
  changing anything the per-sequence and overall state (`upToDate`, `stale`, `conflict`,
  `missing`) and for each kind `active`, `present`, `missing`, `upToDate`, `stale`, `edited`,
  `untracked`, `removed`, `lockedTracks`, plus `locked`, `conflicts` and `linesWithoutOutput`.
- **Social toolbar target, preview and badge:** the **Target sequence** selector
  (`script.targetSequence`; options `script.targetSequence.option.active`,
  `.option.all` and `.option.sequence.<id>`) chooses the active sequence, all sequences with
  generated outputs, or a named project sequence for creating and syncing outputs; creation
  buttons are disabled when **All generated sequences** is chosen. The toolbar shows the
  generated-output state badge (`script.generatedStatus`). **Sync generated**
  (`script.syncGenerated`) first runs a dry-run preview; when there are hand-edited or untracked
  conflicts it opens the **Update generated outputs?** prompt (`script.syncConflict`) with
  **Overwrite manual edits** (`script.syncConflict.overwrite`) or **Keep manual edits**
  (`script.syncConflict.keep`), then runs the sync and reports markers, captions and text clips
  counts in the status bar. Keyboard and automation reach the selector, buttons, badge and prompt.
- **Linked B-roll media:** `script.linkMedia {item, line, source, sourceIn?, duration?}` links a
  Project media clip, resolvable subclip or multicamera source sequence to a script line. The line
  stores an optional `media` link (`ScriptMediaLink {source?, sourceName, sourceIn?, duration?,
  sourceIdentity?}`, camelCase JSON with unset fields omitted; older scripts read with no link).
  `sourceIn` is checked inside the source media; `duration` is positive ticks.
  `script.unlinkMedia {item, line}` clears the link. Deleting a linked Project item clears
  `source` while keeping `sourceName`, so the line reports **Missing media** and can be relinked;
  same-footage relinks refresh `sourceIdentity` and time shifts move `sourceIn`. Section copy/paste
  keeps links; pasted links whose source is unavailable are detached. In Social Media mode the
  toolbar links the selected Project clip to the selected line with **Link media**
  (`script.linkMedia`) and clears it with **Unlink media** (`script.unlinkMedia`); dragging a
  Project clip onto a row links that row (`script.linkMediaPreview`). Lined mode drops still add
  takes. The toolbar shows the selected line's state (`script.mediaStatus`).
- **Media suggestions:** `script.suggestMedia {item, line?, limit?}` suggests Project media for
  unlinked B-roll lines (`role` equal to `B-roll`), or for one explicit `line`, without changing
  the script. It tokenizes the line text and matches it against media item names (extension
  stripped) and metadata values; already linked and offline media are excluded. Candidates that
  also share tokens with the script's already-linked media and whose search text matches the line
  role get a smaller ranking boost; each candidate is returned as `{item, name, score, reasons}`
  sorted by score, name and id and limited per line (`limit` 1–20, default 5). The response is
  `{item, lineCount, count, suggestions: [{line, role, text, candidates}]}`. The toolbar's
  **Suggest media** button (`script.suggestMedia.open`) opens a popover with the summary
  (`script.suggestMedia.summary`), each line (`script.suggestMedia.line.<line id>`), its candidates
  with reasons (`script.suggestMedia.candidate.<line id>.<item id>`) and an explicit **Link this
  media** button (`script.suggestMedia.link.<line id>.<item id>`) per candidate; nothing is linked
  until a suggestion is chosen. Keyboard and automation reach the button, candidates and links.
- **Shooting plan:** `script.shootingPlan {item}` returns every non-empty line in order with its
  role, text, cumulative `startSeconds`/`endSeconds`/`seconds`, `isBroll`, linked-media fields,
  `status` (`linked`, `missing`, `unlinked`) and `shot`, plus `totalSeconds` and `counts` (`lines`,
  `broll`, `linked`, `brollLinked`, `missing`, `unlinked`, `shot`, `brollShot`).
  `script.setShot {item, line, endLine?, shot: bool}` checks or clears the shooting-plan **Shot**
  flag on a row range (optional `shot` field on `ScriptLine`, omitted when false so older scripts
  read unchanged). `script.shootingPlanText {item, format?: "text"|"markdown"}` returns the plan
  as plain text or a Markdown task list (`text`, `lines`, `counts`, `totalSeconds`) for copy or
  export. The **Shooting plan** toolbar button (`script.shootingPlan.open`) opens a popover with a
  **Copy shooting plan** button (`script.shootingPlan.copy`), the summary
  (`script.shootingPlan.summary`), and one row per line: a thumbnail of its linked media when
  available, a **Shot** checkbox (`script.shootingPlan.shot.<line id>`), its time range, duration,
  role and linked-media status (`script.shootingPlan.line.<line id>`).
- **Insert linked media:** `script.insertMedia {item, sequence?, lines?, track?, audioTrack?,
  video?, audio?}` places one clip per linked non-empty line at its cumulative target timing on
  the **B-roll** video track (created if absent; `track` names a track id, `V1`/name or `"new"`),
  overwriting in one undo step. `lines` restricts insertion to validated line ids; without it all
  linked lines insert. `audio: true` places sound on **B-roll Audio** (or `audioTrack`);
  audio-only sources place sound as long as video or audio is enabled. The source range starts at
  `sourceIn`, else the clip's mark In, subclip range or start; its span is `duration`, else a
  marked span (when `sourceIn` is not set), else the line's target duration, clamped to the
  remaining finite media and snapped to the sequence frame rate. Clips shorter than the target are reported in `shorter`
  and each item's `short`. The response is `{item, sequence, inserted, missing, skipped, shorter,
  clips, items, track?, audioTrack?}`; `missing` counts unavailable sources, `skipped` unlinked
  or unsupported lines. Inserting targets the active or named sequence and leaves the open
  sequence active; **All generated sequences** disables the button (`script.insertMedia`).
- **Sync linked B-roll:** inserted linked-media clips carry `TrackItem.script` (a `ScriptClipLink`
  with the script item, line and a `generated` stamp of the source item and timing).
  `script.syncMedia {item, sequence?, dryRun?, onConflict?}` retimes and moves those clips on the
  active or named sequence after target-duration or line-order changes, updates a changed line
  source/sourceIn/name, preserves clip IDs and effects, adds linked clips for newly linked lines on
  the existing B-roll tracks (matching the video/audio channels already linked), removes duplicate
  linked clips on a track, and removes linked clips whose line was deleted, unlinked or has a
  missing source. It refuses when the sequence has no linked B-roll clips for this script.
  `dryRun: true` previews without editing; `onConflict` (`overwrite` default, `skip`, `error`)
  applies to hand-moved or hand-trimmed clips (`conflicts` entries have `kind: "broll"`, `reason:
  "edited"|"untracked"`), locked tracks refuse, and overlapping retimes roll back unchanged. The
  response is `{item, sequence, dryRun, updated, added, removed, skipped, shorter, conflicts,
  clips, items}`. `script.deleteLine` and joining lines also remove that line's linked B-roll clips
  in the same undo step. The toolbar's **Sync linked media** button (`script.syncMedia`) runs the
  sync on the active or chosen target sequence when it holds linked B-roll clips.
- **Teleprompter:** the Script toolbar's **Teleprompter** button (`script.teleprompter.open`) fills
  the Script panel with large script lines, the current line highlighted and scrolled into view.
  The target timer (`script.teleprompter.clock`) counts elapsed time against the script's target
  runtime; the speech timer (`script.teleprompter.speechClock`) counts only active speaking time
  and pauses while a marked pause is open. **Mark pause** / **Resume speech**
  (`script.teleprompter.pauseSpeech`) records pause intervals in the elapsed timeline, shown in
  `script.teleprompter.pauseCount` and one row per pause (`script.teleprompter.pause.<index>`).
  While playing, auto-follow advances the highlighted line at its target timing. The
  **Previous line** / **Next line** controls step the reading position manually; **Previous role**
  / **Next role** (`script.teleprompter.prevRole`, `.nextRole`) jump between role groups (or back
  to the start of the current role group). Navigation turns off target following, and the pacing
  alert (`script.teleprompter.gap`) shows **Ahead of target**, **Behind target**, **On target** or
  **Over target** with the gap in seconds; **Follow target** resyncs to the clock. **Start/Pause**,
  **Reset**, **Fullscreen** (maximizes the Script panel), **Second display** (opens a separate
  display-only teleprompter window with the same large lines, timers, pacing alert and display
  options; `script.teleprompter.secondDisplay`) and **Close teleprompter** are available by
  keyboard and automation. **Display options** (`script.teleprompter.options`) opens text size
  (`script.teleprompter.size`, options `.option.0` small / `.option.1` medium / `.option.2`
  large), line spacing (`script.teleprompter.spacing`, compact/comfortable/wide) and **Show roles**
  (`script.teleprompter.showRoles`); the choices are saved in the Script UI state.
  `script.teleprompter {open?, play?, reset?, next?, prev?, nextRole?, prevRole?, follow?,
  speechPause?, fullscreen?, secondDisplay?, textSize?, lineSpacing?, showRoles?}` controls it
  headlessly and returns `{open, playing, elapsedSeconds, speechElapsedSeconds, speechPaused,
  pauseCount, pauses, totalSeconds, line, lines, role, followTarget, fullscreen, secondDisplay,
  pace, gapSeconds, textSize, lineSpacing, showRoles}` (`pauses` entries are `{index,
  startSeconds, endSeconds, durationSeconds, open}`).
- Existing takes, candles, marks, search, selection and copy/paste remain available in either mode.
- Limits: roles are plain text (no retention or scheduling targets); target durations are planning
  estimates, not measured speech timing; generated clips are text graphics rather than spoken-audio
  or media clips, and captions follow script text without automatic speech alignment. Sync updates
  text and target timing only: manual edits to the text or timing of generated outputs are replaced,
  and generated clips stay separate graphics rather than linked media or B-roll. Linked media is
  planned from target durations (not measured speech), insertion overwrites the chosen B-roll
  track and never replaces generated text clips, and `syncGenerated` does not retime or replace
  linked B-rolls; media shorter than its line target is trimmed and reported as `shorter`.
  `syncMedia` retimes one sequence at a time (not `targets: "all"`), its toolbar button replaces
  hand-edited timing by default, and moving B-rolls is overwrite-style rather than ripple-insert.
  Shooting-plan export is text/Markdown through the clipboard or command result (no direct file
  writer, PDF or image export), and thumbnails are visual only. The teleprompter has no
  microphone/speech tracking or automatic pause detection (pauses are marked manually); it has no
  mirror mode, and the speech timer only excludes marked pauses while the prompter is playing.
  Media suggestions use local token/metadata matching only (no semantic or audio analysis) and
  never link automatically. Pacing gaps come from manual line stepping, role jumps or running past
  the target runtime.
