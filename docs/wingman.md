# Wingman in FilmCraft

Save as .fcproj projects to retain chats, drafts, earlier threads and context summaries. **Threads** reopens or deletes them; save afterward. Sharing a project also shares its chat text and tool receipts. Credentials, provider configuration, approvals and preview pixels are not automatically embedded, and reopening never runs an action. Rendered or lossy exports do not retain conversations.

Initially added in [PR#226](https://github.com/storytold/craft-ai-integrations/pull/226), so long as `../craft-ai-integrations/integrations/wingman/.cargo/editor.toml` exists, the build includes the wingman bridge, similar to how `craft-fonts` works when the adjacent folder is present for craft-related fonts' inclusion in the build, the ai-integrations layer must be cloned adjacently, the build will automatically include this layer thereafter.

From the directory containing this editor, run `git clone --branch feat/wingman https://github.com/CommanderTurtle/craft-ai-integrations.git craft-ai-integrations`. Then run `cargo build --release` inside the editor checkout. Without the integration, the same command builds the regular app.

Adding or removing the sibling checkout changes Cargo's dependency graph. Run that build once without `--locked` before using locked checks or packaging; keep the resulting local lockfile with that build configuration. Stock CI and release jobs remain stock unless their builder supplies the sibling checkout.

Enable **Settings → General → Show Wingman pane**, then select **Wingman** in the header. Use `@sequence` to include the active timeline’s frame rate, playhead, and marks.

[FilmCraft tool guide](https://github.com/CommanderTurtle/craft-ai-integrations/blob/feat/wingman/integrations/wingman/editors/filmcraft/docs/wingman.md)

`cargo build --release --features wingman` explicitly selects the default-enabled integration; `--all-features` includes it too. The adjacent checkout is still required: no Wingman code is downloaded or bundled when it is absent, and Cargo reports that the feature was skipped. Plain `cargo build --release` continues to include it automatically when present.
