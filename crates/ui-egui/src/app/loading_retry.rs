//! Commands whose media was still being fetched (the web build): run again on a later frame.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use filmcraft_project::{FileRecord, ItemId, MediaIdentity, MediaRef};
use serde_json::{Value, json};
use web_time::Instant;

use crate::FilmcraftApp;

/// How long a command is tried again before its error is reported as it is.
pub const LOADING_RETRY_TIMEOUT: Duration = Duration::from_secs(30);

/// What to do with a command's final result.
type Then = Box<dyn FnOnce(&mut FilmcraftApp, Result<Value, String>) + Send>;
/// How a partial result continues: the next-request builder and the dialog's alive flag.
type Follow = (Option<Box<dyn Fn(&Value) -> Option<Value> + Send>>, Option<Arc<AtomicBool>>);

/// The error answer a waiting request gets when a newer request for the same clip replaces it.
pub(crate) fn replaced_request_status() -> String {
    tl!("Not done: a newer request for the same clip replaced it").to_string()
}

/// The media state of a clip when a retry was queued.
#[derive(Clone, PartialEq)]
struct ItemMediaState {
    instance: u64,
    media: MediaRef,
    offline: bool,
    proxy: Option<MediaRef>,
    proxy_made_from: Option<FileRecord>,
    identity: Option<MediaIdentity>,
    last_read: Option<FileRecord>,
}

impl ItemMediaState {
    /// Whether `now` still describes the same media, ignoring an identity that landed in
    /// `last_read` after this snapshot was taken.
    fn same_media(&self, now: &Self) -> bool {
        let same_read = match (&self.last_read, &now.last_read) {
            (Some(a), Some(b)) => {
                a.file == b.file
                    && match (a.stamp, b.stamp) {
                        (Some(sa), Some(sb)) => {
                            sa == sb
                                && match (a.identity, b.identity) {
                                    (Some(a), Some(b)) => a == b,
                                    _ => true,
                                }
                        }
                        _ => true,
                    }
            }
            (None, None) => true,
            // A read landing (or its record going away) is not a media replacement.
            _ => true,
        };
        self.instance == now.instance
            && self.media == now.media
            && self.offline == now.offline
            && self.proxy == now.proxy
            && self.proxy_made_from == now.proxy_made_from
            && self.identity == now.identity
            && same_read
    }
}

fn same_item_media(a: &Option<ItemMediaState>, b: &Option<ItemMediaState>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.same_media(b),
        (None, None) => true,
        _ => false,
    }
}

/// A command whose media was still loading: run again on a later frame (data arriving repaints).
pub(crate) struct LoadingRetry {
    /// The request's own identifier, which owns its status independently of the status text.
    id: u64,
    command: String,
    params: Value,
    /// The media state of the items the command named when it was queued.
    media: Vec<(u64, Option<ItemMediaState>)>,
    /// When the command stops being tried again.
    deadline: Instant,
    /// The `Session::document_epoch` the command was asked in, for a command that names items of that
    /// document: another project opened meanwhile drops it.
    document: Option<u64>,
    /// The status this command's wait put up, taken down when it is answered.
    status: Option<String>,
    /// The loading error of the last attempt, the answer once the time is up.
    last_error: Option<String>,
    /// The last partial Ok result, kept so an expired partial retry still has an answer.
    last_result: Option<Value>,
    /// For a command whose `Ok` result can still be partial: the next request parameters, if
    /// another attempt is needed.
    next: Option<Box<dyn Fn(&Value) -> Option<Value> + Send>>,
    /// A request that belongs to a dialog stops when that dialog closes.
    guard: Option<Arc<AtomicBool>>,
    then: Then,
}

/// The items a command names (`item`, `items`, `othersItems`), for telling which queued
/// requests a newer one replaces and which media state they check.
fn named_items(params: &Value) -> Vec<u64> {
    let one = params.get("item").and_then(Value::as_u64);
    let many = params.get("items").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_u64);
    let others = params.get("othersItems").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_u64);
    one.into_iter().chain(many).chain(others).collect()
}

impl FilmcraftApp {
    /// Runs `command`. When it fails because media it reads is still loading (the pending flag set
    /// by this run), it runs again on a later frame instead of reporting the error; `then` gets the
    /// final result. Other errors and successes reach `then` at once.
    pub fn execute_when_loaded(&mut self, command: &str, params: Value, then: impl FnOnce(&mut FilmcraftApp, Result<Value, String>) + Send + 'static) {
        let _ = self.queue_loading(command, params, false, Instant::now() + LOADING_RETRY_TIMEOUT, (None, None), Box::new(then));
    }

    /// [`Self::execute_when_loaded`], returning the queued request's id so a specific request can be
    /// cancelled later without affecting other requests for the same command.
    pub(crate) fn execute_when_loaded_tracked(
        &mut self,
        command: &str,
        params: Value,
        then: impl FnOnce(&mut FilmcraftApp, Result<Value, String>) + Send + 'static,
    ) -> u64 {
        self.queue_loading(command, params, false, Instant::now() + LOADING_RETRY_TIMEOUT, (None, None), Box::new(then))
    }

    /// [`Self::execute_when_loaded`] for a command that names items of the open document: when another
    /// project is opened while it waits, it is not run, and `then` gets an error.
    pub fn execute_in_document_when_loaded(
        &mut self,
        command: &str,
        params: Value,
        then: impl FnOnce(&mut FilmcraftApp, Result<Value, String>) + Send + 'static,
    ) {
        self.queue_loading(command, params, true, Instant::now() + LOADING_RETRY_TIMEOUT, (None, None), Box::new(then));
    }

    /// [`Self::execute_in_document_when_loaded`] for a request owned by a dialog: once `alive`
    /// is cleared, the queued command does not run again.
    pub(crate) fn execute_in_document_when_loaded_guarded(
        &mut self,
        command: &str,
        params: Value,
        alive: Arc<AtomicBool>,
        then: impl FnOnce(&mut FilmcraftApp, Result<Value, String>) + Send + 'static,
    ) -> u64 {
        self.queue_loading(command, params, true, Instant::now() + LOADING_RETRY_TIMEOUT, (None, Some(alive)), Box::new(then))
    }

    /// [`Self::execute_in_document_when_loaded`] for a command whose `Ok` result can still contain
    /// partial rows to retry: `next` gets the result and returns the next request's parameters,
    /// or `None` when the result is final.
    pub(crate) fn execute_partial_in_document_when_loaded(
        &mut self,
        command: &str,
        params: Value,
        next: impl Fn(&Value) -> Option<Value> + Send + 'static,
        then: impl FnOnce(&mut FilmcraftApp, Result<Value, String>) + Send + 'static,
    ) {
        self.queue_loading(command, params, true, Instant::now() + LOADING_RETRY_TIMEOUT, (Some(Box::new(next)), None), Box::new(then));
    }

    /// The report for an unprocessed partial proxy batch that a newer request replaced: each
    /// deferred clip is named so the final results account for it.
    fn replaced_proxy_batch_report(&self, params: &Value) -> Value {
        let items = named_items(params);
        let paths: Vec<String> =
            params.get("paths").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect()).unwrap_or_default();
        let skipped: Vec<Value> = items
            .iter()
            .enumerate()
            .map(|(i, id)| {
                let source = self
                    .session
                    .project
                    .item(ItemId(*id))
                    .and_then(|it| it.as_media())
                    .and_then(|m| match &m.media {
                        MediaRef::File { path } => Some(path.clone()),
                        _ => None,
                    })
                    .unwrap_or_else(|| paths.get(i).cloned().unwrap_or_default());
                serde_json::json!({
                    "item": id,
                    "source": source,
                    "path": paths.get(i).cloned().unwrap_or_default(),
                    "reason": replaced_request_status(),
                })
            })
            .collect();
        serde_json::json!({"attached": [], "skipped": skipped, "unused": []})
    }

    fn item_media_state(&self, id: u64) -> Option<ItemMediaState> {
        self.session.project.items.get(&ItemId(id)).and_then(|i| {
            let m = i.as_media()?;
            Some(ItemMediaState {
                instance: i.instance,
                media: m.media.clone(),
                offline: m.offline,
                proxy: m.proxy.clone(),
                proxy_made_from: m.proxy_made_from.clone(),
                identity: m.identity,
                last_read: m.last_read.clone(),
            })
        })
    }

    fn push_loading(&mut self, command: &str, params: Value, in_document: bool, deadline: Instant, follow: Follow, then: Then) -> u64 {
        let (next, guard) = follow;
        let document = in_document.then_some(self.session.document_epoch);
        let media = if in_document { named_items(&params).into_iter().map(|id| (id, self.item_media_state(id))).collect() } else { Vec::new() };
        if in_document {
            let items = named_items(&params);
            if !items.is_empty() {
                // A newer request for the same items replaces an older one still waiting for its media, which then never runs.
                let (replaced, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.loading_retries)
                    .into_iter()
                    .partition(|r| r.document.is_some() && named_items(&r.params).iter().any(|i| items.contains(i)));
                self.loading_retries = kept;
                for r in replaced {
                    if r.command == "media.attachProxies" && r.next.is_some() {
                        let report = self.replaced_proxy_batch_report(&r.params);
                        self.answer_loading(r, Ok(report));
                    } else {
                        self.answer_loading(r, Err(replaced_request_status()));
                    }
                }
            }
        }
        let id = self.next_loading_id;
        self.next_loading_id = self.next_loading_id.wrapping_add(1);
        self.loading_retries.push(LoadingRetry {
            id,
            command: command.to_owned(),
            params,
            deadline,
            document,
            media,
            status: None,
            last_error: None,
            last_result: None,
            next,
            guard,
            then,
        });
        id
    }

    fn queue_loading(&mut self, command: &str, params: Value, in_document: bool, deadline: Instant, follow: Follow, then: Then) -> u64 {
        let id = self.push_loading(command, params, in_document, deadline, follow, then);
        self.run_queued_retry(id);
        id
    }

    /// Runs one queued retry while the others stay in the queue, so terminal-exit cleanup can
    /// still see another retry that owns the same import.
    /// Put up a loading status for a deferred import that was queued, without overwriting a
    /// newer message. The status belongs to the retry and is cleared when it finishes.
    fn set_loading_status(&mut self, id: u64, params: &Value) {
        if !(self.ui.status.is_empty() && self.status_owner.is_none_or(|owner| owner == id)) {
            return;
        }
        let name = params.get("path").and_then(Value::as_str).and_then(|p| std::path::Path::new(p).file_name()).map(|n| n.to_string_lossy().into_owned());
        let status = match name {
            Some(name) => tlf!("Loading {name}…", name),
            None => tl!("Loading…").to_string(),
        };
        self.ui.status = status.clone();
        self.status_owner = Some(id);
        if let Some(retry) = self.loading_retries.iter_mut().find(|r| r.id == id) {
            retry.status = Some(status);
        }
        self.status_seen.0.clear();
    }

    fn run_queued_retry(&mut self, id: u64) {
        if let Some(pos) = self.loading_retries.iter().position(|r| r.id == id) {
            let retry = self.loading_retries.remove(pos);
            self.run_loading_attempt(retry);
        }
    }

    /// A fresh owner id for an import request whose retained preflight is released when its
    /// retries reach a terminal exit.
    fn next_import_owner(&mut self) -> String {
        let id = self.next_loading_id;
        self.next_loading_id = self.next_loading_id.wrapping_add(1);
        format!("ui-{id}")
    }

    /// Record the active sequence (or explicitly none) and its instance for a deferred import.
    fn bind_request_sequence(&self, params: &mut Value) {
        let sequence = self.session.state.active_sequence;
        params["_requestSequence"] = serde_json::json!(sequence.map(|s| s.0));
        if let Some(instance) = sequence.and_then(|id| self.session.project.item(id)).map(|item| item.instance) {
            params["_requestSequenceInstance"] = serde_json::json!(instance);
        }
    }

    fn abandon_import_owner(&mut self, owner: &str, document: Option<u64>) {
        if document.is_some_and(|epoch| epoch == self.session.document_epoch)
            && !self.loading_retries.iter().any(|r| r.params.get("importId").and_then(Value::as_str) == Some(owner))
        {
            self.session.abandon_interchange_preflight_for(owner);
        }
    }

    fn run_loading_attempt(&mut self, mut retry: LoadingRetry) {
        if retry.guard.as_ref().is_some_and(|alive| !alive.load(Ordering::SeqCst)) {
            self.answer_loading(retry, Err(tl!("Not done: the dialog closed").to_string()));
            return;
        }
        if retry.document.is_some_and(|epoch| epoch != self.session.document_epoch) {
            self.answer_loading(retry, Err(tl!("Nothing attached: another project opened meanwhile").to_string()));
            return;
        }
        self.session.poll_media_reads();
        if retry.media.iter().any(|(id, state)| !same_item_media(&self.item_media_state(*id), state)) {
            self.answer_loading(retry, Err(tl!("Not done: the clip's media changed while waiting").to_string()));
            return;
        }
        // A deferred import that can contain captions must land in the sequence (or no sequence)
        // that was active when it was requested, and in the same sequence instance.
        if let Some(bound) = retry.params.get("_requestSequence") {
            let active = self.session.state.active_sequence;
            let same_id = active.map(|id| id.0) == bound.as_u64();
            let same_instance = retry
                .params
                .get("_requestSequenceInstance")
                .and_then(Value::as_u64)
                .is_none_or(|instance| active.and_then(|id| self.session.project.item(id)).is_some_and(|item| item.instance == instance));
            if !same_id || !same_instance {
                self.answer_loading(retry, Err(tl!("Not done: the active sequence changed while waiting").to_string()));
                return;
            }
        }
        // A retry whose time is up is answered before it runs: it changes nothing.
        if Instant::now() >= retry.deadline {
            let result = match retry.last_error.take() {
                Some(error) => Err(error),
                None => match retry.last_result.take() {
                    Some(mut value) => {
                        // The continuation already accumulated this report's completed rows;
                        // keep only its deferred rows so the final report counts each row once.
                        if retry.next.is_some()
                            && let Some(obj) = value.as_object_mut()
                        {
                            obj.insert("attached".into(), serde_json::json!([]));
                            obj.insert("skipped".into(), serde_json::json!([]));
                            obj.insert("unused".into(), serde_json::json!([]));
                        }
                        Ok(value)
                    }
                    None => Err(tl!("Not done: the media is still loading").to_string()),
                },
            };
            self.answer_loading(retry, result);
            return;
        }
        // The pending flag is shared by every read on this thread: this attempt's reads are told
        // apart from another operation's, whose state is put back as it was.
        let earlier = filmcraft_media::pending::save();
        let mut execute_params = retry.params.clone();
        if let Some(obj) = execute_params.as_object_mut() {
            obj.remove("_requestSequence");
            obj.remove("_requestSequenceInstance");
        }
        let result = self.session.execute(&retry.command, execute_params).map_err(|e| e.to_string());
        let deferred = filmcraft_media::pending::take();
        filmcraft_media::pending::restore(earlier);
        match result {
            Err(e) if deferred && e.contains(filmcraft_engine::media_pool::STILL_LOADING) && Instant::now() < retry.deadline => {
                // The first deferral puts up the status. A later one never writes over a newer message,
                // but it reclaims an empty status once the previous owner has cleared it.
                if retry.status.is_none() || (self.ui.status.is_empty() && self.status_owner.is_none_or(|owner| owner == retry.id)) {
                    let name = retry
                        .params
                        .get("path")
                        .and_then(Value::as_str)
                        .and_then(|p| std::path::Path::new(p).file_name())
                        .map(|n| n.to_string_lossy().into_owned());
                    let status = match name {
                        Some(name) => tlf!("Loading {name}…", name),
                        None => tl!("Loading…").to_string(),
                    };
                    self.ui.status = status.clone();
                    self.status_owner = Some(retry.id);
                    retry.status = Some(status);
                }
                // While the wait still owns the status, the status bar's eight-second expiry starts again:
                // `status_text` stamps a message it has not seen.
                if self.status_owner == Some(retry.id) && retry.status.as_deref() == Some(self.ui.status.as_str()) {
                    self.status_seen.0.clear();
                }
                retry.last_error = Some(e);
                self.loading_retries.push(retry);
                self.repaint_context.request_repaint_after(Duration::from_millis(50));
            }
            Ok(v) => {
                let next_params = retry.next.as_ref().and_then(|next| next(&v));
                if let Some(next_params) = next_params {
                    let old_targets = named_items(&retry.params);
                    let remaining = named_items(&next_params);
                    let newly_completed: Vec<u64> = if retry.command == "media.attachProxies" {
                        v["attached"].as_array().into_iter().flatten().filter_map(|row| row["item"].as_u64()).collect()
                    } else {
                        Vec::new()
                    };
                    // Keep snapshots for the remaining targets and for rows completed by an
                    // earlier round; drop deferred rows that left the request, then capture the
                    // post-attachment state only for the rows this round completed. An undo that
                    // reverses a completed row must stop the deferred retry from adding another
                    // history entry to the same batch.
                    retry.media.retain(|(id, _)| remaining.contains(id) || !old_targets.contains(id));
                    for id in newly_completed {
                        if let Some(state) = self.item_media_state(id) {
                            if let Some((_, watched)) = retry.media.iter_mut().find(|(watched, _)| *watched == id) {
                                *watched = Some(state);
                            } else {
                                retry.media.push((id, Some(state)));
                            }
                        }
                    }
                    retry.last_result = Some(v);
                    retry.params = next_params;
                    retry.last_error = None;
                    self.loading_retries.push(retry);
                    self.repaint_context.request_repaint_after(Duration::from_millis(50));
                } else {
                    self.answer_loading(retry, Ok(v));
                }
            }
            result => self.answer_loading(retry, result),
        }
    }

    /// Gives a command its final result, after taking down the status its wait put up.
    fn answer_loading(&mut self, retry: LoadingRetry, result: Result<Value, String>) {
        let owner = retry.params.get("importId").and_then(Value::as_str).map(str::to_owned);
        let document = retry.document;
        if self.status_owner == Some(retry.id) {
            if retry.status.as_ref().is_some_and(|status| *status == self.ui.status) {
                self.ui.status.clear();
            }
            self.status_owner = None;
        }
        (retry.then)(self, result);
        if let Some(owner) = owner {
            self.abandon_import_owner(&owner, document);
        }
    }

    /// Runs the queued retries once each (called every frame next to `poll_native_dialog`).
    pub(crate) fn poll_loading_retries(&mut self, ctx: &egui::Context) {
        if self.loading_retries.is_empty() {
            return;
        }
        let ids: Vec<u64> = self.loading_retries.iter().map(|r| r.id).collect();
        for id in ids {
            self.run_queued_retry(id);
        }
        if !self.loading_retries.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(50));
        }
    }

    /// How many commands wait for their media to load.
    pub fn loading_retries_queued(&self) -> usize {
        self.loading_retries.len()
    }

    /// Drops the queued retry with this id, taking down its loading status before answering it.
    pub(crate) fn cancel_loading_retry(&mut self, id: u64) {
        if let Some(pos) = self.loading_retries.iter().position(|r| r.id == id) {
            let r = self.loading_retries.remove(pos);
            self.answer_loading(r, Err(tl!("Not done: a newer request replaced it").to_string()));
        }
    }

    /// Imports from the Media Browser, retrying deferred interchange imports on later frames.
    /// Completed paths in a multi-path request are kept; only paths whose error says their media
    /// is still loading are tried again.
    pub(crate) fn import_media_browser(&mut self, mut params: Value) -> Result<Value, String> {
        if params.is_null() {
            params = serde_json::json!({});
        } else if !params.is_object() {
            return Err("mediaBrowser.import params must be an object".into());
        }
        // Capture a selection-backed request and its preference once: retries must import the
        // same selection with the same image-sequence setting, even if the preference changes.
        if params.get("paths").is_none() {
            if let Some(path) = params.get("path").and_then(Value::as_str) {
                params["paths"] = serde_json::json!([path]);
            } else if params.get("path").is_none() {
                params["paths"] = serde_json::json!(self.session.browser.selection);
            }
        }
        if params.get("imageSequence").and_then(Value::as_bool).is_none() {
            params["imageSequence"] = serde_json::json!(self.session.prefs.media_browser.import_as_image_sequence);
        }
        let owner = self.next_import_owner();
        let epoch = self.session.document_epoch;
        params["importId"] = Value::String(owner.clone());
        self.bind_request_sequence(&mut params);
        // Ask for structured outcomes so an all-deferred import still carries each path's
        // effective interpretation into its retry.
        params["allowEmpty"] = json!(true);
        let earlier = filmcraft_media::pending::save();
        let result = self.session.execute("mediaBrowser.import", params.clone()).map_err(|e| e.to_string());
        let deferred = filmcraft_media::pending::take();
        filmcraft_media::pending::restore(earlier);
        match result {
            Err(e) if deferred && e.contains(filmcraft_engine::media_pool::STILL_LOADING) => {
                if self.engine_call {
                    self.abandon_import_owner(&owner, Some(epoch));
                    return Err(e);
                }
                let deadline = Instant::now() + LOADING_RETRY_TIMEOUT;
                self.retry_media_browser_paths(params, deadline);
                Ok(Value::Null)
            }
            Ok(v) => {
                if self.engine_call {
                    self.abandon_import_owner(&owner, Some(epoch));
                    return Ok(v);
                }
                let next = deferred_media_browser_paths(&params, &v).unwrap_or_default();
                if next.is_empty() {
                    let errors = non_loading_errors(&v);
                    if !errors.is_empty() {
                        self.ui.status = errors.join("; ");
                    }
                    self.abandon_import_owner(&owner, Some(epoch));
                } else {
                    let deadline = Instant::now() + LOADING_RETRY_TIMEOUT;
                    let shared = Arc::new(Mutex::new(non_loading_errors(&v)));
                    self.schedule_media_browser_retries(next, deadline, shared);
                }
                Ok(v)
            }
            other => {
                self.abandon_import_owner(&owner, Some(epoch));
                other
            }
        }
    }

    /// File ▸ Import from Media Browser: retries a deferred import on later frames, preserving
    /// the original selection, the action's parameter defaults and its image-sequence setting.
    pub(crate) fn import_file_from_media_browser(&mut self, mut params: Value) -> Result<Value, String> {
        if params.is_null() {
            params = serde_json::json!({});
        } else if !params.is_object() {
            return Err("file.importFromMediaBrowser params must be an object".into());
        }
        let paths = match params.get("paths").and_then(Value::as_array) {
            Some(a) => a.clone(),
            None => self.session.browser.selection.iter().map(|x| serde_json::json!(x)).collect(),
        };
        if paths.is_empty() {
            return Err("select files in the Media Browser".into());
        }
        let seq = params.get("imageSequence").and_then(Value::as_bool).unwrap_or(false);
        let mut next_params = serde_json::json!({"paths": paths, "imageSequence": seq});
        if let Some(bin) = params.get("bin") {
            next_params["bin"] = bin.clone();
        }
        let owner = self.next_import_owner();
        let epoch = self.session.document_epoch;
        next_params["importId"] = Value::String(owner.clone());
        self.bind_request_sequence(&mut next_params);
        // Ask for structured outcomes so an all-deferred import still carries each path's
        // effective interpretation into its retry.
        next_params["allowEmpty"] = json!(true);
        let earlier = filmcraft_media::pending::save();
        let result = self.session.execute("file.import", next_params.clone()).map_err(|e| e.to_string());
        let deferred = filmcraft_media::pending::take();
        filmcraft_media::pending::restore(earlier);
        match result {
            Err(e) if deferred && e.contains(filmcraft_engine::media_pool::STILL_LOADING) => {
                if self.engine_call {
                    self.abandon_import_owner(&owner, Some(epoch));
                    return Err(e);
                }
                let deadline = Instant::now() + LOADING_RETRY_TIMEOUT;
                let shared = Arc::new(Mutex::new(Vec::new()));
                for next in split_file_import_retry_params(&next_params) {
                    self.retry_file_import_paths(next, deadline, Arc::clone(&shared));
                }
                Ok(Value::Null)
            }
            Ok(v) => {
                if self.engine_call {
                    self.abandon_import_owner(&owner, Some(epoch));
                    return Ok(v);
                }
                if let Some(nexts) = deferred_file_import_paths(&next_params, &v) {
                    let deadline = Instant::now() + LOADING_RETRY_TIMEOUT;
                    let shared = Arc::new(Mutex::new(non_loading_errors(&v)));
                    for next in nexts {
                        self.retry_file_import_paths(next, deadline, Arc::clone(&shared));
                    }
                } else {
                    let errors = non_loading_errors(&v);
                    if !errors.is_empty() {
                        self.ui.status = errors.join("; ");
                    }
                    self.abandon_import_owner(&owner, Some(epoch));
                }
                Ok(v)
            }
            other => {
                self.abandon_import_owner(&owner, Some(epoch));
                other
            }
        }
    }

    fn retry_file_import_paths(&mut self, params: Value, deadline: Instant, shared: Arc<Mutex<Vec<String>>>) {
        let status_params = params.clone();
        let id = self.push_loading(
            "file.import",
            params.clone(),
            true,
            deadline,
            (None, None),
            Box::new(move |app, result| match result {
                Ok(v) => {
                    let current: Vec<String> = v["errors"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
                    let nexts = if Instant::now() < deadline { deferred_file_import_paths(&params, &v).unwrap_or_default() } else { Vec::new() };
                    let mut carry = shared.lock().unwrap_or_else(|e| e.into_inner());
                    if nexts.is_empty() {
                        for e in current {
                            if !carry.contains(&e) {
                                carry.push(e);
                            }
                        }
                        if !carry.is_empty() {
                            app.ui.status = carry.join("; ");
                        }
                    } else {
                        for e in non_loading_errors(&v) {
                            if !carry.contains(&e) {
                                carry.push(e);
                            }
                        }
                        drop(carry);
                        for next in nexts {
                            app.retry_file_import_paths(next, deadline, Arc::clone(&shared));
                        }
                    }
                }
                Err(e) => {
                    let mut carry = shared.lock().unwrap_or_else(|e| e.into_inner());
                    if !carry.contains(&e) {
                        carry.push(e);
                    }
                    app.ui.status = carry.join("; ");
                }
            }),
        );
        self.set_loading_status(id, &status_params);
        self.repaint_context.request_repaint();
    }

    fn retry_media_browser_paths(&mut self, params: Value, deadline: Instant) {
        self.retry_media_browser_paths_with_errors(params, deadline, Vec::new());
    }

    fn push_media_browser_retry(&mut self, params: Value, deadline: Instant, shared: Arc<Mutex<Vec<String>>>) -> u64 {
        let status_params = params.clone();
        let id = self.push_loading(
            "mediaBrowser.import",
            params.clone(),
            true,
            deadline,
            (None, None),
            Box::new(move |app, result| match result {
                Ok(v) => {
                    let current: Vec<String> = v["errors"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
                    let mut carry = shared.lock().unwrap_or_else(|e| e.into_inner());
                    for e in non_loading_errors(&v) {
                        if !carry.contains(&e) {
                            carry.push(e);
                        }
                    }
                    let next = deferred_media_browser_paths(&params, &v).unwrap_or_default();
                    if !next.is_empty() && Instant::now() < deadline {
                        drop(carry);
                        app.schedule_media_browser_retries(next, deadline, shared);
                    } else {
                        for e in current {
                            if !carry.contains(&e) {
                                carry.push(e);
                            }
                        }
                        if !carry.is_empty() {
                            app.ui.status = carry.join("; ");
                        }
                    }
                }
                Err(e) => {
                    let mut carry = shared.lock().unwrap_or_else(|e| e.into_inner());
                    if !carry.contains(&e) {
                        carry.push(e);
                    }
                    app.ui.status = carry.join("; ");
                }
            }),
        );
        self.set_loading_status(id, &status_params);
        id
    }

    fn schedule_media_browser_retries(&mut self, nexts: Vec<Value>, deadline: Instant, shared: Arc<Mutex<Vec<String>>>) {
        for next in nexts {
            self.push_media_browser_retry(next, deadline, Arc::clone(&shared));
        }
        self.repaint_context.request_repaint();
    }

    fn retry_media_browser_paths_with_errors(&mut self, params: Value, deadline: Instant, inherited: Vec<String>) {
        let shared = Arc::new(Mutex::new(inherited));
        let id = self.push_media_browser_retry(params, deadline, shared);
        self.run_queued_retry(id);
    }
}

/// The deferred outcomes of an import command's structured result.
fn deferred_outcomes(result: &Value) -> Vec<&Value> {
    result["outcomes"].as_array().into_iter().flatten().filter(|o| o["status"].as_str() == Some("deferred") && o["path"].as_str().is_some()).collect()
}

/// The effective interpretation of each outcome, carried to the retry so narrowing the input
/// set cannot re-detect a still as an image sequence.
fn outcome_interpretations(outcomes: &[&Value]) -> Value {
    serde_json::json!(
        outcomes
            .iter()
            .map(|o| {
                serde_json::json!({
                    "path": o["path"].clone(),
                    "imageSequence": o["imageSequence"].as_bool().unwrap_or(false),
                })
            })
            .collect::<Vec<_>>()
    )
}

/// The paths of a Media Browser import whose media is still loading, grouped by their destination
/// bin as retry requests that keep the other parameters. Folder children retry into the bin that
/// already holds their folder, without recreating the folder bins.
fn deferred_media_browser_paths(params: &Value, result: &Value) -> Option<Vec<Value>> {
    use std::collections::{BTreeMap, HashSet};

    let outcomes = deferred_outcomes(result);
    if outcomes.is_empty() {
        return None;
    }
    let folder_bins = result["folderBins"].as_object();
    let base_bin = params["bin"].as_u64();
    let mut failed: BTreeMap<Option<u64>, Vec<&Value>> = BTreeMap::new();
    let mut seen: HashSet<(Option<u64>, String)> = HashSet::new();
    for outcome in outcomes {
        let path = outcome["path"].as_str()?;
        let bin = outcome["bin"].as_u64().or_else(|| folder_bins.and_then(|bins| bins.get(path)).and_then(Value::as_u64)).or(base_bin);
        if seen.insert((bin, path.to_owned())) {
            failed.entry(bin).or_default().push(outcome);
        }
    }
    if failed.is_empty() {
        return None;
    }
    Some(
        failed
            .into_iter()
            .map(|(bin, outcomes)| {
                let paths: Vec<&str> = outcomes.iter().filter_map(|o| o["path"].as_str()).collect();
                let mut next = params.clone();
                next["paths"] = serde_json::json!(paths);
                next["interpretations"] = outcome_interpretations(&outcomes);
                if let Some(bin) = bin {
                    next["bin"] = serde_json::json!(bin);
                }
                next
            })
            .collect(),
    )
}

/// The `file.import` retries for the inputs whose media is still loading.
fn deferred_file_import_paths(params: &Value, result: &Value) -> Option<Vec<Value>> {
    let outcomes = deferred_outcomes(result);
    if outcomes.is_empty() {
        return None;
    }
    let paths: Vec<&str> = outcomes.iter().filter_map(|o| o["path"].as_str()).collect();
    let mut next = params.clone();
    next["paths"] = serde_json::json!(paths);
    next["interpretations"] = outcome_interpretations(&outcomes);
    Some(split_file_import_retry_params(&next))
}

/// Whether `file.import` reads a path as captions, which land in the active sequence.
fn is_sequence_bound_import(path: &str) -> bool {
    let ext = std::path::Path::new(path).extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase);
    matches!(ext.as_deref(), Some("srt" | "vtt" | "scc" | "webvtt" | "mcc" | "stl" | "ttml" | "dfxp" | "xml"))
}

/// Splits a `file.import` retry into sequence-bound caption retries and bin-based retries.
/// Only the caption retries keep `_requestSequence`, so a sequence change does not cancel
/// unrelated media.
fn split_file_import_retry_params(params: &Value) -> Vec<Value> {
    let paths: Vec<&str> = params["paths"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    if paths.is_empty() {
        return vec![params.clone()];
    }
    let mut groups: [Vec<&str>; 2] = [Vec::new(), Vec::new()];
    for path in paths {
        if is_sequence_bound_import(path) {
            groups[0].push(path);
        } else {
            groups[1].push(path);
        }
    }
    groups
        .into_iter()
        .enumerate()
        .filter(|(_, group)| !group.is_empty())
        .map(|(index, group)| {
            let mut next = params.clone();
            next["paths"] = serde_json::json!(group);
            if index == 1
                && let Some(obj) = next.as_object_mut()
            {
                obj.remove("_requestSequence");
                obj.remove("_requestSequenceInstance");
            }
            next
        })
        .collect()
}

/// The errors of `result` whose outcome is not deferred, classified by the structured outcome
/// status so a permanent error in a filename containing the loading text is kept.
fn non_loading_errors(result: &Value) -> Vec<String> {
    let deferred = |error: &str| {
        result["outcomes"].as_array().into_iter().flatten().any(|o| o["status"].as_str() == Some("deferred") && o["error"].as_str() == Some(error))
    };
    result["errors"].as_array().into_iter().flatten().filter_map(Value::as_str).filter(|e| !deferred(e)).map(str::to_owned).collect()
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    use filmcraft_engine::{FsServices, Services, Session};
    use filmcraft_media::{ByteReader, SharedReader};
    use serde_json::{Value, json};

    use crate::FilmcraftApp;

    /// The file system, whose first read of a `.wav` file is still loading (the browser fetching it).
    struct LoadingOnce(Arc<AtomicBool>);

    impl Services for LoadingOnce {
        fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
            FsServices.read_file(path)
        }
        fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
            FsServices.write_file(path, data)
        }
        fn reader(&self, path: &str) -> Option<std::io::Result<SharedReader>> {
            let opened = FsServices.reader(path)?;
            Some(opened.map(|r| Arc::new(Defer(r, self.0.clone())) as SharedReader))
        }
    }

    struct Defer(SharedReader, Arc<AtomicBool>);

    impl ByteReader for Defer {
        fn len(&self) -> u64 {
            self.0.len()
        }
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
            if self.1.swap(false, Ordering::SeqCst) {
                return Err(filmcraft_media::pending::would_block());
            }
            self.0.read_at(offset, buf)
        }
        fn modified(&self) -> Option<std::time::SystemTime> {
            self.0.modified()
        }
    }

    /// A 16-bit mono WAV of `frames` silent samples.
    fn wav(frames: u32) -> Vec<u8> {
        let data = frames * 2;
        let mut b = b"RIFF".to_vec();
        b.extend((36 + data).to_le_bytes());
        b.extend(b"WAVEfmt ");
        b.extend(16u32.to_le_bytes());
        b.extend([1, 0, 1, 0]);
        b.extend(48_000u32.to_le_bytes());
        b.extend(96_000u32.to_le_bytes());
        b.extend([2, 0, 16, 0]);
        b.extend(b"data");
        b.extend(data.to_le_bytes());
        b.extend(vec![0; data as usize]);
        b
    }

    #[test]
    fn execute_when_loaded_retries_a_deferred_command() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("tone.wav");
        std::fs::write(&file, wav(4_800)).unwrap();
        let ctx = egui::Context::default();
        let mut app = FilmcraftApp::new(Session::new(Arc::new(LoadingOnce(Arc::new(AtomicBool::new(true))))), &ctx);
        let answers: Arc<Mutex<Vec<Result<Value, String>>>> = Arc::default();
        let params = json!({"path": file.to_string_lossy()});
        let keep = |answers: &Arc<Mutex<Vec<Result<Value, String>>>>| {
            let answers = answers.clone();
            move |_: &mut FilmcraftApp, r| answers.lock().unwrap().push(r)
        };

        let _ = filmcraft_media::pending::take();
        app.execute_when_loaded("file.mediaPropertiesFile", params.clone(), keep(&answers));
        assert!(answers.lock().unwrap().is_empty(), "the answer waits for the bytes");
        assert_eq!(app.loading_retries_queued(), 1);
        assert!(!filmcraft_media::pending::is_set(), "the flag is the retry's, not left for another operation");

        app.poll_loading_retries(&ctx);
        assert_eq!(app.loading_retries_queued(), 0);
        let answers_now = answers.lock().unwrap();
        let [Ok(info)] = &answers_now[..] else { panic!("one answer, the file's info: {answers_now:?}") };
        assert_eq!(info["name"], json!("tone.wav"));
        drop(answers_now);

        // a path that is no file is an answer at once, as is any other failure
        let answers: Arc<Mutex<Vec<Result<Value, String>>>> = Arc::default();
        app.execute_when_loaded("file.mediaPropertiesFile", json!({"path": dir.path().join("none.wav").to_string_lossy()}), keep(&answers));
        assert!(matches!(&answers.lock().unwrap()[..], [Err(_)]));
        assert_eq!(app.loading_retries_queued(), 0);
    }

    /// An app whose first read of `tone.wav` is still loading, `flag` set while it is, and that file.
    fn loading_app(dir: &std::path::Path) -> (FilmcraftApp, egui::Context, Arc<AtomicBool>, serde_json::Value) {
        let file = dir.join("tone.wav");
        std::fs::write(&file, wav(4_800)).unwrap();
        let ctx = egui::Context::default();
        let flag = Arc::new(AtomicBool::new(true));
        let app = FilmcraftApp::new(Session::new(Arc::new(LoadingOnce(flag.clone()))), &ctx);
        (app, ctx, flag, json!({"path": file.to_string_lossy()}))
    }

    fn keep(answers: &Arc<Mutex<Vec<Result<Value, String>>>>) -> impl FnOnce(&mut FilmcraftApp, Result<Value, String>) + Send + 'static {
        let answers = answers.clone();
        move |_, r| answers.lock().unwrap().push(r)
    }

    /// A command that names items of the document is not run in another project opened while it waited:
    /// it is answered with an error and reads nothing.
    #[test]
    fn a_retry_queued_before_another_project_opened_does_not_run() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx, flag, params) = loading_app(dir.path());
        let answers: Arc<Mutex<Vec<Result<Value, String>>>> = Arc::default();
        let _ = filmcraft_media::pending::take();
        app.execute_in_document_when_loaded("file.mediaPropertiesFile", params, keep(&answers));
        assert_eq!(app.loading_retries_queued(), 1);
        assert!(app.ui.status.starts_with("Loading"), "{}", app.ui.status);

        flag.store(true, Ordering::SeqCst);
        app.session.document_epoch += 1;
        app.poll_loading_retries(&ctx);
        assert_eq!(app.loading_retries_queued(), 0);
        let answers = answers.lock().unwrap();
        let [Err(e)] = &answers[..] else { panic!("one error: {answers:?}") };
        assert!(e.contains("another project opened"), "{e}");
        assert!(flag.load(Ordering::SeqCst), "the command was not run: the file was not read");
        assert!(app.ui.status.is_empty(), "the wait's status is taken down: {}", app.ui.status);
    }

    /// The wait's status goes when the command is answered, and a command still loading at its deadline
    /// is answered with the error as it is.
    #[test]
    fn the_loading_status_is_taken_down_and_the_wait_ends_at_its_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx, flag, params) = loading_app(dir.path());
        let answers: Arc<Mutex<Vec<Result<Value, String>>>> = Arc::default();
        let _ = filmcraft_media::pending::take();
        app.execute_when_loaded("file.mediaPropertiesFile", params.clone(), keep(&answers));
        assert_eq!(app.ui.status, "Loading tone.wav…");
        app.poll_loading_retries(&ctx);
        assert!(matches!(&answers.lock().unwrap()[..], [Ok(_)]));
        assert!(app.ui.status.is_empty(), "the answer takes the status down: {}", app.ui.status);

        // another message that came meanwhile stays
        flag.store(true, Ordering::SeqCst);
        app.execute_when_loaded("file.mediaPropertiesFile", params.clone(), keep(&answers));
        app.ui.status = "Saved".into();
        flag.store(true, Ordering::SeqCst);
        app.poll_loading_retries(&ctx);
        assert_eq!(app.loading_retries_queued(), 1, "still waiting");
        assert_eq!(app.ui.status, "Saved", "a later deferral keeps the newer message");
        app.poll_loading_retries(&ctx);
        assert_eq!(app.loading_retries_queued(), 0);
        assert_eq!(app.ui.status, "Saved");

        // never loaded: the error is the answer once the time is up, not after a count of frames
        flag.store(true, Ordering::SeqCst);
        let answers: Arc<Mutex<Vec<Result<Value, String>>>> = Arc::default();
        app.execute_when_loaded("file.mediaPropertiesFile", params, keep(&answers));
        assert_eq!(app.loading_retries_queued(), 1);
        for _ in 0..3 {
            flag.store(true, Ordering::SeqCst);
            app.poll_loading_retries(&ctx);
            assert!(answers.lock().unwrap().is_empty() && app.loading_retries_queued() == 1, "still waiting before the deadline");
        }
        app.loading_retries[0].deadline = web_time::Instant::now();
        flag.store(true, Ordering::SeqCst);
        app.poll_loading_retries(&ctx);
        assert_eq!(app.loading_retries_queued(), 0);
        let answers = answers.lock().unwrap();
        let [Err(e)] = &answers[..] else { panic!("the error as it is: {answers:?}") };
        assert!(e.contains("still loading"), "{e}");
        assert!(app.ui.status.is_empty(), "{}", app.ui.status);
    }

    /// A retry whose time is up is answered with its last loading error before it runs, even when the bytes
    /// are there by now: an expired attach or relink changes nothing.
    #[test]
    fn an_expired_retry_is_answered_before_it_runs() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx, _flag, params) = loading_app(dir.path());
        let answers: Arc<Mutex<Vec<Result<Value, String>>>> = Arc::default();
        let _ = filmcraft_media::pending::take();
        app.execute_in_document_when_loaded("file.mediaPropertiesFile", params, keep(&answers));
        assert_eq!(app.loading_retries_queued(), 1);
        app.loading_retries[0].deadline = web_time::Instant::now();
        app.poll_loading_retries(&ctx);
        assert_eq!(app.loading_retries_queued(), 0);
        let answers = answers.lock().unwrap();
        let [Err(e)] = &answers[..] else { panic!("the last loading error, not a run: {answers:?}") };
        assert!(e.contains("still loading"), "{e}");
        assert!(app.ui.status.is_empty(), "{}", app.ui.status);
    }

    /// The status bar clears a message eight seconds after it first showed it: a wait that owns the status
    /// starts that time again at each attempt, so "Loading..." stays while the read waits. Other messages go.
    #[test]
    fn the_loading_status_stays_up_past_eight_seconds_while_the_read_waits() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx, flag, params) = loading_app(dir.path());
        let shown = |app: &mut FilmcraftApp, ctx: &egui::Context, t: f64| {
            let mut text = String::new();
            let mut out = ctx.run_ui(egui::RawInput { time: Some(t), ..Default::default() }, |ui| text = app.status_text(ui));
            out.textures_delta.clear();
            text
        };
        let answers: Arc<Mutex<Vec<Result<Value, String>>>> = Arc::default();
        let _ = filmcraft_media::pending::take();
        app.execute_when_loaded("file.mediaPropertiesFile", params, keep(&answers));
        assert_eq!(shown(&mut app, &ctx, 0.0), "Loading tone.wav…");
        for t in [5.0, 10.0, 15.0, 20.0, 29.0] {
            flag.store(true, Ordering::SeqCst);
            app.poll_loading_retries(&ctx);
            assert_eq!(app.loading_retries_queued(), 1);
            assert_eq!(shown(&mut app, &ctx, t), "Loading tone.wav…", "at {t} s");
        }

        // another message keeps its eight seconds
        app.ui.status = "Saved".into();
        assert_eq!(shown(&mut app, &ctx, 30.0), "Saved");
        let _ = shown(&mut app, &ctx, 39.0);
        assert!(app.ui.status.is_empty(), "{}", app.ui.status);
    }

    /// A proxy attach still waiting for its header does not run after a newer attach to the same clip: the
    /// newer request replaces it, and the newer proxy stays.
    #[test]
    fn a_newer_attach_is_not_replaced_by_an_older_one_still_loading() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx, flag, params) = loading_app(dir.path());
        let (a, b) = (dir.path().join("a.wav"), dir.path().join("b.wav"));
        std::fs::write(&a, wav(4_800)).unwrap();
        std::fs::write(&b, wav(4_800)).unwrap();
        flag.store(false, Ordering::SeqCst);
        app.session.execute("file.import", json!({"paths": [params["path"]]})).unwrap();
        let item = app.session.project.items.iter().find(|(_, i)| i.as_media().is_some()).map(|(id, _)| id.0).expect("the imported clip");
        let (a_answers, b_answers): (Arc<Mutex<Vec<Result<Value, String>>>>, Arc<Mutex<Vec<Result<Value, String>>>>) = Default::default();
        let _ = filmcraft_media::pending::take();

        flag.store(true, Ordering::SeqCst);
        app.execute_in_document_when_loaded("media.attachProxies", json!({"item": item, "path": a.to_string_lossy()}), keep(&a_answers));
        assert_eq!(app.loading_retries_queued(), 1);
        app.execute_in_document_when_loaded("media.attachProxies", json!({"item": item, "path": b.to_string_lossy()}), keep(&b_answers));
        assert!(matches!(&b_answers.lock().unwrap()[..], [Ok(_)]), "the newer attach applies at once: {:?}", b_answers.lock().unwrap());

        app.poll_loading_retries(&ctx);
        assert_eq!(app.loading_retries_queued(), 0);
        let proxy = app.session.project.items.values().find_map(|i| i.as_media()).and_then(|m| m.proxy.clone());
        let Some(filmcraft_project::MediaRef::File { path }) = proxy else { panic!("a proxy stays attached: {proxy:?}") };
        assert!(path.ends_with("b.wav"), "the newer proxy stays: {path}");
        let a_answers = a_answers.lock().unwrap();
        let [Err(e)] = &a_answers[..] else { panic!("the older request is answered with an error: {a_answers:?}") };
        assert!(e.contains("newer request"), "{e}");
    }

    /// An earlier deferral on the thread is put back whole, the bytes available and the chunk requested too.
    #[test]
    fn a_retry_leaves_an_earlier_deferral_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx, flag, params) = loading_app(dir.path());
        let answers: Arc<Mutex<Vec<Result<Value, String>>>> = Arc::default();
        let _ = filmcraft_media::pending::take();
        let _ = filmcraft_media::pending::would_block_with_request(5, 7);
        app.execute_when_loaded("file.mediaPropertiesFile", params, keep(&answers));
        assert_eq!(app.loading_retries_queued(), 1);
        assert!(!flag.load(Ordering::SeqCst), "the file's read deferred");
        app.poll_loading_retries(&ctx);
        assert!(filmcraft_media::pending::is_set());
        assert_eq!((filmcraft_media::pending::available_bytes(), filmcraft_media::pending::requested_chunk()), (Some(5), Some(7)));
        let _ = filmcraft_media::pending::take();
    }
}
