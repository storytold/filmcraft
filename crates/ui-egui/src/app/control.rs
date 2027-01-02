use craft::automation::ControlRequest;
use craft::automation::control::ControlResponse;
use craft::automation::screenshot::DocumentId;
use craft::ui::runtime::motion;
use craft::ui::runtime::windows::WindowHost;
use serde_json::{Value, json};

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
                self.cancel_control_with(Some(ctx), AGENTS_STOPPED);
                self.control = None;
            }
            if let Some(requests) = update.requests {
                self.control = Some(craft::automation::ControlChannel::new(requests));
            }
        }
        // A running `ui.drag` advances one step at a time, obeying the pointer hold's
        // commands; later requests wait for it, as they did behind its queued steps.
        if let Some(mut drag) = self.control_drag.take() {
            if drag.advance(ctx) {
                self.control_drag = Some(drag);
            } else if drag.withdrawn {
                self.control_drag_withdrawn = true;
            }
            self.raise_for_control(ctx);
        }
        let Some(mut channel) = self.control.take() else { return };
        let host = WindowHost::of(ctx);
        // The access tree is what `ui.click {id}`, `ui.elements` and the screenshot regions read.
        host.keep_access_trees();
        self.answer_resizes(ctx);
        // A withdrawn drag settles first (`control_after_pass` answers its held reply
        // input-cancelled, which drains every input waiter): admitting the next
        // request here would cancel that request's waiter along with the drag's,
        // and a successor drag would keep the cancellation from being delivered.
        while self.control_drag.is_none()
            && !self.control_drag_withdrawn
            && self.resizes.is_empty()
            // Let the modal window finish an input request before choosing the next request's target.
            && self.ui.settings.as_ref().is_none_or(|d| d.viewport == egui::ViewportId::ROOT || (!d.closing && host.injected_idle()))
            && let Some(req) = channel.next_request()
        {
            if req.method.starts_with("ui.") {
                self.raise_for_control(ctx);
            }
            if req.method == "ui.resize" {
                self.start_resize(ctx, req);
                // the requests after it wait for a pass at the new size (`answer_resizes`)
                host.paint_while_hidden();
                ctx.request_repaint();
                break;
            }
            // A panel or dock change lays the window out anew: the requests after it wait for
            // a pass that drew the new layout, rather than read the access tree drawn before it.
            let changes_layout = matches!(req.method.as_str(), "ui.set" | "ui.panel.show" | "ui.panel.close");
            let had_settings = self.ui.settings.is_some();
            let reply = control::handle(self, ctx, &req);
            channel.settle(req, reply, Some(self.control_document()), craft::automation::screenshot::settle_ms(ctx.global_style().animation_time));
            if changes_layout || (!had_settings && self.ui.settings.is_some()) {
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
        // A running drag's reply waits for its last step, not for the step in flight.
        if self.control_drag.is_none() {
            if self.control_drag_withdrawn {
                self.control_drag_withdrawn = false;
                channel.input_cancelled(craft::automation::synthetic::TARGET_CHANGED);
            } else {
                channel.poll_input(&host);
            }
        }
        if ctx.will_discard() {
            return;
        }
        let size = ctx.content_rect().size();
        for wait in &mut self.resizes {
            wait.drawn |= (size - wait.size).abs().max_elem() < RESIZE_SLACK;
        }
        channel.captures.note_pass();
        let finished = channel.captures.issue(&host, motion::now(), document);
        channel.finish_captures(finished, &mut write_png);
    }

    /// The app is exiting: every waiting screenshot and input reply gets an error now, rather
    /// than a timeout once the transport gives up.
    pub(super) fn cancel_control(&mut self) {
        self.cancel_control_with(None, QUITTING);
    }

    /// Every waiting screenshot and input reply of the control channel gets `reason` now.
    /// With a context (the agent link stopped or was replaced, and the window lives on),
    /// a running drag first queues its release and modifier cleanup and finishes that
    /// before the replacement channel's requests run; on exit there is no next pass.
    fn cancel_control_with(&mut self, ctx: Option<&egui::Context>, reason: &str) {
        self.control_drag_withdrawn = false;
        if let Some(mut drag) = self.control_drag.take()
            && let Some(ctx) = ctx
            && drag.cancel(ctx)
        {
            self.control_drag = Some(drag);
        }
        for wait in self.resizes.drain(..) {
            let _ = wait.reply.send(json!({"ok": false, "error": reason}));
        }
        let Some(channel) = self.control.as_mut() else { return };
        let finished = channel.captures.cancel_all(reason);
        channel.finish_captures(finished, &mut write_png);
        channel.input_cancelled(reason);
    }

    /// `ui.resize {width, height}`: asks the window for that inner size (points). The reply waits for
    /// the window to present a frame at that size, so the next request reads the new layout:
    /// `ui.click {id}`, `ui.elements` and screenshot regions read the access tree of the frame last
    /// presented, and a click sent right after the resize would otherwise aim at where the target was
    /// in the old window, which may lie outside the new one.
    fn start_resize(&mut self, ctx: &egui::Context, req: ControlRequest) {
        let dim = |key: &str, default: f32| req.params.get(key).and_then(Value::as_f64).map_or(default, |v| v as f32);
        let size = egui::vec2(dim("width", 1600.0), dim("height", 1000.0));
        if !(size.x.is_finite() && size.y.is_finite() && size.x >= 1.0 && size.y >= 1.0) {
            let _ = req.reply.send(json!({"ok": false, "error": "ui.resize: `width` and `height` must be positive"}));
            return;
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
        ctx.request_repaint();
        self.resizes.push(ResizeWait { size, reply: req.reply, deadline: motion::now() + RESIZE_WAIT, drawn: false });
    }

    /// Answers the `ui.resize` requests whose size a presented frame has (the pass before this one, which
    /// [`Self::control_after_pass`] judged), and with an error those the window has not reached within
    /// [`RESIZE_WAIT`] (a window manager may refuse or clamp a size, and the web build cannot resize).
    fn answer_resizes(&mut self, ctx: &egui::Context) {
        if self.resizes.is_empty() {
            return;
        }
        let now = motion::now();
        let have = ctx.content_rect().size();
        self.resizes.retain(|wait| {
            let answer = if wait.drawn {
                json!({"ok": true, "result": {"width": wait.size.x, "height": wait.size.y}})
            } else if now >= wait.deadline {
                let error = format!("ui.resize: the window is {}×{} points, not the {}×{} asked for", have.x.round(), have.y.round(), wait.size.x, wait.size.y);
                json!({"ok": false, "error": error})
            } else {
                return true;
            };
            let _ = wait.reply.send(answer);
            false
        });
        if !self.resizes.is_empty() {
            // A window already at the size gets no resize event: the passes that judge and answer must still run.
            WindowHost::of(ctx).paint_while_hidden();
            ctx.request_repaint();
        }
    }
}

/// How far, in points, a window's size may lie from a `ui.resize` request's and still count as it:
/// a fractional display scale rounds the inner size to whole pixels.
const RESIZE_SLACK: f32 = 1.0;
/// How long a `ui.resize` waits for the window to reach its size.
const RESIZE_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// A `ui.resize` request waiting for a presented frame at its size.
pub(crate) struct ResizeWait {
    /// The inner size asked for, in points.
    size: egui::Vec2,
    reply: std::sync::mpsc::Sender<ControlResponse>,
    deadline: motion::Instant,
    /// A pass that egui presented ran at `size`; the next pass answers.
    drawn: bool,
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
