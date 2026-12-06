# Wingman in FilmCraft

In the desktop app, enable **Settings → General → Show Wingman pane**, then select **Wingman** in the header. The web build has no Wingman setting. Use `@sequence` to include the active timeline’s frame rate, playhead, and marks.

The [FilmCraft Wingman guide](https://github.com/CommanderTurtle/craft-libs/blob/feat/wingman/integrations/wingman/editors/filmcraft/docs/wingman.md) describes the panel, tools, and supported commands. The [shared integration](https://github.com/CommanderTurtle/craft-libs/tree/feat/wingman/integrations/wingman) owns the implementation; this workspace’s Cargo pin selects the version compiled by `cargo build --release`.
