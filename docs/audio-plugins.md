# Audio plug-ins

FilmCraft runs third-party audio effects in the **VST3**, **CLAP** and **LV2** formats, and on
macOS **Audio Units**, on clips, in playback and in export. They are not available in the web
build. The host is tested on Linux (real plug-ins and the test plug-in); on Windows and macOS it is
compile-checked but not yet run with plug-ins, so Audio Units have not been run at all yet.
How the hosting is built and why it may use `unsafe`: [ADR 0003](adr/0003-audio-plugin-ffi.md).

## Where FilmCraft looks

FilmCraft scans the standard folders of each format, including the vendor sub-folders installers
create inside them:

| Format | Linux | Windows | macOS |
|---|---|---|---|
| VST3 | `~/.vst3`, `/usr/local/lib/vst3`, `/usr/lib/vst3` | `%LOCALAPPDATA%\Programs\Common\VST3`, `%COMMONPROGRAMFILES%\VST3` | `~/Library/Audio/Plug-Ins/VST3`, `/Library/Audio/Plug-Ins/VST3` |
| CLAP | `~/.clap`, `/usr/local/lib/clap`, `/usr/lib/clap` | `%LOCALAPPDATA%\Programs\Common\CLAP`, `%COMMONPROGRAMFILES%\CLAP` | `~/Library/Audio/Plug-Ins/CLAP`, `/Library/Audio/Plug-Ins/CLAP` |
| LV2 | `~/.lv2`, `/usr/local/lib/lv2`, `/usr/lib/lv2`, `/usr/lib64/lv2` | `%APPDATA%\LV2`, `%COMMONPROGRAMFILES%\LV2` | `~/.lv2`, `~/Library/Audio/Plug-Ins/LV2`, `/Library/Audio/Plug-Ins/LV2` |

`VST3_PATH` and `CLAP_PATH` (lists of folders, `:`-separated, `;` on Windows) add folders in front
of these; `LV2_PATH` replaces the LV2 list, as other LV2 hosts do.

Audio Units are not looked for in folders: macOS registers every unit installed in
`~/Library/Audio/Plug-Ins/Components` and `/Library/Audio/Plug-Ins/Components` (and Apple's own),
and FilmCraft lists the effect units (`aufx`, `aumf`) the system knows.

## Scanning

**Settings ▸ Plugins ▸ Audio Plug-ins**:

- **Scan the plug-in folders at every startup** (off by default): with it on, every start scans
  the folders again in the background and updates the list. With it off, FilmCraft uses the list
  of the last scan, saved as `audio-plugins.json` in its data folder.
- **Rescan**, next to it, scans the folders again. The scan runs in the background, a format at a
  time, as a job (it shows with the other background jobs): the window keeps working, the status
  line says it is scanning, and when it ends the lists update and the status line says how many
  plug-ins it found. Below the button, the number of plug-ins found per format, and how many files
  could not be read (the log says why). One scan runs at a time. The list is saved as each format
  ends, so a crash later in the scan keeps what was found; a cancelled scan puts the previous list
  back.
  Each VST3 and CLAP module has its own "main thread" for loading and starting it, so one that is
  slow to load does not hold up the plug-ins of other modules.

The Effects panel's **Audio Plug-ins** folder has the same **Rescan Plug-in Folders** row.

## Using a plug-in

The Effects panel lists the plug-ins found under **Audio Plug-ins**, one sub-folder per format
(only formats with plug-ins found appear). Apply one like a built-in audio effect: drag it onto an
audio clip, or select clips and double-click it. Search finds plug-ins by name or vendor.

A plug-in can also be an insert on an audio track, a submix or the Mix: in the Audio Track Mixer,
open an empty effect slot and pick it under **Audio Plug-ins**, one sub-menu per format.
Double-click the slot (or choose **Edit…** in its menu) to set its parameters in the Track Fx
Editor.

On a clip, Effect Controls shows the plug-in's parameters as ordinary controls: numbers, switches
and lists, under a **Parameters** section that is closed until you open it. They can be
keyframed. The names of plug-ins, of their parameters and of their choices are the vendor's and
are shown as they are, in every interface language.

Values are shown in the plug-in's own units:

- LV2, CLAP and Audio Units parameters have their range in their units (for example −24 to +12 dB),
  and FilmCraft stores and shows those numbers.
- VST3 plug-ins exchange every parameter as 0 to 1. When scanning, FilmCraft reads the text the
  plug-in shows for a parameter at 33 evenly spaced values. If every text starts with a number in
  one unit and the numbers run one way, that is the scale shown and stored: a VST3 "Output" shows
  −24 to +12 dB and is set in dB, and FilmCraft turns the number back into 0 to 1 for the plug-in
  (between the 33 readings it interpolates; rounded text that follows a straight or logarithmic
  line is taken as that line). Otherwise it uses the controller's plain values when they differ
  from 0 to 1, and otherwise 0 to 1 itself (for example a parameter whose text is words, or one
  that shows "-inf"). Choices and switches always show the plug-in's own labels.
- The scale is saved with the project's copy of the plug-in, so a project shows the same numbers
  on a computer without the plug-in. Keyframes are in these numbers, so a ramp in dB is linear in
  dB.

## Changing the order of effects

Effects and inserts are processed from first to last. In Effect Controls, drag an effect by the
handle on its header, or right-click the header and choose **Move Up** or **Move Down**; the
intrinsic effects (Motion, Opacity, Volume…) keep their places. In the Audio Track Mixer (tracks,
submixes and the Mix), drag a filled slot to another one, or right-click it for the same two
commands. Keyframes, automation and open editors stay with their effect, and each move is one undo
step. Scripts use `effects.move` and `mixer.moveInsert`.

## The plug-in's own editor

On Linux with an X11 display (XWayland included), a CLAP, VST3 or LV2 plug-in that has an X11
editor can open it in its own window: **Open editor** on the clip's effect in Effect Controls, or
**Open editor** in the menu of a mixer insert (double-clicking the insert opens it too, and the
Track Fx Editor where there is no such window). The button is disabled, with the reason in its
tooltip, where there is none: on Windows and macOS (editor windows are not opened there yet),
without an X11 display, for Audio Units, and for plug-ins with no editor of a kind FilmCraft can
embed. One window is open per effect; asking again brings it forward. It closes with its effect
(removed, or undone), with the project, and when another sequence becomes the active one.

The editor runs on its own instance of the plug-in, apart from the ones that process audio (an
LV2 editor that asks for `instance-access` is given one), and
everything goes through the project's parameter values: what you do in the editor sets them, and
they reach audio as any parameter change does; values changed in the project (undo, Effect
Controls, the mixer) are sent back to the editor. One press-and-release of a control is one undo
step; a plug-in that reports no gestures (every LV2 editor) gets one step for the values that come
less than half a second apart. Anything an editor keeps that is not a parameter (a loaded sample,
a preset name) is not saved with the project, and meters in the editor do not move, since no audio
runs through its instance.

An editor is opened only for a plug-in the scan of this computer found, like processing; an LV2
editor's binary must also lie inside the plug-in's bundle.

## Export and Render Audio

What is written out (a media export, the audio an AAF or OMF export renders, and Render Audio) is not heard as it renders, and FilmCraft
tells each plug-in so, so that it may take as long as it needs: VST3 gets the `kOffline` process
mode, CLAP `CLAP_RENDER_OFFLINE` through its `render` extension (unless it says it can only run in
real time), LV2 1 on its `lv2:freeWheeling` port, and an Audio Unit the `OfflineRender` property.
Playback runs them in real-time mode; the two never share a running instance.

## macOS bundles

The executable of a VST3 or CLAP bundle is the one its `Info.plist` names
(`CFBundleExecutable`, read from an XML property list), else the one named like the bundle, else
the only file in `Contents/MacOS`.

## Projects

The project saves each plug-in effect with its format, its identifier, where it was found, its
parameters and their values (and keyframes). Opened on a computer where the plug-in is missing,
the effect keeps its parameters and values, Effect Controls shows it as **missing** with the
reason, and its audio passes through unchanged until the plug-in is installed and the folders are
rescanned.

The project's copy is only a reference: FilmCraft loads a plug-in's code only from what the scan
of this computer's plug-in folders found (matched by format and identifier), never from the path
a project file names. An effect whose plug-in the scan did not find is missing ("not in your
scanned plug-ins") even when a file exists at the saved path, and its audio passes through.
`filmcraft-cli` uses the list the app saved in the data directory (`--data-dir`, else the app's),
and its `plugins.scan` saves there. A media export reports every plug-in effect that did not run in
what it rendered in its `warnings`, which the CLI prints; an AAF or OMF export whose audio essence
is rendered (`renderAudioEffects`, or nested sequences) reports it in its `report`. Render Audio
does not save a preview whose plug-in did not run. A plug-in whose reported latency takes a clip's
chain, or the mix of a track, submix or the Mix, past what is compensated (10 seconds) is
bypassed, with the same warning, rather than the whole mix going silent; it runs again once its
settings bring it within. A clip whose built-in effects alone add more latency than that is
silent, as such a track mix is. A plug-in that stops working while it runs (a CLAP restart, a VST3
reset that fails, or a VST3 block that fails, `kResultFalse` included) passes its audio through
from then on and is reported the same way. A block a plug-in fails to process for now (a CLAP
`start_processing` or `process` that fails, an Audio Unit render error) passes through and is
reported the same way, so Render Audio does not save that part either; the next blocks run. A
latency that changes during a render (a setting, a restart) is compensated in the request it
changed in: that request is rendered again, once, for the new latency, and only what that second
attempt found is reported. When the latency changes again during that second attempt, its audio
is kept but may be out of sync: the export warns of it and Render Audio does not save it.

An effect after a plug-in with latency (on a clip or a track) hears audio that much older; its
automation is read at the time it hears, so a keyframe lands on the sound it was set on.

A plug-in binary replaced on disk while FilmCraft runs (an update) is not loaded again (plug-in
code is never unloaded): FilmCraft asks to "restart FilmCraft to use the new version". For VST3
and CLAP a rescan says so; for LV2, whose rescan reads only the bundle's description, the
plug-in says so when it is next started (it is then reported as not run). A replaced binary is
recognised by its size and modification time: an update that keeps both is not noticed, and
Audio Units (which the system loads) are not watched at all. So restart FilmCraft after updating
a plug-in, an Audio Unit included, even when no warning appears. The audio previews of a
mix with plug-ins are keyed on each plug-in's executable as this run of FilmCraft runs it (the
copy loaded, else the file on disk: its size and time) and on the bundle's other files (at most
64 of them), so a preview an old version made is not taken for the new one's (also by the same project
snapshot, and by a render that loads a file updated after its keys were chosen: that render is
not saved). That leaves an
update that only changes a bundle file past those 64 (a resource the plug-in reads, say) with the
same key, and Audio Units, which the system resolves, so only what the unit says of itself (its
version among it) is in the key. After such an update, delete the audio previews of the
sequences that use the plug-in, so they are rendered again.

The app and `filmcraft-cli` save the plug-in list to the same data folder. A scan that finds the
list saved by another of them while it ran does not save over it: it uses its own list in this
run, and says the list was not saved. The processes take turns on a lock file
(`audio-plugins.lock`, next to the list) for that check and the replacement, so it holds even
when two scans end at once.

## Automation

| Command | Does |
|---|---|
| `plugins.scan` `{"folders":[{"format":"vst3"\|"clap"\|"lv2"\|"au","path":str}]?,"background":bool?}` | Scans the standard folders (or the given ones), saves the list and returns it: `plugins`, `failures`, `folders`, `formats`, and `saved` (false with `saveError` when the list could not be saved: the next start without a scan restores the previous one). It waits for the scan (and for one already running); with `"background": true` it returns `{"job": id}` at once and the job (`jobs.list`) ends with the count found; cancelled (`jobs.cancel`, between formats) it keeps the previous list. `failures` also names plug-in folders that exist but cannot be read. |
| `plugins.list` `{}` | The plug-ins found, the formats this build hosts (`available`, `formats`), `scanAtStartup`, and the project's plug-in effects that cannot run here (`missing`, with `reason`). |
| `effects.list` `{"folder":"Audio Plug-ins"}` | Plug-ins as effects (`plugin:<format>:<id>`), with their parameters (`detail: true`). |
| `effects.apply` `{"effect":"plugin:lv2:…"\|"<plug-in name>"}` | Applies one to the selected (or given) clips. A name is looked up among the built-in effects first, so a plug-in named like one (Reverb, Compressor) is applied by its `plugin:…` id. |
| `effects.setParam` `{"clip":id,"effect":index,"param":"<id>","value":v}` | Sets a parameter (VST3 / CLAP / Audio Units: its number; LV2: the port symbol or the parameter's URI). A number takes a number in the shown units (see above); a switch takes `true` or `false`; a choice takes the option's zero-based index in the shown list, or its label (`"value":"Hall"`), not the plug-in's own value for it. |

The setting is `plugins.scanAtStartup`. A scan at startup loads whatever plug-ins the folders hold
then, so only the person turns it on, in Settings ▸ Audio Plug-ins: `prefs.set` refuses to turn it
on (it may turn it off).

## Starting playback in the middle

A plug-in that is started afresh (playback or a render from a point) first hears the audio before
that point, so its echoes and reverb are already there. How much follows the tail it reports (VST3
`getTailSamples`, CLAP `clap.tail`, Audio Unit tail time), on top of its latency: at least 0.5 s,
at most 10 s. 0.5 s for a tail that never ends, and for LV2, which has no way to report one.
Plug-ins in series are run up for the longest of their tails, not the sum.

## Limits

- Plug-ins run inside FilmCraft: a plug-in that crashes takes FilmCraft with it, scans included.
  A scan notes the file it is reading, so the next scan leaves that file alone and lists it as
  failed ("crashed during the last scan"). It is read again once it changes (an update), or after
  `audio-plugins-crashed.json` is deleted from the data folder. Closing FilmCraft while a scan
  reads a file counts the same way.
- Only effects with audio in and out are listed; instruments are not.
- Plug-in editor windows open only on Linux with X11; plug-in presets and saved plug-in state
  (beyond the parameter values) are not kept yet.
- A plug-in gets at most two channels: a mono plug-in hears the average of a stereo pair and fills
  both channels of it, and the channels past a plug-in's own (the surrounds of a 5.1 clip) pass
  through unchanged. A plug-in
  with latency on audio wider than it writes would leave those channels out of sync: its audio
  passes through instead, with the reason. A plug-in
  whose main input or output is wider than stereo (after FilmCraft asks for mono or stereo) is
  refused, not cut down. CLAP side-chain and other extra ports get buffers of their own width:
  extra inputs are silent, extra outputs are not used. VST3 side-chain and other extra buses are
  deactivated and handed over with their declared channel count and a channel-pointer array of
  null pointers (FilmCraft feeds and reads only the main bus); a bus of more than 64 channels
  refuses the plug-in.
- LV2 audio inputs after the first two, and any marked `lv2:isSideChain`, get silence; outputs
  after the second are not used. The main signal is the first two other inputs, so a side-chain a
  plug-in does not mark, as the second input of a mono one, is fed as the right channel.
- An LV2 bundle whose description names a binary outside the bundle folder (after links) is
  refused, at the scan and when started.
- LV2 parameters listed as `patch:writable` are offered only when the plug-in has an input atom
  port to send them on. An LV2 toggle (a toggled control port or a boolean `patch:writable`) is
  off at 0 and on at 1 whatever its declared range, as LV2 reads it (nonpositive off, positive
  on). An atom port whose `rsz:minimumSize` is over 64 MiB refuses the plug-in.
- CLAP: the calls CLAP reserves for the main thread (creating, activating, deactivating and
  destroying a plug-in, its port and parameter queries, and the `on_main_thread` callbacks it asks
  for) run on a dedicated thread per module, which FilmCraft treats as its main thread; processing
  runs on the renderer's threads. Editor windows are run by these dedicated threads (CLAP, VST3,
  LV2), not by the app's UI thread.
- Audio Units: version 2 units that open synchronously; version 3 units that only open
  asynchronously are skipped. They are compile-checked for macOS (x86_64 and arm64) but have not
  been run yet.
- VST2 is not supported: Steinberg no longer licenses the VST2 SDK, and there is no free
  replacement FilmCraft could ship.
