//! The MCP server. Tool names are snake_case.

use std::sync::{Arc, Mutex, PoisonError};

use base64::Engine as _;
use filmcraft_engine::Session;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock as Content};
use rmcp::{ErrorData as McpError, ServerHandler, ServiceExt, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::live::{Live, LiveConfig, Target};
use crate::roots::AutomationRoots;
use crate::{AutomationError, BridgeClient, png_rgba};

pub enum Backend {
    Headless(Arc<Mutex<Session>>),
    Bridge(Arc<BridgeClient>),
    /// The open window while agents may use it, otherwise a headless session ([`crate::live`]).
    Live(Arc<Live>),
}

/// Where one tool call runs, found once per call ([`FilmcraftMcp::on`]). A call made of several
/// requests (a batch, a long export's polls, a frame render) keeps it, so a live session that finds
/// the app gone halfway doesn't finish the call in another session.
#[derive(Clone)]
pub(crate) enum On {
    Session(Arc<Mutex<Session>>),
    App(Arc<BridgeClient>),
}

/// The bridge tools that drive the live app's input: while file access is confined they are
/// refused, since they could drive its file dialogs past the roots. `ui_control` is refused with
/// them (it calls any control-channel method, `ui.set` included, which can point the app's
/// exports and scratch disks anywhere).
const DRIVING_UI: &[&str] = &["ui.click", "ui.drag", "ui.key", "ui.type"];

/// A panic payload as text.
fn panic_message(p: Box<dyn std::any::Any + Send>) -> String {
    p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_else(|| "panic".into())
}

/// A failed blocking task: a panic is reported as an internal error and the session stays usable.
fn join_error(e: tokio::task::JoinError) -> AutomationError {
    match e.try_into_panic() {
        Ok(p) => AutomationError::Other(format!("internal error: {}", panic_message(p))),
        Err(e) => AutomationError::Other(e.to_string()),
    }
}

#[derive(Clone)]
pub struct FilmcraftMcp {
    backend: Arc<Backend>,
    /// Bridge `render_frame` moves the app's one playhead and screenshots the one Program monitor, so
    /// calls (which MCP clients may send in parallel) take turns instead of seeing each other's frame.
    render_lock: Arc<tokio::sync::Mutex<()>>,
    /// While confined, bridge commands take turns: the check that the app's ingest is off and the command it
    /// lets through are two requests, and a `file.open` sent in parallel could turn ingest on between them.
    confined_lock: Arc<tokio::sync::Mutex<()>>,
    /// The folders commands may read and write (`--automation-read-root/--automation-write-root`);
    /// `None`: nothing is confined.
    roots: Option<Arc<AutomationRoots>>,
    tool_router: ToolRouter<Self>,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct ListParams {
    /// Only commands whose id or label contains this text (case-insensitive).
    #[serde(default)]
    pub filter: Option<String>,
    /// Only commands that can run right now.
    #[serde(default)]
    pub enabled_only: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RunParams {
    /// Command id, e.g. `sequence.addEdit`, `timeline.trim`, `effects.apply`, `file.import`.
    pub id: String,
    /// Parameters object (see `params` in `command_list`).
    #[serde(default)]
    pub params: Option<Value>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct BatchStep {
    /// Command id.
    pub id: String,
    /// Parameters object.
    #[serde(default)]
    pub params: Option<Value>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct BatchParams {
    /// Commands to run in order.
    pub steps: Vec<BatchStep>,
    /// Stop at the first failing step (default true).
    #[serde(default)]
    pub stop_on_error: Option<bool>,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct RenderParams {
    /// Timeline time in seconds (default: the playhead).
    #[serde(default)]
    pub seconds: Option<f64>,
    /// Longest side of the PNG (default 960).
    #[serde(default)]
    pub max_side: Option<u32>,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct ShotParams {
    /// Panel to crop to (e.g. `Timeline`, `Program`); omit for the whole window.
    #[serde(default)]
    pub panel: Option<String>,
    /// Longest side of the PNG (default 1600).
    #[serde(default)]
    pub max_side: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ClickParams {
    /// Element id from `ui_elements` (e.g. `timeline.track.V1.lock`, `tools.Razor`, `project.item.12`).
    #[serde(default)]
    pub id: Option<String>,
    /// Or screen coordinates in points.
    #[serde(default)]
    pub x: Option<f64>,
    #[serde(default)]
    pub y: Option<f64>,
    /// left | right | middle
    #[serde(default)]
    pub button: Option<String>,
    /// Number of clicks (0–10; defaults to 1). Use 2 for double-click. Larger values are rejected.
    #[serde(default)]
    pub count: Option<u32>,
    /// {"shift":bool,"alt":bool,"command":bool,"ctrl":bool}
    #[serde(default)]
    pub modifiers: Option<Value>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DragParams {
    /// Start: {"id":..} or {"x":..,"y":..} (optionally "fx"/"fy" fractions inside the element).
    pub from: Value,
    /// End point, same forms.
    pub to: Value,
    /// Movement steps (0–1024; defaults to 12; 0 or 1 uses 2). Larger values are rejected.
    #[serde(default)]
    pub steps: Option<u32>,
    #[serde(default)]
    pub modifiers: Option<Value>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct KeyParams {
    /// Key with optional modifiers, e.g. `Space`, `Cmd+K`, `Shift+Delete`, `I`, `L`.
    pub key: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TypeParams {
    pub text: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct MediaImportParams {
    /// Absolute paths to media files (MP4/MOV, WAV/MP3/FLAC/AIFF/Ogg, PNG/JPEG/…).
    pub paths: Vec<String>,
    /// Bin ID to import into (optional).
    #[serde(default)]
    pub bin: Option<u64>,
    /// Import numbered stills as an image sequence (optional, default false).
    #[serde(default)]
    pub image_sequence: Option<bool>,
}

/// `file.import` params for a `media_import` call.
fn media_import_params(p: MediaImportParams) -> Value {
    let mut params = json!({"paths": p.paths});
    if let Some(bin) = p.bin {
        params["bin"] = json!(bin);
    }
    if let Some(seq) = p.image_sequence {
        params["imageSequence"] = json!(seq);
    }
    params
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct ElementsParams {
    /// Only element ids starting with this prefix (e.g. `timeline.clip.`).
    #[serde(default)]
    pub prefix: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ControlParams {
    /// Any control-channel method (e.g. `ui.set`, `ui.scroll`, `ui.timeline.hit`, `ui.playback`).
    pub method: String,
    #[serde(default)]
    pub params: Option<Value>,
}

fn ok_json(v: &Value) -> CallToolResult {
    CallToolResult::success(vec![Content::text(serde_json::to_string_pretty(v).unwrap_or_default())])
}
fn fail(e: impl std::fmt::Display) -> CallToolResult {
    CallToolResult::error(vec![Content::text(e.to_string())])
}
fn png_result(png: &[u8], note: &str) -> CallToolResult {
    CallToolResult::success(vec![Content::image(base64::engine::general_purpose::STANDARD.encode(png), "image/png"), Content::text(note.to_string())])
}
fn wrap(r: Result<Value, AutomationError>) -> Result<CallToolResult, McpError> {
    Ok(match r {
        Ok(v) => ok_json(&v),
        Err(e) => fail(e),
    })
}

impl FilmcraftMcp {
    /// A server on an in-process `session`, with nothing confined.
    pub fn headless(session: Session) -> Self {
        Self {
            backend: Arc::new(Backend::Headless(Arc::new(Mutex::new(session)))),
            render_lock: Arc::default(),
            confined_lock: Arc::default(),
            roots: None,
            tool_router: Self::tool_router(),
        }
    }
    /// A server on the app listening at `addr`, with nothing confined.
    pub fn bridge(addr: &str) -> Result<Self, AutomationError> {
        Ok(Self {
            backend: Arc::new(Backend::Bridge(Arc::new(BridgeClient::new(addr)?))),
            render_lock: Arc::default(),
            confined_lock: Arc::default(),
            roots: None,
            tool_router: Self::tool_router(),
        })
    }

    /// Confine an in-process session's file services to `roots`, refusing if jobs, autosave, or
    /// queued exports are already active.
    fn confine_session(s: &Arc<Mutex<Session>>, roots: &Arc<AutomationRoots>) -> Result<(), AutomationError> {
        let mut g = s.lock().unwrap_or_else(PoisonError::into_inner);
        let pair = roots.resolved_pair();
        if g.files_confined {
            if g.files_confined_roots.as_ref() != Some(&pair) {
                return Err(AutomationError::BadRequest("session is already confined to different automation roots".into()));
            }
            return Ok(());
        }
        if g.jobs.iter().any(|j| j.result.lock().unwrap_or_else(PoisonError::into_inner).is_none()) {
            return Err(AutomationError::BadRequest("confine the session before starting jobs".into()));
        }
        // The worker saves into a folder beside the open project, or the project itself, which no check here sees.
        if g.persistence.is_some() {
            return Err(AutomationError::BadRequest("stop the autosave worker before confining the session".into()));
        }
        // Queued exports keep the paths they were given, and starting one doesn't check them again.
        if !g.export_queue.items.is_empty() {
            return Err(AutomationError::BadRequest("confine the session before queueing exports".into()));
        }
        g.services = Arc::new(crate::confined_services::ConfinedServices::new(g.services.clone(), roots.clone()));
        // Sources opened so far (`--project`) read through the old services: open them again.
        g.media.clear();
        g.files_confined = true;
        g.files_confined_roots = Some(pair);
        Ok(())
    }

    /// Confine the files commands may read and write (`#985`): every command run through this
    /// server, on any backend, must keep its file parameters inside the roots, and a headless
    /// session's own file access is checked too. `None` (the default) leaves everything as it is.
    ///
    /// An error if a headless session already has a job running, since the job keeps the sources
    /// it opened and nothing here can reach them, or has anything in its export queue, since each
    /// item keeps its own output path. Confine the session before starting either, as the CLI does.
    pub fn with_roots(mut self, roots: Option<Arc<AutomationRoots>>) -> Result<Self, AutomationError> {
        if let (Some(r), Backend::Headless(s)) = (&roots, &*self.backend) {
            Self::confine_session(s, r)?;
        }
        self.roots = roots;
        Ok(self)
    }
    /// Plain `mcp`: the open window while agents may use it, otherwise headless ([`crate::live`]).
    pub fn live(config: LiveConfig) -> Self {
        Self {
            backend: Arc::new(Backend::Live(Arc::new(Live::new(config)))),
            render_lock: Arc::default(),
            confined_lock: Arc::default(),
            roots: None,
            tool_router: Self::tool_router(),
        }
    }

    pub async fn serve_stdio(self) -> Result<(), AutomationError> {
        self.serve_io(tokio::io::stdin(), tokio::io::stdout()).await
    }

    /// Serve MCP over any line stream. A line that isn't JSON gets a JSON-RPC parse error
    /// (`-32700`, id null) instead of being dropped silently; the rest go to the rmcp service. One
    /// writer task owns `output`, so replies never interleave. Parse errors wait for room in a
    /// small queue before more input is read: a client that sends junk and never reads its output
    /// stalls its own input instead of growing the server's memory.
    pub async fn serve_io(
        self,
        input: impl tokio::io::AsyncRead + Unpin + Send + 'static,
        output: impl tokio::io::AsyncWrite + Unpin + Send + 'static,
    ) -> Result<(), AutomationError> {
        // A full-size 268M-pixel RGBA PNG encoded as base64 can exceed 1 GiB.
        // Bound both directions without imposing the internal duplex pipe's 1 MiB capacity.
        const MAX_MCP_LINE: usize = 2 * 1024 * 1024 * 1024;
        let craft::jsonrpc::async_lines::Adapter { service_in, service_out, tasks } =
            craft::jsonrpc::async_lines::spawn(input, output, MAX_MCP_LINE, MAX_MCP_LINE);
        let running = self.serve((service_in, service_out)).await.map_err(|e| AutomationError::Other(format!("MCP init: {e}")))?;
        let r = running.waiting().await.map_err(|e| AutomationError::Other(e.to_string()));
        tasks.finish().await;
        r.map(|_| ())
    }

    /// Where the next call runs. A live session looks for the app first (or applies the closed-app
    /// choice); its error tells the agent what to do.
    pub(crate) async fn on(&self) -> Result<On, AutomationError> {
        match &*self.backend {
            Backend::Headless(s) => Ok(On::Session(s.clone())),
            Backend::Bridge(b) => Ok(On::App(b.clone())),
            Backend::Live(live) => match live.resolve().await.map_err(AutomationError::Other)? {
                Target::Window(b) => Ok(On::App(b)),
                Target::Headless(h) => Ok(On::Session(h.session.clone())),
            },
        }
    }

    /// Run an engine command on whichever backend. With roots in force, the command's file
    /// parameters are checked first: one outside them is an error the agent can act on.
    pub async fn run(&self, id: &str, params: Value) -> Result<Value, AutomationError> {
        let on = self.on().await?;
        self.run_on(&on, id, params).await
    }

    /// Run an engine command where `on` says, enforcing automation roots when configured.
    pub(crate) async fn run_on(&self, on: &On, id: &str, params: Value) -> Result<Value, AutomationError> {
        let _turn = match (&self.roots, on) {
            (Some(_), On::App(_)) => Some(self.confined_lock.lock().await),
            _ => None,
        };
        let params = match self.roots.clone() {
            Some(roots) => {
                let on_app = matches!(on, On::App(_));
                if on_app {
                    AutomationRoots::check_bridge_command(id, &params).map_err(AutomationError::BadRequest)?;
                } else if let On::Session(s) = on {
                    Self::confine_session(s, &roots)?;
                }
                // The check of a write walks folders, which doesn't belong on an async worker.
                let id_owned = id.to_string();
                let checked = tokio::task::spawn_blocking(move || {
                    roots.check_command(&id_owned, &params)?;
                    // Only now, with the paths inside the roots, may the files themselves be looked at.
                    if on_app {
                        roots.check_bridge_media_files(&id_owned, &params)?;
                    }
                    Ok::<_, String>(params)
                })
                .await
                .map_err(join_error)?
                .map_err(AutomationError::BadRequest)?;
                // A session in the app isn't confined, so its ingest would still run. Only a clear "off" will do.
                if let On::App(b) = on
                    && AutomationRoots::names_files(id)
                    && b.execute("project.inspect", json!({})).await?.get("ingestEnabled") != Some(&Value::Bool(false))
                {
                    return Err(AutomationError::BadRequest(format!(
                        "`{id}` is not available while file access is confined and ingest is on in the app's project: \
                         it copies what is imported to a folder of its own. Turn ingest off in the app's Project Settings first"
                    )));
                }
                checked
            }
            None => params,
        };
        // The app's Auto Save writes into a folder beside the open project, or over the project, wherever it lives, and
        // the person at its keyboard can turn it on at any time. Only a clear "off" will do, so both settings are asked
        // before every command.
        if self.roots.is_some()
            && let On::App(b) = on
        {
            for key in ["autoSave.enabled", "autoSave.saveCurrentProject"] {
                if b.execute("prefs.get", json!({"key": key})).await? != Value::Bool(false) {
                    let why = format!("the app's Auto Save writes beside the open project, wherever it lives: turn off `{key}` in its settings first");
                    return Err(AutomationError::BadRequest(why));
                }
            }
        }
        match on {
            On::Session(s) => {
                let s = s.clone();
                let id = id.to_string();
                tokio::task::spawn_blocking(move || {
                    // A command that panicked earlier poisoned the lock; the session is still usable.
                    let mut g = s.lock().unwrap_or_else(PoisonError::into_inner);
                    g.execute(&id, params).map_err(AutomationError::from)
                })
                .await
                .map_err(join_error)?
            }
            On::App(b) => b.execute(id, params).await,
        }
    }

    /// The project tree plus the active sequence (null when there is none).
    ///
    /// `project.inspect` and `sequence.inspect` are two separate calls (two lock scopes in
    /// headless mode, two round trips to the app in bridge mode), so the active sequence can
    /// change between them if another client, or the app's own UI, switches sequence tabs in
    /// that window (#1477). Pinning `sequence.inspect` to the `activeSequence` id this
    /// `project.inspect` just reported keeps the pair consistent: the returned `sequence`, when
    /// not null, always describes the sequence the returned `project.activeSequence` names.
    async fn document(&self) -> Result<Value, AutomationError> {
        let on = self.on().await?;
        let project = self.run_on(&on, "project.inspect", json!({})).await?;
        // `ItemId` is a u64 (`item_p` parses the `item` param with `u64_p`): read it as one too,
        // not `as_i64`, so an id above `i64::MAX` is still looked up instead of silently going null.
        let active = project.get("activeSequence").and_then(Value::as_u64);
        let sequence = match active {
            Some(id) => self.run_on(&on, "sequence.inspect", json!({"item": id})).await.ok(),
            None => None,
        };
        Ok(json!({"project": project, "sequence": sequence}))
    }

    /// The open app this call goes to, or why there is none.
    async fn app(&self) -> Result<Arc<BridgeClient>, String> {
        match self.on().await.map_err(|e| e.to_string())? {
            On::App(b) => Ok(b),
            On::Session(_) => Err(self.no_window()),
        }
    }

    /// Why a tool that needs the open window has none in this session.
    fn no_window(&self) -> String {
        match &*self.backend {
            Backend::Live(_) => "this tool needs the open FilmCraft window, and this MCP session works without one: agents aren't turned on \
                 for FilmCraft (Settings ▸ AI Integrations, or with the suite's AI-MCP flag the ArtCraft Launcher's AI agents switch), \
                 or FilmCraft was closed and Settings ▸ AI Integrations ▸ When FilmCraft \
                 Is Closed is set to work without a window (or `--when-closed headless`). The session stays without a window; start a new \
                 MCP session once FilmCraft is open"
                .into(),
            _ => "this tool needs the open FilmCraft window: turn on agents in FilmCraft's Settings ▸ AI Integrations (with the suite's \
                 AI-MCP flag: ArtCraft Launcher › Settings › AI agents) and run plain `filmcraft-cli mcp` (without --headless)"
                .into(),
        }
    }

    /// Call `method` on the live app: refused for [`DRIVING_UI`] while confined, an error without a window.
    async fn ui(&self, method: &str, params: Value) -> Result<CallToolResult, McpError> {
        if let Some(roots) = &self.roots
            && DRIVING_UI.contains(&method)
        {
            return Ok(fail(format!(
                "`{method}` is not available while file access is confined ({}): the live app's file dialogs could write outside the roots",
                roots.describe()
            )));
        }
        match self.app().await {
            Ok(b) => wrap(b.call(method, params).await),
            Err(e) => Ok(fail(e)),
        }
    }
}

#[tool_router]
impl FilmcraftMcp {
    #[tool(
        title = "List commands",
        description = "List every command (id, label, menu path, shortcut, parameter doc, enabled now). Menus, shortcuts, panels and timeline gestures all map to these ids.",
        annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true, open_world_hint = false)
    )]
    async fn command_list(&self, Parameters(p): Parameters<ListParams>) -> Result<CallToolResult, McpError> {
        let r = self.run("command.list", json!({})).await.map(|v| {
            let f = p.filter.unwrap_or_default().to_ascii_lowercase();
            let only = p.enabled_only.unwrap_or(false);
            Value::Array(
                v.as_array()
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|c| {
                        let id = c["id"].as_str().unwrap_or("").to_ascii_lowercase();
                        let label = c["label"].as_str().unwrap_or("").to_ascii_lowercase();
                        (f.is_empty() || id.contains(&f) || label.contains(&f)) && (!only || c["enabled"].as_bool() == Some(true))
                    })
                    .collect(),
            )
        });
        wrap(r)
    }

    #[tool(
        title = "Run a command",
        description = "Run a command by id with JSON params, e.g. {\"id\":\"timeline.razor\",\"params\":{\"seconds\":3.5}} or {\"id\":\"effects.apply\",\"params\":{\"effect\":\"Gaussian Blur\"}}. Undoable edits land in History.",
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = false, open_world_hint = false)
    )]
    async fn command_run(&self, Parameters(p): Parameters<RunParams>) -> Result<CallToolResult, McpError> {
        wrap(self.run(&p.id, p.params.unwrap_or(json!({}))).await)
    }

    #[tool(
        title = "Run several commands",
        description = "Run several commands in order: {steps: [{id, params?}], stop_on_error?: true}. Returns {completed, failed, results: [{ok, result | error}]}; each edit is its own undo step.",
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = false, open_world_hint = false)
    )]
    async fn command_batch(&self, Parameters(p): Parameters<BatchParams>) -> Result<CallToolResult, McpError> {
        let stop = p.stop_on_error.unwrap_or(true);
        let on = match self.on().await {
            Ok(on) => on,
            Err(e) => return Ok(fail(e)),
        };
        let (mut completed, mut failed, mut results) = (0u32, 0u32, Vec::new());
        for st in p.steps {
            match self.run_on(&on, &st.id, st.params.unwrap_or(json!({}))).await {
                Ok(v) => {
                    completed += 1;
                    results.push(json!({"ok": true, "result": v}));
                }
                Err(e) => {
                    failed += 1;
                    results.push(json!({"ok": false, "error": e.to_string()}));
                    if stop {
                        break;
                    }
                }
            }
        }
        let v = json!({"completed": completed, "failed": failed, "results": results});
        Ok(if failed > 0 { CallToolResult::error(vec![Content::text(v.to_string())]) } else { ok_json(&v) })
    }

    #[tool(
        title = "Inspect the document",
        description = "The project as JSON: the tree (as project_inspect) plus the active sequence (as sequence_inspect; null when there is none).",
        annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true, open_world_hint = false)
    )]
    async fn doc_inspect(&self) -> Result<CallToolResult, McpError> {
        wrap(self.document().await)
    }

    #[tool(
        title = "Render a preview",
        description = "The active sequence's frame at `seconds` (default: the playhead) as PNG, same as render_frame (bridge mode: Program monitor screenshot).",
        annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true, open_world_hint = false)
    )]
    async fn render_preview(&self, p: Parameters<RenderParams>) -> Result<CallToolResult, McpError> {
        self.render_frame(p).await
    }

    #[tool(
        title = "Inspect the project tree",
        description = "Project tree (bins and items with ids, types, durations), active sequence, source clip.",
        annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true, open_world_hint = false)
    )]
    async fn project_inspect(&self) -> Result<CallToolResult, McpError> {
        wrap(self.run("project.inspect", json!({})).await)
    }

    #[tool(
        title = "Inspect the active sequence",
        description = "The active sequence as JSON: settings, tracks, clips (ids, start/duration in ticks and frames, effects), transitions, markers, in/out, playhead, selection. 254016000000 ticks = 1 second.",
        annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true, open_world_hint = false)
    )]
    async fn sequence_inspect(&self) -> Result<CallToolResult, McpError> {
        wrap(self.run("sequence.inspect", json!({})).await)
    }

    #[tool(
        title = "Import media",
        description = "Import media files by absolute path (MP4/MOV, WAV/MP3/FLAC/AIFF/Ogg, PNG/JPEG/…).",
        annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = false, open_world_hint = false)
    )]
    async fn media_import(&self, Parameters(p): Parameters<MediaImportParams>) -> Result<CallToolResult, McpError> {
        wrap(self.run("file.import", media_import_params(p)).await)
    }

    #[tool(
        title = "Render a frame",
        description = "Render the active sequence's frame (at `seconds` or the playhead) and return it as PNG.",
        annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true, open_world_hint = false)
    )]
    /// Render the active sequence frame at `seconds` (or the playhead), confining a headless session first when roots are set.
    async fn render_frame(&self, Parameters(p): Parameters<RenderParams>) -> Result<CallToolResult, McpError> {
        let max = p.max_side.unwrap_or(960);
        let on = match self.on().await {
            Ok(on) => on,
            Err(e) => return Ok(fail(e)),
        };
        match on {
            On::Session(s) => {
                let roots = self.roots.clone();
                let r = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, AutomationError> {
                    if let Some(roots) = &roots {
                        Self::confine_session(&s, roots)?;
                    }
                    let g = s.lock().unwrap_or_else(PoisonError::into_inner);
                    // read-only: render at `seconds` without moving the playhead (#114)
                    let t = p.seconds.map_or_else(|| g.playhead(), filmcraft_time::Tick::from_seconds_f64);
                    let (w, h) =
                        g.active_sequence().map(|q| (q.settings.width, q.settings.height)).ok_or_else(|| AutomationError::Other("no sequence".into()))?;
                    let scale = render_scale(max, w, h);
                    let img = g.try_render_program_at(scale, t).map_err(|e| AutomationError::Other(e.to_string()))?;
                    png_rgba(img.w as u32, img.h as u32, img.over_black_rgba8(), max)
                })
                .await
                .unwrap_or_else(|e| Err(join_error(e)));
                Ok(match r {
                    Ok(png) => png_result(&png, "rendered frame"),
                    Err(e) => fail(e),
                })
            }
            On::App(b) => {
                // held until the playhead is back, also for the no-`seconds` screenshot, which must not catch another call's seek
                let _turn = self.render_lock.lock().await;
                let Some(sec) = p.seconds else {
                    return self.screenshot(&b.clone(), Some("Program".into()), max).await;
                };
                let on = On::App(b.clone());
                // The Program monitor shows the playhead's frame, so the live playhead has to move
                // for the screenshot; put it (and the selection, which may follow it) back after,
                // so the tool stays read-only (#114).
                let before = match self.run_on(&on, "sequence.inspect", json!({})).await {
                    Ok(v) => v,
                    Err(e) => return Ok(fail(e)),
                };
                if let Err(e) = self.run_on(&on, "playhead.set", json!({"seconds": sec})).await {
                    return Ok(fail(e));
                }
                let shot = self.screenshot(&b.clone(), Some("Program".into()), max).await;
                if let Some(t) = before.get("playhead").and_then(Value::as_i64) {
                    let _ = self.run_on(&on, "playhead.set", json!({"time": t})).await;
                }
                // only when it changed: selecting also leaves trim mode
                let now = self.run_on(&on, "sequence.inspect", json!({})).await.ok();
                if let Some(sel) = before.get("selection").filter(|v| v.is_array())
                    && now.as_ref().and_then(|n| n.get("selection")) != Some(sel)
                {
                    let _ = self.run_on(&on, "timeline.select", json!({"clips": sel})).await;
                }
                shot
            }
        }
    }

    #[tool(
        title = "Live app: UI state",
        description = "Live app: UI state (tool, workspace, panels, timeline zoom, playback, selection, fps).",
        annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true, open_world_hint = false)
    )]
    async fn ui_inspect(&self) -> Result<CallToolResult, McpError> {
        self.ui("ui.inspect", json!({})).await
    }

    #[tool(
        title = "Live app: on-screen elements",
        description = "Live app: every on-screen interactive element with id, label and rect (points). Use ids with ui_click/ui_drag.",
        annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true, open_world_hint = false)
    )]
    async fn ui_elements(&self, Parameters(p): Parameters<ElementsParams>) -> Result<CallToolResult, McpError> {
        self.ui("ui.elements", json!({"prefix": p.prefix.unwrap_or_default()})).await
    }

    /// Forward a click to the live editor; an omitted count is sent as null and uses its default.
    #[tool(
        title = "Live app: click",
        description = "Live app: click an element by id or at x,y (points). Supports right/middle button, double-click (count=2) and modifiers.",
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = false, open_world_hint = false)
    )]
    async fn ui_click(&self, Parameters(p): Parameters<ClickParams>) -> Result<CallToolResult, McpError> {
        let mut v = json!({"button": p.button, "count": p.count, "modifiers": p.modifiers});
        if let Some(id) = p.id {
            v["id"] = json!(id);
        } else {
            v["x"] = json!(p.x);
            v["y"] = json!(p.y);
        }
        self.ui("ui.click", v).await
    }

    /// Forward a drag to the live editor, which applies the step default and validates its bounds.
    #[tool(
        title = "Live app: drag",
        description = "Live app: press-drag-release from one point/element to another (move clips, trim edges, scrub, resize panels, drop project items onto tracks).",
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = false, open_world_hint = false)
    )]
    async fn ui_drag(&self, Parameters(p): Parameters<DragParams>) -> Result<CallToolResult, McpError> {
        self.ui("ui.drag", json!({"from": p.from, "to": p.to, "steps": p.steps, "modifiers": p.modifiers})).await
    }

    #[tool(
        title = "Live app: press a key",
        description = "Live app: press a key or shortcut (e.g. `Space`, `L`, `Cmd+K`, `Shift+Delete`, `Cmd+Z`).",
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = false, open_world_hint = false)
    )]
    async fn ui_key(&self, Parameters(p): Parameters<KeyParams>) -> Result<CallToolResult, McpError> {
        self.ui("ui.key", json!({"key": p.key})).await
    }

    #[tool(
        title = "Live app: type text",
        description = "Live app: type text into the focused field.",
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = false, open_world_hint = false)
    )]
    async fn ui_type(&self, Parameters(p): Parameters<TypeParams>) -> Result<CallToolResult, McpError> {
        self.ui("ui.type", json!({"text": p.text})).await
    }

    #[tool(
        title = "Live app: screenshot",
        description = "Live app: screenshot of the window or one panel (PNG).",
        annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true, open_world_hint = false)
    )]
    /// A PNG of the live app or one panel; bridge mode only.
    async fn ui_screenshot(&self, Parameters(p): Parameters<ShotParams>) -> Result<CallToolResult, McpError> {
        match self.app().await {
            Ok(b) => self.screenshot(&b, p.panel, p.max_side.unwrap_or(1600)).await,
            Err(e) => Ok(fail(e)),
        }
    }

    #[tool(
        title = "Live app: control-channel call",
        description = "Live app: call any control-channel method directly (ui.set, ui.scroll, ui.timeline.hit, ui.timeline.locate, ui.playback, ui.panel.show, ui.menu.list, …).",
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = false, open_world_hint = false)
    )]
    /// Any control-channel method; refused outright while confined.
    async fn ui_control(&self, Parameters(p): Parameters<ControlParams>) -> Result<CallToolResult, McpError> {
        if let Some(roots) = &self.roots {
            return Ok(fail(format!(
                "ui_control is not available while file access is confined ({}): the live app's file dialogs could write outside the roots",
                roots.describe()
            )));
        }
        self.ui(&p.method, p.params.unwrap_or(json!({}))).await
    }

    #[tool(
        title = "Agent folders",
        description = "Where FilmCraft opens and saves files for agents. Put files FilmCraft should open in read_folder (or a folder below it) and find what it saves in write_folder. Both are usually FilmCraft's agent folder in Documents/ArtCraft/Agents; the person may have set others in Settings > AI Integrations. null means there is no such folder now. `confined` says whether FilmCraft holds agents to these folders.",
        annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true, open_world_hint = false)
    )]
    /// Report the folders agents should use and whether automation roots are enforced.
    async fn agent_folders(&self) -> Result<CallToolResult, McpError> {
        let folders = match &*self.backend {
            Backend::Live(live) => match live.current() {
                Some(Target::Headless(h)) => craft::control::agents::folders_answer(&headless_folders(&h.folders)),
                _ => match live.window_folders().await {
                    Ok(folders) => craft::control::agents::folders_answer(&folders),
                    Err(e) => return Ok(fail(e)),
                },
            },
            Backend::Headless(_) | Backend::Bridge(_) => json!({"read_folder": null, "write_folder": null}),
        };
        Ok(ok_json(&folders_reply(folders, self.roots.as_deref())))
    }
}

/// A headless session's folders in the shape of the window's: the first read folder.
fn headless_folders(f: &craft::control::agents::HeadlessFolders) -> craft::control::agents::AgentFolders {
    let mut folders = craft::control::agents::AgentFolders::default();
    folders.read = f.read.first().cloned();
    folders.write = f.write.clone();
    folders
}

/// `agent_folders`' answer: reports the active automation roots and `"confined": true` when roots
/// are set, or the configured folders with `"confined": false` when unconfined.
fn folders_reply(mut folders: Value, roots: Option<&AutomationRoots>) -> Value {
    if let Some(roots) = roots {
        folders["read_folder"] = json!(roots.read_root().and_then(std::path::Path::to_str));
        folders["write_folder"] = json!(roots.write_root().and_then(std::path::Path::to_str));
        folders["confined"] = json!(true);
        folders["note"] = json!(format!("FilmCraft enforces these automation roots: {}.", roots.describe()));
    } else {
        folders["confined"] = json!(false);
        folders["note"] = json!(
            "Use these folders for the files you give FilmCraft and the files you ask it to save. FilmCraft does not yet refuse paths outside them, so stay inside them yourself."
        );
    }
    folders
}

impl FilmcraftMcp {
    async fn screenshot(&self, b: &BridgeClient, panel: Option<String>, max: u32) -> Result<CallToolResult, McpError> {
        // The desktop bridge needs a pathname, so use a freshly-created,
        // owner-only directory rather than exposing image bytes at a
        // predictable shared-temp filename.
        let dir = match tempfile::tempdir() {
            Ok(dir) => dir,
            Err(e) => return Ok(fail(format!("screenshot: {e}"))),
        };
        let path = dir.path().join("screenshot.png");
        if let Err(e) = b.call("ui.screenshot", json!({"path": path.to_string_lossy(), "panel": panel})).await {
            return Ok(fail(e));
        }
        let bytes = match tokio::fs::read(&path).await {
            Ok(b) => b,
            Err(e) => return Ok(fail(format!("screenshot: {e}"))),
        };
        let bytes = match image::load_from_memory(&bytes) {
            Ok(img) => {
                let rgba = img.to_rgba8();
                let (w, h) = rgba.dimensions();
                png_rgba(w, h, rgba.into_raw(), max).unwrap_or(bytes)
            }
            Err(_) => bytes,
        };
        Ok(png_result(&bytes, "screenshot of the live FilmCraft window"))
    }
}

impl FilmcraftMcp {
    /// The first argument `tool` doesn't take, as a message naming the ones it does.
    fn unknown_arg(&self, tool: &str, args: Option<&rmcp::model::JsonObject>) -> Option<String> {
        let def = self.tool_router.get(tool)?;
        let props = def.input_schema.get("properties").and_then(Value::as_object).cloned().unwrap_or_default();
        let bad = args?.keys().find(|k| !props.contains_key(*k))?;
        let accepted: Vec<&str> = props.keys().map(String::as_str).collect();
        let accepted = if accepted.is_empty() { "no arguments".to_string() } else { accepted.join(", ") };
        Some(format!("unknown argument \"{bad}\" for {tool}; expected: {accepted}"))
    }
}

const INSTRUCTIONS: &str = "FilmCraft video editor (Premiere Pro-class). Every edit is an engine command: `command_list` to discover ids/params, `command_run` to execute (undoable; `command_batch` runs several). `doc_inspect` (or `project_inspect`/`sequence_inspect`) returns ids you can pass to commands; `render_preview` shows the result; `agent_folders` tells where to put files for FilmCraft and where it saves. With the open app the `ui_*` tools drive its window: `ui_elements` lists clickable ids, `ui_click`/`ui_drag`/`ui_key` operate it, `ui_screenshot` shows it. Time is in ticks: 254016000000 per second (commands also accept `seconds`, `frame` or `timecode`).";

/// Resources: the project (as `doc_inspect`) and the command catalog (as `command_list`).
const DOCUMENT_URI: &str = "filmcraft://document";
const COMMANDS_URI: &str = "filmcraft://commands";

/// MCP 2026-07-28 clients (current Claude Code) require `ttlMs` and `cacheScope` on list and read
/// results; rmcp fills `resultType` and leaves the cache hints to the server, as the generated
/// `tools/list` does. The resource list never changes; the document does, so reads aren't cached.
fn cache_hints(context: &rmcp::service::RequestContext<rmcp::RoleServer>, ttl_ms: u64) -> Option<(u64, rmcp::model::CacheScope)> {
    context.protocol_version().is_some_and(|v| v >= rmcp::model::ProtocolVersion::V_2026_07_28).then_some((ttl_ms, rmcp::model::CacheScope::Private))
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for FilmcraftMcp {
    /// The server's capabilities and instructions, which name the roots in force.
    fn get_info(&self) -> rmcp::model::ServerConfig {
        // Tell the agent what it may touch, so a rejection names something it can act on.
        let mut instructions = INSTRUCTIONS.to_string();
        if let Some(roots) = &self.roots {
            instructions.push_str(&format!(" File access is confined: {}.", roots.describe()));
        }
        rmcp::model::ServerConfig::new(rmcp::model::ServerCapabilities::builder().enable_tools().enable_resources().build())
            .with_server_info(rmcp::model::Implementation::new("filmcraft", env!("CARGO_PKG_VERSION")))
            .with_instructions(instructions)
    }

    /// Strict arguments and long exports in front of the tool router.
    async fn call_tool(
        &self,
        request: rmcp::model::CallToolRequestParams,
        context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::CallToolResponse, McpError> {
        if let Some(m) = self.unknown_arg(&request.name, request.arguments.as_ref()) {
            return Err(McpError::invalid_params(m, None));
        }
        // A blocking export reports progress and can be cancelled (docs/agents.md § Long exports).
        // Bridge mode too: the app runs it as a job, so it stays responsive (#91, #92).
        if request.name == "command_run"
            && let Some(a) = &request.arguments
            && let Some(id) = a.get("id").and_then(Value::as_str)
        {
            let params = a.get("params").cloned().filter(Value::is_object).unwrap_or_else(|| json!({}));
            if crate::long_job::is_long(id, &params) {
                return Ok(self.run_long(id, params, &context).await.into());
            }
        }
        let tcc = rmcp::handler::server::tool::ToolCallContext::new(self, request, context);
        self.tool_router.call(tcc).await
    }

    async fn list_resources(
        &self,
        _request: Option<rmcp::model::PaginatedRequestParams>,
        context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::ListResourcesResult, McpError> {
        use rmcp::model::Resource;
        let mut r = rmcp::model::ListResourcesResult::with_all_items(vec![
            Resource::new(DOCUMENT_URI, "document")
                .with_title("Project")
                .with_description("The project tree and the active sequence (same as doc_inspect).")
                .with_mime_type("application/json"),
            Resource::new(COMMANDS_URI, "commands")
                .with_title("Command catalog")
                .with_description("Every command with id, label, menu path, shortcut, params and enabled state (same as command_list).")
                .with_mime_type("application/json"),
        ]);
        if let Some((ttl, scope)) = cache_hints(&context, 600_000) {
            r = r.with_ttl_ms(ttl).with_cache_scope(scope);
        }
        Ok(r)
    }

    async fn read_resource(
        &self,
        request: rmcp::model::ReadResourceRequestParams,
        context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::ReadResourceResponse, McpError> {
        let v = match request.uri.as_str() {
            DOCUMENT_URI => self.document().await,
            COMMANDS_URI => self.run("command.list", json!({})).await,
            other => return Err(McpError::resource_not_found(format!("resource not found: {other}"), None)),
        }
        .map_err(|e| McpError::internal_error(e.to_string(), None))?;
        let text = serde_json::to_string_pretty(&v).map_err(|e| McpError::internal_error(e.to_string(), None))?;
        let mut r = rmcp::model::ReadResourceResult::new(vec![rmcp::model::ResourceContents::text(text, request.uri).with_mime_type("application/json")]);
        if let Some((ttl, scope)) = cache_hints(&context, 0) {
            r = r.with_ttl_ms(ttl).with_cache_scope(scope);
        }
        Ok(r.into())
    }
}

/// Render scale that fits the longest side of a `w` x `h` sequence into `max_side` (never upscales; 0 = no limit, as in `png_rgba`).
fn render_scale(max_side: u32, w: u32, h: u32) -> f32 {
    if max_side == 0 {
        return 1.0;
    }
    (max_side as f32 / w.max(h).max(1) as f32).min(1.0)
}

#[cfg(test)]
mod tests;
