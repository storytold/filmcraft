# Wingman in FilmCraft

Enable **Settings → General → Show Wingman pane**, then select **Wingman** in the header. Use `@sequence` to include the active timeline’s frame rate, playhead, and marks.

From this app checkout, run `cargo build --release`. Cargo includes Wingman when `../craft-ai-integrations/integrations/wingman` is present; without it the same command builds the regular app. No feature flag, model server, or prebuilt Wingman binary is required to build.

The companion checkout contains this editor’s tool guide at `integrations/wingman/editors/filmcraft/docs/wingman.md`.
