# Wingman in FilmCraft

Desktop chats, drafts, earlier threads, context summaries and tool receipts are saved as `<project filename>-wingman.json` beside the project, not inside it. The session loads when Wingman first opens. If the project has changed since the last chat save, check that the file is yours before choosing **Attach existing chats…**. Save As follows the new project filename, even when the pane has not opened, and preserves any destination chats as separate threads. Untitled projects retain chats in this window until saved. Browser builds use **Threads → Session JSON** to export or import chats explicitly. Session JSON keeps history, not model preferences, credentials, destination fingerprints, approvals or preview pixels. Older profiles are ignored. You can read chats offline; confirm the selected destination before sending restored history. Secrets typed in chats or returned by tools can still be saved; reopening never runs an action.

New chats leave the native project format unchanged, so stock apps can open and save the project without touching its separate session. On desktop, older embedded chats migrate to the session file before their embedded copy is removed. The on-disk project still contains those chats until you save it again; do not share the old project as chat-free before that save.

In a browser, exporting Session JSON does not remove embedded chats. Export the session first, then use **Threads → Delete project chats… → Delete all chats** and save the document to remove its embedded copy. Keep the exported JSON if you want to restore those chats later.

Legacy projects containing embedded extensions still need an enabled open/save to migrate their chats. New sidecar-only saves keep the stock schema; no newer project reader is needed just for Wingman conversations.

Initially added in [PR#226](https://github.com/storytold/craft-ai-integrations/pull/226), so long as `../craft-ai-integrations/crates/app/ai-panel/bridge/editor.toml` exists, the build includes the wingman bridge, similar to how `craft-fonts` works when the adjacent folder is present for craft-related fonts' inclusion in the build, the ai-integrations layer must be cloned adjacently, the build will automatically include this layer thereafter.

From the directory containing this editor, run `git clone --branch feat/wingman https://github.com/CommanderTurtle/craft-ai-integrations.git craft-ai-integrations`. Then run `cargo build --release` inside the editor checkout. Without the integration, the same command builds the regular app.

Cargo reads the sibling’s build configuration even with `--no-default-features`. Use only a trusted checkout. For stock releases build without that sibling; for Wingman releases record both reviewed commits. Changing the layout can change dependency resolution: build once without `--locked` and keep the resulting lockfile with that configuration.

Enable **Settings → General → Show Wingman pane**, then select **Wingman** in the header. Use `@sequence` to include the active timeline’s frame rate, playhead, and marks.

[FilmCraft tool guide](https://github.com/CommanderTurtle/craft-ai-integrations/blob/feat/wingman/crates/app/ai-panel/editors/filmcraft/docs/wingman.md)

Plain `cargo build --release` automatically includes Wingman when the adjacent checkout is present. The application’s default-enabled `wingman` feature forwards through its internal dependencies; `--features wingman` selects it explicitly and `--all-features` includes it. `--no-default-features` disables it for the selected application package. Without the adjacent checkout, Cargo reports that Wingman was skipped and builds the stock application. No Wingman implementation is fetched as a substitute; the declared official `craft-ai-agents` permissions dependency and ordinary native dependencies can still require Cargo’s normal Git/registry fetches.
