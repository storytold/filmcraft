# Agents

FilmCraft is built to be driven by AI agents, and largely built by them. Part 1 covers using
FilmCraft from an agent. Part 2 covers developing FilmCraft as an agent.

# Part 1: driving FilmCraft

## 1. MCP server

`filmcraft-cli mcp` serves MCP on stdio. You don't run it yourself: your MCP client starts it as a
command, so you register the command and its arguments with the client once. It has these modes:

| Mode | Command | What it drives |
|---|---|---|
| Live | `filmcraft-cli mcp` | the open FilmCraft window while agents are on in FilmCraft; while they are on and FilmCraft is closed, `--when-closed` opens it, works without a window or answers an error; while they are off, a session without a window |
| Headless | `filmcraft-cli mcp --headless`, `--demo` or `--project p.fcproj` | an in-process engine session, no window |
| Bridge (deprecated) | `filmcraft-cli mcp --bridge 127.0.0.1:9886` | the running desktop app started with `filmcraft --control 9886`; still works for now, prints a deprecation line |

`--data-dir DIR` names the data folder (user presets; in live mode also where the app publishes its
connection and keeps Settings). File-confinement flags are documented below. Any other option is
rejected (exit 2).

**File confinement** (#985, as in VectorCraft and EffectCraft). Start the server with
`--automation-read-root DIR` and/or `--automation-write-root DIR` (each an existing folder; a
missing or non-folder one is a usage error, exit 2). A command may then only read files under a
read root and only write files under a write root. A root left out grants no access of its kind;
with neither flag, nothing is confined. While confined:

- Paths must be absolute. Each is resolved (links followed, `..` below a missing folder refused) and
  must land inside the root, or the tool returns an error naming the root so the agent can correct
  itself. The named file parameters, any string under a path-like key, and any other absolute path
  in the parameters are all checked.
- On Windows, a network path (`\\host\share\x`, `\\?\UNC\…`, `\\host@SSL\…`), a `\\.\` device or a
  `\\?\` volume is refused before any file call, because even looking at it would contact that host
  and send it your Windows credentials. So is a link leading to one, and a reserved device name such
  as `NUL` or `COM1:`. The one exception is a share that a root itself stands on: when a root is
  `\\host\share\media`, paths on that server and share (in any spelling or case) work, and no other
  network path does.
- `mediaBrowser.navigate` with `up`, `back` or `forward` is refused: they go to a folder that no path
  names. Give the folder as `path`.
- `file.exportAaf` and `file.exportOmf` also write a folder named after `path` with ` Media` or
  ` Audio Files` added, beside it. That folder is checked too, so with the write root itself as `path`
  the export is refused: give a file name inside the root.
- Every command has to be known to stay inside the roots. One that isn't is refused, and so are
  commands that can't be kept inside them, each with its reason: render previews, proxies, Project
  Manager, XMP sidecars, ingest, recovery, and adding to the app's libraries.
- A command must name its destination where it would otherwise pick one: `tts.create` and
  `tts.edit` need `dir`; `audio.voiceover.stop` needs `dir` unless `{"discard":true}` is passed;
  `file.save`, `file.saveAsTemplate` and `graphics.template.export` need `path`.
- A command that writes is refused while the folder it writes in, or any folder below that or
  reached through a link from there, holds a link leading out of the write root: exports choose the
  final file names after the check, so any name there could be used. A write that would have to
  look at over a million files and folders this way is refused too.
- Headless sessions enforce the read root when footage is opened, so footage inside the write root
  but outside the read root fails to open. `media.status` reports `unreadable` when a normal
  media-source open records the failure, and remains `online` before that or when a failed open does
  not set the offline status (for example, opening the original only for audio behind a proxy with
  fewer audio streams). `media.findMissing` can still omit that footage even after the failed open,
  because its existence check accepts either root (via `file_size`).
- Window modes (`live` connected to the open app, or `--bridge`) enforce the command checks before
  each command reaches the app, and refuse the UI-driving tools (`ui_click`, `ui_drag`, `ui_key`,
  `ui_type`, `ui_control`), since they could drive the app's file dialogs past the roots. The app
  itself is not confined: footage a project names is opened wherever it is, so only open projects
  whose media you would let the agent read. The same holds for what the app does by itself, such as
  Auto Save, which is why that has to be off.
- Window modes also refuse every `export.queue.*` command, because the app's queue can hold exports
  its user added to anywhere. Use `file.exportMedia` or `export.quick`, which are checked.
  They refuse `file.revert` too, which reads the app's project from wherever it's saved.
- Window modes refuse every command that names files while the app's project has ingest on, which
  would copy what is imported to a folder of its own. Turn ingest off in the app's Project Settings.
  The server checks that and then sends the command, one command at a time. Another client of the
  same app, or the person at its keyboard, can still turn ingest on in between, so confine an app that
  nobody else is driving.
- A headless session skips ingest while confined: `file.import` still adds the files, without copying
  or transcoding them, and its result says so in `ingest.skipped`. An import is not a media copy.
- Folder preferences (`general.defaultOutputFolder`, `mediaCache.location`, `mediaCache.databaseLocation`) must be given as an
  absolute folder; empty or null is refused, because it would pick a default folder beside the
  project, and a bare name would be read against the server's working folder.
- The app's Auto Save writes a folder beside the open project, and with `autoSave.saveCurrentProject` over the
  project itself, wherever it lives. A window command is refused until both `autoSave.enabled` and
  `autoSave.saveCurrentProject` are off in the app's settings, and `prefs.set` can't turn either on, nor can
  `prefs.reset` without a category or with `autoSave`, which put the defaults back. A
  headless session can't be confined while its autosave worker runs (the CLI never starts one).
- Window modes import media files only: each named path must be a file, not a folder named like one. The app would add a preset file to its library, write a
  document's audio beside it, and take all that a folder holds. `captions.import` still reads
  captions, `file.importAaf` still imports a document inside both roots, and a headless session
  can import documents.

A path is checked and opened a moment later. Another program on the same computer that changes a
folder in between can redirect the open outside the root: the roots keep an agent to the files it
was given, and don't stop other local programs. On a shared server, run the agent under an account
that other users can't write to, and put both roots in folders other users can't change.

Not confined: the `--project` file the server was started with (the footage it names is), temporary
files, the settings and libraries the app keeps in its data folder, and the desktop app's own
panels. For a server shared between people, give each one their own `--data-dir`.

### Setting up an MCP client

**Get the CLI.** From the root of a FilmCraft checkout:

```sh
cargo install --path apps/filmcraft-cli --locked    # installs filmcraft-cli into ~/.cargo/bin
```

or use a release build's `filmcraft-cli` (`cargo build --release -p filmcraft-cli` puts it in
`target/release/`). Without a checkout, use the CLI an installed release ships: see
[From an installed release](#from-an-installed-release) for where it is (on macOS it is the separate
`filmcraft-cli-<version>-macos-<arch>.zip` release asset, not part of the `.app`). Register it by its
**absolute path**: an MCP client does not always start commands with your shell's `PATH`.

**The open window.** The client starts plain `filmcraft-cli mcp`; its configuration holds no port
and no token.

1. Turn on agents in FilmCraft: Settings › AI Integrations › *Let AI agents use this window* (off by
   default; Allow Agent Control stays on), then select **OK** to save it. The open app then serves
   its agent link (below) at once, without a restart, and the page says the port agents can connect
   on. With the suite's `AI-MCP` flag the ArtCraft Launcher's switch lets agents in instead
   (below). A Nightly FilmCraft can't take agents in its window; use `mcp --headless` with it. A
   FilmCraft started with `--control` (or with `FILMCRAFT_CONTROL_PORT` set) serves only that channel
   and publishes no connection file, so plain `mcp` can't find it: start FilmCraft without
   `--control` and with `FILMCRAFT_CONTROL_PORT` unset, or use the bridge (below). Control Port picks the port;
   0 is any free one, published for `mcp` to find.
2. Register the command with your MCP client, for example:

   ```json
   { "mcpServers": { "filmcraft": { "command": "/abs/path/to/filmcraft-cli", "args": ["mcp"] } } }
   ```

3. Use FilmCraft as usual. Each tool call finds the window by itself through
   `agent-connection.json`, so FilmCraft may start, quit or move to another port while the client
   stays connected. What happens while FilmCraft is closed: `--when-closed` (below). A session that
   went headless (FilmCraft closed and the closed-app choice set to work without a window, or agents
   off) stays headless after the window opens: restart the MCP server in your client to reach the
   window.

`filmcraft --control 9886` with `mcp --bridge 127.0.0.1:9886` and the same `FILMCRAFT_CONTROL_TOKEN`
on both sides ([control-protocol.md](control-protocol.md#desktop-control-channel)) still works for
now; it is deprecated.

**Without a window.** The client starts `filmcraft-cli mcp --headless` (or `--demo`, or
`--project /abs/path/p.fcproj`): an engine session of its own, no FilmCraft window needed.

```json
{ "mcpServers": { "filmcraft-headless": { "command": "/abs/path/to/filmcraft-cli", "args": ["mcp", "--headless"] } } }
```

Without `--automation-read-root` / `--automation-write-root`, headless `mcp` reads and writes
wherever your user account can. Pass those flags (see **File confinement** above) to hold an agent
to specific folders. Refusing to start without both flags is still missing, so `mcp` still starts without them.

### Agents in the open window

- Who lets agents in: FilmCraft's own Settings › AI Integrations › *Let AI agents use this window*
  (`integrations.connectAgents`, off by default, also in a preferences file saved before it existed;
  a saved Control Port alone doesn't turn it on). Allow Agent Control off keeps agents out either way. With the
  suite's `AI-MCP` flag, the ArtCraft Launcher's switch decides instead (its Settings › AI agents ›
  *Let AI agents use Craft apps*, which also writes the MCP client entries); the page then also
  shows the agent folders and the closed-app choice.
  On macOS, leave the `AI-MCP` flag off and use FilmCraft's own setting for now: the launcher lists
  no apps there today ([craft-launcher#1653](https://github.com/storytold/craft-launcher/issues/1653)),
  so with the flag on the open window never takes agents. Turn the flag on once a launcher with the
  fix ([craft-launcher#1697](https://github.com/storytold/craft-launcher/pull/1697)) is released.
- While agents may use FilmCraft, the open app serves its control channel on `127.0.0.1` for agents
  (Settings › AI Integrations › Control Port; 0 picks a free port) with a token kept in its data folder (`agent-token`,
  owner-only), and publishes the port, its process id and the token file in `agent-connection.json`
  beside it. When agents are turned off, the server stops and the file goes, without a restart.
  `filmcraft --control` manages its own server for the whole run instead.
- `filmcraft-cli mcp` reads that file on every tool call, so the app may start, quit or change port
  while the MCP client stays connected. It signs in with the challenge handshake: the app first
  proves it holds the token, and the token never crosses the wire.
- While agents may use FilmCraft but it is closed, Settings › AI Integrations › When FilmCraft Is
  Closed decides (`--when-closed launch|headless|error` overrides it): open FilmCraft and wait for it,
  work without a window, or answer with an error that says to open it. A session that went headless
  stays headless, so the project doesn't move under the agent.
- `agent_folders` tells the agent where to put files for FilmCraft and where it saves. With both root
  flags it reports those roots and `"confined": true`, and FilmCraft enforces them. Without them it reports
  Settings › AI Integrations' folders, else `Documents/ArtCraft/Agents/FilmCraft`, with `"confined": false`:
  FilmCraft does not refuse paths outside them, and the agent must stay inside them itself.
- Only the person changes Settings › AI Integrations: `prefs.set` and `prefs.reset` refuse the
  `integrations` keys, `ui.set` refuses them in the Settings dialog's draft, and the dialog's OK
  puts back values that control input (`ui.click`, `ui.type`, `ui.key`) changed, so an agent can't
  turn itself on or widen its own folders.

**Developing FilmCraft.** The repository's `.mcp.json` registers both servers (`filmcraft` = bridge,
`filmcraft-headless` = demo). Both point at `target/release/filmcraft-cli`, so build it first:

```sh
cargo build --release -p filmcraft-cli -p filmcraft
export FILMCRAFT_CONTROL_TOKEN="$(python3 -c 'import secrets; print(secrets.token_hex(32))')"
./target/release/filmcraft --control 9886 &      # only for the bridge server
claude                                           # approve the project MCP servers when asked
```

To register the server by hand, or for another MCP client, use the absolute binary path:

```sh
claude mcp add filmcraft-headless -- /abs/path/filmcraft/target/release/filmcraft-cli mcp --demo
```

### Effect parameter replies

`effects.setParam` returns `{"keyframes": n, "param": id, "value": value}` on success.
The keyframe count is zero for a static parameter: this is a successful static edit,
not a failure. `param` identifies the edited parameter and `value` reports the accepted
value; a choice supplied by name is returned as its numeric option index. An animated
edit reports the value written at the requested time, rather than the static fallback.
For example, setting opacity `blend` to `"Screen"` returns
`{"keyframes": 0, "param": "blend", "value": 8}`.

When `with` lists other clips, `skipped` identifies each clip left unchanged and gives the reason.
An ordinary value edit skips an animated parameter on a companion clip outside the playhead.
This avoids adding an unintended keyframe at the nearest edge. Static parameters still follow the
edit. Use `keyframe: true` to key the nearest frame or set an explicit time with `time`,
`frame`, `seconds` or `timecode`.

`effects.setParam` and the keyframe commands `effects.addKeyframe`, `effects.setKeyframe` and `effects.moveKeyframe`
refuse a number outside the parameter's range, a mask's feather, opacity and expansion included: nothing changes; at a
keyframe that is already there, `effects.addKeyframe` removes it and doesn't look at `value`. A stored keyframe that is
already outside the range can still be moved in time with `effects.moveKeyframe`, without a `value` or with the one it
has, and `effects.setKeyframe` can keep that value while it changes something else.

`effects.addKeyframe` toggles: it returns `{"added": true, "mediaTime": t}` when it added a keyframe and
`{"added": false, "mediaTime": t}` when it removed the one already there; `mediaTime` is where the keyframe
is, to find it again. An explicit `time` keeps its place, outside the clip too, as in `effects.setParam`;
only the playhead (when no `time` is given) is held to the clip's last tick. `effects.deleteKeyframe`
returns `{"removed": true}` or `{"removed": false}` (no keyframe sat exactly at `mediaTime`).

Use the optional `interp` argument to set interpolation when `effects.addKeyframe` adds a key,
`effects.setParam` writes a new key, or `effects.toggleAnimation` seeds the first key. It accepts
`linear`, `bezier`, `autoBezier`, `continuousBezier`, `hold`, `easeIn`, and `easeOut`, ignoring case.
An unrecognized name uses linear. When `interp` is omitted, `effects.setParam` inherits the preceding
key's interpolation if there is one, provided the new key was inserted without `keyframe: true`. Other
new keys start as linear. Use `effects.setInterpolation` with `interpolation` to change an existing key.

### From an installed release

The release packages ship `filmcraft-cli` alongside the desktop app, so no build is needed:

| Install | CLI |
|---|---|
| Windows (MSI) | `%LOCALAPPDATA%\Programs\ArtCraft\FilmCraft\filmcraft-cli.exe` by default (`C:\Program Files\ArtCraft\FilmCraft\filmcraft-cli.exe` for an all-users install, under `Program Files (x86)` instead for the 32-bit build, or wherever you installed it otherwise), not on `PATH` |
| Linux (deb, rpm) | `/usr/bin/filmcraft-cli` |
| macOS | `/Applications/FilmCraft.app/Contents/MacOS/filmcraft-cli` (inside the app, wherever you put it), or the separate `filmcraft-cli-<version>-macos-<arch>.zip` release asset for use without the app |

```sh
# Windows (PowerShell), default install folder
claude mcp add filmcraft -- "$env:LOCALAPPDATA\Programs\ArtCraft\FilmCraft\filmcraft-cli.exe" mcp
# Linux, or macOS with the CLI unzipped onto PATH
claude mcp add filmcraft -- filmcraft-cli mcp
# macOS, the CLI inside the app
claude mcp add filmcraft -- /Applications/FilmCraft.app/Contents/MacOS/filmcraft-cli mcp
```

### Tools

| Tool | Modes | Purpose |
|---|---|---|
| `command_list` | both | every command: id, label, menu, shortcut, params, enabled now (`filter`, `enabled_only`) |
| `command_run` | both | run a command `{id, params}`; edits are undoable |
| `command_batch` | both | run several commands in order `{steps: [{id, params}], stop_on_error}` → `{completed, failed, results}` |
| `doc_inspect` | both | the project tree and the active sequence in one call (`project_inspect` + `sequence_inspect`) |
| `render_preview` | both | same as `render_frame` |
| `project_inspect` | both | bins and items with ids, types, durations; active sequence |
| `sequence_inspect` | both | the active sequence: tracks, clips (`start` / `end` and `sourceIn` / `sourceOut` in ticks, frames, `speed`, `reverse`: the clip plays its `sourceIn` to `sourceOut` stretch backward, `gainDb`), effects, transitions, markers (name and `comment`), playhead, selection |
| `media_import` | both | import files by absolute path (`paths`, an array; optional `bin`, `image_sequence`) |
| `render_frame` | both | PNG of the program frame at `seconds` (headless renders; bridge screenshots the Program monitor). Read-only: the playhead and selection are left as they were. Parallel bridge calls take turns, so each returns its own frame |
| `ui_inspect` | bridge | UI state: tool, workspace, panels, zoom, playback, fps |
| `ui_elements` | bridge | on-screen interactive elements with id, label and rect (`prefix` filter) |
| `ui_click` | bridge | click by `id` or `x`,`y`; `button`, `count`, `modifiers` |
| `ui_drag` | bridge | press–move–release between points or element ids |
| `ui_key` | bridge | key or shortcut: `Space`, `Cmd+K`, `Shift+Delete` |
| `ui_type` | bridge | type text into the focused field |
| `ui_screenshot` | bridge | PNG of the window or one `panel` |
| `ui_control` | bridge | call any control-channel method directly (`ui.set`, `ui.scroll`, `ui.timeline.locate`, …) |

Typical loop: `project_inspect` / `sequence_inspect` → get ids → `command_run` → `render_frame` or
`ui_screenshot` → look at the result → `edit.undo` if it's wrong.

On a long sequence, read one stretch at a time: `command_run` `sequence.inspect` with `from` / `to`
(ticks, or `{"seconds": n}`, `{"frame": n}`, `{"timecode": "…"}`) lists only the clips, transitions
and markers that touch that window; every track is still listed.

### Conventions

The server follows a few conventions that make it predictable for agents. They are not
FilmCraft-specific: the sibling craft apps' MCP servers can follow the same ones, so an agent that has
driven one app can drive the others.

- **Core tools.** `command_list`, `command_run`, `command_batch`, `doc_inspect` and `render_preview`
  work in both modes. The FilmCraft tools above stay as they are.
- **Titles and annotations.** Every tool has a `title` and the four MCP hints (`readOnlyHint`,
  `destructiveHint`, `idempotentHint`, `openWorldHint`), so a client can let the read-only tools
  (lists, inspects, renders, screenshots) run without asking and ask before edits. When you add a
  tool, set them in its `#[tool(...)]` attribute; a test checks every listed tool.
- **Strict arguments.** An unknown tool argument is a JSON-RPC `-32602` error that names it and the
  accepted ones (`unknown argument "filtr" for command_list; expected: enabled_only, filter`), not a
  silently ignored key. `command_run.params` goes to the command unchanged.
- **Errors.** A failing command is an `isError` result with the engine's message. A line that is not
  JSON gets a `-32700` parse error (id `null`) and the server keeps serving. A command that panics is
  reported as `internal error: …`, and the session stays usable.
- **Resources.** `filmcraft://document` (the project tree and active sequence, as `doc_inspect`) and
  `filmcraft://commands` (the command catalog, as `command_list`), both `application/json`. For MCP
  2026-07-28 clients such as current Claude Code, list and read results carry the `ttlMs` and
  `cacheScope` hints that revision requires.

### Long exports: progress and cancellation

`command_run {"id": "file.exportMedia", "params": {…, "wait": true}}` in headless mode blocks until
the file is written. It uses the MCP progress and cancellation utilities, so a client can show
progress and stop it:

- The export runs as the same background job `jobs.list` shows. The session is locked only for short
  polls, so other requests (`ping`, `doc_inspect`, `jobs.list`, …) are answered while it encodes.
- `file.exportMedia` with `wait: true`, an export job in `jobs.list` and each `export.queue.list`
  item carry `offlineMedia`: the offline items the export drew the placeholder for (see §2b), `[]`
  when none. The export itself still succeeds; deciding what to do about it is up to the caller.
- Every job in `jobs.list` carries `kind` (`export`, `quickExport`, `queue`, `preview`, `audioPreview`, or `other`). Every job and every encoding item of `export.queue.list` carries `etaSeconds`: the
  time left at the job's speed over the last 15 seconds, measured between the batches of frames it
  finishes and counting down in between, `null` until a second of progress has been measured (a
  loudness pass, a seek) and once it is done. The app shows it as `37% · 2:05 left` in the status
  bar, the Export queue and the Progress panel, each refreshed once a second.
- With `"_meta": {"progressToken": T}` on the `tools/call`, the server sends
  `notifications/progress` `{progressToken: T, progress: <frames done>, total: <frames>, message:
  <job status>}` at most every 100 ms while frames advance. Without a token it sends none.
- `notifications/cancelled` for the request stops the encode at the next batch (`jobs.cancel`),
  deletes the partial output (the movie, or the frames and caption sidecar written so far, and no
  other export's files beside them) and sends no response, as the MCP cancellation utility asks.
- Without `wait` the command returns `{job, path, poll: "jobs.list", cancel: "jobs.cancel"}` at
  once: poll `jobs.list` for the job's `kind`, `progress`, `etaSeconds`, `finished` and `result`, and stop it
  with `jobs.cancel` (`export.queue.list` lists the Export Queue only, not direct exports, #1544). Other exports (`file.exportFrame`, interchange formats, …) finish quickly and
  ignore the token.
- An image sequence (PNG, TIFF, DPX, ... stills) never writes the path it is given: `a.png` becomes
  `a000.png`, `a001.png` and so on. `file.exportMedia`, `export.quick` and the job's `result` then
  name the first still as `path`, the name `file.import` takes for the sequence, and the two commands
  add `lastPath`, the last still, and `basePath`, the name the stills are numbered from (a cancelled
  long export's clean-up removes only the stills numbered from `basePath` with the digits of
  `lastPath`, up to it). `filmcraft-cli export` prints the first and the last.
- `file.exportMedia`, `export.quick`, `export.resolve` and `export.queue.add` also return `warnings` (an array of
  strings, empty when none). If the default or explicitly selected In/Out range covers one
  sequence frame and at least one mark is set, the warning suggests `range: "entire"` (#3364).
  The export still succeeds, including with `wait: true` over MCP or the bridge. Explicit custom,
  work-area and entire-sequence ranges are unchanged and do not warn. Queue additions collect
  warnings from the newly added ranges. `filmcraft-cli export` (including `--queue`)
  also prints the warning on stderr and suggests `--range entire`; the warning does not change
  the exit status. Frame counts here use the sequence rate, even when the export rate differs.
- A finished export's `result` (`file.exportMedia` with `wait: true`, its job in `jobs.list`, each
  finished item of `export.queue.list` and `export.queue.add`) names the video encoder that ran in `encoder`: `"NVENC"` or `"VideoToolbox"`, or `"software"` for
  FilmCraft's own (absent for audio, image sequences and GIF). `hardwareEncoding: "auto"` asks for
  a hardware encoder but does not promise one: when it declines the export (two-pass VBR, HDR, MXF,
  no driver…) the software encoder runs, and `result.warnings` says so with the reason when there is
  one, e.g. `hardware encoding declined (NVENC: two-pass VBR); the software H.264 encoder ran`. The
  app logs the same line as a warning and shows it in Events after the job's "Finished" line, and
  `filmcraft-cli export` (with or without `--queue`) prints it on stderr.
- Bridge mode works the same way: the export runs as an app job (the app stays responsive and shows
  "Exporting… NN%" in its status bar) and the call returns when it is written, however long it
  takes. `filmcraft-cli --bridge … exec file.exportMedia … wait=true` blocks the same way.

### Export a Project bin

After splitting footage on the timeline, select each shot and choose **Clip ▸ Make Subclip**
to keep its source range. Use **Sequence ▸ Make Subsequence** to keep a timeline edit with its
effects and linked audio. Select the resulting items in the Project panel and choose
**File ▸ New ▸ Bin From Selection**. Scene Edit Detection can also create a bin of subclips.

Right-click the bin, or focus it and press **Shift+F10**, then choose **Send to Export Queue**.
The batch uses the current Export mode settings and Location. If no Location is set, it uses
the default export directory. Each media clip, subclip or nonempty sequence in the bin or its
sub-bins gets its own output name. FilmCraft uses the item's range and adds a suffix if the
name is already in use. Video formats require picture and audio-only formats require sound.
Open **Export** and choose **Start Queue** to render the jobs. If a file appears at a queued
destination before FilmCraft writes it, the job reports a conflict. **Retry** picks another
name when the old destination is occupied. A job that fails or is cancelled removes the caption
sidecar it wrote (in the browser, a sidecar already offered as a download cannot be recalled).
Choose another destination for any individual queue export whose output would overlap a queued
bin export. The status bar names each skipped item and the reason.

In the browser, each output is offered as a download. The browser's `/opfs` storage cannot
create files exclusively, as bin exports require, so a destination under `/opfs` is refused when
the batch is added; choose `/exports` instead. Without a `path`, the command uses the project's
folder, or `/exports` when the project is unsaved or stored under `/opfs`.

The equivalent command is `export.queue.addBin`. Pass `bin` from the Project tree, an optional
directory `path`, and the usual `preset` or export settings. Each item exports its own range, so
`range`, `ranges` and start or end times are refused. This works even when no sequence is open.
Pass `start: true` to start the queue immediately and `wait: true` to wait for it. The response
lists new queue IDs in `added` and gives the ID and reason of each skipped entry in `skipped`,
with its `name` when the item still exists. Unrenderable and empty bins return an error. For media clips and subclips,
`sourceItem` is the item's ID in the Project tree and `sequence` is the ID used in the export snapshot.

```sh
filmcraft-cli --project cuts.fcproj exec export.queue.addBin bin=14 path=renders preset="Apple ProRes 422 HQ" start=true wait=true
```

## 2. Control channel

`filmcraft --control 9886` (or `FILMCRAFT_CONTROL_PORT=9886`) listens on `127.0.0.1` only. Send one
JSON request per line and get one JSON reply per line. Set a fresh `FILMCRAFT_CONTROL_TOKEN` for the
desktop session as above; the CLI / MCP bridge must inherit the same variable. Raw requests must
send it in an `auth` request once per connection (replace the placeholder below). If the listener could not
start (port already bound, missing token), `ui.inspect` reports it under `control`; a bridge that
reaches another program's server names that instead of a parse error. Full setup and method table:
[control-protocol.md](control-protocol.md).

```jsonc
{"id":0,"method":"auth","params":{"token":"<FILMCRAFT_CONTROL_TOKEN>"}}
{"id":1,"method":"engine.commands"}
{"id":2,"method":"engine.execute","params":{"command":"file.openDemoProject"}}
{"id":3,"method":"engine.execute","params":{"command":"playhead.set","params":{"seconds":2}}}
{"id":4,"method":"engine.execute","params":{"command":"sequence.addEdit"}}
{"id":5,"method":"engine.execute","params":{"command":"effects.apply","params":{"effect":"Gaussian Blur"}}}
{"id":6,"method":"ui.elements","params":{"prefix":"tools."}}
{"id":7,"method":"ui.click","params":{"id":"tools.Razor"}}
{"id":8,"method":"ui.key","params":{"key":"Cmd+Z"}}
{"id":9,"method":"ui.screenshot","params":{"path":"/tmp/timeline.png","panel":"Timeline"}}
```

Replies look like `{"id":4,"ok":true,"result":{"cuts":2}}` or `{"id":7,"ok":false,"error":"…"}`.
Minimal client:

```python
import json, os, socket
s = socket.create_connection(("127.0.0.1", 9886)); f = s.makefile("rw")
def call(method, **params):
    f.write(json.dumps({"id": 1, "method": method, "params": params}) + "\n"); f.flush()
    return json.loads(f.readline())
call("auth", token=os.environ["FILMCRAFT_CONTROL_TOKEN"])
print(call("engine.execute", command="sequence.inspect"))
```

Notes:

- Time is in ticks (254 016 000 000 per second). Commands also accept `seconds`, `frame` or
  `timecode`.
- `sequence.addEdit` and `sequence.addEditAllTracks` cut on the nearest frame, as they do at the
  playhead: `seconds=3.5` in a 23.976 fps sequence cuts at frame 84. A video clip whose own edge is
  between frames is left whole, and not counted in `cuts`, when the cut would leave a piece of it
  shorter than a frame. Audio is still cut there.
- A track parameter (`track`, `audioTrack`) is a track id or a name such as `"V1"` / `"A2"`.
  Leaving it out picks the command's default track; naming a track the sequence does not have is
  an "invalid parameters" error, never a different track.
  In `timeline.place`, `track` is where the picture goes and `audioTrack` where the sound goes;
  an audio track given as `track` places the sound alone, on that track.
  The clip lands on the frame grid: its start and its end (`time + duration`) each snap to the
  nearest frame.
- `timeline.razor` and `captions.split` cut on the nearest frame, as the Razor tool does:
  `seconds=3.5` in a 23.976 fps sequence cuts at frame 84.
- `sequence.inspect` reports `durationFrames` as the number of frames, at the sequence's frame
  rate, that an Entire Sequence export renders: a sequence that ends partway through a frame
  counts that frame. An empty sequence is the exception: it reports 0, and its export renders one
  frame. When the sequence has video or audio, captions that run past the last clip are left out,
  so they count in `duration` (the timeline's length) but not in `durationFrames`; a sequence of
  only captions counts them. An export at another frame rate (the Animated GIF preset runs at 15
  fps) can render a different number of frames; `export.resolve` reports `frames` for the chosen
  settings and range. Entire Sequence ignores In and Out points. The default
  In/Out range takes in the Out point's frame when there is an Out point, captions past the
  media included, and a custom range ends where it says. With an In point past the media and no
  Out point, the export runs to the end of the captions, or for one frame when the In point is
  at or past their end.
- `engine.execute` also runs UI-only commands (`tool.razor`, `playback.toggle`,
  `window.workspace.color`, `window.panel.<name>`).
- A command that works on the selection is disabled ("no clips selected", "select a clip in the
  Project panel") until something is selected, unless the call names its targets under a key the
  command documents (`clips` / `clip` for timeline clips, `items` / `item` for project items):
  `clip.replaceFromBin {"clips":[12],"item":4}` runs with nothing selected and leaves the
  selection alone. Only the selection condition is answered by the named targets; every other
  one (an open sequence, a filled clipboard, the right kind of clip) still applies, and ids of
  nothing do not count. `command_list` / `engine.commands` keep reporting the selection's state.
- Element ids come from the previous frame. If an element is missing right after a layout change,
  the app retries on later frames before giving up.
- `timeline.move` takes linked partners along while Linked Selection is on: moving a picture
  clip moves its sound by the same offset (pass `"linked": false` to move only the listed clips).
  It returns `{"moved": [ids]}`, every clip that moved.
- Without a window, `filmcraft-cli run script.jsonl` (lines of `{"id":"…","params":{…}}`) runs the
  same commands headlessly. See §2b for the rest of the CLI.

## 2b. Command-line interface

Every command is also one shell call away. Options go anywhere; output is JSON; exit status is 0 on
success, 1 when a command fails and 2 on a usage error. `filmcraft-cli help`, `filmcraft-cli --help`
and `filmcraft-cli -h` print the reference and exit successfully.
If the reader of stdout closes the pipe early (`filmcraft-cli commands | head`), the CLI drops the rest
of its output but still finishes the work, saves included, and the exit status still reports
failures; any other stdout write error is reported and makes the status 1.

```sh
filmcraft-cli commands razor                     # find ids (add --json for machine output)
filmcraft-cli describe timeline.razor            # one command: menu, shortcut, params, enabled now
filmcraft-cli --demo inspect sequence            # project / sequence as JSON
filmcraft-cli --project p.fcproj --save exec timeline.razor seconds=3.5
filmcraft-cli --project p.fcproj exec effects.apply '{"effect":"Gaussian Blur"}'
filmcraft-cli --project p.fcproj exec markers.exportCsv path=review.csv
filmcraft-cli --project p.fcproj --save import a.mov b.wav
filmcraft-cli --project p.fcproj export out.mp4  # format from the extension; waits for the job
filmcraft-cli --project p.fcproj export out --preset "YouTube 1080p Full HD" --start 0 --end 10
filmcraft-cli export --list-presets prores       # built-in + user presets (--data-dir for another library)
filmcraft-cli --project p.fcproj exec export.queue.add preset="Apple ProRes 422 HQ" path=renders/ start=true wait=true
echo '{"id":"file.newBin","params":{"name":"Selects"}}' | filmcraft-cli --project p.fcproj --save run -
filmcraft-cli --bridge 127.0.0.1:9886 exec window.workspace.color   # the running app
```

`key=value` values are parsed as JSON when they can be (`3.5`, `true`, `[1,2]`), otherwise taken as
strings; dotted keys nest (`color.r=1`). `run` prints one JSON line per command
(`{"line","id","ok","result"|"error"}`) and stops at the first failure unless `--keep-going`.
`--save` writes back to `--project`; `--save-as path` writes elsewhere. A run that stops at a failed
line skips that save, so the lines that passed aren't saved either; it says so on stderr and exits 1.
With `--keep-going`, the lines that pass are saved and the exit status is still 1. Every line is read
before any runs, so a malformed line is a usage error (exit 2) with nothing run.

Runs that save over the project they opened take turns, so parallel scripts don't lose edits. Each
holds an OS lock on `.<name>.lock` next to the project from before it reads the file until it exits;
the next one says so on stderr, waits, and then edits what the first one saved. A run through a
symbolic link takes the lock next to the file the link points to instead, so it takes turns with
runs through the real path or another link too. A crash releases the lock, and the empty file left behind
is harmless. Only these CLI runs take the lock: the desktop app,
`mcp`, and a `file.save` line in a script run without `--save` don't. OS locks can also be unreliable
over network shares and synced folders. A lock file another user made, which this user can't
write, is locked through a read-only handle, so their runs still take turns. A lock file the run
can't open or create, for any reason, stops it before it reads the project, with exit 1 and nothing
saved. If the file opens but the file system won't lock it (one without locks), the run warns on
stderr and saves anyway.

Media that is offline when it is needed (the file is missing, was made offline, or can't be read)
renders as the "media not found" placeholder. `export` and `render` then name each such item on
stderr (`item 8 a.mp4 (missing): /path/a.mp4`) and exit 1 after writing the output, so a moved or
unmounted media folder doesn't pass as a good render. `--allow-offline` accepts the placeholder
frames: the warning stays and the exit status is 0. The export result lists the same items as
`offlineMedia` (`[{item, name, path, status, error}]`, `status` as in `media.status`: `missing`,
`offline` or `unreadable`), and `[]` when every clip it drew was online; check before exporting with
`exec media.status` or `exec media.findMissing`.

`markers.exportCsv {path}` exports all markers in the active sequence, including colours hidden
in the UI and markers outside In/Out, sorted by start then id. The UTF-8 CSV has a header and CRLF
records; quotes, commas and embedded newlines are escaped. Columns are Sequence, Marker ID, Name,
Comment, Kind, Color, Start Timecode, End Timecode, Duration Frames, Start Ticks, Duration Ticks,
Frame Rate (exact numerator/denominator), Author, and URL. Custom colors use canonical `#RRGGBB`;
preset Color uses the user's display label from Settings ▸ Labels. Timecodes include the sequence's start timecode and
drop-frame setting; End is exclusive, and a point marker's End equals Start. Duration Frames is
rounded down; tick columns preserve sub-frame timing (254016000000 ticks per second).
An empty sequence writes just the header. User text starting with a spreadsheet formula character
(`=`, `+`, `-`, `@`, including after whitespace) gets a leading apostrophe in the exported cell.
The export leaves the project, dirty flag and undo history untouched, works with locked tracks,
and uses the host's file service (atomic
on desktop, a download on web). It exports sequence markers only, not clip/source markers;
reports are limited to 100000 markers and a conservative 16 MiB output budget. Invalid timing or a
failed write reports an error. The menu opens the normal save dialog; cancelling writes nothing.

## 3. Verifying UI work

For any UI change, look at the result:

1. `cargo run --release -p filmcraft -- --control 9886`
2. Drive the feature through the control channel or the MCP bridge: commands, then clicks and drags
   by automation id.
3. Assert on `ui.inspect`, `ui.elements` and `sequence.inspect`.
4. Take `ui.screenshot` (the whole window and the panel you changed) and open the PNG.

Screenshots you commit must follow [standards/clean-room.md](https://github.com/storytold/craft-contrib/blob/main/standards/clean-room.md): FilmCraft only, openly licensed
media, sidecar and `ATTRIBUTION.md` entry.

# Part 2: developing FilmCraft

## 4. Orientation, in this order

1. [AGENTS.md](../AGENTS.md): the shared rules and the facts about this repository.
2. [contributing.md](contributing.md): setup, checks and commits.
3. [ROADMAP.md](../ROADMAP.md) for the summary, then [gaps.md](gaps.md) (the ranked shortfalls) first,
   [target-app-parity.md](target-app-parity.md) and [roadmap.md](roadmap.md) (milestones, current focus).
4. [architecture.md](architecture.md), then the README and tests of the crate you'll touch.
5. [contributing.md](contributing.md) (how to add things, gates) and [testing.md](testing.md).

Maintainers also keep a local planning folder, `plan/`. It is gitignored and not in the repository,
and holds the task-level plan, the status file and behaviour reference notes. If you don't have it,
everything you need to contribute is in the public docs above. Ask a maintainer for a task id.

## 5. Autonomous work loop

1. **Orient.** Pick the next task: the next unchecked task in the maintainer status file, or an open
   [gaps.md](gaps.md) entry. Prefer those gaps (stability, `.prproj`, camera media, measurement,
   hardware, Windows/Linux) over adding more checklist items. Read the relevant
   architecture section and crate README.
2. **Plan tests first.** Write down the acceptance test before writing code.
3. **Implement and test.**
4. **Verify.** Run the checks for the crates you changed (contributing.md §3). For UI work, run the app with `--control`, drive it
   and look at the screenshots (§3).
5. **Record.** Update the crate README (behaviour decisions, test results, limitations) and
   the progress docs when a milestone moves (ROADMAP.md, docs/roadmap.md, the relevant parity doc
   and gaps.md, with their timestamps). Commit as `M<n>.<k>: …`, then move on to the next task.

For parallel agents, use one git worktree and one `CARGO_TARGET_DIR` per agent, and keep each crate
with one owner ([contributing.md §5](contributing.md#5-parallel-work-several-agents-or-worktrees)).

## 6. Decision rules

Don't block on choices you can make yourself:

- **Behaviour.** Match the publicly documented and observable behaviour of professional editors
  (help pages, published shortcut lists, using the app). Never inspect application internals
  ([standards/clean-room.md](https://github.com/storytold/craft-contrib/blob/main/standards/clean-room.md)). If behaviour is undocumented, choose what editors most commonly
  expect and record the choice in the crate README.
- **Ask a human only about:**
  - licences outside the allowlist;
  - spending money;
  - publishing or pushing;
  - personal data;
  - destructive git operations;
  - anything AGENTS.md leaves unclear ("when in doubt, leave it out").

## 7. Definition of Done

A feature is done when:

- [ ] its command(s) are registered with label, menu path, shortcut (if any) and a parameter doc;
- [ ] tests cover its behaviour per [testing.md](https://github.com/storytold/craft-contrib/blob/main/standards/testing.md), including undo/redo and the disabled case where they apply;
- [ ] the UI is wired: menu, panel control and shortcut;
- [ ] every new interactive widget has an automation id;
- [ ] you have driven it through the control channel and reviewed a screenshot;
- [ ] the checks for the crates you changed pass, and new assets have sidecars;
- [ ] the crate README and the progress docs (ROADMAP.md, docs/gaps.md, the parity docs) are updated where relevant;
- [ ] it is committed with its task id.

### Reporting progress honestly

ROADMAP.md and [target-app-parity.md](target-app-parity.md) keep two numbers: **feature breadth**
(does it exist?) and **ready for real work** (does it hold up?). When you update either:

- say how a number was obtained: *measured* (a test, a diff, a benchmark you ran) or *estimated*;
- count an approximation, a stub or a partly wired setting as such, never as done;
- record known bugs and limitations in the crate README and [gaps.md](gaps.md), not only
  what works;
- benchmarks state the machine, the load average and before/after on the same build;
- don't raise a percentage without evidence a reviewer can rerun.

### Add Colored Marker commands

Markers ▸ Add Colored Marker has one command per marker color, `markers.add.<color>`
(`markers.add.violet` … `markers.add.yellow`, the 16 label colors), so each color can have
its own key in Edit ▸ Keyboard Shortcuts. They ship unbound. Each runs `markers.add` with
its color: it adds at the playhead of the active sequence, or to the Source clip with
`target:"source"` (a bound key does this when the Source monitor has focus), takes the same
`time`, `name`, `comment`, `author` and `durationFrames`, and is one Undo step. A `color`
other than `null` is an error (`null` is the same as leaving it out); use `markers.add` to
choose any color. Through `engine.execute` they always add a marker. From a key, a button or
the menu, on a frame that already has a marker, they open that marker's Edit Marker dialog
instead, as Add Marker does. The menu items, `shortcuts.list` and
`shortcuts.get` use the label names from Settings ▸ Labels; the Edit ▸ Keyboard Shortcuts dialog
names the built-in color (its command names come from the shortcut catalogue).
`markers.add` keeps its own key and its Green default.

### Marker authors and custom colors

`markers.add`, the range/chapter/Flash Cue marker commands, and `markers.edit` accept
`author` (text, at most 1024 UTF-8 bytes without control characters) and `color` (an
existing label name or six hex digits, optionally prefixed with `#`). Commands and CSV
report custom colors as uppercase `#RRGGBB`. Omitting either property while editing
preserves it; `author: null` also preserves the author, `author: ""` clears attribution,
and choosing a preset clears custom color.
The source-target variants of Add/Edit accept the same properties. Inspect reports
include `author` and the effective `color`.

`markers.edit` also accepts `kind:"comment|chapter|segmentation|webLink|flashCue"`.
The editor's visible Type radio group (`markerProperties.kind`, with choices
`markerProperties.kind.<kind>`) applies type changes with the other fields in one Undo
step. The form dialog follows Name, Author, Time/Duration, Notes, then grouped Color
and vertical Type choices. The editor offers Comment, Chapter, Segmentation and Web Link;
existing legacy marker types are retained unless explicitly changed. Footer buttons follow the
platform order and size to their content; the form's OK button saves the draft.
It retains the same sequence/source owner.
Notes scroll within a bounded field. Time and Duration accept only digits and colons
in `HH:MM:SS:FF` form (three frame digits at 100 fps or higher); OK is disabled for incomplete or invalid timecodes.
Unchecked Duration ignores its draft value and saves a point marker with zero duration.
Text fields use normal text editing shortcuts and their own Undo/Redo history.

Previous/Next (`markerProperties.previous`, `markerProperties.next`) save valid changes
to the current marker as one Undo step, then open its neighbour in chronological order
with marker ID breaking time ties. Navigation stays in the original sequence/source view,
even if another is opened. Unchanged navigation adds no Undo step; invalid drafts remain
open without moving or changing the project. Ends disable the corresponding button.
Cancel discards only the current draft; edits saved by earlier navigation remain undoable.
These controls change the editor, without redirecting another sequence/source playhead.

Web Link markers show a separate URL field (`markerProperties.url`) and an explicit
Open Link button (`markerProperties.openLink`). Notes remain independent. `markers.edit`
accepts `url` (an absolute HTTP(S) address, up to 8192 UTF-8 bytes, no control characters
or embedded credentials); an empty string clears it and omission/null retains it.
The URL is retained across type changes. Opening uses the existing browser service
and never occurs during playback, seeking, project load or Undo/Redo. URLs survive
project/OTIO round trips and appear in a separate CSV column; other interchange formats
report URL loss. Imported addresses are checked again before opening.

`colors.addCustom {color:"#RRGGBB"}` saves a reusable project-local marker/clip swatch (maximum 64). Duplicate colors are no-ops. Palette additions are independently undoable from marker edits.
Interchange imports fill missing names on existing swatches while preserving target names,
even when the palette is full. Formats that cannot retain the saved palette warn about its
loss even if none of its colors are assigned; FilmCraft projects and OTIO retain it.
An OTIO collection unions its timelines' saved palettes in encounter order, preserving the
first valid name and filling missing names for retained colors. Empty later palettes do
not clear earlier colors. Colors beyond the project's 64-entry limit produce a warning.

`edit.label` also accepts a hex `label` and `saveColor:true` to save and apply a custom clip color atomically. Markers and clips share the unchanged sixteen clip presets; Red, Orange, Cyan and Pink are aliases for Rose, Mango, Teal and Magenta.

Adding a marker stays immediate and does not open an editor. The dialogs described here are
marker editing controls, opened explicitly for an existing marker.
If a command changes or removes that marker while its editor is open, the editor and its
native color session close with a status message; reopen it to edit the current values.
Changes to other markers do not discard the draft.

Range markers split their flag vertically, placing the left half at the start and the right
half at the end in the Timeline, Source, and Program rulers. Both ends retain the marker's
identity for editing; `timeline.markerEnd.<id>`, `source.markerEnd.<id>`, and
`program.markerEnd.<id>` expose the end flags to automation. Point markers keep their whole flag.

Color dialogs and form color rows host the framework `ColorPicker`, whose value-based `show`
includes a SystemPanel row where available. The `<prefix>.native` button opens the system panel;
`<prefix>.hex` edits the opaque color. Live changes affect the draft until its owning dialog
applies them. Inline value wells use `ColorPopover`, with alpha only for values that carry it,
such as gradient stops.

### Finding markers across the project

`markers.find {text?, in?, caseSensitive?, color?, kind?}` lists the markers of every sequence,
every media item and every clip on a timeline, not only the open sequence or source. `text`
matches the name or the comment (`in:"all"`, the default), or only one of them
(`in:"name"`, `in:"comment"`); it ignores case unless `caseSensitive` is true. `color` takes a
preset name or `#RRGGBB`: a preset matches markers of that preset without a custom colour, and a
hex value matches that exact custom colour. `kind` is `comment`, `chapter`, `segmentation`,
`webLink` or `flashCue`, the same names each result's `kind` uses. Every filter given must match, and no filter lists every marker of the
project. Results come in Project panel order; a sequence lists its own markers, then those of
its clips. A subclip shows its media's markers, so they are listed once, under the media item.

Each result has `marker`, `start` and `duration` (ticks), `name`, `comment`, `kind`, `color`,
`author`, `url`, `ownerName`, `clipName` for a clip's marker, and `owner` in the form
`markers.goTo` takes. `markers.edit` and `markers.delete` take the sequence and source forms;
they don't edit a clip's markers yet.

| Marker | `owner` | `start` is |
|---|---|---|
| sequence marker | `{"target":"program","sequence":id}` | sequence time |
| clip marker of a media item | `{"target":"source","item":id}` | media time |
| marker of one clip on a timeline | `{"target":"clip","sequence":id,"clip":id}` | the clip's media time |

`markers.goTo {...owner, marker}` opens the owner and puts the playhead on the marker's start:
a sequence marker opens its sequence in the Timeline, and a media item's marker opens the item
in the Source monitor. A clip's marker opens the sequence at the frame where the clip shows the
marker's media frame; when the clip's In or Out point has trimmed that frame away, the command
fails and says so.

Edit ▸ Find… has a Markers scope (`edit.find {scope:"markers", text, in, caseSensitive, color, kind}`)
over the same search. Find goes to the first match and Find Next to the next one, opening each
marker's sequence or source in turn. A match that can't be shown (a clip's marker trimmed out of
the clip) reports why, and the next Find Next moves past it. A colour or kind alone is enough to
search. The scope searches for one text that the name or comment contains: it refuses a second
non-empty row and any operator but `contains`. In the dialog, `find.scope.markers` chooses the
scope, `find.markerIn.<all|name|comment>` the field, `find.markerColor` the colour (the presets, the
project palette, then up to 64 more custom colours that markers use outside the palette) and
`find.markerKind` the kind; `find.row.0.text` and `find.caseSensitive` are shared with the other
scopes.
