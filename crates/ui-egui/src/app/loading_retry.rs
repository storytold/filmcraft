//! Commands whose media was still being fetched (the web build): run again on a later frame.

use std::time::Duration;

use serde_json::Value;
use web_time::Instant;

use crate::FilmcraftApp;

/// How long a command is tried again before its error is reported as it is.
pub const LOADING_RETRY_TIMEOUT: Duration = Duration::from_secs(30);

/// What to do with a command's final result.
type Then = Box<dyn FnOnce(&mut FilmcraftApp, Result<Value, String>) + Send>;

/// Why queued proxy-attach retries are being cancelled.
#[derive(Clone, Copy)]
pub(crate) enum AttachCancel {
    Detached,
    Superseded,
}

impl AttachCancel {
    fn reason(self) -> &'static str {
        match self {
            Self::Detached => "the proxy was detached meanwhile",
            Self::Superseded => "a newer request attached the proxy",
        }
    }
}

/// A command whose media was still loading: run again on a later frame (data arriving repaints).
pub(crate) struct LoadingRetry {
    command: String,
    params: Value,
    /// When the command stops being tried again.
    deadline: Instant,
    /// The `Session::document_epoch` the command was asked in, for a command that names items of that
    /// document: another project opened meanwhile drops it.
    document: Option<u64>,
    /// The status this command's wait put up, taken down when it is answered.
    status: Option<String>,
    /// The identifier of the status message this wait owns.
    status_owner: Option<u64>,
    /// The loading error of the last attempt, the answer once the time is up.
    last_error: Option<String>,
    /// The target clip's media binding for a queued reconnect; a newer relink changes it.
    reconnect_binding: Option<String>,
    /// The media bindings of the clips a queued proxy attach targets; a source replacement changes them.
    attach_bindings: Vec<(u64, String)>,
    /// The item/proxy path pairs selected when a proxy attach batch was queued.
    attach_pairs: Vec<(u64, String)>,
    /// Targets with no matching proxy row, captured when the batch was queued.
    attach_unmatched: Vec<Value>,
    /// Skipped targets and unused proxy files from a reduced proxy batch, carried into the report.
    carried_skipped: Vec<Value>,
    carried_unused: Vec<String>,
    then: Then,
}

impl LoadingRetry {
    /// Whether this wait owns the status bar message with `status` and identifier `owner`.
    pub(super) fn owns_status(&self, owner: u64, status: &str) -> bool {
        self.status_owner == Some(owner) && self.status.as_deref() == Some(status)
    }
}

/// The items a command names (`item`, `items`), for telling which queued requests a newer one replaces.
fn named_items(params: &Value) -> Vec<u64> {
    let one = params.get("item").and_then(Value::as_u64);
    let many = params.get("items").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_u64);
    one.into_iter().chain(many).collect()
}

impl FilmcraftApp {
    /// Runs `command`. When it fails because media it reads is still loading (the pending flag set
    /// by this run), it runs again on a later frame instead of reporting the error; `then` gets the
    /// final result. Other errors and successes reach `then` at once.
    pub fn execute_when_loaded(&mut self, command: &str, params: Value, then: impl FnOnce(&mut FilmcraftApp, Result<Value, String>) + Send + 'static) {
        self.queue_loading(command, params, false, LOADING_RETRY_TIMEOUT, Box::new(then));
    }

    /// [`Self::execute_when_loaded`] for a command that names items of the open document: when another
    /// project is opened while it waits, it is not run, and `then` gets an error.
    pub fn execute_in_document_when_loaded(
        &mut self,
        command: &str,
        params: Value,
        then: impl FnOnce(&mut FilmcraftApp, Result<Value, String>) + Send + 'static,
    ) {
        self.queue_loading(command, params, true, LOADING_RETRY_TIMEOUT, Box::new(then));
    }

    fn queue_loading(&mut self, command: &str, params: Value, in_document: bool, timeout: Duration, then: Then) {
        self.session.poll_media_reads();
        let document = in_document.then_some(self.session.document_epoch);
        let reconnect_binding = (in_document && matches!(command, "media.reconnectFullRes" | "media.relink"))
            .then(|| params.get("item").and_then(Value::as_u64).and_then(|id| self.media_binding(id)))
            .flatten();
        let attach_bindings = if in_document && command == "media.attachProxies" {
            named_items(&params).into_iter().filter_map(|id| self.media_binding(id).map(|binding| (id, binding))).collect()
        } else {
            Vec::new()
        };
        let attach_pairs = if in_document && command == "media.attachProxies" { self.attach_pairs_for(&params) } else { Vec::new() };
        let attach_unmatched = if in_document && command == "media.attachProxies" { self.attach_unmatched_for(&params) } else { Vec::new() };
        if in_document {
            let items = named_items(&params);
            if !items.is_empty() {
                // A newer request for the same items replaces an older one still waiting for its media, which then never runs.
                // A proxy batch that only partly overlaps keeps its other pairs queued.
                let mut replaced = Vec::new();
                let mut kept = Vec::new();
                let same_link = matches!(command, "media.relink" | "media.reconnectFullRes");
                for mut r in std::mem::take(&mut self.loading_retries) {
                    let old_items = named_items(&r.params);
                    let same_link = same_link && matches!(r.command.as_str(), "media.relink" | "media.reconnectFullRes");
                    if !(r.document.is_some() && (r.command == command || same_link) && old_items.iter().any(|i| items.contains(i))) {
                        if matches!(command, "media.relink" | "media.reconnectFullRes")
                            && matches!(r.command.as_str(), "media.relink" | "media.reconnectFullRes")
                        {
                            let mut exclude: Vec<u64> =
                                r.params.get("excludeItems").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_u64).collect();
                            for id in &items {
                                if !exclude.contains(id) {
                                    exclude.push(*id);
                                }
                            }
                            r.params["excludeItems"] = serde_json::json!(exclude);
                        }
                        kept.push(r);
                        continue;
                    }
                    if command == "media.attachProxies" && old_items.len() > 1 && !old_items.iter().all(|i| items.contains(i)) {
                        let remaining: Vec<(u64, String)> = r.attach_pairs.iter().filter(|(id, _)| !items.contains(id)).cloned().collect();
                        if !remaining.is_empty() {
                            self.carry_dropped_pairs(&mut r, &remaining, "a newer request for the clip replaced it");
                            r.params["items"] = serde_json::json!(remaining.iter().map(|(id, _)| *id).collect::<Vec<_>>());
                            r.params["paths"] = serde_json::json!(remaining.iter().map(|(_, path)| path.clone()).collect::<Vec<_>>());
                            r.attach_pairs = remaining;
                            r.attach_bindings.retain(|(id, _)| !items.contains(id));
                            kept.push(r);
                            continue;
                        }
                    }
                    replaced.push(r);
                }
                self.loading_retries = kept;
                let before = self.ui.status.clone();
                let before_owner = self.loading_status_owner;
                let prior_wait = replaced.iter().any(|r| self.loading_status_owned_by(r));
                let cancelled = !replaced.is_empty();
                let mut cancelled_statuses = Vec::new();
                for r in replaced {
                    if let Some(status) = self.answer_cancelled_loading(r, tl!("Not done: a newer request for the same clip replaced it").to_string()) {
                        cancelled_statuses.push(status);
                    }
                }
                if command == "media.attachProxies" && cancelled {
                    self.restore_loading_status_after(before, before_owner, prior_wait, &cancelled_statuses);
                }
            }
        }
        self.run_loading_attempt(LoadingRetry {
            command: command.to_owned(),
            params,
            deadline: Instant::now() + timeout,
            document,
            status: None,
            status_owner: None,
            last_error: None,
            reconnect_binding,
            attach_bindings,
            attach_pairs,
            attach_unmatched,
            carried_skipped: Vec::new(),
            carried_unused: Vec::new(),
            then,
        });
    }

    /// Targets of a partial by-name proxy batch that had no matching proxy when it was queued.
    fn attach_unmatched_for(&self, params: &Value) -> Vec<Value> {
        if !(params.get("byName").and_then(Value::as_bool).unwrap_or(false) && params.get("partial").and_then(Value::as_bool).unwrap_or(false)) {
            return Vec::new();
        }
        let ids = named_items(params);
        let originals: Vec<(filmcraft_project::ItemId, String)> =
            ids.iter().filter_map(|id| self.media_file_path(*id).map(|path| (filmcraft_project::ItemId(*id), path))).collect();
        if originals.len() != ids.len() {
            return Vec::new();
        }
        let paths: Vec<String> = params.get("paths").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
        filmcraft_engine::proxies::partial_unmatched_by_name(&originals, &paths)
            .into_iter()
            .map(|(item, reason)| {
                let source = self.media_file_path(item.0).unwrap_or_default();
                serde_json::json!({"item": item.0, "source": source, "path": null, "reason": reason})
            })
            .collect()
    }

    /// The item/proxy path pairs a queued proxy attach batch selects from `params`.
    fn attach_pairs_for(&self, params: &Value) -> Vec<(u64, String)> {
        let items: Vec<u64> = params.get("items").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_u64).collect();
        let paths: Vec<String> = params.get("paths").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
        if items.is_empty() || paths.is_empty() {
            return Vec::new();
        }
        let by_name = params.get("byName").and_then(Value::as_bool).unwrap_or(false);
        let partial = params.get("partial").and_then(Value::as_bool).unwrap_or(false);
        if by_name {
            let originals: Vec<(filmcraft_project::ItemId, String)> =
                items.iter().filter_map(|id| self.media_file_path(*id).map(|path| (filmcraft_project::ItemId(*id), path))).collect();
            if originals.len() != items.len() {
                return Vec::new();
            }
            if partial {
                filmcraft_engine::proxies::partial_pairs_by_name(&originals, &paths)
                    .into_iter()
                    .filter_map(|(item, index)| paths.get(index).map(|path| (item.0, path.clone())))
                    .collect()
            } else {
                filmcraft_engine::proxies::match_by_name(&originals, &paths)
                    .ok()
                    .map(|pairs| pairs.into_iter().map(|(item, path)| (item.0, path)).collect())
                    .unwrap_or_default()
            }
        } else {
            items.into_iter().zip(paths).collect()
        }
    }

    /// After cancellation callbacks, restore the surviving retry's status and owner together.
    /// Only a waiting request that owned the displayed status before the callbacks may restore its
    /// message; an unrelated newer status is preserved. With no surviving retry, clear the obsolete
    /// loading status.
    fn restore_loading_status_after(&mut self, before_status: String, before_owner: Option<u64>, prior_wait: bool, cancelled_statuses: &[String]) {
        let dismissed = &self.dismissed_loading_status;
        let matches_cancelled = cancelled_statuses.iter().any(|status| status == &self.ui.status);
        let stale = self.ui.status == before_status || self.loading_status_owner == before_owner || matches_cancelled;
        if prior_wait {
            if let Some((status, owner)) = self
                .loading_retries
                .iter()
                .filter(|r| r.status_owner.is_some_and(|owner| !dismissed.contains(&owner)))
                .find_map(|r| r.status.clone().zip(r.status_owner))
            {
                if stale || self.ui.status.is_empty() {
                    self.ui.status = status;
                    self.loading_status_owner = Some(owner);
                }
            } else if stale {
                self.ui.status.clear();
                self.loading_status_owner = None;
            }
        } else if matches_cancelled {
            self.ui.status = before_status;
            self.loading_status_owner = before_owner;
        }
    }

    /// Keep the skipped targets and unused proxy files from a batch reduced before it ran, so the
    /// final report still identifies them.
    fn carry_dropped_pairs(&self, retry: &mut LoadingRetry, remaining: &[(u64, String)], reason: &str) {
        let kept_ids: std::collections::BTreeSet<u64> = remaining.iter().map(|(id, _)| *id).collect();
        let kept_paths: std::collections::BTreeSet<&str> = remaining.iter().map(|(_, path)| path.as_str()).collect();
        let unmatched: std::collections::BTreeMap<u64, Value> =
            retry.attach_unmatched.iter().filter_map(|row| row.get("item").and_then(Value::as_u64).map(|id| (id, row.clone()))).collect();
        for id in named_items(&retry.params) {
            if kept_ids.contains(&id) {
                continue;
            }
            let pair = retry.attach_pairs.iter().find(|(item, _)| *item == id).map(|(_, path)| path.clone());
            if pair.is_none() && retry.carried_skipped.iter().any(|row| row.get("item").and_then(Value::as_u64) == Some(id)) {
                continue;
            }
            if let Some(path) = pair {
                let source = self.media_file_path(id).unwrap_or_default();
                retry.carried_skipped.push(serde_json::json!({"item": id, "source": source, "path": path, "reason": reason}));
                if !kept_paths.contains(path.as_str()) && !retry.carried_unused.contains(&path) {
                    retry.carried_unused.push(path);
                }
            } else if let Some(row) = unmatched.get(&id) {
                retry.carried_skipped.push(row.clone());
                if let Some(path) = row.get("path").and_then(Value::as_str)
                    && !kept_paths.contains(path)
                    && !retry.carried_unused.iter().any(|p| p.as_str() == path)
                {
                    retry.carried_unused.push(path.to_owned());
                }
            } else {
                let source = self.media_file_path(id).unwrap_or_default();
                retry.carried_skipped.push(serde_json::json!({"item": id, "source": source, "path": null, "reason": "no matching proxy file"}));
            }
        }
        let old_paths: Vec<String> =
            retry.params.get("paths").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
        for path in old_paths {
            if !kept_paths.contains(path.as_str()) && !retry.carried_unused.contains(&path) {
                retry.carried_unused.push(path);
            }
        }
    }

    /// The target-scoped binding of project item `id`: its media and the pool's picture key change
    /// when the clip is replaced, relinked, attached or removed, but not on unrelated edits.
    fn media_binding(&self, id: u64) -> Option<String> {
        let item = filmcraft_project::ItemId(id);
        self.session.project.item(item)?.as_media()?;
        self.session.media.binding_key(&self.session.project, item).map(|key| key.to_string())
    }

    /// The original file path of project item `id`, for splitting a by-name proxy batch.
    fn media_file_path(&self, id: u64) -> Option<String> {
        let m = self.session.project.item(filmcraft_project::ItemId(id))?.as_media()?;
        match &m.media {
            filmcraft_project::MediaRef::File { path } => Some(path.clone()),
            _ => None,
        }
    }

    /// Remove the targets of a queued proxy attach whose media binding changed since it was queued.
    /// Returns whether any target remains to attach; unchanged item/path pairs keep their bindings.
    fn drop_changed_attach_targets(&mut self, retry: &mut LoadingRetry) -> bool {
        let changed: Vec<u64> =
            retry.attach_bindings.iter().filter(|(id, expected)| self.media_binding(*id).as_deref() != Some(expected.as_str())).map(|(id, _)| *id).collect();
        if changed.is_empty() {
            return true;
        }
        retry.attach_bindings.retain(|(id, _)| !changed.contains(id));
        if !retry.attach_pairs.is_empty() {
            let remaining: Vec<(u64, String)> = retry.attach_pairs.iter().filter(|(id, _)| !changed.contains(id)).cloned().collect();
            if remaining.is_empty() {
                return false;
            }
            self.carry_dropped_pairs(retry, &remaining, "the clip's media changed meanwhile");
            retry.attach_pairs = remaining;
            retry.params["items"] = serde_json::json!(retry.attach_pairs.iter().map(|(id, _)| *id).collect::<Vec<_>>());
            retry.params["paths"] = serde_json::json!(retry.attach_pairs.iter().map(|(_, path)| path.clone()).collect::<Vec<_>>());
            return true;
        }
        if let Some(items) = retry.params.get("items").and_then(Value::as_array) {
            let items: Vec<u64> = items.iter().filter_map(Value::as_u64).collect();
            let retained: Vec<u64> = items.iter().copied().filter(|id| !changed.contains(id)).collect();
            if retained.is_empty() {
                return false;
            }
            let paths: Vec<String> =
                retry.params.get("paths").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
            if retry.params.get("byName").and_then(Value::as_bool).unwrap_or(false) {
                let originals: Vec<(filmcraft_project::ItemId, String)> =
                    retained.iter().filter_map(|id| self.media_file_path(*id).map(|path| (filmcraft_project::ItemId(*id), path))).collect();
                let pairs = filmcraft_engine::proxies::partial_pairs_by_name(&originals, &paths);
                retry.params["paths"] = serde_json::json!(pairs.iter().filter_map(|(_, index)| paths.get(*index)).cloned().collect::<Vec<_>>());
            } else {
                let pairs: Vec<(u64, String)> = items.iter().copied().zip(paths).filter(|(id, _)| !changed.contains(id)).collect();
                retry.params["paths"] = serde_json::json!(pairs.iter().map(|(_, path)| path.clone()).collect::<Vec<_>>());
            }
            retry.params["items"] = serde_json::json!(retained);
            return true;
        }
        retry.params.get("item").and_then(Value::as_u64).is_some_and(|id| !changed.contains(&id))
    }

    fn run_loading_attempt(&mut self, mut retry: LoadingRetry) {
        if retry.document.is_some_and(|epoch| epoch != self.session.document_epoch) {
            self.answer_loading(retry, Err(tl!("Nothing attached: another project opened meanwhile").to_string()));
            return;
        }
        // Session::execute polls finished reads before dispatching; poll them here first so the
        // binding checks below see any source replaced by a finished same-path re-read.
        self.session.poll_media_reads();
        if let Some(expected) = retry.reconnect_binding.as_deref()
            && retry.params.get("item").and_then(Value::as_u64).and_then(|id| self.media_binding(id)).as_deref() != Some(expected)
        {
            self.answer_loading(retry, Err(tl!("Not connected: the clip's media changed meanwhile").to_string()));
            return;
        }
        if !retry.attach_bindings.is_empty() && !self.drop_changed_attach_targets(&mut retry) {
            self.answer_loading(retry, Err(tl!("Not attached: the clip's media changed meanwhile").to_string()));
            return;
        }
        // A retry whose time is up is answered with its last loading error before it runs: it changes nothing.
        if Instant::now() >= retry.deadline
            && let Some(error) = retry.last_error.take()
        {
            self.answer_loading(retry, Err(error));
            return;
        }
        // The pending flag is shared by every read on this thread: this attempt's reads are told
        // apart from another operation's, whose state is put back as it was.
        let earlier = filmcraft_media::pending::save();
        let result = self.session.execute(&retry.command, retry.params.clone()).map_err(|e| e.to_string());
        let deferred = filmcraft_media::pending::take();
        filmcraft_media::pending::restore(earlier);
        match result {
            Err(e) if deferred && e.contains(filmcraft_engine::media_pool::STILL_LOADING) && Instant::now() < retry.deadline => {
                // The first deferral puts up the status. A later one never writes over a newer message,
                // but puts its own message back if it was taken down meanwhile.
                if retry.status.is_none() {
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
                    let owner = self.next_loading_status_owner;
                    self.next_loading_status_owner = self.next_loading_status_owner.wrapping_add(1);
                    self.ui.status = status.clone();
                    self.loading_status_owner = Some(owner);
                    retry.status = Some(status);
                    retry.status_owner = Some(owner);
                } else if self.ui.status.is_empty()
                    && self.loading_status_owner.is_none()
                    && !retry.status_owner.is_some_and(|owner| self.dismissed_loading_status.contains(&owner))
                    && let Some(status) = retry.status.clone()
                {
                    self.ui.status = status;
                    self.loading_status_owner = retry.status_owner;
                }
                // While the wait still owns the status, the status bar's eight-second expiry starts again:
                // `status_text` stamps a message it has not seen.
                if self.loading_status_owned_by(&retry) {
                    self.status_seen.0.clear();
                }
                retry.last_error = Some(e);
                self.loading_retries.push(retry);
                self.repaint_context.request_repaint_after(Duration::from_millis(50));
            }
            result => {
                if let Ok(value) = &result {
                    self.cancel_attach_retries_for_command(&retry.command, value);
                }
                self.answer_loading(retry, result);
            }
        }
    }

    /// Whether `retry` currently owns the status message on screen.
    fn loading_status_owned_by(&self, retry: &LoadingRetry) -> bool {
        retry.status_owner.is_some() && retry.status_owner == self.loading_status_owner && retry.status.as_deref() == Some(self.ui.status.as_str())
    }

    /// Takes down the current loading status, or hands it to another wait that shows the same message.
    fn drop_loading_status(&mut self) {
        let next_owner = self
            .loading_retries
            .iter()
            .find(|r| {
                r.status_owner.is_some_and(|owner| !self.dismissed_loading_status.contains(&owner)) && r.status.as_deref() == Some(self.ui.status.as_str())
            })
            .and_then(|r| r.status_owner);
        if let Some(owner) = next_owner {
            self.loading_status_owner = Some(owner);
        } else {
            self.ui.status.clear();
            self.loading_status_owner = None;
        }
    }

    /// Answers a cancelled request and returns the status its callback wrote, if any.
    fn answer_cancelled_loading(&mut self, retry: LoadingRetry, message: String) -> Option<String> {
        let before = self.ui.status.clone();
        let owned = self.loading_status_owned_by(&retry);
        self.answer_loading(retry, Err(message));
        let after = self.ui.status.clone();
        (after != before || owned).then_some(after).filter(|status| !status.is_empty())
    }

    /// Gives a command its final result, after taking down the status its wait put up.
    fn answer_loading(&mut self, retry: LoadingRetry, result: Result<Value, String>) {
        if self.loading_status_owned_by(&retry) {
            self.drop_loading_status();
        }
        if let Some(owner) = retry.status_owner {
            self.dismissed_loading_status.remove(&owner);
        }
        let result = match result {
            Ok(mut report) => {
                if !retry.carried_skipped.is_empty() {
                    let mut skipped = report.get("skipped").and_then(Value::as_array).cloned().unwrap_or_default();
                    skipped.extend(retry.carried_skipped.iter().cloned());
                    report["skipped"] = Value::Array(skipped);
                }
                if !retry.carried_unused.is_empty() {
                    let mut unused = report.get("unused").and_then(Value::as_array).cloned().unwrap_or_default();
                    unused.extend(retry.carried_unused.iter().map(|path| serde_json::json!(path)));
                    report["unused"] = Value::Array(unused);
                }
                Ok(report)
            }
            Err(error) => Err(error),
        };
        if result.is_err() && matches!(retry.command.as_str(), "media.relink" | "media.reconnectFullRes" | "media.autoRelink") {
            filmcraft_engine::relink::clear_relink_checks(&self.session);
            if let (Some(item), Some(path)) = (retry.params.get("item").and_then(Value::as_u64), retry.params.get("path").and_then(Value::as_str)) {
                filmcraft_engine::relink::clear_relink_confirmation(&self.session, filmcraft_project::ItemId(item), path);
            }
        }
        (retry.then)(self, result);
    }

    /// Runs the queued retries once each (called every frame next to `poll_native_dialog`).
    pub(crate) fn poll_loading_retries(&mut self, ctx: &egui::Context) {
        if self.loading_retries.is_empty() {
            return;
        }
        for retry in std::mem::take(&mut self.loading_retries) {
            self.run_loading_attempt(retry);
        }
        if !self.loading_retries.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(50));
        }
    }

    /// How many commands wait for their media to load.
    pub fn loading_retries_queued(&self) -> usize {
        self.loading_retries.len()
    }

    /// A successful attach supersedes any older queued attach for the clips it actually attached.
    pub(crate) fn cancel_attach_retries_for_command(&mut self, command: &str, result: &Value) {
        if command != "media.attachProxies" {
            return;
        }
        let items: Vec<u64> =
            result.get("attached").and_then(Value::as_array).into_iter().flatten().filter_map(|entry| entry.get("item").and_then(Value::as_u64)).collect();
        if !items.is_empty() {
            let before = self.ui.status.clone();
            let before_owner = self.loading_status_owner;
            let prior_wait = self.loading_retries.iter().any(|r| r.command == "media.attachProxies" && self.loading_status_owned_by(r));
            let cancelled_statuses = self.cancel_attach_retries(Some(&items), AttachCancel::Superseded);
            if !cancelled_statuses.is_empty() || self.ui.status != before || self.loading_status_owner != before_owner {
                self.restore_loading_status_after(before, before_owner, prior_wait, &cancelled_statuses);
            }
        }
    }

    /// Cancels queued retries for a command that a newer request replaced.
    pub(crate) fn cancel_command_retries(&mut self, command: &str) {
        let (cancelled, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.loading_retries).into_iter().partition(|r| r.command == command);
        self.loading_retries = kept;
        for retry in cancelled {
            let _ = self.answer_cancelled_loading(retry, tl!("Not done: a newer file was chosen").to_string());
        }
    }

    /// Cancels queued links for `items` after Offline All, so they cannot bring the clips online.
    pub(crate) fn cancel_relink_retries_for_items(&mut self, items: &[u64]) {
        if items.is_empty() {
            return;
        }
        let mut kept = Vec::new();
        let mut dropped = Vec::new();
        for retry in std::mem::take(&mut self.loading_retries) {
            let is_link = matches!(retry.command.as_str(), "media.relink" | "media.reconnectFullRes");
            if is_link && named_items(&retry.params).iter().any(|id| items.contains(id)) {
                dropped.push(retry);
            } else {
                kept.push(retry);
            }
        }
        self.loading_retries = kept;
        for retry in dropped {
            let _ = self.answer_cancelled_loading(retry, tl!("Not linked: the clip was made offline").to_string());
        }
    }

    /// A detach ran on `items` (`None`: every item): a proxy attach still waiting for its file is
    /// answered and dropped, so it does not attach the proxy the user detached.
    pub(crate) fn cancel_attach_retries(&mut self, items: Option<&[u64]>, cause: AttachCancel) -> Vec<String> {
        let detached = |id: u64| items.is_none_or(|items| items.contains(&id));
        let mut kept = Vec::new();
        let mut dropped = Vec::new();
        for mut retry in std::mem::take(&mut self.loading_retries) {
            if retry.command != "media.attachProxies" {
                kept.push(retry);
                continue;
            }
            let batch_items: Vec<u64> = retry.params.get("items").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_u64).collect();
            let mut ids = batch_items.clone();
            if let Some(one) = retry.params.get("item").and_then(Value::as_u64) {
                ids.push(one);
            }
            if !ids.iter().any(|id| detached(*id)) {
                kept.push(retry);
                continue;
            }
            let all_detached = batch_items.is_empty() || batch_items.iter().all(|id| detached(*id));
            if all_detached {
                dropped.push(retry);
                continue;
            }
            let pairs: Option<Vec<(u64, String)>> = if !retry.attach_pairs.is_empty() {
                Some(retry.attach_pairs.clone())
            } else {
                let Some(paths) = retry.params.get("paths").and_then(Value::as_array) else {
                    dropped.push(retry);
                    continue;
                };
                let by_name = retry.params.get("byName").and_then(Value::as_bool).unwrap_or(false);
                let partial = retry.params.get("partial").and_then(Value::as_bool).unwrap_or(false);
                if by_name {
                    let originals: Vec<(filmcraft_project::ItemId, String)> =
                        batch_items.iter().filter_map(|id| self.media_file_path(*id).map(|path| (filmcraft_project::ItemId(*id), path))).collect();
                    let paths: Vec<String> = paths.iter().filter_map(Value::as_str).map(str::to_owned).collect();
                    if originals.len() == batch_items.len() {
                        if partial {
                            Some(
                                filmcraft_engine::proxies::partial_pairs_by_name(&originals, &paths)
                                    .into_iter()
                                    .filter_map(|(item, file)| paths.get(file).map(|path| (item.0, path.clone())))
                                    .collect(),
                            )
                        } else {
                            filmcraft_engine::proxies::match_by_name(&originals, &paths)
                                .ok()
                                .map(|pairs| pairs.into_iter().map(|(item, path)| (item.0, path)).collect())
                        }
                    } else {
                        None
                    }
                } else {
                    Some(batch_items.iter().copied().zip(paths.iter().filter_map(Value::as_str).map(str::to_owned)).collect())
                }
            };
            let Some(pairs) = pairs else {
                dropped.push(retry);
                continue;
            };
            let remaining: Vec<(u64, String)> = pairs.into_iter().filter(|(id, _)| !detached(*id)).collect();
            if remaining.is_empty() {
                dropped.push(retry);
                continue;
            }
            self.carry_dropped_pairs(&mut retry, &remaining, cause.reason());
            retry.params["items"] = serde_json::json!(remaining.iter().map(|(id, _)| *id).collect::<Vec<_>>());
            retry.params["paths"] = serde_json::json!(remaining.iter().map(|(_, path)| path).collect::<Vec<_>>());
            retry.attach_pairs = remaining.clone();
            retry.attach_bindings.retain(|(id, _)| remaining.iter().any(|(kept, _)| kept == id));
            kept.push(retry);
        }
        self.loading_retries = kept;
        let mut cancelled_statuses = Vec::new();
        for r in dropped {
            if let Some(status) = self.answer_cancelled_loading(r, format!("Not attached: {}", cause.reason())) {
                cancelled_statuses.push(status);
            }
        }
        cancelled_statuses
    }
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
