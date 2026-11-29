# Wingman capability map — FilmCraft

[Guide](wingman.md) · [Command index](wingman-commands.md) · [Capability map](wingman-parity.md)

**Live references:** `@sequence`, `@selection`. Type a reference in the composer to include it in the request.

| Editor workflow | What Wingman can do | Relevant tools |
| --- | --- | --- |
| Timeline | Read the active sequence, find a clip, then move, split or trim it. | `sequence_info`, `list_tracks`, `list_clips`, `move_clip`, `trim_clip` |
| Media and effects | Discover a project item, inspect the clip stack and look up effect parameters. | `list_media`, `find_effect`, `inspect_clip_effect` |
| Native editing | Search for caption, color, mask or audio automation commands and pass only the documented arguments. | `find_film_command`, `read_film_command`, `edit_film_command` |
| Visual review | Pause playback. A vision-enabled agent may request an exact CPU-rendered Program Monitor image; a GPU-only preview is not substituted. | Editor UI |

**Try it:** “List project media, identify the clip and track, inspect its effects, then add a keyframe to the intended parameter.”

## Maintaining the contract

From this checkout, run `cargo test --locked -p filmcraft-ui-egui --lib wingman`. The parity fixture compares this editor’s advertised tools with the command index and checks representative read/edit classifications as well as the native command IDs and their access levels. Update both when deliberately changing the contract. No provider, credentials, or sibling checkout is needed for the fixture.
