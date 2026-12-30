# Project files

FilmCraft projects are `.fcproj` files: UTF-8 JSON with an explicit schema version. Reading and
writing them is `crates/format` (`filmcraft-format`); the engine's `file.*` commands use it.

## Format

```json
{
  "format": "filmcraft.project",
  "schema_version": 22,
  "generator": "FilmCraft 0.12.0",
  "project": { "name": "…", "settings": { … }, "root": { … }, "items": { … }, "next_id": 48 },
  "view": { "open_sequences": [21, 50], "active_sequence": 50, "sequences": { "21": { "pps": 40.0, "scroll": 0.0, … } } }
}
```

- `schema_version` is the version of the whole document. This build writes
  `filmcraft_format::SCHEMA_VERSION` and reads every version from 1 up to it.
- `project` is the serialized `filmcraft_project::Project` (bins, media clips, sequences, tracks,
  clips, effects, keyframes, markers). Media is referenced by path, never embedded.
- Files are written compact (no indentation). A 2,000-clip project is about 1.4 MB.
- `view` (optional) is what was open when the project was saved: the Timeline's sequence tabs in
  order, the active one, each sequence's zoom, scroll and track heights, and each sequence's
  playhead (`filmcraft_project::ProjectView`). It is beside the project, not in it: it is not part of the
  edit, never an undo step, and changing it does not mark the project as changed. Opening a
  project restores its sequence view when the Timeline preference "Restore open sequences when opening projects"
  is on. Lined Script independently restores its open tabs in order and its active tab. In
  `script_tabs`, a null tab ID represents Help. Help edits live only in memory. Older builds
  ignore unfamiliar view fields. On load, FilmCraft drops missing or mismatched tab IDs, clamps
  view values to their supported ranges, and snaps each playhead to a frame of its sequence.
  A project with an unreadable or missing view opens on its first sequence and the Help script.
- A coordinate of an effect's point parameter may be `null`. Point parameters use NaN for "auto"
  (the frame centre, or the source centre for `anchor`), and JSON writes NaN as `null`; it reads back
  as "auto". Placing a clip resolves these points at once. An interchange import resolves them
  too, except the `anchor` of a clip whose media file was not found. That one stays "auto", and
  the renderer centres it, until Link Media (`media.relink`, `media.autoRelink`) reads the file
  and with it the real picture size; a file that merely comes back at its old path does not
  change it. `null` anywhere else is a damaged file.

### Light Leaks in older projects

New Light Leaks effects draw two animated washes, a drifting band and a diagonal streak.
They start with muted violet and cyan, Intensity 100%, Direction 60°, Scale 100%, Speed 1
and Screen blending. Set Speed to 0 to hold the pattern still.

An effect saved with the older noise pattern keeps that look. Reset restores its original
orange and pink colours, 70% intensity and 30° direction. To switch to the new look,
remove the old effect and apply Light Leaks again.

Use a FilmCraft project or OTIO to keep the older look when moving a sequence.
FCP7 XML and FCPXML load Light Leaks with the new washes on reimport.
FilmCraft warns on export when this will change a saved effect.

### Reuse work from another project

Choose **File ▸ Import…** and select a `.fcproj`, or import it from the Media Browser.
Its bins and items appear in the current Project panel bin. Open an imported sequence from
that panel to edit its existing tracks, effects, transitions, keyframes, and graphics.
The current project's name, settings, notes, and open tabs stay in place. Each imported
project is one undo step.

FilmCraft reads media and proxy paths relative to the source project. It references the
original files in place. Missing originals and proxies are listed under File ▸ Link Media….
The source project file and its media are left untouched.

Use `file.import {paths: ["source.fcproj"], bin?}` through automation or
`filmcraft-cli --project destination.fcproj --save import source.fcproj` from the shell.
The result lists new timeline IDs in `sequences`. Each native-project entry under
`documents` includes `path`, `items`, `sequences`, and `missingMedia`.

### Schema history

| Version | Since | Shape |
|---|---|---|
| 1 | M0 | the bare `Project` object with a `"version": 1` field |
| 2 | M11.1 | the envelope above; the project's own `version` field is gone |
| 3 | M10.2 | graphic clips (`ItemKind::Graphic` with text/shape layers); a no-op step for older data |
| 4 | M7.4 | Essential Sound: clip audio types and settings; no-op step |
| 5 | M8.8 | colour management: working space, Interpret Footage colour space, LUT library; no-op step |
| 6 | M11.7/M11.9 | media identity fingerprints, ingest settings; no-op step |
| 7 | M5.5 | effect masks: `masks` on effect instances with keyframable Bézier `Path` values; no-op step |
| 8 | M12 | multi-camera source sequences and clips, merged clips; no-op step |
| 9 | M10.5 | transcripts of media items (`project.transcripts`); no-op step |
| 10 | M3.10 | clip time interpolation, Hold Filters, Field Options, audio source channels, Modify ▸ Audio Channels map, subclip Restrict Trims; no-op step |
| 11 | M3.11 | search bins (`project.search_bins`), Flash Cue markers, Project Settings safe areas, capture format and scratch disks; no-op step |
| 12 | M10.7 | graphics design data: `TrackItem::graphic` (roll / crawl, responsive time, template link), `EffectInstance::layer` (layer uid, per-character styles, responsive pins), `project.source_graphics`; no-op step |
| 13 | Multi-stream audio | `MediaInfo::audio_streams` and `TrackItem::audio_stream`; older `audio` objects load as stream zero, missing clip indices default to zero; no-op step |
| 14 | Narrations | Text-to-Speech narration data; existing projects need no changes; no-op step |
| 15 | Project notes | Project notes default empty; no-op step |
| 16 | Marker and custom colors | Marker authors, custom marker/clip colors and named project palettes; existing presets remain unchanged and new fields default empty; no-op step |
| 17 | Marker URLs | Marker URLs default empty; older builds refuse v17 instead of silently discarding saved URLs; no-op step |
| 18 | Camera raw Source Settings | Media items store white balance, exposure, highlights, demosaic quality and output colour space in `Interpretation::raw`. Absent settings use the values from the footage. Builds from before the craft-libs pin move also wrote Script items as v18; those files upgrade normally; no-op step |
| 19 | Script items | Preserves screenplay rows, linked takes, marks, and independent thumbnail positions. Existing projects need no data rewrite; no-op step |
| 20 | Mask colour ranges | Effect masks may carry a colour range; existing masks have none, and older builds refuse v20 instead of silently dropping saved colour ranges. This build keeps a mask's colour range as read and writes it back unchanged, but does not apply it yet; no-op step |
| 21 | MXF components | MXF audio and picture components may have independent identities and paths; earlier media references, Script items, RAW settings and mask colour ranges keep their representation; no-op step |
| 22 | Discrete 7.1 audio | Audio tracks, clip channel formats and a sequence's `audio_master` may be discrete 7.1 (`"Surround71"`, WAVE order L, R, C, LFE, Lrs, Rrs, Ls, Rs); existing layouts are unchanged, and older builds refuse v22 instead of failing on, or dropping, the new layout. This build has no 7.1 track yet: it refuses to open a file that uses `"Surround71"` (an unknown channel layout) rather than drop it, and an interchange 7.1 track comes in as stereo, with a warning in the import report; no-op step |

### Layer compositing documents

`project.compositing` maps a timeline clip id to its layer-compositing document (a small
EffectCraft project JSON; see [compositing.md](compositing.md)). It is an optional field with no
schema step: files without it open with none, and older builds ignore it when saving (their
files would drop the documents). Undo snapshots, autosave and project folder mode keep it.

A standalone **composition item** is a sequence item whose optional `composition` field holds
`{document, background, duration, linked?}` (`Sequence::composition`; `linked` is the optional
EffectCraft `.ecproj` path, file stamp and relative-path map for a linked composition, see
[compositing.md](compositing.md)). It uses the same EffectCraft document format as
`project.compositing`, is optional and skipped when absent, and needs no schema step: older builds
read the item as a plain sequence and ignore its layers; newer builds keep it through save/open,
undo and project import. FCPXML/OTIO/EDL interchange does not carry the document (only the
sequence's tracks).

### Graphic styles and linked palettes

`project.graphic_styles` (`[{id, name, kind, params}]`) and `project.palettes`
(`[{id, name, colors: [{id, name, color}]}]`) hold reusable graphic styles and colour palettes;
`EffectInstance::layer.palette_links` maps a layer colour parameter to a palette slot. All are
optional fields skipped when absent, with no schema step: older builds ignore them and their
files drop them, while this build keeps them through undo, autosave and project folder mode.
See [graphics.md](graphics.md#graphic-styles-and-linked-palettes).

### Releases

Which released FilmCraft reads which schema. A release refuses a project written in a newer schema
(see [Newer files](#newer-files)) and opens every older one.

| Release | Writes | Reads |
|---|---|---|
| 0.21.0 | v19 | v1 to v19 |
| the next release after 0.21.0 | v22 | v1 to v22 |

**After 0.21.0, projects are saved in schema v22.** Projects saved by FilmCraft after 0.21.0 need
that version or a later one: FilmCraft 0.21.0 and earlier refuse them with "this project was saved
by a newer version of FilmCraft (project schema v22); this build reads up to v19. Update FilmCraft to
open it." They do not open part of the file. Older projects open and upgrade as before. The first
save over an older project keeps the original next to it as a backup (see below). The backup keeps
the original's schema, so FilmCraft 0.21.0 can open it only when that schema is v19 or earlier.

### Migrations

Older files are upgraded on load, in memory, by a chain of single-step functions
(`filmcraft_format::MIGRATIONS`, where entry *i* upgrades v*i+1* to v*i+2*). Each step rewrites the JSON
document; after the last one the result is deserialized into the current model. To change the schema:

1. add a function `vN_to_vN1(doc: Value) -> Result<Value, String>` and append it to `MIGRATIONS`
   (`SCHEMA_VERSION` follows automatically);
2. add a small hand-made fixture of the old shape to `crates/format/tests/fixtures/` and a test that it
   loads;
3. never edit a migration that has shipped.

Fields added with `#[serde(default)]` don't need a migration: missing values take their defaults.
But when new data would make the file unreadable to an older build (a new enum variant such as
`ItemKind::Graphic`, a new required shape), bump the schema with a no-op step so older builds refuse
the file with the message below instead of failing with a parse error. Do the same when an older
build would load the file but silently drop new fields on its next save.

When you open an older file FilmCraft says so ("Upgraded project from schema v1 to v2"). The file
on disk is unchanged until you save. The **first save over it** keeps the original next to it as
`<name> (schema v1 backup).fcproj`, so an older FilmCraft can still open your work.

### Newer files

A file with a `schema_version` newer than the build supports is **refused**, not half-read:

> this project was saved by a newer version of FilmCraft (project schema v12); this build reads up to
> v11. Update FilmCraft to open it.

Reading it partially and saving it back would silently drop whatever the newer version added.

## Developer project-folder converter

For a local trial, start the desktop editor with
`filmcraft --experimental-project-folders edit-folder/project.fcmod` after packing a copy
as shown below. File → Open (All files) and the `file.open` command accept the same
manifest with this flag. Save publishes changed records and a new manifest together.
Another writer changing the revision blocks the save. Save As switches to a standard
`.fcproj`, and Save a Copy leaves the folder open. Use a destination outside the folder.

During editing, crash recovery writes a local checkpoint. The first checkpoint records
every item. Later checkpoints append changed items, metadata and an index, periodically
compacting into a new file. Recover through FilmCraft, keeping the whole recovery
directory together. Its `snapshot.fcproj` is a versioned pointer for these sessions,
so a previous build cannot open the draft.

By default, periodic auto-save versions are full standard projects inside the folder’s
`Auto-Save` directory. Allow space for those versions when copying a folder. The option to also save the current
project never replaces a folder manifest. A recovered draft opens without a save path
so it cannot overwrite a newer revision. This trial loads the whole project into memory
and keeps the current project size limit. It does not enable shared editing.

Use the native `project_folder` example to split a saved project into a new directory or
rebuild a standard project file from that directory. Both destination parents must exist.
The example is a command-line wrapper around `filmcraft_format::project_folder`, which is
built for native targets only.

```sh
cargo run -p filmcraft-format --example project_folder -- pack edit.fcproj edit-folder
cargo run -p filmcraft-format --example project_folder -- unpack edit-folder restored.fcproj
```

Use `project_folder inspect FOLDER` to list the current revision, sequences and other items.
For the current schema, an unreadable item is listed as unavailable. The editor refuses to
open an incomplete folder for writing. You can still use `rescue` with the printed revision
and sequence ID to recover an intact cut and its sources into a new file. A readable
sequence can depend on an unavailable source, in which case rescue fails. Older schemas
still require the whole project for migration.

Each bin and project item (including each sequence) has its own JSON record. The
`project.fcmod` manifest maps stable project IDs to filenames. Each filename is the
lowercase SHA-256 digest of its contents. A separate record retains the project envelope,
view, and item inventory. Bin order, unfiled items and extension fields survive conversion.
The converter also carries camera RAW settings at `interpret.raw` through pack and unpack.
The experimental folder editor keeps those settings when saving changed items.
Packing an older supported standard project applies the ordinary in-memory schema migrations.

The converter rebases relative original-media and proxy paths against each destination
document so offline media can still be relinked. It reads only project data. Media files
stay where they are. When a Windows network share and the destination are on different
volumes, the converter can retain an absolute UNC path. FilmCraft still applies its network
access rules when it opens media. Moving a completed folder later can change what its relative paths
resolve to, just as moving a standard project can.

Packing reserves a fresh directory, reads the records back, reconstructs the project with
FilmCraft's standard reader, and publishes the manifest last. An interruption can leave
records in the new directory. A folder without a manifest is incomplete. Retry packing
the original project into a fresh destination. Unpacking checks every referenced digest
and record ID before publishing a new standard file. Both commands refuse occupied
destinations and keep their inputs intact.

Both supported folder layouts accept at most 100,000 bin and item records, a 16 MiB manifest,
and 256 MiB of combined record data. A standard input or export must also fit FilmCraft's
ordinary project size limit.

### Incremental saves

`project_folder checkout FOLDER NEW_FILE.fcproj` exports the current snapshot and prints
its revision digest. Edit the exported file, then run
`project_folder save FOLDER BASE_REVISION EDITED.fcproj` with that digest. A successful
save prints the next digest. An unchanged save returns the same digest. A stale or busy
writer gets an error and retains its edited file. A stale writer can check out a fresh
snapshot before reapplying its edits.

On a local filesystem the writer holds an OS lock across the revision check and commit.
The lock file stays in the folder so later writers lock the same file.
Changed records and the previous manifest are written first. Replacing the current manifest
commits the entire edit, including moves between bins. Changed bin and item records acquire
an internal UTC edit time and revision number. Imported edit times start unknown.
The first changed save upgrades the folder to layout version 2, which retains its previous
manifests by digest. Each save still reads and validates the complete project. Shared
filesystem locking requires separate qualification.

### Editor sessions

`filmcraft_format::project_folder::FolderSnapshot` is an editor's open folder. `open` checks
every record. `save` takes the project as last saved and as it is now, and writes only the
records that differ, so an editor can save or discard one bin's changes on their own. Unknown
fields of an edited record are kept where possible. A changed list is replaced whole unless each
of its elements has an ID of its own, so editing one of a clip's effects also drops the unknown
fields of the others. If keeping them would make the record unreadable, or read as something
other than the edit, the record is saved without any of them. `while_current` runs a step with
other writers locked out, if the folder is still at the revision the editor has.
The first edit to a folder in an older schema rewrites all of its records in the current one.

`save_transfers` saves one side of a sequence moved between bins:

- **The destination alone.** The sequence keeps its ID there, and whatever plays it follows
  the saved cut. The source bin's record isn't rewritten. Until that bin is saved, its entry
  reads as a copy of the cut as it was. The copy is a new sequence, saved in its own record: it,
  its tracks, clips, markers and transitions have new IDs, and it has only the fields this build
  knows. The manifest's `copies` hold which entry it stands for.
- **The source alone.** The revision keeps the cut as it left, in its `moves`. `rescue` and
  `restore-copy` take that cut's digest in place of a historical revision, and
  `project_folder move-backups FOLDER` lists them, newest first: revision number, source bin,
  destination bin, sequence, the revision that last saved it there, and the cut.

Builds from before these fields refuse a folder that has them, rather than save without them.

### Crash-recovery checkpoints

`CheckpointStore` writes checkpoints of a project that has unsaved changes, in a directory that
belongs to one editing session. It isn't part of a project folder: a checkpoint publishes nothing
to one, and needs nothing from one. The first checkpoint writes the whole project. Each later one
appends the items that changed, the rest of the project if that did, and an index of where all of
them are. Then the editor stores where the checkpoint is, such as in its recovery journal, and
`load_checkpoint` reads it from there after a crash. Until that is stored, the checkpoint before
is the one to recover, and it is still whole: nothing in the file is ever written over. When most
of the file is out of date, the next checkpoint is a whole one in a new file. The old file goes
once the new checkpoint is stored.

### Recover a sequence

Run `project_folder history FOLDER` to list revision numbers and digests, newest first.
Use `project_folder restore-copy FOLDER BASE_REVISION HISTORICAL_REVISION SEQUENCE_ID`
to add the old cut alongside the current one. The result prints the new project item ID
and revision. The copy goes into the current cut's bin, or the root if the original
was removed. The copy's tracks, clips, markers and transitions get new IDs, so editing
one cut never changes the other. Existing media and nested sequences keep their IDs. If a
required source is missing or changed, one deleted before that revision is back, its attached data
changed, or the project LUT library differs, use `rescue` to export the historical cut as a separate project. Sources
saved again by the editor without changes still count as unchanged.

`project_folder rescue FOLDER HISTORICAL_REVISION SEQUENCE_ID NEW_FILE.fcproj` writes
a standard project with the selected cut, its transitive sources and a fresh root bin.
It follows subclips, nested sequences, multicam angles and merged sources. File-backed
media and proxy references are rebased to the destination. The root manifest, requested
history chain, envelope and required item payloads must still be readable. Unrelated bins
and items can be missing. This command leaves the damaged folder available for further
recovery. Keep a separate backup for loss of the underlying volume.

### Earlier versions

In a local folder opened with `--experimental-project-folders`, right-click in the Project
panel and choose **Sequence Recovery**. Choose a saved version, click **Browse**, then
select a sequence and click **Restore Copy**. FilmCraft adds an undoable copy named
with “(Recovered)” in the original sequence’s current bin, or at the root if the
original has been deleted. Review the copy and save to keep it. If a source or the
LUT library has changed, use `rescue` to recover into a separate project instead.

Use **Bin Backup Limits** in the same menu to allow or disable cleanup and set both
limits. Applying limits leaves existing saves intact. Choose **Preview Backup Cleanup**
to see how many saves would be retired and how many unused records would be deleted.
Confirm only if you no longer need those saves. Cleanup runs in the background. If the
history or limits change before cleanup begins, preview again. These limits apply to
saved bin history, independently of Auto-Save files and crash recovery checkpoints.

Every save keeps the version it replaces. To stop them piling up, a folder has a limit on its bin
backups. A save makes one of each bin it changes: the bin as it was before. A save that changes no
bin, only project settings for example, makes one of the root bin. The default limits are 2,000
backups of all bins together and 2,000 of any one bin. `set_retention_policy` changes them or turns
cleanup off.

`clean_up` (or `project_folder clean-up FOLDER`) brings a folder past a limit down to 90% of
it. It retires the oldest versions, and deletes the records that only they use. A version that
backs up several bins stays while any of them is within its own limit, so another of them can
keep more than that. `history` leaves retired versions out, and `rescue` and `restore-copy`
refuse them. These always stay, and don't count:

- the live version, and those kept with `keep_version`
- the cuts that moved sequences can be recovered from
- what a move that is only half saved relies on (`TransferSave::pending_sources`)

`recovery-retention.json` in the folder holds the limits and which versions are retired. It is
written before any record is deleted, so a cleanup that was interrupted can be finished by the
next. One runs beside an editor: it takes the writer lock for moments at a time, and a save waits
up to a second for that. If the live version is damaged, or a version that should stay has records
missing, nothing is deleted, as an older version may be the only whole one. Manifests of retired
versions stay in the folder.

## Saving is atomic

Every write of a project file, auto-save, recovery snapshot or preferences file goes through
`filmcraft_format::atomic_write`:

1. write the bytes to a hidden temp file in the **same directory** (`.<name>.<pid>-<n>.tmp`);
2. `fsync` the temp file;
3. rename it over the target (an atomic replace on every supported OS);
4. `fsync` the directory so the rename itself is durable.

When both file and directory sync complete successfully on a filesystem that supports durable sync,
a crash, `kill -9` or power cut after the save leaves either the complete old file or the complete
new one. Some writable network filesystems, including some macOS SMB shares, support atomic
replacement but explicitly do not support durable file sync. FilmCraft still performs the atomic
rename there so an ordinary save is not refused, but the filesystem cannot guarantee which bytes
survive a sudden power loss. Failures before the rename remove the temp file and leave the old file
untouched. A directory-sync failure after the rename is treated as best-effort: the new file remains
published, and the old file is no longer present at the target path.

An auto-save is always a new file, so it is renamed to its name only if nothing has that name yet.
exFAT on macOS can't do that in one step: there FilmCraft first claims the name with an empty file,
and a crash in between leaves that empty file. One left in a project folder doesn't stop later saves.

Atomic writes keep the file whole, but they don't merge: of two sessions that opened the same project,
the one that saves last replaces what the other saved. `filmcraft-cli --save` runs take turns on a lock
to avoid that ([agents.md](agents.md)); the desktop app and `mcp` sessions don't.

A save through a symbolic link follows it. The file the link points to is replaced, with the temp file
in that file's folder, and the link stays as it was. A link to a file that doesn't exist is an error,
and nothing is written.

## Commands

| Id | Menu | |
|---|---|---|
| `file.newProject {name?, path?, force?}` | File ▸ New ▸ Project… (⌥⌘N) | start an empty project; with `path`, saved there as a new file it is named after |
| `file.save {path?}` | File ▸ Save (⌘S) | write to the project's path (or `path`) |
| `file.saveAs {path}` | File ▸ Save As… (⇧⌘S) | write and adopt the new path |
| `file.saveCopy {path}` | File ▸ Save a Copy… (⌥⌘S) | write a copy; the project keeps its path and unsaved state |
| `file.revert` | File ▸ Revert | reload the last saved version, discarding changes |
| `file.open {path}` | File ▸ Open Project… (⌘O) | opens a `.fcproj` (returns `{schemaVersion, migrated}`) or a `.prproj` (returns `{format, linkedMedia, offlineMedia, report, missingMedia}`) |
| `file.exportPremiereProject {path, items?}` | File ▸ Export ▸ Selection as Premiere Project… | write the selected project-panel items as a `.prproj` project; returns `{path, items, bytes, report}` |

A `.prproj` path given to `file.save`, `file.saveAs` or `file.saveCopy` writes a Premiere Pro
project instead of a `.fcproj`; `file.open` on a `.prproj` opens it as a FilmCraft project and keeps
that path, so a later Save writes the Premiere format back. Captions, text graphics with their
Source Text styling, per-character style ranges, transforms and transform keyframes, Opacity and
blend modes, and the common effects listed in `crates/interchange/README.md` round-trip; animated
Source Text and animated styling keep their first value, Premiere ignores the extra Source Text
fields carrying gradients, second strokes, colour alpha and font style, and what the writer cannot
carry (shape layers, other effects, masks, responsive pins, custom label colours, clip markers,
reversed speed) is named in the returned `report`. `file.exportInterchange
{format: "prproj", path, sequence?}` writes one sequence the same way.

In the UI, New Project (File ▸ New ▸ Project… and Home's card) opens a window that asks for a name and a folder,
and Create saves the project there. It starts in the folder the last project was created in, or in Documents, and
never replaces a file. In the web app, it asks only for a name and the project starts unsaved. Importing media with
no project open starts an unsaved one too.

In the UI, Save / Save As / Save a Copy without a `path` show a file dialog (FilmCraft or Premiere
Pro Project; `.fcproj` is suggested unless you pick the Premiere filter or type `.prproj`).
Open Project… shows one too and accepts `.fcproj` and `.prproj`. In the desktop app, when the current project has unsaved changes, it
then asks *"Save changes to 'X' before closing?"* with **Cancel**, **Don't Save** and **Save**, and
the chosen project opens after Save or Don't Save. File ▸ Open Recent and Home's Recent list ask the
same way. So do New Project's Create, where **Cancel** goes back to its window, and Demo Project, from File ▸ New,
Home's card and the empty Timeline. A script's `engine.execute` isn't asked: see the copy below.

## Auto Save

Preferences ▸ Auto Save (Edit ▸ Preferences ▸ Auto Save…, ⌘,; FilmCraft ▸ Settings… on macOS) works
like Premiere's:

| Setting | Key | Default |
|---|---|---|
| Automatically save projects | `autoSave.enabled` | on |
| Automatically Save Every N minute(s) | `autoSave.intervalMinutes` | 5 (1–1440) |
| Maximum Project Versions | `autoSave.maxVersions` | 20 (1–1000) |
| Auto Save also saves the current project(s) | `autoSave.saveCurrentProject` | off |
| Keep a recovery copy of unsaved changes | `autoSave.recoveryJournal` | on |
| Update it at least every N second(s) | `autoSave.recoveryIntervalSeconds` | 5 (1–600) |

At each interval, if the project changed since the last auto-save, a copy is written to the
`Auto-Save` folder next to the project as `<name>-YYYY-MM-DD_HH-MM-SS-<unix seconds>.fcproj` (local time, then the real time that orders
the copies, so a clock change at the end of daylight saving time cannot reorder them). An
unsaved project uses `<data dir>/Auto-Save/`. After each write the oldest copies beyond the limit are
deleted. Only files named exactly `<name>-<timestamp>.fcproj` or `<name>-<timestamp>-<unix seconds>.fcproj` are ever deleted. An auto-save is an
ordinary project file: open it with File ▸ Open Project. `file.listAutoSaves` lists them, newest
first.

Before New Project, Open Project, Demo Project or Import with `replace` replaces a project that has
unsaved changes, the project is written to its auto-save copies at once, also when it was never
saved, and the command's answer names that file in `snapshot` (New, Open and Demo answer `null`
when nothing was unsaved; Import leaves it out).
The copy stores media paths the way an auto-save does. When there is nowhere to keep a copy (no
auto-save folder) or it can't be written, the command refuses and leaves the project as it is,
unless `{"force": true}` says to discard the changes, as Close Project's `force` does. The web build
has no auto-save folder and is unchanged: it takes no snapshot, and its crash-recovery copy follows
the project that replaces it. `file.listAutoSaves` takes `name` (and `dir`, the folder a `snapshot`
went to) to list a replaced project's copies after the switch.

Project Settings ▸ Scratch Disks can send auto-saves (Project Auto Save), render previews (Video
Previews), captured and generated media (Captured Audio and Video, also the default for proxies)
and audio previews to another folder. A folder named in a project file is used only when it is
inside the project's own folder or was chosen in Scratch Disks on this computer (remembered in
`autoSave.scratchFolders`). Otherwise FilmCraft uses the default location and says so when the
project opens. Folders on another computer or a device are never used.

Preferences are stored in `<data dir>/preferences.json`. The `prefs.*` commands read and change them.

## Crash recovery

For all sessions, a full recovery volume triggers a warning and slows automatic journal retries
from two seconds up to one minute. An explicit flush still tries immediately.
In `file.autoSaveStatus`, `status.lastBytes` counts the most recent write. For a folder
checkpoint it counts the bytes appended, not the total size of all recovery records.

Premiere's auto-save can lose up to one interval of work. FilmCraft also keeps a **recovery journal**:

- Whenever the project has unsaved changes, a snapshot is written to
  `<data dir>/Recovery/<started>-<pid>[-<n>]/snapshot.fcproj`, plus `session.json` (time, revision, project
  name and path). It is written about 1 s after the last edit, or after at most
  `recoveryIntervalSeconds` while edits keep coming. Saving the project deletes the snapshot.
- Each running FilmCraft holds an OS file lock on `<session>/lock`. When the process dies (crash,
  `kill -9`, power loss) the OS releases the lock.
- At startup, every other session directory whose lock can be taken and that has a snapshot is a
  recovery candidate. FilmCraft asks: *"FilmCraft quit unexpectedly while 'X' had unsaved changes.
  Recover unsaved changes from 2026-10-01 00:02:09?"*, with the buttons **Recover**, **Not Now** and
  **Discard**. Stale directories without a snapshot are removed. Journals of running sessions are
  never touched.
- If discarding a recovery session fails, FilmCraft reports the error and keeps that session and
  the remaining candidates in the recovery list for retry. Sessions already deleted stay removed.
- If the auto-save worker stops unexpectedly, FilmCraft reports the failure once in the Events
  panel and an error notification; `file.autoSaveStatus` reports `running: false`. Edits remain in
  the open project. Use **File ▸ Save** or **Save As** to save them; the worker is not restarted
  automatically. Ordinary write errors are reported without treating a live worker as stopped.
- Recovering loads an **unsaved** project. A standard snapshot retains its original path,
  so Save writes over the original file. A folder draft opens without a path and asks
  for a new destination. The recovered state goes into the new session's own journal before the old
  journal is deleted. Both the replacement snapshot and its metadata must be successfully written
  for that recovered revision. If journaling is disabled, writing fails, or the worker cannot
  confirm the write, recovery reports an error and retains the original candidate. The recovered
  project remains open and unsaved; use Save or Save As to keep it.
- If removing the old recovery folder fails after the replacement is confirmed, the recovered project
  stays open and the candidate stays listed. The old folder may have been partly removed. Save or use
  Save As before retrying: if the old snapshot remains intact, another recovery can overwrite unsaved edits.
- A normal quit with nothing unsaved removes the session directory. Quitting with unsaved changes
  (Quit, Cmd+Q or the window's close button) first asks *"Save changes to 'X' before closing?"*
  with **Cancel**, **Don't Save** and **Save** (Save on a never-saved project opens the Save dialog);
  Don't Save discards the changes and their snapshot. A quit that does not ask (the control
  channel's `app.quit`, the OS ending the session) keeps the snapshot, marked `cleanExit`, and FilmCraft offers it on the next launch ("FilmCraft was
  closed while … had unsaved changes").

Desktop flags: `--recover` recovers the newest candidate without asking. `--no-recover` starts
without asking; the changes stay available through File ▸ Recover Unsaved Changes…. `--data-dir
<dir>` (or `FILMCRAFT_DATA_DIR`) moves the data directory. The default is `~/Library/Application
Support/FilmCraft` on macOS, `%APPDATA%\FilmCraft` on Windows, and `$XDG_DATA_HOME/filmcraft` or
`~/.local/share/filmcraft` elsewhere. A `portable.txt` file next to the executable (the Windows
portable zip ships one) makes it `data` next to the executable instead.

### Effect Presets

User effect presets live in `<data dir>/presets.json`. In addition, FilmCraft creates and scans
`<data dir>/Effect Presets` on startup (and whenever **Effects ▸ Presets ▸ Scan Presets Folder** or
`presets.scan` runs) for `.prfpset` (Adobe Premiere Pro Effect Preset, plain XML or gzip-compressed)
and `.json` preset packs. Dropping `.prfpset` files into `<data dir>/Effect Presets`, into the
application window, or importing them via **File ▸ Import…** / **Effects ▸ Presets ▸ Import Presets…**
loads their presets with their nested folder hierarchy, static parameters, animated keyframes,
Bezier curves, and keyframe scaling/anchoring modes.

### Cost

The UI thread only gives the worker thread an `Arc<Project>`: the immutable snapshot the engine
already keeps for undo, passed through a channel. JSON encoding and all file I/O run on the
`filmcraft-autosave` thread. Measured on the development Mac (release build) with a 2,000-clip project
(`cargo test --release -p filmcraft-format --test fixtures -- --nocapture`):

| Step | Time | Size |
|---|---|---|
| encode, compact (what is written) | 2.5 ms | 1.4 MB |
| encode, pretty (not used) | 7.1 ms | 5.6 MB |
| decode | 4.6 ms | |
| atomic write + fsync (APFS SSD) | 30 ms | |

In the running app with the demo project, a recovery write measured 0.1 ms to encode and 27 ms to
write (two fsynced files).

## Commands

| Id | |
|---|---|
| `file.recoveryList` | candidates: `id`, `projectName`, `projectPath`, `savedAt`, `revision`, `cleanExit`… |
| `file.recover {id?}` | recover (newest when no `id`). From the UI, `{}` opens the recovery dialog |
| `file.discardRecovery {id?, all?}` | delete a candidate's journal |
| `file.autoSaveNow` | write an auto-save now (if anything is unsaved) |
| `file.autoSaveStatus` | prefs, folders, last auto-save / journal times, last encode/write ms and bytes |
| `file.listAutoSaves` | auto-save files of the current project, newest first; `name` and `dir` list a replaced project's copies |
| `prefs.get {key?}` / `prefs.set {key, value}` or `{values:{…}}` / `prefs.reset {category?}` | settings (below) |

Answer the recovery and Revert prompts through the `choice` field of `ui.dialog.set` or
`ui.dialog.confirm`. File ▸ Revert asks first when invoked without params on a project with
unsaved changes; on a clean project it reverts without a prompt.

## Settings

Premiere's Settings dialog (app menu ▸ Settings ▸ <category> on macOS, Edit ▸ Preferences
elsewhere; General is Cmd+,; the window is titled "Preferences"). The values are user preferences,
not project data: they live in `preferences.json` in the per-user data directory (written
atomically on every change) and never touch the `.fcproj` schema. The file carries a `version`
(currently 2); older files are migrated on load, unknown dropdown values, bad colours and
out-of-range numbers are repaired to defaults/limits, and an unreadable file falls back to the
defaults.

Every value is a dotted key whose first segment is its category: `timeline.stillImageDuration`,
`labels.colors.rose.name`. `prefs.get` / `prefs.set` / `prefs.reset {category?}` reach them from the
CLI, the control channel and MCP; `prefs.set` rejects values that are not one of a dropdown's
choices. `prefs.schema {category?}` lists every category with its fields (label, kind, choices,
range, unit, current value, and `wired`: whether FilmCraft acts on it yet). `app.settings.<category>`
opens the dialog on a page.

| Category | Takes effect |
|---|---|
| General | At Startup (Show Home = demo project, Open Most Recent, empty project; recent projects are remembered on open/save), Show Tool Tips, Default Output Folder `defaultOutputFolder` (the default destination for Export mode, Quick Export and Export Frame while their folder is left at its default; an explicit path or folder wins; empty = beside the saved project or the platform default; `~/` is expanded, a relative value is ignored) |
| Appearance | Appearance Mode `appearanceMode` (`auto` = Sync with system / `dark` (default) / `light`; the header button and View ▸ Appearance ▸ Next Appearance Mode cycle the store's mode), Dark Theme `darkTheme` (`darkest` (default) / `dark`), Light Theme `lightTheme` (`light`), highlight colour, accessible contrast. `colorTheme` (Darkest / Dark / Light) is legacy input: setting it (older files and clients) sets that theme and fixes the mode to its family; a file without `appearanceMode` migrates to its theme's fixed mode. These appearance values seed the suite theme store once, while no selection is saved; from then on the store's selection (`appearance.lastSuite`, written only by the interface and refused by `prefs.set`) is the theme shown, and View ▸ Appearance or `ui.set` `theme` changes it. It is kept in line with the choices: the theme a fixed mode shows, the dark theme in Auto |
| Audio | Automatch Time, Large Volume Adjustment, automation keyframe thinning (linear, minimum time) |
| Audio Hardware | device class (cpal host), output device, I/O buffer size, sample rate, force document rate, Output Mapping (programme L/R → device channels) |
| Auto Save | the auto-save ring and the crash-recovery journal |
| Color | stored only (display colour management, EDR monitoring, HDR graphics white) |
| Graphics | new text layers: smart quotes, ligatures, default font |
| Labels | the 16 label names and colours (timeline, Project panel, Edit ▸ Label), label defaults for imported movies / video / audio / stills and new sequences, Label Color Presets: JSON files (`{"name", "labels": [16 × {"name", "color": "#rrggbb"}]}`) in `<data dir>/Label Presets`, built in: "Default" (the labels FilmCraft ships with), "Bright" (16 saturated hues) and "Roles" (B-Roll, Footage, Dialogue… named so the label defaults land on matching roles) (`labels.presets`, `labels.importPreset {path}`, `labels.exportPreset {path}`, `labels.deletePreset {name}`; `labels.preset` is the selected one) |
| Media | Indeterminate Media Timebase (frame rate of stills), Default Media Scaling (Fit oversized media reduces Motion Scale to fit the whole picture by default, preserving aspect ratio and leaving smaller sources at native size. None, Scale to frame size and Set to frame size are also available), Enable proxies, Find media (which saved path of a media file a project tries first: relative to the project, the default, or the saved location; see Stored paths) |
| Media Analysis & Transcription | auto-transcribe imported clips (scope "all imported"), speech model, default language / auto-detect, speaker labelling (defaults of `transcript.generate`) |
| Media Cache | location (`<data dir>/Media Cache` by default; unsaved projects' render previews live there), automatic deletion (older than N days / beyond N GB), Delete… (`mediaCache.clean {all?}`, `mediaCache.info`) |
| Memory | frame cache budget of the monitors and thumbnails |
| Playback | preroll / postroll (Play Around, trim loop), Step forward/back many |
| Plugins | stub (no plugins) |
| Timeline | video / audio transition and still image default durations (frames or seconds), playback auto-scrolling (none / page / smooth), snap playhead, return to beginning at playback end, play after rendering previews, Show Clip Mismatch Warning dialog (the first clip put into an empty sequence it doesn't match asks whether the sequence takes the clip's settings) |
| Trim | Large Trim Offset, Selection tool picks roll (on the cut) / ripple (on the edge) without a modifier, playhead determines trim loop |

The remaining fields are kept for parity and shown, but have no effect yet (`wired: false`).

UI automation ids: `settings.category.<id>`; `settings.<key>` for every control (for example
`settings.timeline.autoScroll`, `settings.labels.colors.rose.color`); `settings.<key>.<value>` for
the items of an open dropdown; `settings.<key>.browse`, `settings.<key>.hex`;
`settings.mediaCache.clean`; `settings.help`, `settings.reset` (this page back to its defaults),
`settings.cancel`, `settings.ok`. The open dialog's page and draft are `ui.settings` in `ui.inspect`;
`ui.set {"settings": {"page": id, "values": {key: value}}}` edits the draft (OK applies it).

## Media: offline, relinking, proxies, ingest

Media is referenced by path. Each imported file also records its **identity**
(`MediaClip::identity`): the size and a 64-bit fingerprint of the size, the first MiB and the last
MiB. Reading 2 MiB is cheap on any file, and it tells a moved original from a different take with
the same name. The field is optional (`skip_serializing_if`); it and `ProjectSettings::ingest` came with schema
v6, so builds that would drop them on save refuse the file instead. Projects from older builds
have no identity, so relinking them skips the fingerprint check.

FilmCraft also records what it last read of each file (`MediaClip::last_read`, a `FileRecord`):
the item's **record of its original** (`MediaClip::original`). A record is one read of one file,
and all of it comes from that read: the file; its **stamp** (size and modification time in
nanoseconds from 1970, the time hex-encoded like the fingerprint, with a `-` before a time before
1970), the stamp of the file held open; and its identity, read through that same open. The read
resolves the path once, to its final file with symbolic links resolved, opens that file and names
it in the record: `link/../a.mov` is the file the link's target folder holds, not `a.mov` beside
the link, and a link retargeted around the open never puts another file's name on what was read. A
path that reaches no file, and the browser's name for a file it was given, are kept as given.
Files are read at import, when the media watcher reads a changed file again, when a relink (Link
Media, Replace Footage, Reconnect Full Resolution Media) opens its candidate, and, for an item with
a proxy made from a recorded file, when opening a project, or an import that finds a missing file
again, finds that the item's path reaches another file, the file has another stamp, or the record
has no identity. A read is of the file, whichever item it was made for: it is kept as the latest
read at the path its item names (below). A part the read
couldn't take is unknown, never kept from another read: the stamp where the host keeps no
modification time (the browser), the identity where the bytes are still loading (an interchange
import in the browser) or the file won't open as media. Before any read of this build reached an
item (its file missing since an older build saved the project), its record of its original is
what the project saved of the file: its path and the identity import took, its stamp unknown.
Attaching a proxy records beside it the original it was made from (`MediaClip::proxy_made_from`,
a record of the same kind). Both fields are optional and need no schema step: a project from an
older build, or saved by one, has neither. Its proxies are never stale, as before, and its items
are recorded as this build reads their files.

### Offline media

- **Opening a project** checks every file (`media.findMissing`). Missing items don't stop the open.
  They render the **offline slate** (`crates/render/src/offline.rs`, our own design: a red striped
  field, a warning triangle, "MEDIA NOT FOUND", the file name and a hint), their audio is silent,
  and the app opens the **Link Media** dialog. `file.open` returns `missingMedia`: how many items
  `media.findMissing` lists, `missing`, `offline` (made offline on purpose) and `proxyMissing`
  alike, leaving out only those listed for a proxy out of date (`proxyStale`). The prompt and its
  message count only the `missing` ones.
- **Make Offline** (`media.makeOffline {items?, deleteFiles?}`) sets `MediaClip::offline`. The clip
  then shows "MEDIA SET OFFLINE" even though the file exists, until it is linked again. Files are
  deleted only with `deleteFiles: true`.
- The media pool caches sources per item **and** per reference (path, offline flag). So relinking,
  Make Offline and undoing either take effect on the next frame.
- **Stored paths.** Media and proxy paths read from a document (the project file, a project
  template, an interchange file) are opened only when they name a file on this computer or on
  the network share the document itself is on (`crates/engine/src/doc_path.rs`, built on
  `craft-docpath`); a relative path is taken from the document's folder. Other paths (another
  computer, a device) count as missing: the item shows the offline slate, the open says why, and
  the Link Media dialog lists it. A file imported or linked in this session is opened as given.
- **Relative and saved locations.** A project file stores a media or proxy path relative to its
  own folder when it can, so a project and the media beside it can move together (#3067). For
  each path stored that way it also keeps the file's absolute path (`project.saved_media_paths`,
  by media item). Opening tries both and uses the first that names a file, so a project file
  copied away from its media, such as a template duplicated for each video, still finds it
  (#5568). Settings ▸ Media ▸ Find media picks the order (`media.findMedia`:
  `relativeFirst`, the default, or `savedLocationFirst`). It matters only when both paths name a
  file, for example a template folder copied whole while the original is still in place:
  relative first uses the copy's media. Both paths follow the rules above. The field is
  optional and needs no schema step: a build that does not know it opens the file and only
  loses the fallback. Files saved by v0.21.0 have relative paths only; a copy of one that has
  lost its media needs Link Media once, and saving it again stores both.

### Link Media

| Command | |
|---|---|
| `media.findMissing` | `{missing: [{item, name, fileName, path, status: missing\|offline\|proxyMissing\|proxyStale, duration, startTimecode}]}` |
| `media.status {item?}` | per item: `online`, `missing`, `offline`, `unreadable` or `generated`, plus identity and proxy (`{path, online, stale}`) |
| `media.linkMedia` | File ▸ Link Media… (rescans; the UI opens the dialog when an item is missing or offline, else its status line says all media is online and how many proxy files are missing or out of date) |
| `media.relink {item, path, force?, confirmScriptSameFootage?, relinkOthers?=true, alignTimecode?, match?}` | check, link, then the others |
| `media.autoRelink {from, to}` / `{folder}` | batch relink: a folder-prefix remap, or a search of a folder tree |
| `media.search {folder, item?, exactName?=true}` | ranked candidates with `ok`, `identityMatch`, `problems` |
| `media.replaceFootage {item, path}` | force relink (Replace Footage); still checks Script marks |
| `media.offlineAll` | close the dialog and leave the rest offline |

`match` selects which properties must agree. Each defaults as shown:

- `fileName` (true): the file name stem;
- `extension` (true);
- `clipId` (true): the fingerprint; a mismatch is refused with "not the same file…";
- `duration` (true): within one frame;
- `mediaStart` (false): the start timecode;
- `metadata` (true): frame size, frame rate and audio channels.

A file of another frame size (the original of a proxy) links with `force`, or with `metadata` off
and every other check that fails off too (`clipId` when the proxy has a recorded identity, since the
original's fingerprint differs; `fileName` when the names differ). Motion's Anchor Point then keeps
its spot in the picture, scaled by the new size over the old one, keyframes too. Position (sequence
pixels) and Scale (relative to the source) stay as they are.

`force: true` bypasses the media matching checks, but not the Script mark review described below.
**Relink others automatically** works out the folder remap from the
file just linked, by dropping the common trailing path components (`/Volumes/A/shoot/a.mov` →
`/Users/me/shoot/a.mov` gives `/Volumes/A` → `/Users/me`). It applies the remap to the other missing
files and checks each one. It also looks in the new file's folder. Windows and macOS separators both
work. **Align Timecode** keeps clips on the same timecode when the new file starts at a different
timecode: the clips' source in-points, keyframes, marks and markers move with it
(`Project::shift_media_time`). Media an EDL names starts at timecode 00:00:00:00 until its file is
linked, because the list's source times are timecodes; relink it with Align Timecode to land on the
same frames as importing the EDL next to its media. One relink, together with the files it pulls
along, is one undo step.

Script takes refer to the same Project media items as sequence clips. Relinking an offline item to
its original file preserves Script marks and candles. If a relink candidate cannot be verified as
the same file and a linked Script take has marks, the command stops before changing any media.
The Link Media dialog asks for an explicit same-footage confirmation; command clients may pass
`confirmScriptSameFootage: true` after review. This preserves the marks; to use different footage,
replace the take in the Lined Script window instead.

Link Media dialog automation ids: `linkMedia.row.<n>`,
`linkMedia.match.<fileName|extension|clipId|duration|mediaStart|metadata>`, `linkMedia.alignTimecode`,
`linkMedia.relinkOthers`, `linkMedia.folder`, `linkMedia.browse`, `linkMedia.exactName`,
`linkMedia.search`, `linkMedia.candidate.<n>`, `linkMedia.preview`, `linkMedia.link`,
`linkMedia.locate`, `linkMedia.offline`, `linkMedia.offlineAll`, `linkMedia.cancel`,
`linkMedia.scriptMarks.cancel`, `linkMedia.scriptMarks.confirm`.
Make Offline: `makeOffline.deleteFiles.keep|delete`, `makeOffline.ok|cancel`. In the Project panel, offline items get a
broken-link badge (`project.item.<id>.offline` in Icon and List view), and items with a proxy get
a **P** badge (`project.item.<id>.proxy`); a stale proxy's badge reads **Out of date** in the
warning colour and its tip says why. Hovering an Unreadable badge shows why the file cannot be read, such as "no
decoder for Apple Intermediate Codec video".

### Proxies

| Command | Menu | |
|---|---|---|
| `media.createProxies {items?, preset?, destination?, attach?=true, wait?}` | Clip ▸ Proxy ▸ Create Proxies… | background job; attaches when done |
| `media.attachProxies {item, path}` / `{items, paths, byName?, partial?}` | Attach Proxies… | duration within one frame and the same frame rate are required; size and aspect may differ. `items` and `paths` pair in order and must have the same non-zero length, with no empty path. With `byName: true` the paths come in any order and each pairs with the clip it is named for: the clip's file name, else `<name>_Proxy` or `<name>_Proxy <n>` (the names Create Proxies writes), extensions aside and ignoring case; refused when a clip is left without a file, two files of one name fit the same two clips, or two clips share a name. By default the batch is atomic. The desktop multi-clip picker sets `byName: true, partial: true` (without `force`), allowing unequal non-empty lists. It keeps complete pairings when possible, otherwise skips ambiguous matches and prefers a single unnumbered match over numbered copies. Only compatible matches attach, in one undo step. The result lists `attached` pairs, `skipped` sources with reasons and `unused` paths. The browser attaches one clip at a time. |
| `media.detachProxies {items?}` | Detach Proxies | |
| `media.reconnectFullRes {item, path}` | Reconnect Full Resolution Media… | link the full-resolution file of a clip that has a proxy |
| `media.toggleProxies {enabled?}` | View ▸ Toggle Proxies, monitor button | Preferences ▸ Media ▸ `media.enableProxies` |
| `media.proxyPresets` | | |

The presets use our own encoders:

- `prores_proxy_quarter` (default), `prores_proxy_half`, `prores_lt_half`: ProRes 422 Proxy or LT
  in MOV with PCM audio;
- `h264_quarter`, `h264_half`: H.264 + AAC in MP4.

Proxies go to `<media folder>/Proxies/<name>_Proxy.<ext>`, or to the chosen folder. Job progress is
in `jobs.list`. `Session::poll_persistence`, which the app calls every frame, attaches finished
proxies.

A proxy can be traced to its source without the project. When the source has a start timecode,
the proxy has a timecode track that starts at the same timecode (drop-frame when the source's
is), with the clip's Tape Name as its reel. Mono, stereo and 5.1 sources keep their channels; other channel counts become stereo. Ingest
transcodes and Project Manager transcodes do the same.

With proxies enabled, monitors, thumbnails and playback read the proxy. The proxy source reports
the original's size. The compositor derives its pixel scale from the frame it gets, so Motion and
pixel-size effect parameters (blur radii…) give the same picture at the proxy's resolution. A
320×180 clip with Motion and Gaussian Blur and a ½-size ProRes Proxy measures 44 dB PSNR against
full resolution (48 dB at ½ playback resolution). **Export always uses full resolution**
(`MediaPool::full_res_provider`). Toggling proxies bumps the revision so caches refresh, but it is
not an edit and doesn't mark the project as modified.

A proxy is **current** only when the project's two records prove it was made from the file its
item reads: `proxy_made_from` against the item's record of its original
(`MediaClip::proxy_is_stale`). Both identities are known and equal, and so are both stamps where
both are known, wherever the two files are. Nothing is read to decide it, so playback, the
monitors' picture keys, `media.status`, `media.findMissing` and the Project panel all decide it
from the project alone. Anything short of that proof is **stale**:

- **Another identity** is another file, whatever the stamps say: two files can have one size and
  modification time.
- **Another stamp** is another file too, wherever it is: an identity reads only the first and last
  MiB, so a file written over in the middle keeps it, at its own path or carried to another by a
  copy, a hard link, a move or Collect Files. A file whose time alone changed (`touch`) counts as
  written over too, as the watcher already treats it.
- **An unknown identity** on either side proves nothing: an interchange import whose identity was
  still loading, a file that won't open as media, an item that records no identity at all. The
  identity is taken at the next whole read of the file (a change the watcher reads, a relink, the
  project opened with a proxy on the item); the browser keeps no stamps, so there a file read
  before its bytes have loaded keeps its identity unknown until a relink reads it again.

So a copy of the original is the file the proxy was made from only when it kept the original's
time, as a Finder copy, `cp -p` and a folder moved whole do: a moved project, a link to such a copy
and Reconnect Full Resolution Media keep a current proxy current on it; Collect Files proves its
own copy instead (below). An
original that goes missing keeps the record of its last read, so its proxy stands in for it. A
proxy attached by an older build records nothing it was made from and is never stale, as before.

**The cost of asking for proof.** A proxy can go stale where its original's content didn't
change: a file with another stamp is stale even when its bytes are the same (touched, a copy
that didn't keep its time, as `cp` without `-p` makes it, or a copy on a FAT or exFAT drive, which
store times coarsely), and so is a proxy whose item's record has no identity. The monitors then
play the original, as export does, until Create Proxies makes a new proxy, which is always safe.

**What can't be seen:** a file written over at the same size with its modification time set back,
or another file with the same identity and stamp, or, while Collect Files copies an original,
another file with the same identity there only during the copy. Telling those apart would mean
reading every byte.

A change is seen when FilmCraft reads the file anew: the media watcher reading a changed file again
(Settings ▸ Media ▸ Automatically refresh growing files, or `media.refreshChanged`), a relink,
Reconnect Full Resolution Media, and, for an item with a proxy, an import that finds a missing file
again and opening the project. Opening a project reads no file's content: it starts a job that reads
whole each file a proxy's record needs, once however many items name it: one at a new path (a moved
project's), with another stamp, or whose record has no identity, whether automatic refresh is on or
off. Where files have no modification times (the browser) a look at a file can't show it unchanged,
so there every file a proxy was made from is read so. Until that read lands, each item on the file
records only what a stat of it tells, with no identity, so its proxy proves nothing and the original
plays; a copied original written over before the project opens there is so seen before its proxy is
read. A file read so again before the first read lands (an import that finds it once it was missing)
awaits only the newer read: the older lands nowhere, whichever finishes first. A proxy job's own
copy of the file, opened after the read was asked for, is that read when it read the file the stat
names, at its stamp: it lands as the read would, and the job's proxy is checked against it, so a job
that finishes first attaches its proxy. The path then still awaits the read asked for
last: one that read another file than the copy did, or a file whose order against the copy can't
be known (another identity at the copy's own stamp), replaces the copy's record, and the proxy is
out of date again rather than current for a file FilmCraft hasn't read. A read asked for just as
the copy opens counts as asked after it, even if the copy opened the very file that read is for: to
be safe, the job then says the clip changed, and its proxy stays on disk, not attached. A read anew
that can't read the file (in the
browser, its bytes still loading) tells no more than the stat, so the path still awaits a read, and
such a copy made once the file opens lands as it. Other items keep their records, at no read: what a
project saved of each file is the last read of it where the item's path still reaches that file, or
no file, and the watcher's first look compares the file with it, so a file changed since the save,
or replaced after the project opens, is read then. At a new path (a moved project) the first look
only remembers the file, so a project whose copies didn't keep their times isn't read whole there.
Each look of the watcher compares the file at a path with the stamp the last look saw, and with what
each item on the path records of the file its latest read names (an import, a link, a project's
saved record): a file changed since an item read it is read again for it, at the first look too, and
though a read made for another item came after the change. A path with no read yet is only
remembered. A path the project stopped naming keeps its read and drops its stamp; an item that names
it again records that read (a history change gives every item the latest read at its path), so one
written over while no item named the path is read when the item comes back to it. The file of media
made offline isn't looked at, but keeps the stamp it was last seen with, so a change made meanwhile
is read at the first look after the media comes back (an undo of Make Offline), and a proxy made
from the file before is then stale; meanwhile such media still takes the reads made for every item
on its file, as when the watcher reads it for other media there.
**With automatic refresh off, a file replaced on disk is seen only on those occasions**: until then
the item's record, the monitors' decoder and the proxy all still describe the file as it was read. A
changed file that won't open (refused, or not media FilmCraft reads) is recorded by the stamp the
watcher saw, its identity unknown, so its proxy is stale, and the pool lets go of the source it
opened from the file before: the item shows the file as it is, the offline slate, rather than the
old file through a source still holding it open. The watcher tries such a file again only once its
stamp changes again: one that becomes readable without a new size or modification time is read
again by a relink, or, for an item with a proxy, an import that finds it or the project opened
again. A missing original that comes back unreadable is recorded the same way: by the watcher if it
has a read or a stamp of the file from before it went missing, else by an import that finds it, a
relink or the project opened again; until then its proxy stands in for it. What was read of a file
is a fact about the file, not an edit. Every read of a file is kept as the latest read at the path
its items name, beside the watcher's stamp of that path (`Session::media_stamps`). A read the
watcher makes, or one made when the pool opens the project's files anew once its job finishes, is
every item's on the path at once. An import's or a link's read is its own item's: another item on
the file keeps the
source it opened, and its record, until the watcher reads the file for it, which it does at its
next look when that item's record no longer matches the file, as after an import of a file another
item names, written over since that item read it. Undo, redo, a revert and a cancelled gesture give
every item the latest read at its path, whichever edit or look made it: an undo can't bring back a
file written over since, even across links away from the file and back. An item whose record
changes so lets go of the source the pool opened under the old one, and reads the file anew. A
project saved before the change is compared, once opened again, with the file as it is then.

A stale proxy is not read: the monitors show the original, as export does. `media.findMissing` lists
an item by its original's status first: `missing` or `offline` when the original is missing or made
offline, whatever its proxy; otherwise `proxyMissing` when its proxy file is missing, and
`proxyStale` only after those. `media.status` gives a stale proxy `stale: true` whatever the
original's status. Its badge and the List view's Proxy column read **Out of date** (the column reads
**Attached** for a current proxy). Create Proxies makes a new one, made from the file the item reads
now.

A proxy job opens a copy of the file of its own, and its proxy records what that copy read: the
stamp the open file had and its identity, read through the copy's own reader. So, for media of one
file, no file put at the path in its place (renamed over it, or saved by replacing it) before or
after the open changes what it was made from. An image sequence records its first frame, read before
the sequence opens it, and the sequence reads its later frames by their paths as it goes, so a frame
put in another's place while the job runs is read without its record showing it. That covers
replacing the file at its path only: a write into the open file itself, in place, still changes what
the job reads, while its record keeps the stamp the file had at the open; once FilmCraft reads the
file again, the new stamp makes the proxy stale. The copy's reader, reopened after the pool of open
files closed it, reaches only the file it opened on unix (its device and inode). On Windows it can
compare the file's length alone, as `std` exposes no stable file identity there, so a file at least
as long put at the path while the job runs can be read in its place. A file that won't open as it is
now makes no proxy: the job never reads the monitors' source instead, which may hold the file as it
was.

A job's output goes into the project only if, when the job ends, its item names the path and length
it named when the job started, and the records prove that the copy the output was encoded from is
the file the item records; each output is checked against its own copy, so a job that read one
item's file twice never takes one output for the other. Proxies and ingest transcodes alike: an
output whose item records no identity is refused (unless a proxy job's own copy is the read anew the
item awaits, above), and so is one whose item's record is older than the file the job read (a file
changed since FilmCraft last read it, until the watcher or another read reads it anew). A
transcode's copy is never taken for that read: linked, the transcode is the clip's own file, which
no later read corrects, so a transcode that finishes while a read anew of its item's file is still
on its way is refused as changed, and its output stays on disk. An original that went missing while the
job ran was not read since, so its record still proves the copy: its proxy attaches and stands in
for it, and its transcode is linked in its place. Proxies written without attaching them
(`attach: false`) are the job's whole product: no change to their originals refuses them, and with
nothing to prove, their copies stand in for no read.

A proxy attached by hand records its item's record of its original; attached while the original
is missing, that is the record of its last read, or what the project saved of it (above), so a
later link to other footage makes it stale. A relink records the candidate it checked, as its open
read it, even if the path names another file by the time the link is made. A link (Link Media,
Replace Footage, Reconnect Full Resolution Media, `force` included) moves what a proxy was made
from to the new file only when the records prove the proxy was made from the file the link read: a
current proxy stays current on a copy of its original that kept its time, and a later change of
that copy shows by its stamp. Otherwise the proxy keeps what it was made from, and is stale on the
new file: Reconnect to the item's own path, written over since FilmCraft last read it, compares the
file it opened, not the records from before.

Collect Files copies each original whole. It lists a proxy that records what it was made from, and
Calculate counts it, only when a read of the original as it is on disk, whatever the project last
read of it, proves the proxy was made from that file, its modification time known. The job takes the
proxy along only when the original is still that read once it is copied, its modification time known
again, and the copy is that file: an edit of the source during the copy, even one its identity can't
see, or a time that can't be read, before the copy or after it, leaves the proxy behind, and the
job's result (`jobs.list`) and the Events log say how many proxies stayed behind and why. The copy
itself has a time of its own, so it is compared with the read before it by identity: a file of the
same identity put in the original's place only while it is copied, and put back before the read
after, is copied unseen, as above. The proxy's copy then records the original's copy as what it was
made from, so it is current there. A proxy not listed is left behind, and the collected item has
none. A proxy attached by an older build records nothing it was made from: it is copied along with
an original copied whole, as it was, and still records nothing.

**Cost.** These numbers are from `proxy_playback_perf_4k`, an ignored test: `RAYON_NUM_THREADS=1
cargo test --release -p filmcraft-engine proxy_playback_perf_4k -- --ignored --nocapture`. It plays a
2 s 3840×2160 H.264 clip (ffmpeg `testsrc2`, libx264) on one core of the development Mac and reports
milliseconds per frame:

| | decode (GPU path) | CPU composite at ½ | CPU composite at ¼ | proxy creation |
|---|---|---|---|---|
| full resolution | 9.2 | 277 | 201 | |
| ProRes Proxy ¼ | 8.9 | 150 | 35 | 17.8 s |
| H.264 ¼ | 0.7 | 131 | 48 | 8.9 s |

The test pattern is unusually cheap for H.264 to decode, so real camera footage gains more from
proxies. The CPU composite (YUV→linear conversion and resampling) is what proxies cut most:
5.7× at ¼ resolution, where the proxy needs no resampling.

Create Proxies dialog ids: `proxies.preset.<id>`, `proxies.destination`, `proxies.browse`,
`proxies.ok`, `proxies.cancel`. Monitor button: `program.transport.media.toggleProxies` (and
`source.…`). It is lit while proxies are on.

### Ingest settings

`project.ingestSettings {enabled, action: copy|transcode|createProxies|copyAndCreateProxies,
destination?, preset?}` (Project Settings ▸ Ingest) acts on media files directly imported with `file.import`:

- **copy** copies the file to the destination (default `<media folder>/Ingested Media`), checks the
  copy's fingerprint against the original, and then uses the copy;
- **transcode** writes the preset's format (default ProRes 422 LT) in the background and switches the
  clip to the result when it is done;
- **createProxies** makes proxies in the background and attaches them;
- **copyAndCreateProxies** does both.

Copied files keep their names when available; collisions receive a numbered suffix before the
extension (`A001 2.mov`) and never replace an existing file. Transcodes reserve distinct output
names for every clip in the import batch. Copies keep their source fingerprint, and each proxy
stays attached to its corresponding take.

`file.import` reports this under `ingest`.

## Project Manager

`file.projectManager` (File ▸ Project Manager…) makes a self-contained copy of a project:

```json
{"destination": "/path/Folder", "mode": "collect|consolidate", "sequences": [id], "excludeUnused": true,
 "handles": 30, "preset": "prores_lt", "includeProxies": true, "includePreviews": false,
 "projectName": "…", "dryRun": false, "overwrite": false, "wait": false}
```

- **collect** copies every media file that the chosen sequences use (following nested sequences and
  subclips), plus their proxies and render previews if asked.
- **consolidate** writes only the used range of each movie or audio file, plus `handles` frames on
  each side, with a transcode preset (`prores_lt`, `prores_hq`, `h264`). It then re-bases the clips'
  media time, so every edit, keyframe and marker stays in place. Stills are copied.
- **excludeUnused** drops media items and sequences that the chosen sequences don't use.
- **dryRun** returns the plan and the disk-space estimate (`originalBytes`, `resultBytes`, `files`)
  without writing anything.

The copy runs as a job. The project file (`<destination>/<name>.fcproj`) is written last, with the
new paths and fingerprints, so it opens with no missing media.

Dialog ids: `pm.seq.<id>`, `pm.mode.<collect|consolidate>`, `pm.preset.<id>`, `pm.excludeUnused`,
`pm.handles`, `pm.includeProxies`, `pm.includePreviews`, `pm.destination`, `pm.browse`,
`pm.calculate`, `pm.sizes`, `pm.ok`, `pm.cancel`.

## Effect presets

Effect presets (Effects panel ▸ Presets; Effect Controls ▸ right-click an effect ▸ Save Preset…) are
not part of the project. Built-in presets are defined in code (`filmcraft_engine::presets`); user
presets live in `<data dir>/effect-presets.json`, and `presets.export` / `presets.import` read and
write the same JSON format:

```json
{"format": "filmcraft.effect-presets", "version": 1, "presets": [
  {"name": "My Vignette", "description": "", "keyframes": "AnchorToIn",
   "source_duration": 2540160000000, "source_size": [1920, 1080],
   "effects": [ /* EffectInstance, exactly as in .fcproj: effect, enabled, params, masks */ ]}
]}
```

Keyframe times are relative to the in point of the clip the preset was saved from
(`source_duration` is that clip's media length in ticks). Applying re-times them: `Scale` stretches
them over the target clip, `AnchorToIn` / `AnchorToOut` keep their distance from the target's in /
out point. Point parameters, mask paths, feather and expansion are scaled by the target / source
frame-size ratio. Intrinsic effects (Motion, Opacity…) replace the clip's own instance; other
effects are added. Applying is one undo step; saving, renaming, deleting and importing change the
library, not the project, and are not undoable. Files with another `format`, a newer `version` or
unknown effect ids are refused.

## Marker web addresses (schema v17)

Markers may store an optional `url` independently of their name and notes. Older files
load with an empty URL. Schema v17 prevents older builds from silently dropping links
on save. Changing marker type retains the address. Project loading never opens it; the
Edit Marker dialog offers explicit HTTP(S) browser opening for Web Link markers.
