//! Plain `filmcraft-cli mcp`: tools go to the open FilmCraft window while agents may use it (Settings
//! ▸ AI Integrations; with the suite's `AI-MCP` flag the ArtCraft Launcher's switch), found through
//! the connection file the app publishes in its data folder, and otherwise to a session without a
//! window, as `mcp` always did (`--headless` forces that). The file is read again on every tool call, so the app may start,
//! quit or move to another port while the MCP client stays connected; the client's configuration
//! holds no port and no token.
//!
//! While agents may use the app but it is closed, Settings ▸ AI Integrations ▸ When FilmCraft Is
//! Closed (or `--when-closed`) decides: start the app and wait for it, work without a window, or an
//! error that says what to do. A session that went headless stays headless for the rest of the MCP
//! session, so the project doesn't move under the agent.
//!
//! The lookup is the framework's, shared by every Craft app (`craft::control::agents::Live`); this
//! module supplies FilmCraft's parts: where its settings are, its window client
//! ([`BridgeClient::signed_in`]) and its headless session.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use craft::control::agents::{self, AgentFolders, AgentSettings, Consent, HeadlessFolders, Route, Window};

pub use craft::control::agents::WhenAppClosed;
use filmcraft_engine::Session;
use filmcraft_engine::autosave::Integrations;

use crate::BridgeClient;

pub use craft::control::agents::{LAUNCH_TIMEOUT, LaunchFn, mcp_flag};

/// The id the ArtCraft Launcher's app list names FilmCraft by (its catalog id).
pub const LAUNCHER_APP_ID: &str = "filmcraft";
/// The app's name in the lookup's messages and in its default agent folder,
/// `Documents/ArtCraft/Agents/FilmCraft`.
pub const APP_NAME: &str = "FilmCraft";
/// The desktop app's file name beside the CLI (without `.exe`).
const APP_EXE: &str = "filmcraft";
/// The preferences file in the data folder, where Settings ▸ AI Integrations is saved.
const PREFS_FILE: &str = "preferences.json";

/// Makes the session a headless call works in (the CLI's `--data-dir` presets and so on).
pub type OpenSessionFn = Box<dyn Fn() -> Result<Session, String> + Send + Sync>;

/// Whether agents may use the open window now, with Settings ▸ AI Integrations as saved in the data
/// folder: with the suite's `AI-MCP` flag the ArtCraft Launcher's switch; without it FilmCraft's own
/// consent ([`Integrations::connect_agents`]), as the app decides.
pub fn agents_allowed_now(integrations: &Integrations) -> bool {
    agents::agents_allowed(agents::mcp_flag(), agents::launcher_allows(LAUNCHER_APP_ID), integrations.connect_agents)
}

/// Settings ▸ AI Integrations as saved in the data folder `dir`, read (and migrated) as the app reads
/// it; defaults when nothing is saved or the file can't be read, so the CLI never fails over the
/// app's settings.
pub fn read_integrations(dir: &Path) -> Integrations {
    filmcraft_engine::autosave::Preferences::load(&dir.join(PREFS_FILE)).integrations
}

/// The framework's part of [`read_integrations`].
pub fn read_agent_settings(dir: &Path) -> AgentSettings {
    read_integrations(dir).agents
}

pub struct LiveConfig {
    /// The app's data folder: its connection file, token file and preferences.
    pub data_dir: PathBuf,
    /// Overrides the app's closed-app choice (`--when-closed`).
    pub when_closed: Option<WhenAppClosed>,
    /// Starts the app; `None` when this install can't (no app beside the CLI).
    pub launch: Option<LaunchFn>,
    pub launch_timeout: Duration,
    /// Whether the person lets agents use the open app, given the saved Settings ▸ AI Integrations
    /// ([`agents_allowed_now`]); tests replace it.
    pub allowed: fn(&Integrations) -> bool,
    /// The session a headless call works in.
    pub open_session: OpenSessionFn,
    /// The default agent folder for an empty folder setting (`Documents/ArtCraft/Agents/FilmCraft`);
    /// tests replace it.
    pub default_folder: Option<PathBuf>,
}

impl LiveConfig {
    pub fn new(data_dir: PathBuf, open_session: OpenSessionFn) -> Self {
        LiveConfig {
            data_dir,
            when_closed: None,
            launch: None,
            launch_timeout: LAUNCH_TIMEOUT,
            allowed: agents_allowed_now,
            open_session,
            default_folder: agents::default_folder(APP_NAME),
        }
    }
}

/// A session without a window, and the folders it was made for.
pub struct Headless {
    pub session: Arc<Mutex<Session>>,
    pub folders: HeadlessFolders,
}

/// Where a tool call goes once [`Live::resolve`] has run.
#[derive(Clone)]
pub enum Target {
    Window(Arc<BridgeClient>),
    Headless(Arc<Headless>),
}

impl From<Route<Arc<BridgeClient>, Arc<Headless>>> for Target {
    fn from(route: Route<Arc<BridgeClient>, Arc<Headless>>) -> Self {
        match route {
            Route::Window(b) => Target::Window(b),
            Route::Headless(h) => Target::Headless(h),
        }
    }
}

type Shared = agents::Live<Arc<BridgeClient>, Arc<Headless>>;

pub struct Live {
    shared: Arc<Shared>,
    /// The app's data folder and default agent folder, for [`Self::window_folders`].
    data_dir: PathBuf,
    default_folder: Option<PathBuf>,
}

impl Live {
    pub fn new(cfg: LiveConfig) -> Self {
        let LiveConfig { data_dir, when_closed, launch, launch_timeout, allowed, open_session, default_folder } = cfg;
        let consent = move |dir: &Path| {
            let integrations = read_integrations(dir);
            Consent::new(allowed(&integrations), integrations.agents)
        };
        let connect = |w: &Window| BridgeClient::signed_in(w.addr(), w.token.clone()).map(Arc::new).map_err(|e| e.to_string());
        let headless = move |folders: &HeadlessFolders| {
            let session = open_session()?;
            Ok(Arc::new(Headless { session: Arc::new(Mutex::new(session)), folders: folders.clone() }))
        };
        let mut shared = agents::LiveConfig::new(APP_NAME, data_dir.clone(), consent, connect, headless);
        shared.when_closed = when_closed;
        shared.launch = launch;
        shared.launch_timeout = launch_timeout;
        shared.default_folder = default_folder.clone();
        Live { shared: Arc::new(agents::Live::new(shared)), data_dir, default_folder }
    }

    /// The route the last [`Self::resolve`] chose, if any.
    pub fn current(&self) -> Option<Target> {
        self.shared.current().map(Target::from)
    }

    /// Find the app (or apply the closed-app choice) before a tool call. The error is the tool's
    /// result: it tells the agent, and through it the person, what to do. The lookup blocks (file
    /// reads, a loopback probe, polling while the app starts), so it runs off the async runtime.
    pub async fn resolve(&self) -> Result<Target, String> {
        let shared = self.shared.clone();
        tokio::task::spawn_blocking(move || shared.resolve().map(Target::from)).await.map_err(|e| format!("task failed: {e}"))?
    }

    /// The folders the open window gives agents: its saved agent folders, the default agent folder
    /// for an empty one (`AgentSettings::folders_with`). Reads the settings file off the runtime.
    pub async fn window_folders(&self) -> Result<AgentFolders, String> {
        let (dir, default) = (self.data_dir.clone(), self.default_folder.clone());
        tokio::task::spawn_blocking(move || read_agent_settings(&dir).folders_with(default.as_deref())).await.map_err(|e| format!("task failed: {e}"))
    }
}

/// How to start the desktop app that ships with the CLI at `cli` (detached, with no standard
/// streams: the CLI's carry the MCP protocol, and the app must outlive the MCP client).
pub fn launcher(cli: &Path) -> Option<LaunchFn> {
    agents::launcher(cli, APP_EXE)
}
