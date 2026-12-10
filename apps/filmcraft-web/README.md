# filmcraft-web

FilmCraft in the browser (wasm32): the engine and egui UI on eframe's web runner, with browser
implementations of the host services (Blob media reads, downloads, OPFS auto-save and recovery,
WebAudio output, WebCodecs decoding) and the `window.filmcraft` agent API.

Build with `cargo xtask web [--serve PORT]`. Toolchain, architecture and the API: [docs/web.md](../../docs/web.md).

`web/` holds the static files copied next to the generated `filmcraft_web.js` / `.wasm`;
`tests/smoke.mjs` is a dependency-free headless-Chrome smoke test. `tests/recovery_startup.mjs`
checks rejected snapshots, download failures and same-name imports after skipped or unreadable
recovery media. Startup uses one complete media directory list to reserve existing names and restore readable files.
The `?fresh` option reserves names and skips restoration. A list error or more than 100,000 entries pauses
snapshots and copies of imported media.
Normal writes reject reserved recovery paths. Exclusive writes reject all OPFS paths and reserved media names.
These rejections leave the file table, storage, and write callbacks untouched.
Startup recovery warnings use fixed console messages; detailed project/storage errors remain in the recovery UI.
Other recovery-read failures keep snapshots paused while a copy is held or storage remains unavailable.
On `?fresh`, a storage request that stays pending times out. The editor opens with manual saves available.
Confirmed absence of a snapshot lets autosave resume; media copies remain allowed when names are protected.
The host can supply media through `filmcraft:open` under `/files/`. This preserves the paths in hosted projects.
In host mode, picker and drop imports and `filmcraft.importFiles` use `/session-files/<session>/`.
Standalone and custom runners also use this path when they cannot verify durable names.
Use the path that each import returns. Relink session imports when a project needs them after reload.
The hosted Media Browser starts at the virtual root and lists the `files` and `session-files` folders as media arrive.
The editor remains usable for manual saves while the recovery warning asks for a reload/retry.
If the browser does not support OPFS, reload alone cannot enable recovery; use manual saves or
an OPFS-capable browser. Run `node apps/filmcraft-web/tests/recovery_startup.mjs URL [CHROME]`
against the built app to exercise malformed-project recovery with an isolated browser profile.
Add `review` after the Chrome path to check the media directory failure and the hosted Media Browser.

Custom eframe runners use `WebApp::new(app)` to connect the app to its file intake. Set any audio or host
bridge and call `set_context` from the app creator to initialize the shared UI runtime. Keep the `WebRunner` alive for as long as
the embedded app is active so its callbacks can continue to run. Custom runners do not write
automatic browser snapshots. Imported media are not persisted until standalone startup has protected their
names; the provided `start` entry point initializes browser recovery. For the external-consumer regression,
set `BUILD_OUTPUT_DIR` and `CARGO_TARGET_DIR` to disposable output and run
`python3 apps/filmcraft-web/tests/custom_runner.py` through a runner that removes that output afterward.
