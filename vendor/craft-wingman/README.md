# Wingman

Native assistant panel for ArtCraft document editors. The host owns the document, the selection and undo. The panel owns the provider connection, thread, approvals and external tools.

Enable **Show Wingman pane** in the host's settings, then open Wingman in the editor. **Settings JSON** opens the current desktop profile's `wingman.json`. A new file points to `http://127.0.0.1:8000/v1`. Reload declared models or choose **Find models** for a configured discovery endpoint. No connection is made simply by enabling the launcher. A remote endpoint receives the text and approved context you send to it.

Each agent can have its own model, instructions, credentials, context window, reasoning levels and capabilities. The configuration vocabulary matches [GridCraft Wingman](https://github.com/CommanderTurtle/gridcraft/blob/42556202b3bd204026cf4aab34e146a66fc9d376/docs/wingman.md); available tool sections and references belong to the current editor. Type `@` to attach a supported live reference. `/help` lists that host's references. Enter sends; Shift+Enter adds a line.

Chat only exposes no tools. Read only exposes inspection. Read / write adds native edit commands. Read / write / MCP also permits **explicitly connected** servers from `context_servers`. Approvals default to **Ask every time**. Changing modes or agents or closing the pane revokes standing approvals. Native visual inspection, when supplied by the editor and model, always needs a separate approval. A change in document or selection invalidates pending calls. External actions are outside the document undo stack.

**New chat** archives the previous thread for this session; **History** reopens a thread for its original agent. Ctrl+O and Ctrl+T in the composer toggle tool details and reasoning. `/compact` summarizes the preceding conversation. Tool rounds can be bounded or unlimited; Stop cancels further work and retains completed edit receipts.

Host integration: set the existing profile directory with `set_config_dir`, expose a default-off launcher and a resizable right dock, and call `Wingman::close` when dismissed. Implement `Host` with a stable target token and a typed allowlist, routing edits through the same command history as the native UI. Tools declare whether they write, their JSON schema, and their section. Do not expose arbitrary shell, file or dispatcher access. See [NOTICE](NOTICE) for component provenance.
