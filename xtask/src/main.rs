//! Workspace automation: `cargo xtask <layers|wasm|ci>`.
//!
//! - `layers`: enforces the dependency layering of `docs/architecture.md` §1 (downward-only edges,
//!   listed same-layer edges, L0 codec crates depend on `bitstream` only, no UI/OS crates below L5).
//! - `wasm`: `cargo check --target wasm32-unknown-unknown` for every crate in L0–L4, the egui UI
//!   and the web app.
//! - `web [--dev] [--serve PORT]`: build the web app (`apps/filmcraft-web`) into
//!   `<target>/web/dist` with `wasm-bindgen` (docs/web.md); `--serve` serves it on localhost.
//! - `assets`: every asset file (image, icon, font, LUT, audio, video…) has a complete
//!   `<file>.attribution` sidecar and an entry in `ATTRIBUTION.md` (standards/clean-room.md).
//! - `fixtures [crate…]`: pre-generate the ffmpeg fixture matrix of the oracle tests (runs each
//!   crate's ignored `generate_fixtures` test, i.e. the same generators the tests use) and print
//!   what was made, reused or skipped.
//! - `parity [--area menus|effects|transitions] [--reference FILE] [--out FILE] [--min PERCENT]`:
//!   measured parity of our shipped menu bar, or of the effects / transitions the Effects panel
//!   lists, against a reference list (default: the local `plan/premiere/<area>.json`), presence and
//!   placement reported separately (`parity.rs`, docs/gaps.md G7).
//! - `ico <out.ico> <in.png>…`: pack PNGs into a Windows `.ico` (used by `packaging/icons.sh`).
//! - `i18n-report`: print the interface strings each language's catalog lacks (they show in
//!   English). It never fails.
//! - `ci`: fmt check, clippy -D warnings, tests (`cargo nextest run` when installed) and doctests,
//!   the i18n report, layers, assets, wasm.

mod ico;
mod parity;
mod version;
mod web_fonts;

use std::process::{Command, ExitCode};

use serde_json::Value;

/// (crate name without the `filmcraft-` prefix, layer).
const LAYERS: &[(&str, u8)] = &[
    ("testkit", 0),
    ("time", 0),
    ("geom", 0),
    ("color", 0),
    ("bitstream", 0),
    ("isobmff", 0),
    ("matroska", 0),
    ("cfb", 0),
    ("dng", 0),
    ("frame", 1),
    ("media", 1),
    ("project", 1),
    ("audio-dsp", 1),
    ("text", 1),
    ("edit", 2),
    ("codecs", 2),
    ("captions", 2),
    ("speech", 2),
    ("tts", 2),
    ("tts-text", 2),
    ("interchange", 2),
    ("render", 3),
    ("gpu", 3),
    ("golden", 3),
    ("scopes", 3),
    ("export", 3),
    ("format", 3),
    ("engine", 4),
    ("platform", 5),
    ("ui-egui", 5),
    ("automation", 5),
    ("filmcraft", 6),
    ("cli", 6),
    ("web", 6),
];

/// L0 crates that are not codecs/containers (no `bitstream`-only restriction).
const L0_FOUNDATION: &[&str] = &["time", "geom", "color", "bitstream", "testkit"];

/// Allowed same-layer edges (from, to).
const SAME_LAYER: &[(&str, &str)] =
    &[("media", "frame"), ("project", "media"), ("project", "frame"), ("export", "render"), ("gpu", "render"), ("cli", "filmcraft"), ("tts", "tts-text")];

/// Crates that must not appear below L5 (UI toolkits, windowing, OS audio/menus, and the
/// frontend framework crates only the egui layer and the apps use). `craft-control` is
/// deliberately absent: the engine (L4) uses its agent-settings types. `wgpu` is absent too:
/// the L3 `gpu` crate uses it by design (the wasm compositor).
const UI_ONLY: &[&str] = &[
    "craft-ui",
    "craft-behavior",
    "craft-host",
    "craft-window",
    "craft-keymap",
    "craft-theme",
    "craft-automation",
    "craft-update",
    "egui",
    "eframe",
    "egui-wgpu",
    "egui_extras",
    "egui_kittest",
    "winit",
    "rfd",
    "cpal",
    "muda",
];

/// craft-libs pins that deliberately differ from the workspace rev (package, rev): every other
/// craft-libs dependency must sit on the one workspace rev, moved in its own PR (AGENTS.md
/// rule 10). `craft-fcproj-format` carries the `.fcproj` schema migrations (v18/v19) and stays
/// on the rev those were defined against until the format crate's migration chain moves.
const CRAFT_LIBS_REV_EXCEPTIONS: &[(&str, &str)] = &[("craft-fcproj-format", "33fb95c7189686cab2fc0a6dbc1882ce7237e2c2")];

/// The pinned rev in a cargo source id (`git+…?rev=<40 hex>#<40 hex>`), if it is pinned at all.
fn source_rev(source: &str) -> Option<String> {
    let hex40 = |s: &str| (s.len() == 40 && s.chars().all(|c| c.is_ascii_hexdigit())).then(|| s.to_string());
    if let Some(frag) = source.rsplit('#').next()
        && let Some(rev) = hex40(frag)
    {
        return Some(rev);
    }
    let start = source.find("rev=")? + 4;
    let rest = &source[start..];
    let end = rest.find(['&', '#']).unwrap_or(rest.len());
    hex40(&rest[..end])
}

/// Violations of the single-rev rule among `(crate, dependency, pinned rev)` triples: the
/// canonical rev is the one most dependencies pin (ties break on the rev string, so the choice
/// is deterministic), exceptions aside.
fn rev_violations(deps: &[(String, String, Option<String>)]) -> Vec<String> {
    // Permitted exceptions do not vote: their rev is pinned by the exception, and counting it
    // could elect it canonical if a later change adds more deps at the exception rev.
    let mut counts: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for (_, dep, rev) in deps {
        if let Some(rev) = rev
            && !CRAFT_LIBS_REV_EXCEPTIONS.contains(&(dep.as_str(), rev.as_str()))
        {
            *counts.entry(rev).or_default() += 1;
        }
    }
    let Some((canonical, _)) = counts.iter().max_by(|a, b| a.1.cmp(b.1).then_with(|| a.0.cmp(b.0))) else {
        // Nothing is pinned anywhere, so there is no canonical rev to elect — but every
        // unpinned dep is still a violation, not a silent pass.
        return deps
            .iter()
            .filter(|(_, _, rev)| rev.is_none())
            .map(|(krate, dep, _)| format!("{krate}: `{dep}` from craft-libs is not pinned by rev; pin it in the manifest"))
            .collect();
    };
    let canonical = *canonical;
    fn short_rev(rev: &str) -> &str {
        rev.get(..8).unwrap_or(rev)
    }
    deps.iter()
        .filter_map(|(krate, dep, rev)| match rev {
            None => Some(format!("{krate}: `{dep}` from craft-libs is not pinned by rev; pin it in the manifest")),
            Some(r) if r == canonical => None,
            Some(r) if CRAFT_LIBS_REV_EXCEPTIONS.contains(&(dep.as_str(), r.as_str())) => None,
            Some(r) => Some(format!(
                "{krate}: `{dep}` pins craft-libs {}…, expected the workspace rev {}…; move every craft-libs dep together in its own PR (exceptions: CRAFT_LIBS_REV_EXCEPTIONS in xtask)",
                short_rev(r),
                short_rev(canonical)
            )),
        })
        .collect()
}

/// Every craft-libs dependency of every workspace crate (dev-deps included: a stale dev pin
/// skews the lockfile just the same), as `(crate, dependency, pinned rev)`.
fn craft_libs_deps(md: &Value) -> Vec<(String, String, Option<String>)> {
    let mut out = Vec::new();
    for p in md["packages"].as_array().into_iter().flatten() {
        let krate = p["name"].as_str().unwrap_or_default().to_string();
        for d in p["dependencies"].as_array().into_iter().flatten() {
            let source = d["source"].as_str().unwrap_or_default();
            if source.contains("storytold/craft-libs") {
                out.push((krate.clone(), d["name"].as_str().unwrap_or_default().to_string(), source_rev(source)));
            }
        }
    }
    out
}

fn short(name: &str) -> &str {
    name.strip_prefix("filmcraft-").unwrap_or(name)
}

fn layer_of(name: &str) -> Option<u8> {
    LAYERS.iter().find(|(n, _)| *n == short(name)).map(|(_, l)| *l)
}

fn metadata() -> Result<Value, String> {
    let out = Command::new(env!("CARGO")).args(["metadata", "--format-version", "1", "--no-deps"]).output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into());
    }
    serde_json::from_slice(&out.stdout).map_err(|e| e.to_string())
}

fn workspace_crates(md: &Value) -> Vec<(String, Vec<String>)> {
    md["packages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| p["name"] != "xtask")
        .map(|p| {
            let deps = p["dependencies"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|d| d["kind"].is_null() || d["kind"] == "build")
                .filter_map(|d| d["name"].as_str().map(str::to_string))
                .collect();
            (p["name"].as_str().unwrap_or_default().to_string(), deps)
        })
        .collect()
}

fn layers() -> Result<(), String> {
    let md = metadata()?;
    let mut errors = Vec::new();
    for (name, deps) in workspace_crates(&md) {
        let Some(l) = layer_of(&name) else {
            errors.push(format!("{name}: not assigned a layer (add it to xtask LAYERS and docs/architecture.md §1)"));
            continue;
        };
        for d in &deps {
            if l < 5 && UI_ONLY.contains(&d.as_str()) {
                errors.push(format!("{name} (L{l}) depends on UI/OS crate `{d}`"));
            }
            if !d.starts_with("filmcraft-") {
                continue;
            }
            let Some(dl) = layer_of(d) else {
                errors.push(format!("{}: depends on `{d}`, which has no layer (add it to xtask LAYERS and docs/architecture.md §1)", short(&name)));
                continue;
            };
            let (a, b) = (short(&name), short(d));
            if l == 0 && !L0_FOUNDATION.contains(&a) && b != "bitstream" {
                errors.push(format!("{a} (L0 codec/container) may depend only on bitstream, found {b}"));
            } else if dl > l {
                errors.push(format!("{a} (L{l}) depends upward on {b} (L{dl})"));
            } else if dl == l && l > 0 && !SAME_LAYER.contains(&(a, b)) {
                errors.push(format!("{a} → {b}: same-layer edge (L{l}) not in the allowed list"));
            }
        }
    }
    errors.extend(rev_violations(&craft_libs_deps(&md)));
    if errors.is_empty() {
        println!("layers: ok");
        Ok(())
    } else {
        Err(errors.join("\n"))
    }
}

/// File extensions that count as assets (standards/clean-room.md).
const ASSET_EXT: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "svg", "ico", "icns", "bmp", "tif", "tiff", "heic", "avif", "exr", "ttf", "otf", "ttc", "woff", "woff2", "cube",
    "3dl", "lut", "look", "wav", "mp3", "aac", "flac", "ogg", "opus", "m4a", "aif", "aiff", "mp4", "mov", "m4v", "mkv", "webm", "avi", "mxf", "psd", "ai",
    "eps", "pdf", "prproj", "ffx", "prfpset", "mogrt", "aep",
];

/// Sidecar fields that must be present and non-empty.
const REQUIRED_FIELDS: &[&str] = &["asset", "title", "author", "source", "license", "added"];

fn repo_files() -> Result<Vec<String>, String> {
    let out = Command::new("git").args(["ls-files", "--cached", "--others", "--exclude-standard"]).output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into());
    }
    Ok(String::from_utf8_lossy(&out.stdout).lines().map(str::to_string).filter(|f| std::path::Path::new(f).exists()).collect())
}

fn is_asset(path: &str) -> bool {
    std::path::Path::new(path).extension().and_then(|e| e.to_str()).is_some_and(|e| ASSET_EXT.contains(&e.to_ascii_lowercase().as_str()))
}

fn assets() -> Result<(), String> {
    let files = repo_files()?;
    let index = std::fs::read_to_string("ATTRIBUTION.md").map_err(|e| format!("ATTRIBUTION.md: {e}"))?;
    let mut errors = Vec::new();
    let mut n = 0;
    for f in files.iter().filter(|f| is_asset(f)) {
        n += 1;
        let lower = f.to_ascii_lowercase();
        if lower.contains("adobe") || lower.contains("premiere") {
            errors.push(format!("{f}: asset paths must not reference Adobe/Premiere (AGENTS.md §1)"));
        }
        let side = format!("{f}.attribution");
        match std::fs::read_to_string(&side) {
            Err(_) => errors.push(format!("{f}: missing attribution sidecar {side}")),
            Ok(text) => {
                for field in REQUIRED_FIELDS {
                    let ok = text.lines().any(|l| l.split_once(':').is_some_and(|(k, v)| k.trim() == *field && !v.trim().is_empty()));
                    if !ok {
                        errors.push(format!("{side}: field `{field}` missing or empty"));
                    }
                }
                let lic = text.lines().find_map(|l| l.split_once(':').filter(|(k, _)| k.trim() == "license").map(|(_, v)| v.trim().to_ascii_lowercase()));
                if lic.is_some_and(|l| l.contains("-nc") || l.contains("-nd") || l.contains("adobe") || l.contains("proprietary")) {
                    errors.push(format!("{side}: licence not allowed (no NC/ND, Adobe or proprietary licences)"));
                }
            }
        }
        if !index.contains(&format!("`{f}`")) {
            errors.push(format!("{f}: not listed in ATTRIBUTION.md"));
        }
    }
    for f in files.iter().filter(|f| f.ends_with(".attribution")) {
        let asset = f.trim_end_matches(".attribution");
        if !std::path::Path::new(asset).exists() {
            errors.push(format!("{f}: sidecar for a file that does not exist"));
        }
    }
    if errors.is_empty() {
        println!("assets: ok ({n} assets attributed)");
        Ok(())
    } else {
        Err(errors.join("\n"))
    }
}

fn run(cmd: &mut Command) -> Result<(), String> {
    eprintln!("$ {cmd:?}");
    let st = cmd.status().map_err(|e| e.to_string())?;
    if st.success() { Ok(()) } else { Err(format!("failed: {cmd:?}")) }
}

/// Crates above L4 that must also build for the web.
const WEB_CRATES: &[&str] = &["filmcraft-ui-egui", "filmcraft-web"];

fn wasm() -> Result<(), String> {
    let md = metadata()?;
    let mut cmd = Command::new(env!("CARGO"));
    cmd.args(["check", "--target", "wasm32-unknown-unknown", "--keep-going"]);
    let mut n = 0;
    for (name, _) in workspace_crates(&md) {
        if layer_of(&name).is_some_and(|l| l <= 4) || WEB_CRATES.contains(&name.as_str()) {
            cmd.args(["-p", &name]);
            n += 1;
        }
    }
    if n == 0 {
        return Ok(());
    }
    run(&mut cmd)?;
    println!("wasm: ok ({n} crates)");
    Ok(())
}

/// The wasm-bindgen CLI must match the `wasm-bindgen` crate version exactly.
const WASM_BINDGEN: &str = "0.2.129";

fn target_dir() -> std::path::PathBuf {
    std::env::var_os("CARGO_TARGET_DIR").map(std::path::PathBuf::from).unwrap_or_else(|| std::path::PathBuf::from("target"))
}

/// Build the web app into `<target>/web/dist` (see docs/web.md).
fn web(args: &[String]) -> Result<(), String> {
    let dev = args.iter().any(|a| a == "--dev");
    let serve = args.iter().position(|a| a == "--serve").map(|i| args.get(i + 1).and_then(|p| p.parse::<u16>().ok()).unwrap_or(8765));
    let profile = if dev { "dev" } else { "release" };
    let mut build = Command::new(env!("CARGO"));
    build.args(["build", "--target", "wasm32-unknown-unknown", "-p", "filmcraft-web", "--profile", profile]);
    run(&mut build)?;
    let out = Command::new("wasm-bindgen")
        .arg("--version")
        .output()
        .map_err(|_| format!("wasm-bindgen CLI not found: cargo install wasm-bindgen-cli --version {WASM_BINDGEN} --locked"))?;
    let v = String::from_utf8_lossy(&out.stdout);
    if !v.contains(WASM_BINDGEN) {
        return Err(format!(
            "wasm-bindgen CLI is {} but the crate is {WASM_BINDGEN}: cargo install wasm-bindgen-cli --version {WASM_BINDGEN} --locked",
            v.trim()
        ));
    }
    let dir = if dev { "debug" } else { "release" };
    let wasm = target_dir().join("wasm32-unknown-unknown").join(dir).join("filmcraft_web.wasm");
    let dist = target_dir().join("web").join("dist");
    let _ = std::fs::remove_dir_all(&dist);
    std::fs::create_dir_all(&dist).map_err(|e| e.to_string())?;
    run(Command::new("wasm-bindgen").args(["--target", "web", "--no-typescript", "--out-dir"]).arg(&dist).arg(&wasm))?;
    let bg = dist.join("filmcraft_web_bg.wasm");
    if !dev && Command::new("wasm-opt").arg("--version").output().is_ok() {
        // optional: smaller and faster (binaryen); skipped when not installed
        let opt = dist.join("filmcraft_web_opt.wasm");
        run(Command::new("wasm-opt")
            .args(["-O2", "--enable-bulk-memory", "--enable-nontrapping-float-to-int", "--enable-sign-ext", "--enable-mutable-globals"])
            .arg(&bg)
            .arg("-o")
            .arg(&opt))?;
        std::fs::rename(&opt, &bg).map_err(|e| e.to_string())?;
    }
    // index.html loads the glue and the wasm with `?v=<hash of this build>`: hosts cache them as
    // immutable (packaging/web/_headers), so a new build must change their URLs.
    let build = {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325; // FNV-1a
        for f in ["filmcraft_web.js", "filmcraft_web_bg.wasm"] {
            for b in std::fs::read(dist.join(f)).map_err(|e| format!("{f}: {e}"))? {
                h = (h ^ b as u64).wrapping_mul(0x100_0000_01b3);
            }
        }
        format!("{h:016x}")
    };
    let web = std::path::Path::new("apps/filmcraft-web/web");
    for e in std::fs::read_dir(web).map_err(|e| e.to_string())?.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if name == "index.html" {
            let html = std::fs::read_to_string(e.path()).map_err(|e| format!("{name}: {e}"))?;
            std::fs::write(dist.join(&name), html.replace("__FC_BUILD__", &build)).map_err(|e| format!("{name}: {e}"))?;
        } else if !name.ends_with(".attribution") {
            std::fs::copy(e.path(), dist.join(&name)).map_err(|e| format!("{name}: {e}"))?;
        }
    }
    web_fonts::stage(&root(), &dist)?;
    web_fonts::stage_chinese(&root(), &dist)?;
    let size = |p: &std::path::Path| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
    let total = dir_size(&dist);
    println!("web: {} ({:.1} MB wasm, {:.1} MB total)", dist.display(), size(&bg) as f64 / 1e6, total as f64 / 1e6);
    if let Some(port) = serve {
        serve_dir(&dist, port)?;
    }
    Ok(())
}

/// Recursively sum the sizes of all regular files under `dir` (including nested `fonts/ui/`).
fn dir_size(dir: &std::path::Path) -> u64 {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| {
            let path = entry.path();
            match std::fs::metadata(&path) {
                Ok(meta) if meta.is_dir() => dir_size(&path),
                Ok(meta) if meta.is_file() => meta.len(),
                _ => 0,
            }
        })
        .sum()
}

/// A tiny static file server for the web build (localhost only). Sends the cross-origin
/// isolation headers so `crossOriginIsolated` is true, like a production deployment would.
fn serve_dir(dir: &std::path::Path, port: u16) -> Result<(), String> {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind(("127.0.0.1", port)).map_err(|e| format!("127.0.0.1:{port}: {e}"))?;
    println!("serving {} on http://127.0.0.1:{port}/", dir.display());
    // Idle or slow clients hold a thread each: cap the threads, the header bytes and each wait.
    const MAX_CONNECTIONS: usize = 64;
    const MAX_HEADER_BYTES: u64 = 16 * 1024;
    let active = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    for stream in listener.incoming().flatten() {
        let dir = dir.to_path_buf();
        if active.fetch_add(1, std::sync::atomic::Ordering::AcqRel) >= MAX_CONNECTIONS {
            active.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
            continue; // dropped: the client sees a closed connection
        }
        let done = active.clone();
        let spawned = std::thread::Builder::new().spawn(move || {
            struct Release(std::sync::Arc<std::sync::atomic::AtomicUsize>);
            impl Drop for Release {
                fn drop(&mut self) {
                    self.0.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
                }
            }
            let _release = Release(done);
            let mut stream = stream;
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(10)));
            let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(10)));
            let mut line = String::new();
            let mut reader = BufReader::new(std::io::Read::take(
                match stream.try_clone() {
                    Ok(s) => s,
                    Err(_) => return,
                },
                MAX_HEADER_BYTES,
            ));
            if reader.read_line(&mut line).is_err() {
                return;
            }
            loop {
                let mut h = String::new();
                if reader.read_line(&mut h).map(|n| n == 0).unwrap_or(true) || h.trim().is_empty() {
                    break;
                }
            }
            let path = line.split_whitespace().nth(1).unwrap_or("/").split(['?', '#']).next().unwrap_or("/");
            let file = served_path(&dir, path);
            let (status, body) = match std::fs::read(&file) {
                Ok(b) => ("200 OK", b),
                Err(_) => ("404 Not Found", b"not found".to_vec()),
            };
            let mime = match file.extension().and_then(|e| e.to_str()).unwrap_or("") {
                "html" => "text/html; charset=utf-8",
                "js" => "text/javascript",
                "wasm" => "application/wasm",
                "svg" => "image/svg+xml",
                "png" => "image/png",
                "json" => "application/json",
                "ttf" => "font/ttf",
                "otf" => "font/otf",
                "txt" => "text/plain; charset=utf-8",
                "mp4" => "video/mp4",
                "webm" => "video/webm",
                _ => "application/octet-stream",
            };
            let head = format!(
                "HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nCross-Origin-Opener-Policy: same-origin\r\nCross-Origin-Embedder-Policy: require-corp\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes()).and_then(|_| stream.write_all(&body));
        });
        if spawned.is_err() {
            active.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
        }
    }
    Ok(())
}

fn served_path(root: &std::path::Path, request_path: &str) -> std::path::PathBuf {
    use std::path::Component;
    if request_path == "/" {
        return root.join("index.html");
    }
    let repeated_root = request_path.starts_with("//");
    let raw = request_path.strip_prefix('/').unwrap_or(request_path);
    let relative = std::path::Path::new(raw);
    let windows_prefix = raw.contains('\\') || raw.split('/').next().is_some_and(|part| part.ends_with(':'));
    if !repeated_root && !windows_prefix && relative.components().all(|part| matches!(part, Component::Normal(_))) {
        root.join(relative)
    } else {
        // A path that cannot name a child of the document root deliberately misses.
        root.join(".invalid-request-path")
    }
}

#[cfg(test)]
mod serve_tests {
    use super::served_path;
    use std::path::Path;

    #[test]
    fn preview_paths_cannot_escape_the_document_root() {
        let root = Path::new("/dist");
        assert_eq!(served_path(root, "/"), root.join("index.html"));
        assert_eq!(served_path(root, "/assets/app.js"), root.join("assets/app.js"));
        for hostile in ["/../etc/passwd", "//etc/passwd", "/a/../../etc/passwd", r"C:\\Windows\\win.ini"] {
            assert_eq!(served_path(root, hostile), root.join(".invalid-request-path"));
        }
    }
}

/// (crate, test target, test) whose ignored test builds that crate's fixture matrix.
const FIXTURE_GENERATORS: &[(&str, &str, &str)] = &[
    ("isobmff", "it", "oracle_demux::generate_fixtures"),
    ("matroska", "oracle", "generate_fixtures"),
    ("codecs", "it", "mxf_oracle::generate_fixtures"),
    ("codecs", "it", "mpeg_oracle::generate_fixtures"),
    ("codecs", "it", "ogg_oracle::generate_fixtures"),
];

fn fixtures(only: &[String]) -> Result<(), String> {
    let unknown: Vec<&String> = only.iter().filter(|o| !FIXTURE_GENERATORS.iter().any(|(c, _, _)| *c == short(o))).collect();
    if !unknown.is_empty() {
        let known: Vec<&str> = FIXTURE_GENERATORS.iter().map(|(c, _, _)| *c).collect();
        return Err(format!("no fixture generator for {unknown:?} (known: {})", known.join(", ")));
    }
    let Some(ff) = filmcraft_testkit::ffmpeg() else {
        return Err("ffmpeg not found: set FILMCRAFT_FFMPEG=/path/to/ffmpeg or put ffmpeg on PATH".into());
    };
    println!("ffmpeg:   {}", ff.display());
    println!("fixtures: {}", filmcraft_testkit::fixtures::fixtures_root().display());
    let (mut made, mut cached, mut skipped) = (0, 0, 0);
    let mut failed = Vec::new();
    for (krate, target, test) in FIXTURE_GENERATORS.iter().filter(|(c, _, _)| only.is_empty() || only.iter().any(|o| short(o) == *c)) {
        let pkg = format!("filmcraft-{krate}");
        println!("\n== {pkg} ({test})");
        let mut cmd = Command::new(env!("CARGO"));
        cmd.args(["test", "--release", "-p", &pkg, "--test", target, "--", "--ignored", "--exact", test, "--nocapture"]);
        cmd.stderr(std::process::Stdio::inherit());
        let out = cmd.output().map_err(|e| e.to_string())?;
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let Some(rest) = line.strip_prefix("FIXTURE ") else { continue };
            match rest.split_whitespace().next() {
                Some("made") => made += 1,
                Some("cached") => cached += 1,
                _ => skipped += 1,
            }
            println!("  {rest}");
        }
        if !out.status.success() {
            failed.push(pkg);
        }
    }
    println!("\nfixtures: {made} made, {cached} already present, {skipped} skipped");
    if failed.is_empty() { Ok(()) } else { Err(format!("fixture generation failed in {}", failed.join(", "))) }
}

fn ci() -> Result<(), String> {
    let cargo = env!("CARGO");
    run(Command::new(cargo).args(["fmt", "--check"]))?;
    run(Command::new(cargo).args(["clippy", "--workspace", "--all-targets", "--", "-D", "warnings"]))?;
    let tested = tests();
    i18n_report(true);
    tested?;
    layers()?;
    assets()?;
    wasm()
}

/// Lib, bin and integration tests (examples aren't linked; clippy checked them), then doctests,
/// which nextest doesn't run.
fn tests() -> Result<(), String> {
    let cargo = env!("CARGO");
    let targets = ["--workspace", "--lib", "--bins", "--tests", "--no-fail-fast"];
    let nextest = Command::new(cargo).args(["nextest", "--version"]).output().is_ok_and(|o| o.status.success());
    if nextest {
        run(Command::new(cargo).args(["nextest", "run"]).args(targets))?;
    } else {
        println!("cargo-nextest not found, running cargo test (install: cargo install cargo-nextest --locked)");
        run(Command::new(cargo).arg("test").args(targets))?;
    }
    run(Command::new(cargo).args(["test", "--workspace", "--doc"]))
}

/// The missing-translations report (`i18n::tests::missing_translations_report` in
/// `filmcraft-ui-egui`), printed to the log. A missing translation never fails a build, so
/// neither does this. After `tests`, `workspace` selects the packages and targets the test run
/// did, so it reuses that build: `-p filmcraft-ui-egui --lib` alone resolves features differently
/// and recompiled for about 3 minutes.
fn i18n_report(workspace: bool) {
    let selection: &[&str] = if workspace { &["--workspace", "--lib", "--bins", "--tests"] } else { &["-p", "filmcraft-ui-egui", "--lib"] };
    let filter = ["--", "--exact", "i18n::tests::missing_translations_report", "--nocapture"];
    if let Err(e) = run(Command::new(env!("CARGO")).arg("test").args(selection).args(filter)) {
        eprintln!("i18n report not printed: {e}");
    }
}

/// The headless playback benchmark (`crates/ui-egui/examples/bench_playback.rs`); extra
/// arguments go to the benchmark (`cargo xtask bench-playback --scenario stack3 --res full`).
fn bench_playback() -> Result<(), String> {
    let extra: Vec<String> = std::env::args().skip(2).collect();
    run(Command::new(env!("CARGO")).args(["run", "--release", "-p", "filmcraft-ui-egui", "--example", "bench_playback", "--"]).args(&extra))
}

/// The benchmark suite (`crates/ui-egui/examples/bench/`): decode, playback, scrubbing, timeline
/// UI, export, project save/open and peak memory, written to `target/bench/bench-<label>.{json,md}`
/// (`cargo xtask bench --sections decode,scrub --repeat 3 --label after`). See docs/performance.md.
fn bench() -> Result<(), String> {
    let extra: Vec<String> = std::env::args().skip(2).collect();
    run(Command::new(env!("CARGO")).args(["run", "--release", "-p", "filmcraft-ui-egui", "--example", "bench", "--"]).args(&extra))
}

/// The workspace root (the parent of `xtask/`).
fn root() -> std::path::PathBuf {
    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    // `xtask/` always has a parent; if it somehow did not, fall back to the manifest dir itself.
    manifest_dir.parent().unwrap_or(manifest_dir).to_path_buf()
}

fn main() -> ExitCode {
    let task = std::env::args().nth(1).unwrap_or_default();
    let r = match task.as_str() {
        "layers" => layers(),
        "wasm" => wasm(),
        "assets" => assets(),
        "fixtures" => fixtures(&std::env::args().skip(2).collect::<Vec<_>>()),
        "ci" => ci(),
        "i18n-report" => {
            i18n_report(false);
            Ok(())
        }
        "bench" => bench(),
        "bench-playback" => bench_playback(),
        "web" => web(&std::env::args().skip(2).collect::<Vec<_>>()),
        "version" => {
            let rest: Vec<String> = std::env::args().skip(2).collect();
            version::run(&root(), &rest.iter().map(String::as_str).collect::<Vec<_>>())
        }
        "parity" => {
            let rest: Vec<String> = std::env::args().skip(2).collect();
            parity::run(&root(), &rest.iter().map(String::as_str).collect::<Vec<_>>())
        }
        "ico" => {
            let rest: Vec<String> = std::env::args().skip(2).collect();
            ico::run(&rest.iter().map(String::as_str).collect::<Vec<_>>())
        }
        _ => Err(
            "usage: cargo xtask <layers|assets|wasm|web [--dev] [--serve PORT]|fixtures [crate…]|parity [--area menus|effects|transitions] [--reference FILE] [--out FILE] [--min PERCENT]|ico OUT IN…|version [set X.Y.Z]|ci|bench [args]|bench-playback [args]>"
                .into(),
        ),
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    fn macos_packaging(file: &str) -> String {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../packaging/macos").join(file);
        // Git may check out packaging files with CRLF on Windows.
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display())).replace("\r\n", "\n")
    }

    /// Voice-over recording needs both halves on macOS: the usage string (else the permission
    /// prompt never appears) and the hardened-runtime audio-input entitlement (else the input is
    /// blocked). Regression test for #659.
    #[test]
    fn macos_bundle_may_use_the_microphone() {
        let plist = macos_packaging("Info.plist.in");
        assert!(plist.contains("<key>NSMicrophoneUsageDescription</key>"));
        let entitlements = macos_packaging("entitlements.plist");
        assert!(entitlements.contains("<key>com.apple.security.device.audio-input</key>\n  <true/>"));
    }
}

#[cfg(test)]
mod rev_tests {
    use super::{CRAFT_LIBS_REV_EXCEPTIONS, rev_violations, source_rev};

    fn dep(krate: &str, name: &str, rev: Option<&str>) -> (String, String, Option<String>) {
        (krate.to_string(), name.to_string(), rev.map(str::to_string))
    }

    #[test]
    fn source_rev_reads_the_pinned_commit() {
        let rev = "69c746e9a8e2865d1664fe498b141790cf0da77b";
        assert_eq!(source_rev(&format!("git+https://github.com/storytold/craft-libs?rev={rev}#{rev}")).as_deref(), Some(rev));
        assert_eq!(source_rev(&format!("git+https://github.com/storytold/craft-libs?rev={rev}")).as_deref(), Some(rev));
        assert_eq!(source_rev("git+https://github.com/storytold/craft-libs?branch=main"), None);
        assert_eq!(source_rev("registry+https://github.com/rust-lang/crates.io-index"), None);
    }

    #[test]
    fn only_the_workspace_rev_and_the_named_exception_pass() {
        let main = "a".repeat(40);
        let old = "b".repeat(40);
        let deps = vec![
            dep("filmcraft-a", "craft-video", Some(&main)),
            dep("filmcraft-b", "craft-media", Some(&main)),
            dep("filmcraft-c", "craft-jpeg", Some(&old)),
            dep("filmcraft-d", "craft-fcproj-format", CRAFT_LIBS_REV_EXCEPTIONS.first().map(|e| e.1)),
            dep("filmcraft-e", "craft-ui", None),
        ];
        let violations = rev_violations(&deps);
        assert_eq!(violations.len(), 2, "{violations:?}");
        assert!(violations.iter().any(|v| v.contains("craft-jpeg") && v.contains("expected the workspace rev")), "{violations:?}");
        assert!(violations.iter().any(|v| v.contains("craft-ui") && v.contains("not pinned")), "{violations:?}");
    }

    #[test]
    fn exceptions_do_not_vote_and_unpinned_deps_are_reported_without_a_canonical() {
        let main = "a".repeat(40);
        let exc = CRAFT_LIBS_REV_EXCEPTIONS[0].1;
        let mut deps = vec![dep("filmcraft-a", "craft-video", Some(&main)), dep("filmcraft-b", "craft-media", Some(&main))];
        // Three deps at the exception rev would outvote the workspace rev if exceptions voted.
        for krate in ["filmcraft-c", "filmcraft-d", "filmcraft-e"] {
            deps.push(dep(krate, "craft-fcproj-format", Some(exc)));
        }
        deps.push(dep("filmcraft-f", "craft-jpeg", Some(exc)));
        let violations = rev_violations(&deps);
        assert_eq!(violations.len(), 1, "only the non-exception dep at the exception rev: {violations:?}");
        assert!(violations[0].contains("craft-jpeg"), "{violations:?}");

        let unpinned = vec![dep("filmcraft-a", "craft-video", None), dep("filmcraft-b", "craft-ui", None)];
        let violations = rev_violations(&unpinned);
        assert_eq!(violations.len(), 2, "no canonical rev still reports every unpinned dep: {violations:?}");
    }
}
