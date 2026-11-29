# FilmCraft audit and local-AI change notes

Scope: the `filmcraft-main` zip as downloaded. Checked by reading, grep and building; the full
UI was not run, and the whole workspace was not linted or tested (see "Not checked").

## Findings, most important first

1. **MCP server had no file-access roots (security): fixed, with a known gap.** `AGENTS.md` rule 18
   says `filmcraft-cli mcp` must refuse to start without `--automation-read-root` and
   `--automation-write-root` and refuse files outside them. It now does: `mcp` exits without both
   options, and every path in a `command_run`, `command_batch`, `media_import` or control-channel
   call is resolved (`..`, links, relative paths) and must be inside the read root (import, open,
   probe, relink) or the write root (any other command with a path); see
   `crates/automation/src/roots.rs`. Still open: file access the engine does later on its own is
   not covered: saving a project to the path it was opened from, auto-save, caches and scratch
   disks, and media a project file refers to. Closing that means routing the engine's 128 direct
   `std::fs` uses through the roots.
2. **`allow` attributes against the lint rule.** Rule 13 says to fix what a lint reports, not
   silence it. There are 88 `#[allow(...)]` outside `crates/platform`; 59 are
   `clippy::too_many_arguments` (functions that want a parameter struct), 10 `dead_code`, 4
   `clippy::panic`. Worth a sweep, lowest risk first.
3. **Premiere parity is the project's own stated goal, and it is far along but not finished.**
   `ROADMAP.md` puts feature breadth near 86% and "ready for real work" near 56%. The ranked work is
   in `docs/gaps.md`; the largest items are `.prproj` import (G2), hardware acceleration (G5), UI
   fidelity (G8), plugin hosting (G11) and AI features (G12). "Make it like Premiere" is therefore
   not a single change; it is that list.
4. **Windows build gotcha.** A checkout in a deeply nested folder fails to link
   (`LNK1104`) because the output path passes 260 characters. Build with a short
   `CARGO_TARGET_DIR` such as `C:\fct`.
5. **Workspace warning.** `workspace.package.repository` is reported unused by the current Cargo.
   Harmless.

Layering is clean: `cargo xtask layers` passes. `crates/engine`, `crates/ui-egui` and the others
use the panic-denying lints; counts of `unwrap`/`expect` in `src` files are mostly in unit tests
and were not separated out.

## Not checked

Rendering and codec correctness, GPU paths, the egui UI, the web app, installers and signing, the
whole-workspace clippy and test run, wasm builds (`cargo xtask wasm`), accessibility rules (21), and
asset provenance (`cargo xtask assets`).

## Local AI (new)

Adds `crates/ai` (`filmcraft-ai`, layer L2) and `ai.*` engine commands. A language model on this
computer through Ollama; **Qwen is preferred** (`qwen3`, then `qwen2.5`) and any installed model is
used if no Qwen model exists. Install one with `ollama pull qwen3:8b`.

| Command | What it does |
|---|---|
| `ai.status` | Is Ollama reachable, which model would be used, what is installed |
| `ai.translateCaptions` | `{"to":"French","track":id?}` adds a translated copy of a caption track; the original is kept, timing is kept, one undo removes it |
| `ai.summarizeTranscript` | A short summary and topic list of the active sequence's transcript |

- Off by default. Build with `--features ai` (`cargo run -p filmcraft --features ai`, or
  `filmcraft-cli`); without it the commands report "not available in this build".
- **Privacy:** only loopback hosts (`localhost`, `127.0.0.1`, `[::1]`) are accepted, so transcripts
  and captions never leave the machine. `OLLAMA_HOST` or a `host` parameter can change the port.
- The model call happens before the edit, so a failed or malformed answer leaves the project
  untouched. A batch whose answer has the wrong number of lines is retried line by line.
- Commands run on the calling thread and block until the model answers; a long caption track on a
  CPU can take minutes. A background job with progress would be the next step.
- **No panel yet.** Per rule 14 the commands are the interface; menu entries appear from the command
  registry, but there is no dedicated settings or progress panel. That is the next piece of work.

Checks run: `cargo test -p filmcraft-ai --features ollama` (11 pass, plus one ignored live test
that passed against a local Ollama with `gemma4:e2b`), `cargo test -p filmcraft-engine --lib
ai_tests` (4 pass), clippy `-D warnings` and `cargo fmt --check` on both crates with the feature on
and off, `cargo xtask layers`, and `cargo check -p filmcraft-cli --features ai`. Qwen itself was not
tested because it is not installed on this machine.
