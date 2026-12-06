use craft::automation::screenshot::DocumentId;
use craft::ui::runtime::motion;
use craft::ui::runtime::windows::WindowHost;

use super::FilmcraftApp;
use crate::control;

/// The reason every waiting reply gets when the app quits.
const QUITTING: &str = "the app is quitting";
/// The reason the waiting replies of the agent link's channel get when its server stops or restarts.
#[cfg(not(target_arch = "wasm32"))]
const AGENTS_STOPPED: &str = "the agent connection closed: the ArtCraft Launcher's switch or Settings › AI Integrations changed";

impl FilmcraftApp {
    // ---------------------------------------------------------------- control channel

    /// Make the UI pass run for a control request without stealing the user's keyboard focus: an
    /// occluded or minimized window runs no UI pass of its own.
    pub(crate) fn raise_for_control(&mut self, ctx: &egui::Context) {
        WindowHost::of(ctx).paint_while_hidden();
        ctx.request_repaint();
    }

    /// The document a screenshot belongs to. The framework compares only the generation, so the
    /// generation names the project (the engine's generation of it, which changes whenever another
    /// project replaces it, also on a switch away and back), the active sequence and the revision: a
    /// sequence switch or an edit between admission and capture fails the screenshot rather than
    /// return pixels of another sequence or of a later edit. Passes on the same sequence keep it.
    pub(crate) fn control_document(&self) -> DocumentId {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::hash::DefaultHasher::new();
        (self.session.document_epoch, self.session.state.active_sequence.map(|id| id.0), self.session.revision).hash(&mut hasher);
        DocumentId::new(hasher.finish(), self.session.revision)
    }

    /// The logic pass's control step: run every queued request through the method table and
    /// settle its reply, answer held access-tree requests, then collect finished screenshots.
    /// The integration runs it at the start of every pass, before the UI, so a frame egui runs
    /// again runs it again. A request reads the layout of the pass that ran last; the input it
    /// injects is handed to the next frame's first pass, since this pass already took its input.
    pub(super) fn drain_control(&mut self, ctx: &egui::Context) {
        // While the ArtCraft Launcher's switch lets agents in, the agent link's server is the control channel
        // (`LinkUpdate::requests`); when it stops or restarts, the old channel's waiting replies get an error. Under
        // `--control` the link never starts (`Agents::managed_by_launch`) and the launch's channel stays.
        #[cfg(not(target_arch = "wasm32"))]
        {
            let update = self.agents.sync(&self.session.prefs.integrations, ctx);
            if update.stopped || update.requests.is_some() {
                self.cancel_control_with(AGENTS_STOPPED);
                self.control = None;
            }
            if let Some(requests) = update.requests {
                self.control = Some(craft::automation::ControlChannel::new(requests));
            }
        }
        let Some(mut channel) = self.control.take() else { return };
        let host = WindowHost::of(ctx);
        // The access tree is what `ui.click {id}`, `ui.elements` and the screenshot regions read.
        host.keep_access_trees();
        while let Some(req) = channel.next_request() {
            if req.method.starts_with("ui.") {
                self.raise_for_control(ctx);
            }
            // A panel, dock or size change lays the window out anew: the requests after it wait for
            // a pass that drew the new layout, rather than read the access tree drawn before it.
            let changes_layout = matches!(req.method.as_str(), "ui.set" | "ui.panel.show" | "ui.panel.close" | "ui.resize");
            let reply = control::handle(self, ctx, &req);
            channel.settle(req, reply, Some(self.control_document()), craft::automation::screenshot::settle_ms(ctx.global_style().animation_time));
            if changes_layout {
                host.paint_while_hidden();
                ctx.request_repaint();
                break;
            }
        }
        channel.poll_access_trees(ctx);
        let document = Some(self.control_document());
        channel.captures.note_windows(&host, document);
        let finished = channel.captures.drain(motion::now(), document);
        channel.finish_captures(finished, &mut write_png);
        if channel.captures.any_pending() {
            // A capture needs real passes, hidden window or not: to settle and issue in, and once issued for the
            // frame whose submit reads its pixels back (`Captures::any_pending`).
            host.paint_while_hidden();
            ctx.request_repaint();
        }
        self.control = Some(channel);
    }

    /// The end of every UI pass: answer the input waiters once the pass consumed the last
    /// injected step, and count and issue screenshots. A pass egui will discard and run again in
    /// the same frame neither counts toward a screenshot's settling nor issues one: its layout is
    /// not the one presented. The input waiters are the framework's to judge there
    /// (`injected_idle_at_pass_end` keeps a step a discarded pass carried in flight).
    pub(super) fn control_after_pass(&mut self, ctx: &egui::Context) {
        let document = Some(self.control_document());
        let Some(channel) = self.control.as_mut() else { return };
        let host = WindowHost::of(ctx);
        channel.poll_input(&host);
        if ctx.will_discard() {
            return;
        }
        channel.captures.note_pass();
        let finished = channel.captures.issue(&host, motion::now(), document);
        channel.finish_captures(finished, &mut write_png);
    }

    /// The app is exiting: every waiting screenshot and input reply gets an error now, rather
    /// than a timeout once the transport gives up.
    pub(super) fn cancel_control(&mut self) {
        self.cancel_control_with(QUITTING);
    }

    /// Every waiting screenshot and input reply of the control channel gets `reason` now.
    fn cancel_control_with(&mut self, reason: &str) {
        let Some(channel) = self.control.as_mut() else { return };
        let finished = channel.captures.cancel_all(reason);
        channel.finish_captures(finished, &mut write_png);
        channel.input_cancelled(reason);
    }
}

/// Writes a `ui.screenshot {path}` PNG: the desktop writes the file the request names.
#[cfg(not(target_arch = "wasm32"))]
fn write_png(path: &str, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|e| format!("writing {path}: {e}"))
}

/// The web build has no file system: a screenshot comes back in the reply.
#[cfg(target_arch = "wasm32")]
fn write_png(_path: &str, _bytes: &[u8]) -> Result<(), String> {
    Err("the web build has no file system: leave out `path` to get the PNG in the reply".into())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::FilmcraftApp;

    /// A screenshot's document changes with the active sequence and with an edit, so the framework fails a capture
    /// admitted before either; passes that change neither keep it.
    #[test]
    fn the_screenshot_document_follows_the_sequence_and_the_revision() {
        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        let mut app = FilmcraftApp::new(session, &egui::Context::default());
        let first = app.control_document();
        assert!(first.same_document(app.control_document()), "nothing changed");
        let a = app.session.state.active_sequence.unwrap();
        app.session.execute("file.newSequence", json!({"name": "B"})).unwrap();
        assert_ne!(app.session.state.active_sequence, Some(a));
        let b = app.control_document();
        assert!(!first.same_document(b), "another sequence is another document");
        app.session.execute("markers.add", json!({})).unwrap();
        assert!(!b.same_document(app.control_document()), "an edit changes what the capture shows");
    }
}
