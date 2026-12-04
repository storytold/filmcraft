# Wingman in FilmCraft

[Command index](wingman-commands.md) · [Capability map](wingman-parity.md)

Enable **Settings → General → Show Wingman pane**, then select the labeled **Wingman** tile at the right of the header. Drag the pane’s left edge to resize it. **Open JSON** opens the current desktop profile’s configuration, including when running a self-isolated nightly.

Use `@sequence` for frame rate, resolution, playhead and marks; use `@selection` for the selected timeline clip IDs. Tracks, clips, markers and transitions can be read in pages of 40. Timeline reads return **ticks** (254,016,000,000 per second). Editing tools take **sequence frames**: frame zero is the beginning of the timeline, and a transition duration is a count of frames, not milliseconds.

- “Read @selection. Apply a 12-frame Cross Dissolve to the out edge of the selected video clip, then list the transitions on its track.”
- “Place a sequence marker called ‘Audio handoff’ at frame 360.”
- “Trim the tail of this clip back two frames using regular trim.” Specify **ripple** instead when later material should move.

Edits appear in normal Undo history. A vision-capable model can request the current picture when playback is paused and an exact CPU-rendered Program Monitor preview is available. This sends the picture, not the desktop or source file. A GPU-only preview is not read back just to satisfy a request.

**Film tools** searches the native command catalog. Start with project media IDs, place a clip on a named track, inspect its effect stack, add a mask, keyframe a color parameter, and add captions or mix automation. The catalog reports the arguments and time units for each operation. Use the normal picker to import footage; pause the transport before applying edits.

## Connection and access

**Open JSON** opens this profile’s `wingman.json`. Configure a chat-completions endpoint, then reload the models or choose **Find models**. Chat only sends no tools. Read only allows inspections; Read / write adds document edits. Read / write / MCP also makes explicitly connected external tools available. **Ask every time** is the initial approval policy. External actions do not become document Undo steps.

Type `@` for this editor’s context choices or `/help` for references. Use the arrow keys to select a suggestion, Tab to accept it, or Escape to dismiss it. In the composer, Ctrl+O toggles tool detail and Ctrl+T toggles reasoning. Use `/compact` to summarize earlier exchanges. **New chat** archives the current conversation for this session.
