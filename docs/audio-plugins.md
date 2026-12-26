# Audio plug-ins

FilmCraft runs third-party audio effects in the **VST3**, **CLAP** and **LV2** formats on clips,
in playback and in export. They are not available in the web build. The host is tested on Linux
(real plug-ins and the test plug-in); on Windows it is built but not yet tested with plug-ins, and
on macOS it has not been built yet.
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

## Scanning

**Settings ▸ Plugins ▸ Audio Plug-ins**:

- **Scan the plug-in folders at every startup** (off by default): with it on, every start scans
  the folders again in the background and updates the list. With it off, FilmCraft uses the list
  of the last scan, saved as `audio-plugins.json` in its data folder.
- **Rescan**, next to it, scans the folders now and updates the list. Below it, the number of
  plug-ins found per format, and how many files could not be read (the log says why).

The Effects panel's **Audio Plug-ins** folder has the same **Rescan Plug-in Folders** row.

## Using a plug-in

The Effects panel lists the plug-ins found under **Audio Plug-ins**, one sub-folder per format
(only formats with plug-ins found appear). Apply one like a built-in audio effect: drag it onto an
audio clip, or select clips and double-click it. Search finds plug-ins by name or vendor.

Effect Controls shows the plug-in's parameters as ordinary controls: numbers, switches and lists.
They can be keyframed. A plug-in's own editor window is not opened.

Values are the plug-in's own, as it reports them: LV2 and CLAP parameters in their units (for
example dB); VST3 parameters as 0 to 1, the scale VST3 hosts exchange with plug-ins (a VST3 "Output"
of −24 to +12 dB shows as 0 to 1).

## Projects

The project saves each plug-in effect with its format, its identifier, where it was found, its
parameters and their values (and keyframes). Opened on a computer where the plug-in is missing,
the effect keeps its parameters and values, Effect Controls shows it as **missing** with the
reason, and its audio passes through unchanged until the plug-in is installed and the folders are
rescanned. Exports from `filmcraft-cli` run the plug-ins the project names from where they were
found.

## Automation

| Command | Does |
|---|---|
| `plugins.scan` `{"folders":[{"format":"vst3"\|"clap"\|"lv2","path":str}]?}` | Scans the standard folders (or the given ones), saves the list and returns it: `plugins`, `failures`, `folders`, `formats`. |
| `plugins.list` `{}` | The plug-ins found, the formats this build hosts (`available`, `formats`), `scanAtStartup`, and the project's plug-in effects that cannot run here (`missing`, with `reason`). |
| `effects.list` `{"folder":"Audio Plug-ins"}` | Plug-ins as effects (`plugin:<format>:<id>`), with their parameters (`detail: true`). |
| `effects.apply` `{"effect":"plugin:lv2:…"\|"<plug-in name>"}` | Applies one to the selected (or given) clips. |
| `effects.setParam` `{"clip":id,"effect":index,"param":"<id>","value":n}` | Sets a parameter (VST3 / CLAP: its number; LV2: the port symbol or the parameter's URI). |

The setting is `plugins.scanAtStartup` (`settings.set`).

## Limits

- Plug-ins run inside FilmCraft: a plug-in that crashes takes FilmCraft with it, scans included.
- Only effects with audio in and out are listed; instruments are not.
- Plug-in editor windows are not opened; plug-in presets and saved plug-in state (beyond the
  parameter values) are not kept yet.
- Mono and stereo clips only; a plug-in with other channel layouts gets its first two channels.
- The **Rescan** in Settings and the Effects panel scans while you wait.
- Audio Units (macOS) and VST2 are not supported. The VST2 SDK can no longer be licensed.
