//! Publishing to YouTube (storytold/filmcraft#2626): the OAuth client, the signed-in account, and
//! uploads as background jobs. The protocol work is in `craft-publish`.
//!
//! | Command | What it does |
//! |---|---|
//! | `publish.youtube.status` | whether this build can publish (feature `publish`), the client, whether an account is signed in |
//! | `publish.youtube.setClient` | read a *Desktop app* OAuth client file downloaded from Google Cloud and keep a copy |
//! | `publish.youtube.signIn` | a job: open Google's sign-in in the browser ([`crate::Event::OpenUrl`]) and wait for it to come back |
//! | `publish.youtube.signOut` | forget the account |
//! | `publish.youtube.check` | whether `publish.youtube.upload` would take these details now (account, title, description, tags), without uploading: the Export page asks before it writes a file |
//! | `publish.youtube.upload` | a job: upload a file with its title, description, tags and privacy (private by default; public only with `confirmPublic`); with `afterJob`, once that export has written the file |
//!
//! The client and the account (its refresh token) are kept in the operating system's credential
//! store and nowhere else ([`secrets`]): without one, choosing a client and signing in fail and say
//! so. The access token stays in memory. No command, job or log line shows a token or the client
//! secret. Each data directory has its own entries, so `--data-dir` keeps a run's account apart.
//! A change that can't be finished or undone leaves the credentials in a state nobody chose: credential
//! use is refused until a sign-out goes through.
//!
//! An upload belongs to the account that was signed in when it started, to its end: it uses only
//! that account's tokens, and what Google says about them changes only that account. Signing out,
//! another client or a newer sign-in stops a sign-in still under way, so it stores nothing.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use craft_publish::http::{AVAILABLE, Transport, default_transport};
use craft_publish::oauth::{self, ClientConfig};
use craft_publish::youtube::{Privacy, UPLOAD_SCOPE, UploadSession, Uploader, VideoMetadata};
use craft_publish::{Control, PublishError};
use filmcraft_export::Progress;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::commands::{CommandSpec, always, bad, str_p};
use crate::narration::{new_job, spawn};
use crate::{EngineError, Result, Session};

pub mod secrets;
use secrets::SecretStore;

/// Files of earlier builds of this feature, which held the credentials in plain text: removed when
/// the app opens its data directory ([`State::set_dir`]), whether or not YouTube is used.
const OLD_FILES: [&str; 4] = ["youtube-client.json", "youtube-client.json.part", "youtube-account.json", "youtube-account.json.part"];
/// Refused credential use while a change could not be finished or undone ([`State::recovery`]).
const NEEDS_RECOVERY: &str = "YouTube credentials need recovery: sign out of YouTube (publish.youtube.signOut) before using them again";
/// Names the app to Google.
const USER_AGENT: &str = concat!("FilmCraft/", env!("CARGO_PKG_VERSION"));
const MAX_CLIENT_FILE: u64 = 64 * 1024;
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(300);
/// The access token is refreshed this long before Google says it expires.
const EXPIRY_MARGIN: Duration = Duration::from_secs(60);
/// The status of an upload job waiting for its export (`afterJob`). The status bar shows the
/// export instead of a job in this state.
pub const WAITING_FOR_EXPORT: &str = "Waiting for the export";
/// How long a finished export may take to store its report before the upload gives up.
const REPORT_GRACE: Duration = Duration::from_secs(10);
/// An access token refused this soon after it was fetched is not refreshed again: the refusal is
/// about the account or the channel, not the token's age.
const FRESH_TOKEN: Duration = Duration::from_secs(300);
/// Most access tokens one upload fetches (a long upload outlives several).
const MAX_REFRESHES: u32 = 24;

/// Publishing state shared by the session and its jobs.
#[derive(Default)]
pub struct State {
    access: Arc<Mutex<Option<Access>>>,
    /// The latest sign-in job, stopped by whatever makes its account unwanted ([`stop_sign_in`]).
    sign_in: Option<Arc<Progress>>,
    dir: Option<PathBuf>,
    /// This session's own credential store instead of the app's ([`secrets::use_system`]).
    secrets: Option<Arc<dyn SecretStore>>,
    /// Set when a change to the client or the account could not be undone, so the stored client and
    /// account may not belong together. Credential use is refused ([`NEEDS_RECOVERY`]) until a
    /// sign-out forgets the account.
    recovery: Option<String>,
    /// Tests: the client (with a local token endpoint) and the upload endpoint.
    pub(crate) client: Option<ClientConfig>,
    pub(crate) upload_url: Option<String>,
    /// Tests: [`FRESH_TOKEN`] unless set.
    pub(crate) fresh_token: Option<Duration>,
}

impl State {
    /// The session's publishing directory instead of `<data dir>/publish`: names its credentials.
    pub fn set_dir(&mut self, dir: impl Into<PathBuf>) {
        let dir = dir.into();
        if let Err(e) = remove_old_files(&dir) {
            log::warn!("{e}");
        }
        self.dir = Some(dir);
    }

    /// Keep this session's credentials in `store`.
    pub fn set_secrets(&mut self, store: Arc<dyn SecretStore>) {
        self.secrets = Some(store);
    }
}

/// An access token, the account it is for, and when to stop using it. Whoever holds its lock may
/// change the stored account: the two change together.
struct Access {
    token: String,
    account: Account,
    until: web_time::Instant,
}

/// The account as it is stored.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Account {
    client_id: String,
    refresh_token: String,
}

fn dir(s: &Session) -> Option<PathBuf> {
    s.publish.dir.clone().or_else(|| crate::autosave::default_data_dir().map(|d| d.join("publish")))
}

/// This session's entries in the credential store.
#[derive(Clone)]
struct Vault {
    store: Arc<dyn SecretStore>,
    scope: String,
}

/// Remove the plain-text credentials of earlier builds. `Err` says which are still there.
fn remove_old_files(dir: &Path) -> std::result::Result<(), String> {
    use std::io::ErrorKind;
    let mut left = Vec::new();
    for name in OLD_FILES {
        let path = dir.join(name);
        // `Unsupported`: the web, which never had them.
        if let Err(e) = std::fs::remove_file(&path)
            && !matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory | ErrorKind::Unsupported)
        {
            left.push(format!("{} ({e})", path.display()));
        }
    }
    if left.is_empty() {
        return Ok(());
    }
    Err(format!("YouTube credentials of an earlier build are still on disk and can't be removed; delete them yourself: {}", left.join(", ")))
}

fn old_files_gone(s: &Session) -> std::result::Result<(), String> {
    dir(s).map_or(Ok(()), |dir| remove_old_files(&dir))
}

/// This session's place in the credential store.
fn vault(s: &Session) -> std::result::Result<Vault, String> {
    let store = s.publish.secrets.clone().or_else(secrets::system).ok_or("this system has no credential store to keep a YouTube account in")?;
    let dir = dir(s).ok_or("no data directory")?;
    let dir = std::path::absolute(&dir).unwrap_or(dir);
    let digest = <sha2::Sha256 as sha2::Digest>::digest(dir.as_os_str().as_encoded_bytes());
    let scope = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    Ok(Vault { store, scope })
}

fn store_failed(e: String) -> String {
    format!("the system's credential store failed: {e}")
}

impl Vault {
    fn client_key(&self) -> String {
        format!("filmcraft-youtube-client-{}", self.scope)
    }

    fn account_key(&self) -> String {
        format!("filmcraft-youtube-account-{}", self.scope)
    }

    fn client(&self) -> std::result::Result<Option<ClientConfig>, String> {
        let Some(json) = self.store.get(&self.client_key()).map_err(store_failed)? else { return Ok(None) };
        ClientConfig::from_google_json(json.as_bytes()).map(Some).map_err(|e| e.to_string())
    }

    /// Keep what signing in needs of the client file: a store may take little more than that
    /// (2,560 bytes on Windows).
    fn save_client(&self, client: &ClientConfig) -> std::result::Result<(), String> {
        let json = json!({"installed": {
            "client_id": client.client_id, "client_secret": client.client_secret,
            "auth_uri": client.auth_uri, "token_uri": client.token_uri,
        }});
        self.store.put(&self.client_key(), &json.to_string()).map_err(store_failed)
    }

    /// The account signed in with `client`, if any.
    fn account(&self, client: &ClientConfig) -> std::result::Result<Option<Account>, String> {
        let json = self.store.get(&self.account_key()).map_err(store_failed)?;
        Ok(json.and_then(|j| serde_json::from_str::<Account>(&j).ok()).filter(|a| a.client_id == client.client_id && !a.refresh_token.is_empty()))
    }

    #[cfg(not(target_family = "wasm"))]
    fn save_account(&self, account: &Account) -> std::result::Result<(), String> {
        let json = serde_json::to_string(account).map_err(|e| e.to_string())?;
        self.store.put(&self.account_key(), &json).map_err(store_failed)
    }

    /// Forget the account and its access token. The token goes even if the store fails.
    fn forget_account(&self, access: &mut Option<Access>) -> std::result::Result<(), String> {
        *access = None;
        self.store.remove(&self.account_key()).map_err(store_failed)
    }
}

/// The chosen client, if any.
fn stored_client(s: &Session) -> std::result::Result<Option<ClientConfig>, String> {
    match &s.publish.client {
        Some(client) => Ok(Some(client.clone())),
        None => vault(s)?.client(),
    }
}

fn load_client(s: &Session) -> std::result::Result<ClientConfig, String> {
    stored_client(s)?.ok_or_else(|| "no YouTube client yet: choose the client file from Google Cloud (publish.youtube.setClient)".to_string())
}

/// A regular file of at most `max` bytes. The bound is on what is read, not on what the file system
/// reports, so a device or a pipe (which report no length) or a file growing meanwhile can't make it
/// read without end. Opening a FIFO that has no writer would wait for one (Unix): see
/// [`open_regular`].
fn read_small(path: &Path, max: u64) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    if !std::fs::metadata(path)?.is_file() {
        return Err(not_regular());
    }
    let file = open_regular(path)?;
    let mut bytes = Vec::new();
    file.take(max.saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "too large"));
    }
    Ok(bytes)
}

fn not_regular() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a regular file")
}

/// Open `path` for reading if it is a regular file. On Unix the open doesn't block (`O_NONBLOCK`),
/// so a FIFO put at the path, even after a check of the path, is refused instead of waiting for a
/// writer; the type is checked on the opened file.
fn open_regular(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(not_regular());
    }
    Ok(file)
}

fn lock(access: &Mutex<Option<Access>>) -> MutexGuard<'_, Option<Access>> {
    access.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Stop a sign-in still under way. Called with the account locked, which a sign-in also holds to
/// look at its cancel flag and store its account: it either stored it before, or never will.
fn stop_sign_in(sign_in: &mut Option<Arc<Progress>>) {
    if let Some(job) = sign_in.take() {
        job.cancel.store(true, Ordering::Relaxed);
    }
}

/// Whether this build can publish, without asking the credential store.
pub fn available() -> bool {
    AVAILABLE
}

fn unavailable(cmd: &str) -> EngineError {
    bad(cmd, "publishing is not available in this build (built without the `publish` feature)")
}

fn status(s: &mut Session, _: &Value) -> Result<Value> {
    let found = if AVAILABLE {
        stored_client(s).and_then(|client| {
            let signed_in = match &client {
                Some(client) => vault(s)?.account(client)?.is_some(),
                None => false,
            };
            Ok((client, signed_in))
        })
    } else {
        Ok((None, false))
    };
    // A store that can't be read is not the same as nobody signed in.
    let (client, signed_in, error) = match found {
        Ok((client, signed_in)) => (client, signed_in, None),
        Err(e) => (None, false, Some(e)),
    };
    Ok(json!({
        "available": AVAILABLE,
        "client": client.map(|c| json!({"clientId": c.client_id})),
        "signedIn": signed_in,
        "error": error.or_else(|| s.publish.recovery.clone()),
        "oldFiles": old_files_gone(s).err(),
    }))
}

/// Refuse credential use while [`State::recovery`] stands.
fn check_recovery(s: &Session, cmd: &str) -> Result<()> {
    match s.publish.recovery {
        Some(_) => Err(bad(cmd, NEEDS_RECOVERY)),
        None => Ok(()),
    }
}

fn set_client(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "publish.youtube.setClient";
    let path = str_p(p, "path").ok_or_else(|| bad(cmd, "need `path`: the client file downloaded from Google Cloud"))?;
    let bytes = read_small(Path::new(path), MAX_CLIENT_FILE).map_err(|e| match e.kind() {
        std::io::ErrorKind::InvalidData => bad(cmd, "that file is too large to be an OAuth client file"),
        _ => bad(cmd, format!("can't read {path}: {e}")),
    })?;
    let client = ClientConfig::from_google_json(&bytes).map_err(|e| bad(cmd, e.to_string()))?;
    check_recovery(s, cmd)?;
    old_files_gone(s).map_err(|e| bad(cmd, e))?;
    let vault = vault(s).map_err(|e| bad(cmd, e))?;
    let same_client = load_client(s).is_ok_and(|old| old.client_id == client.client_id);
    let mut access = lock(&s.publish.access);
    let keeps_account = vault.account(&client).map_err(|e| bad(cmd, e))?.is_some();
    let before = vault.client().ok().flatten();
    vault.save_client(&client).map_err(|e| bad(cmd, e))?;
    // An account signed in through another client can't refresh through this one. If it can't be
    // forgotten, its own client comes back: a change that fails changes nothing. If that can't be
    // done either, the client and the account no longer belong together: refuse until signed out.
    if !keeps_account && let Err(e) = vault.forget_account(&mut access) {
        let undone = match &before {
            Some(before) => vault.save_client(before),
            None => vault.store.remove(&vault.client_key()),
        };
        if let Err(u) = undone {
            log::warn!("the YouTube client could not be changed back after its account could not be forgotten: {u}");
            s.publish.recovery = Some(NEEDS_RECOVERY.into());
            return Err(bad(cmd, format!("{e}; the change could not be undone either. {NEEDS_RECOVERY}")));
        }
        return Err(bad(cmd, e));
    }
    if !same_client {
        stop_sign_in(&mut s.publish.sign_in);
    }
    Ok(json!({"clientId": client.client_id}))
}

fn sign_out(s: &mut Session, _: &Value) -> Result<Value> {
    let cmd = "publish.youtube.signOut";
    let (vault, old_files) = (vault(s), old_files_gone(s));
    let mut access = lock(&s.publish.access);
    stop_sign_in(&mut s.publish.sign_in);
    *access = None;
    // Without a store there is no stored account to forget.
    if let Ok(vault) = vault {
        vault.forget_account(&mut access).map_err(|e| bad(cmd, format!("still signed in: {e}")))?;
        // The account is gone, so nothing is left to belong with the client: the recovery is over.
        s.publish.recovery = None;
    }
    old_files.map_err(|e| bad(cmd, e))?;
    Ok(json!({"signedIn": false}))
}

fn sign_in(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "publish.youtube.signIn";
    if !AVAILABLE {
        return Err(unavailable(cmd));
    }
    old_files_gone(s).map_err(|e| bad(cmd, e))?;
    check_recovery(s, cmd)?;
    let client = load_client(s).map_err(|e| bad(cmd, e))?;
    let vault = vault(s).map_err(|e| bad(cmd, e))?;
    // Read the account first: a store that can't be read, or whose entry needs recovery, refuses.
    vault.account(&client).map_err(|e| bad(cmd, e))?;
    let timeout = p
        .get("timeoutSeconds")
        .and_then(Value::as_f64)
        .filter(|t| t.is_finite() && *t > 0.0)
        .map_or(SIGN_IN_TIMEOUT, |t| Duration::from_secs_f64(t.min(3600.0)));
    let wait = p.get("wait").and_then(Value::as_bool).unwrap_or(false);
    start_sign_in(s, cmd, client, vault, timeout, wait)
}

#[cfg(target_family = "wasm")]
fn start_sign_in(_: &mut Session, cmd: &str, _: ClientConfig, _: Vault, _: Duration, _: bool) -> Result<Value> {
    Err(bad(cmd, "signing in to YouTube needs the desktop app"))
}

#[cfg(not(target_family = "wasm"))]
fn start_sign_in(s: &mut Session, cmd: &str, client: ClientConfig, vault: Vault, timeout: Duration, wait: bool) -> Result<Value> {
    let (sign_in, loopback) = oauth::SignIn::start(&client, UPLOAD_SCOPE, "FilmCraft").map_err(|e| bad(cmd, e.to_string()))?;
    let url = sign_in.url.clone();
    s.events.push(crate::Event::OpenUrl(url.clone()));
    let job = new_job(s, "Signing in to YouTube".into());
    job.progress.total.store(1, Ordering::Relaxed);
    set_status(&job.progress, "Waiting for the browser");
    let (prog, res, access) = (job.progress.clone(), job.result.clone(), s.publish.access.clone());
    {
        let _account = lock(&access);
        stop_sign_in(&mut s.publish.sign_in);
        s.publish.sign_in = Some(prog.clone());
    }
    let id = spawn(s, job, wait, "filmcraft-youtube-sign-in", move || {
        let t0 = web_time::Instant::now();
        let r = (|| -> std::result::Result<(), PublishError> {
            let code = loopback.wait(&sign_in, &prog.cancel, timeout)?;
            set_status(&prog, "Signing in");
            let transport = default_transport(USER_AGENT).ok_or_else(|| PublishError::Config("this build can't publish".into()))?;
            let tokens = sign_in.exchange(&*transport, &client, &code)?;
            if !tokens.grants(UPLOAD_SCOPE) {
                return Err(PublishError::SignIn("YouTube uploads weren't allowed: sign in again and keep that box ticked".into()));
            }
            let refresh_token = tokens.refresh_token.clone().ok_or_else(|| PublishError::SignIn("Google sent no refresh token".into()))?;
            let account = Account { client_id: client.client_id.clone(), refresh_token };
            let mut access = lock(&access);
            if prog.cancel.load(Ordering::Relaxed) {
                return Err(PublishError::Cancelled);
            }
            vault.save_account(&account).map_err(PublishError::Config)?;
            *access = Some(Access::new(account, &tokens));
            Ok(())
        })();
        finish(&prog, &res, r.map(|()| ("Signed in to YouTube".into(), String::new())), t0, 0);
    })?;
    Ok(json!({"job": id, "url": url}))
}

fn upload(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "publish.youtube.upload";
    if !AVAILABLE {
        return Err(unavailable(cmd));
    }
    let path = str_p(p, "path").ok_or_else(|| bad(cmd, "need `path`: the video file to upload"))?.to_string();
    let meta = metadata(p, cmd)?;
    // With `afterJob` the export writes the file later; it is checked once the export is done.
    let after = match p.get("afterJob").filter(|v| !v.is_null()) {
        Some(v) => {
            let id = v.as_u64().ok_or_else(|| bad(cmd, "`afterJob` is a job id"))?;
            Some(s.jobs.iter().find(|j| j.id == id).cloned().ok_or_else(|| bad(cmd, format!("no job {id}")))?)
        }
        None => {
            video_size(&path).map_err(|e| bad(cmd, e.to_string()))?;
            None
        }
    };
    let (client, vault, account) = signed_in(s, cmd)?;
    let wait = p.get("wait").and_then(Value::as_bool).unwrap_or(false);
    let job = new_job(s, format!("Uploading “{}” to YouTube", meta.title.trim()));
    set_status(&job.progress, if after.is_some() { WAITING_FOR_EXPORT } else { "Starting the upload" });
    let upload = Upload {
        path,
        meta,
        after,
        client,
        account,
        vault,
        upload_url: s.publish.upload_url.clone(),
        access: s.publish.access.clone(),
        fresh_token: s.publish.fresh_token.unwrap_or(FRESH_TOKEN),
        revoked: Cell::new(false),
    };
    let (prog, res) = (job.progress.clone(), job.result.clone());
    let id = spawn(s, job, wait, "filmcraft-youtube-upload", move || {
        let t0 = web_time::Instant::now();
        let r = upload.run(&prog);
        if upload.revoked.get() {
            // Google refused the refresh token (revoked or expired): the user signs in again. A
            // 401 from the upload API alone keeps the account, and so does another account's job.
            let mut access = lock(&upload.access);
            if upload.is_current()
                && let Err(e) = upload.vault.forget_account(&mut access)
            {
                log::warn!("the refused YouTube account is still stored: {e}");
            }
        }
        let bytes = prog.total.load(Ordering::Relaxed);
        finish(&prog, &res, r.map(|url| (format!("Uploaded to YouTube: {url}"), url)), t0, bytes);
    })?;
    Ok(json!({"job": id}))
}

/// The video's details as YouTube will take them. A public video also needs `confirmPublic`:
/// the Export page sends it when the user picks Public, and an agent driving the commands has to
/// ask the user first, since anyone can then watch the video.
fn metadata(p: &Value, cmd: &str) -> Result<VideoMetadata> {
    let meta: VideoMetadata = serde_json::from_value(p.clone()).map_err(|e| bad(cmd, e.to_string()))?;
    meta.validate().map_err(|e| bad(cmd, e.to_string()))?;
    if meta.privacy == Privacy::Public && p.get("confirmPublic").and_then(Value::as_bool) != Some(true) {
        return Err(bad(cmd, "a public video needs `confirmPublic: true`; ask the user before making it public"));
    }
    Ok(meta)
}

/// The client and the signed-in account. Refused while legacy plain-text files remain or a change
/// needs recovery, as setting a client and signing in are.
fn signed_in(s: &Session, cmd: &str) -> Result<(ClientConfig, Vault, Account)> {
    old_files_gone(s).map_err(|e| bad(cmd, e))?;
    check_recovery(s, cmd)?;
    let client = load_client(s).map_err(|e| bad(cmd, e))?;
    let vault = vault(s).map_err(|e| bad(cmd, e))?;
    let account = vault.account(&client).map_err(|e| bad(cmd, e))?.ok_or_else(|| bad(cmd, "sign in to YouTube first (publish.youtube.signIn)"))?;
    Ok((client, vault, account))
}

fn check(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "publish.youtube.check";
    if !AVAILABLE {
        return Err(unavailable(cmd));
    }
    metadata(p, cmd)?;
    signed_in(s, cmd)?;
    Ok(json!({"ok": true}))
}

/// The size of a file that can be uploaded.
fn video_size(path: &str) -> std::result::Result<u64, PublishError> {
    let file = std::fs::metadata(path).map_err(|e| PublishError::Config(format!("can't read {path}: {e}")))?;
    if !file.is_file() || file.len() == 0 {
        return Err(PublishError::Config(format!("{path} is not a video file")));
    }
    Ok(file.len())
}

/// One upload job's inputs.
struct Upload {
    path: String,
    meta: VideoMetadata,
    /// The export that writes the file.
    after: Option<crate::Job>,
    client: ClientConfig,
    account: Account,
    vault: Vault,
    upload_url: Option<String>,
    access: Arc<Mutex<Option<Access>>>,
    fresh_token: Duration,
    /// Set when Google refused the refresh token itself.
    revoked: Cell<bool>,
}

/// The access token an upload sends, and when it was fetched (None: taken from the cache).
struct Token {
    value: String,
    fetched: Option<web_time::Instant>,
    refreshes: u32,
}

impl Upload {
    /// The video's address. A refused access token is refreshed, unless it was fetched moments ago;
    /// an upload longer than a token's life (about an hour) refreshes as often as it needs.
    fn run(&self, prog: &Progress) -> std::result::Result<String, PublishError> {
        let path = self.wait_for_export(prog)?;
        let size = video_size(&path)?;
        prog.total.store(size, Ordering::Relaxed);
        set_status(prog, "Starting the upload");
        let transport = default_transport(USER_AGENT).ok_or_else(|| PublishError::Config("this build can't publish".into()))?;
        let transport = &*transport;
        let mut control = JobControl { prog };
        let mut token = self.access_token(transport, false)?;
        let session = loop {
            match self.uploader(transport, &token.value).start(&self.meta, size, content_type(&path), &mut control) {
                Err(PublishError::Unauthorized) if self.may_refresh(&token) => token = self.refresh(transport, token.refreshes)?,
                r => break r?,
            }
        };
        let video = loop {
            match self.send(transport, &token.value, &path, &session, &mut control) {
                Err(PublishError::Unauthorized) if self.may_refresh(&token) => token = self.refresh(transport, token.refreshes)?,
                r => break r?,
            }
        };
        Ok(video)
    }

    /// Whether this upload's account is still the one signed in. Ask with the account locked. If
    /// the store can't say, it isn't: the upload then changes nothing of what is stored.
    fn is_current(&self) -> bool {
        self.vault.account(&self.client).is_ok_and(|a| a.as_ref() == Some(&self.account))
    }

    fn may_refresh(&self, token: &Token) -> bool {
        token.refreshes < MAX_REFRESHES && token.fetched.is_none_or(|at| at.elapsed() >= self.fresh_token)
    }

    fn refresh(&self, transport: &dyn Transport, refreshes: u32) -> std::result::Result<Token, PublishError> {
        let mut token = self.access_token(transport, true)?;
        token.refreshes = refreshes.saturating_add(1);
        Ok(token)
    }

    /// The file to upload: the export's own path once it has finished (the `path` param without
    /// `afterJob`). A failed or cancelled export uploads nothing.
    fn wait_for_export(&self, prog: &Progress) -> std::result::Result<String, PublishError> {
        let Some(export) = &self.after else { return Ok(self.path.clone()) };
        // The report, not `finished`, ends the export: an export marks itself finished a moment
        // before its job stores the report.
        let mut finished_at = None;
        let report = loop {
            if let Some(r) = export.result.lock().unwrap_or_else(PoisonError::into_inner).clone() {
                break r;
            }
            if prog.cancel.load(Ordering::Relaxed) {
                return Err(PublishError::Cancelled);
            }
            if export.progress.finished.load(Ordering::Relaxed) && finished_at.get_or_insert_with(web_time::Instant::now).elapsed() > REPORT_GRACE {
                return Err(PublishError::Config("the export stopped, so nothing was uploaded".into()));
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        match report {
            Ok(report) if !report.path.is_empty() => Ok(report.path),
            Ok(_) => Ok(self.path.clone()),
            // `filmcraft_export::ExportError::Cancelled`, as the export queue reads it too
            Err(e) if e == "cancelled" => Err(PublishError::Config("the export was cancelled, so nothing was uploaded".into())),
            Err(e) => Err(PublishError::Config(format!("the export failed ({e}), so nothing was uploaded"))),
        }
    }

    fn send(
        &self,
        transport: &dyn Transport,
        token: &str,
        path: &str,
        session: &UploadSession,
        control: &mut JobControl,
    ) -> std::result::Result<String, PublishError> {
        let mut file = std::fs::File::open(path)?;
        set_status(control.prog, "Uploading");
        Ok(self.uploader(transport, token).upload(session, &mut file, control)?.watch_url())
    }

    fn uploader<'a>(&'a self, transport: &'a dyn Transport, token: &'a str) -> Uploader<'a> {
        let up = Uploader::new(transport, token);
        match &self.upload_url {
            Some(url) => up.with_upload_url(url),
            None => up,
        }
    }

    /// The cached access token, or a new one from the refresh token. A refusal here (`invalid_grant`
    /// or no upload scope) means the account must sign in again: [`Self::revoked`].
    fn access_token(&self, transport: &dyn Transport, force: bool) -> std::result::Result<Token, PublishError> {
        if !force {
            let cached = lock(&self.access);
            if let Some(a) = cached.as_ref()
                && a.account == self.account
                && web_time::Instant::now() < a.until
            {
                return Ok(Token { value: a.token.clone(), fetched: None, refreshes: 0 });
            }
        }
        let tokens = match oauth::refresh(transport, &self.client, &self.account.refresh_token) {
            Ok(tokens) if tokens.grants(UPLOAD_SCOPE) => tokens,
            Ok(_) | Err(PublishError::Unauthorized) => {
                self.revoked.set(true);
                return Err(PublishError::Unauthorized);
            }
            Err(e) => return Err(e),
        };
        let mut access = lock(&self.access);
        if self.is_current() {
            *access = Some(Access::new(self.account.clone(), &tokens));
        }
        drop(access);
        Ok(Token { value: tokens.access_token, fetched: Some(web_time::Instant::now()), refreshes: 0 })
    }
}

impl Access {
    fn new(account: Account, tokens: &oauth::Tokens) -> Self {
        let until = web_time::Instant::now() + tokens.expires_in.saturating_sub(EXPIRY_MARGIN);
        Self { token: tokens.access_token.clone(), account, until }
    }
}

/// The upload's progress and retry waits, shown on its job; `jobs.cancel` stops it.
struct JobControl<'a> {
    prog: &'a Progress,
}

impl Control for JobControl<'_> {
    fn progress(&mut self, sent: u64, total: u64) -> bool {
        self.prog.total.store(total, Ordering::Relaxed);
        self.prog.done.store(sent, Ordering::Relaxed);
        !self.prog.cancel.load(Ordering::Relaxed)
    }

    fn wait(&mut self, delay: Duration) -> bool {
        set_status(self.prog, &format!("Connection problem: trying again in {} s", delay.as_secs().max(1)));
        let step = Duration::from_millis(100);
        let mut left = delay;
        while !left.is_zero() && !self.prog.cancel.load(Ordering::Relaxed) {
            std::thread::sleep(left.min(step));
            left = left.saturating_sub(step);
        }
        set_status(self.prog, "Uploading");
        !self.prog.cancel.load(Ordering::Relaxed)
    }
}

/// The MIME type YouTube is told, from the file name.
fn content_type(path: &str) -> &'static str {
    let ext = Path::new(path).extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
    match ext.as_str() {
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "avi" => "video/x-msvideo",
        "mpg" | "mpeg" => "video/mpeg",
        "ts" | "m2ts" | "mts" => "video/mp2t",
        "wmv" => "video/x-ms-wmv",
        "3gp" => "video/3gpp",
        _ => "application/octet-stream",
    }
}

fn set_status(prog: &Progress, status: &str) {
    *prog.status.lock().unwrap_or_else(PoisonError::into_inner) = status.into();
}

/// End a job: `Ok((status, path))` (the path is the video's address for an upload).
fn finish(
    prog: &Progress,
    res: &Mutex<Option<std::result::Result<filmcraft_export::Report, String>>>,
    r: std::result::Result<(String, String), PublishError>,
    t0: web_time::Instant,
    bytes: u64,
) {
    let seconds = t0.elapsed().as_secs_f64();
    let r = match r {
        Ok((status, path)) => {
            set_status(prog, &status);
            prog.done.store(prog.total.load(Ordering::Relaxed), Ordering::Relaxed);
            Ok(filmcraft_export::Report { path, frames: 0, seconds, bytes, render_fps: 0.0, extra_files: Vec::new(), ..Default::default() })
        }
        Err(e) => {
            let message = e.to_string();
            set_status(prog, &message);
            *prog.error.lock().unwrap_or_else(PoisonError::into_inner) = Some(message.clone());
            Err(message)
        }
    };
    // The result first: whoever sees `finished` reads the result next, and must find it there.
    *res.lock().unwrap_or_else(PoisonError::into_inner) = Some(r);
    prog.finished.store(true, Ordering::Release);
}

#[cfg(test)]
#[path = "publish_tests.rs"]
mod tests;

fn spec(id: &'static str, label: &'static str, params: &'static str, run: fn(&mut Session, &Value) -> Result<Value>) -> CommandSpec {
    CommandSpec { id, label, menu: &[], shortcut: None, params, enabled: always, run, journal: false, named: crate::commands::NamedKeys::NONE }
}

pub fn commands() -> Vec<CommandSpec> {
    vec![
        spec("publish.youtube.status", "YouTube Publishing Status", "{}", status),
        spec("publish.youtube.setClient", "Set YouTube OAuth Client", r#"{"path":str}"#, set_client),
        spec("publish.youtube.signIn", "Sign In to YouTube", r#"{"timeoutSeconds":f64=300,"wait":bool=false}"#, sign_in),
        spec("publish.youtube.signOut", "Sign Out of YouTube", "{}", sign_out),
        spec(
            "publish.youtube.check",
            "Check YouTube Upload Details",
            r#"{"title":str,"description":str?,"tags":[str]?,"categoryId":str?,"privacy":"private|unlisted|public"=private,"confirmPublic":bool=false,"madeForKids":bool=false}"#,
            check,
        ),
        spec(
            "publish.youtube.upload",
            "Upload to YouTube",
            r#"{"path":str,"title":str,"description":str?,"tags":[str]?,"categoryId":str?,"privacy":"private|unlisted|public"=private,"confirmPublic":bool=false,"madeForKids":bool=false,"afterJob":int?,"wait":bool=false}"#,
            upload,
        ),
    ]
}
