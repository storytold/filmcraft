# Custom actions

A custom action is a list of FilmCraft commands that you write once in a small text file and run on
the selected clips with one command. The file is data only: no script, no program, no file paths and
no network address. There is no panel or menu for it yet: run it from the command line, as an agent
or over the [control channel](control-protocol.md).

## The file

One file is `Custom Actions/<any folder name>/action.json` in FilmCraft's data folder (on macOS
`~/Library/Application Support/FilmCraft`, on Windows `%APPDATA%\FilmCraft`, on Linux
`~/.local/share/filmcraft`; the command line's `--data-dir` names another one). Make the folders
yourself: FilmCraft only reads them. The web version has no data folder.

```json
{
  "schema": 1,
  "id": "me.fades",
  "name": "Fades",
  "version": "1",
  "description": "Fades at the free edges of the selected video clips, then a label.",
  "author": "Me",
  "actions": [
    {
      "id": "apply",
      "label": "Fade In and Out",
      "steps": [
        { "command": "sequence.applyVideoTransition", "target": "selectedVideoClips", "only": "freeStart",
          "params": { "edge": "in", "frames": 12 } },
        { "command": "sequence.applyVideoTransition", "target": "selectedVideoClips", "only": "freeEnd",
          "params": { "edge": "out", "frames": 12 } },
        { "command": "edit.label", "target": "selectedClips", "params": { "label": "Violet" } }
      ]
    }
  ]
}
```

| Key | Meaning |
| --- | --- |
| `schema` | Required. `1`. A higher number is refused as made for a newer FilmCraft. |
| `id` | Required. 1 to 64 letters, digits, dots, dashes or underscores; what `customActions.run` takes as `file`. |
| `name` | Required. At most 80 characters. |
| `version`, `author` | Optional, at most 80 characters each. |
| `description` | Optional, at most 2000 characters. |
| `actions` | At most 16. |
| `actions[].id` | Required, like `id`; unique in the file. |
| `actions[].label` | Optional, at most 80 characters: the name of the undo step. Without it the file's `name`. |
| `actions[].steps` | At most 32, run in order. |
| `steps[].command` | Required: one of the commands below. |
| `steps[].params` | The command's parameters, as `filmcraft-cli describe <command>` lists them. |
| `steps[].target` | `selectedClips`, `selectedVideoClips` or `selectedAudioClips`. |
| `steps[].only` | With a `target`: `freeStart`, `freeEnd`, `touchingStart` or `touchingEnd`. |

An unknown key is refused. So are `controls`, `when` and `{placeholders}`, which this version does
not read.

## Commands

`sequence.applyVideoTransition`, `sequence.applyAudioTransition`, `effects.apply`, `effects.remove`,
`effects.setParam`, `edit.label`, `clip.rename`, `clip.enable`, `clip.link`,
`clip.scaleToFrameSize`, `clip.speedDuration`, `clip.audioGain`, `clip.frameHold`, `markers.add`.

`clip.enable` turns each clip on or off, the opposite of what it was. `clip.link` unlinks the clips
when any of them is linked, else links them. `clip.scaleToFrameSize` and `markers.add` take no
`target`; `clip.scaleToFrameSize` turns the setting on or off for every selected clip.
`effects.apply` takes no transition here: use `sequence.applyVideoTransition` or
`sequence.applyAudioTransition`.

## Which clips a step works on

A step with a `target` gets the selected clips of that kind. `only` keeps those with a free start or
end (no clip on the track ends or begins exactly there) or a touching one. The clips are worked out
again for each step, after the steps before it. Where `clip.frameHold` cuts a clip, the later steps
get the held part in its place; the run ends with the selection it began with. A command may also
act on linked clips, as it does when you name clips to it. A step that finds no clip is skipped.

A step without a `target` runs the command once with its `params` alone, so the command chooses what
it works on as it does for any caller: the selection, or the playhead.

## Rules

- One run is one undo step, and one entry in the command journal.
- If a step fails, what the run did is taken back and the message names the file, the step and the
  command. A project that was saved can then still count as changed.
- A run in which no step ran is an error.
- A parameter that holds a folder, a drive or an address such as `https://` is refused. Only `name` and
  `comment` may hold a `/` or `\`.
- A file is at most 64 KB. Symbolic links are not followed; on macOS and Linux neither are hard
  links. At most 200 folders are read, in name order.
- Two files with the same `id`: the first folder in name order wins. The ids `search`, `reload`,
  `openFolder`, `broken` and `broken.…` are reserved, as is `<id>.enabled` or `<id>.reset` beside a
  file called `<id>`.

## Commands for running them

| Command | Parameters | Returns |
| --- | --- | --- |
| `customActions.list` | | `folder`, `folderError`, `files` (each with `folder`, `id`, `name`, `error`, `actions`), `truncated`, `limit` |
| `customActions.reload` | | reads the folder again, then the same as `list` |
| `customActions.run` | `file` (the id), `action` (needed when the file has several) | `file`, `action`, `commands` (how many ran), `clips` (how many clips the steps with a `target` were given) |

```sh
filmcraft-cli exec customActions.list
printf '%s\n' '{"id":"edit.selectAll"}' '{"id":"customActions.run","params":{"file":"me.fades"}}' |
  filmcraft-cli --project p.fcproj --save run -
```
