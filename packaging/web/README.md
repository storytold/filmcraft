# Hosting FilmCraft for the web

`filmcraft-web-<version>.zip` (from the GitHub release, or `packaging/web/package.sh`) holds a
static site in `filmcraft-web-<version>/`:

| File | What it is |
|---|---|
| `index.html` | The page. It loads everything through relative URLs. |
| `filmcraft_web.js` | wasm-bindgen glue (generated, ES module) |
| `filmcraft_web_bg.wasm` | The app, about 13 MB, or 5 MB with compression |
| `filmcraft-cjk-sc.otf`, `filmcraft-cjk-sc.LICENSE.txt` | The Simplified Chinese interface font, fetched when Chinese is chosen (OFL 1.1) |
| `_headers`, `.htaccess` | Sample header rules for Netlify/Cloudflare Pages and Apache |

There is no server-side code. Upload the folder's contents anywhere that serves static files.
A release package needs `CRAFT_FONTS_DIR` set to the pinned craft-fonts checkout so the Chinese
font is included; `package.sh` refuses to package without it.

## Any path works

All URLs in `index.html` are relative, so the site works at a domain root
(`https://example.com/`), under a prefix (`https://example.com/tools/filmcraft/`) and from a CDN
bucket. The assets carry a content
hash in their URL (`index.html` loads them with `?v=<build hash>`), so they can be cached
forever. Only `index.html` needs revalidation.

## Fonts

To add fonts for titles and captions, put the files and their licences under `fonts/` beside
`index.html`. Add an optional UTF-8 `fonts/manifest.txt` in the
[craft-fonts](https://github.com/storytold/craft-fonts) format. Each face takes one line,
with spaces around the vertical bars.

```text
# family | style | file | scripts | licence | licence file | sha256 | source
Vazirmatn | Regular | fonts/Vazirmatn-Regular.ttf | Arab,Latn | OFL-1.1 | fonts/OFL.txt | REPLACE_WITH_SHA256 | https://github.com/rastikerdar/vazirmatn
```

Replace `REPLACE_WITH_SHA256` with the 64 hexadecimal digits from
`shasum -a 256 fonts/Vazirmatn-Regular.ttf`. Use the family and style recorded in the font.
Each family and style pair must be unique across the manifest, including collection
indices. Names differing only in ASCII case count as duplicates. If a face covers several
scripts, list them together on one row. The app rejects a manifest with duplicate faces.

Paths are relative to the app folder and must stay under `fonts/`. Use a `.ttf`, `.otf`, or
`.ttc` file. For a collection, append the zero-based face index, such as `fonts/family.ttc#2`,
and use the digest of the entire file on each row. List the scripts as comma-separated ISO
15924 tags. For example, `Arab` covers Persian text.

Reload the page. The font menus and `fonts.list` show the families as soon as the manifest
loads. A title or caption requests a file when it uses the family or needs a missing glyph
for a listed script. The browser checks the file using Subresource Integrity. A failed
network request gets one automatic retry. If a script font is unavailable the app tries
the next matching face. A missing manifest keeps the usual fonts. No wasm rebuild is needed.

Stepped video exports wait for the required fonts and report a warning if they have to
use a fallback. For a single frame, an image sequence or a GIF, retry the export once
the fonts finish loading if the app reports that it is waiting for them.

The manifest is limited to 512 KiB and 512 faces. The app accepts 32 MiB per hosted file
and keeps up to 96 MiB of hosted files per session. Serve the files from the same asset
base as the wasm and allow CORS if the embedding page uses another origin.

## Required server settings

- **MIME type:** serve `.wasm` as `application/wasm`. Browsers refuse to stream-compile it under
  any other type, and the app then loads slowly or not at all. Serve `.js` as `text/javascript`.
  Most hosts already do both. For nginx, check that `mime.types` has `application/wasm wasm;`.
- **Compression:** turn on gzip or Brotli for `.wasm`, `.js` and `.html`. That takes the
  download from about 13 MB to about 5 MB. You can also precompress (`brotli -k *.wasm`) and let
  the server send `Content-Encoding: br`.
- **Caching:** `Cache-Control: public, max-age=31536000, immutable` on the `.wasm` and `.js`
  files (their URLs carry the build hash), and `no-cache` on `index.html`. `index.html` must not
  be cached, or a browser can pair an old page with new files.
- **HTTPS:** WebGPU (and the clipboard) only work in a secure context, which means `https://`
  or `http://localhost`. Over plain HTTP elsewhere, the app falls back to WebGL2.
- **No special isolation headers:** FilmCraft doesn't use `SharedArrayBuffer`, so it doesn't
  need `Cross-Origin-Opener-Policy` or `Cross-Origin-Embedder-Policy`. If your site already sends
  COEP `require-corp`, also send `Cross-Origin-Resource-Policy: same-origin` (or `cross-origin`
  when the files live on a CDN) on the app's files.

nginx example:

```nginx
location /filmcraft/ {
    types { application/wasm wasm; text/javascript js; text/html html; }
    gzip on;
    gzip_types application/wasm text/javascript text/html;
    location ~* \.(wasm|js)$ { add_header Cache-Control "public, max-age=31536000, immutable"; }
    location ~* index\.html$ { add_header Cache-Control "no-cache"; }
}
```

Local test: `python3 -m http.server 8765` inside the folder, then open http://localhost:8765/.

## Embedding in a page (iframe)

```html
<iframe
  src="https://example.com/filmcraft/"
  title="FilmCraft video editor"
  style="width: 100%; height: 720px; border: 0;"
  allow="fullscreen; clipboard-read; clipboard-write"
  allowfullscreen>
</iframe>
```

- The app fills the iframe and follows its size, so size the iframe and not the app.
- Keyboard shortcuts go to the iframe after the user clicks into it, as with any embedded app.
- **Cross-origin embeds** work. Preferences are kept in the iframe's `localStorage`. Browsers
  that partition or block third-party storage may forget them between visits, and the app
  then starts with defaults.
- **Sandboxed iframes** need at least
  `sandbox="allow-scripts allow-same-origin allow-downloads allow-popups"`. Without
  `allow-same-origin` there's no storage. Without `allow-downloads`, Save and Export (browser
  downloads) are blocked.
- Don't send `X-Frame-Options: DENY` or a `frame-ancestors` CSP that excludes the embedding page.

## The parent bridge (`?host=parent`)

A page framing FilmCraft in a **same-origin** iframe can add `?host=parent` to the iframe's URL
(`https://example.com/filmcraft/?host=parent`) and have FilmCraft hand its files over instead of
downloading them. The two sides talk `postMessage` with plain window messages that carry a `type`:

| Message | Direction | Fields |
|---|---|---|
| `filmcraft:ready` | app → page | `version`, `appVersion`: the app is running and listening; send a file now |
| `filmcraft:open` | page → app | `name`, `bytes` (an `ArrayBuffer` or `Uint8Array`): a `.fcproj` opens like File › Open, anything else imports like a file dropped on the page. Over 512 MiB or malformed: refused with a message in the app, nothing crashes |
| `filmcraft:save` | app → page | `name`, `saveAs`, `bytes` (a transferred `ArrayBuffer`): every file the app would otherwise download — Save, Save As, Save a Copy, video / frame / audio exports, captions, interchange (AAF, OMF, EDL, markers), extracted audio, the schema backup. The page stores it and reports failures itself. `saveAs` says whether the file becomes the document's file — the project the next Save writes: `true` when the app adopts the file and the page didn't already have it as the document (Save As, and the first Save of a project the page never sent); `false` for a Save of the document under its own name and for every copy (Save a Copy, exports, the schema backup beside an upgraded project) |
| `filmcraft:dirty` | app → page | `dirty`: unsaved changes appeared or went away |
| `filmcraft:failed` | app → page | `error`: the app couldn't start (no WebGPU or WebGL2, for example) |

In host mode the app opens no demo project and restores nothing from an earlier visit (no OPFS
snapshot, no restored media), so the framing page should send the file to edit and guard leaving
the page while changes are unsaved. Written files are also kept in the app's virtual file table
(`filmcraft.files()` / `readFile`), but the host page is their destination. Opening `?host=parent`
outside an iframe gives the normal app with downloads.

## Same-document host mode (no iframe)

A host application can also run FilmCraft from its own document: it loads the wasm-bindgen module
itself and gives FilmCraft one of its own canvases, so there is no iframe and no `?host=parent`.
It opts in with `data-host="page"` on that canvas — the exact value `page` — and the canvas keeps
the id the app looks up (`id="filmcraft_canvas"`).

```html
<canvas id="filmcraft_canvas" data-host="page" style="width: 100%; height: 720px; display: block;"></canvas>
```

The page and the app then talk with DOM `CustomEvent`s on the canvas instead of `postMessage`.
The app dispatches the same messages it would post to a parent — `filmcraft:ready`,
`filmcraft:save`, `filmcraft:dirty`, `filmcraft:failed` — with the message fields (without the
`type`) as the event's `detail`, and it opens a file when the page dispatches a `filmcraft:open`
event with `detail: { name, bytes }`. Events do not bubble, so listen on the canvas itself (two
editors on one page can't hear each other).

Add the listeners before `init`: the app announces itself with `filmcraft:ready` while `init` is
still running, and a file sent in reply would otherwise be missed. And unlike the standalone
page, which starts itself, a host calls the glue's exported `start` with the canvas id after
`init`.

```js
import init, { start } from "./filmcraft_web.js"; // the wasm-bindgen glue shipped with the app

const canvas = document.getElementById("filmcraft_canvas");

canvas.addEventListener("filmcraft:ready", async () => {
  // The app is listening; hand it a project now, if you have one.
  const bytes = await projectBytes(); // an ArrayBuffer or Uint8Array
  canvas.dispatchEvent(new CustomEvent("filmcraft:open", {
    detail: { name: "Trailer.fcproj", bytes },
  }));
});

// Every file the app would otherwise download (Save, Save As, exports, …) arrives here.
canvas.addEventListener("filmcraft:save", (event) => {
  const { name, saveAs, bytes } = event.detail; // bytes is an ArrayBuffer
  // Store the file under `name`; `saveAs` says whether it becomes the document's file.
  // Report your own errors.
  storeFile(name, bytes, saveAs);
});
canvas.addEventListener("filmcraft:dirty", (event) => {
  unsaved = event.detail.dirty; // warn before leaving, as you like
});
canvas.addEventListener("filmcraft:failed", (event) => {
  showError(event.detail.error); // the app couldn't start
});

await init({ module_or_path: "./filmcraft_web_bg.wasm?v=<build hash>" });
// The canvas id the app renders on, then the folder the app's files are in: the Chinese font is
// fetched from there, not from this page. Leave the second argument out only when the page itself
// is beside the app's files.
await start("filmcraft_canvas", new URL("./", import.meta.url).href);
```

- Saves are not downloads in this mode: the `bytes` in `filmcraft:save` hold the saved file, and
  the host decides where the file goes.
- The assets carry their build hash as a `?v=` query (as `index.html` loads them), so they can
  be cached forever.
- FilmCraft has no user names that work could be signed with, so there is no `?author=`.
- An unframed page that uses `?host=parent` keeps the normal app with downloads.
  `data-host="page"` turns this mode on only when `?host=parent` is absent: if `?host=parent` is
  present it takes precedence, so a same-origin framed page uses the parent bridge, while an
  unframed or cross-origin page gets no bridge and keeps normal downloads.

The messages and both transports are the shared contract of [`craft-web-host`](https://github.com/storytold/craft-libs/tree/main/crates/web-host) (storytold/craft-libs#420), the same for every Craft app: its README lists every message, including `saved`, with the compatibility notes. In `filmcraft:ready`, `version` is the contract's (`"1"`) and `appVersion` is this app's release. FilmCraft reads bytes, so a host sends `bytes`, not a `File`.

### Trust and limits

- **Who is trusted.** In page host mode the page and FilmCraft share one document, so any script on the page can drive the app: open files in it and receive what it saves. Use this mode only for a page you control. The iframe mode (`?host=parent`) answers only the parent window, on the page's own origin.
- **Files from the host are untrusted input.** An opened file goes through the same reading as one picked with File ▸ Open or dropped on the window, with the same format limits; before it is copied into the app's memory, its size is checked against the host open limit (512 MiB) and a larger file is refused, and a name is cut to 255 characters.
- **The event and message names are the interface.** `filmcraft:ready`, `filmcraft:open`, `filmcraft:save`, `filmcraft:dirty` and `filmcraft:failed`, and the fields they carry (the same as the `?host=parent` messages), stay stable; changing one is a breaking change.

## Renderer selection and fallback flags

FilmCraft renders with wgpu. It uses **WebGPU** when the browser has it and falls back to
**WebGL2** on its own. URL query flags override this, and they work on the iframe `src` too:

| Flag | Effect |
|---|---|
| *(none)* | WebGPU if available, otherwise WebGL2 |
| `?webgl` | Force the WebGL2 backend (useful when a WebGPU driver misbehaves). The page reloads with it by itself when WebGPU is present but fails to start |
| `?cpu` | Force the CPU canvas path (slowest, most compatible) |

For example: `<iframe src="https://example.com/filmcraft/?webgl" ...>`.

A browser with neither WebGPU nor WebGL2 gets a message in place of the app.
