//! Agents in the open window. While the ArtCraft Launcher's switch (Settings › AI agents) lets agents
//! use FilmCraft, the app serves its control channel on loopback for them, with a token kept in its
//! data folder, and publishes where in `agent-connection.json` beside it; `filmcraft-cli mcp` reads
//! that file on every tool call. When the switch turns off, the server stops and the file goes,
//! without a restart. The link, the switch and the Agents page are the framework's
//! (`craft_automation::agents`, `craft_automation::ui::agents`); FilmCraft runs the requests through
//! its own control methods ([`crate::control::handle`]).
//!
//! `filmcraft --control` manages its own server for the whole run instead; the Agents page then says
//! the launch options manage the connection.

use std::sync::mpsc::Receiver;

use craft_automation::agents::{AgentLink, AgentLinkStatus, AgentSettings, AgentSwitch};
use craft_ui::runtime::windows::WindowHost;

use crate::ControlRequest;

/// The agent link, the switch it follows and the requests of the server it runs.
#[derive(Default)]
pub struct Agents {
    link: Option<AgentLink>,
    switch: Option<AgentSwitch>,
    requests: Option<Receiver<craft_automation::ControlRequest>>,
    /// `--control` runs a server of its own: the page names the launch options.
    launch_flags: Option<u16>,
}

impl Agents {
    /// The link the app runs while `switch` lets agents in.
    pub fn new(link: AgentLink, switch: AgentSwitch) -> Self {
        Agents { link: Some(link), switch: Some(switch), requests: None, launch_flags: None }
    }

    /// `filmcraft --control <port>` serves the control channel for the whole run: no agent link.
    pub fn managed_by_launch(port: u16, switch: AgentSwitch) -> Self {
        Agents { link: None, switch: Some(switch), requests: None, launch_flags: Some(port) }
    }

    /// Where the link stands, for the Agents page and `ui.inspect`.
    pub fn status(&self) -> AgentLinkStatus {
        let mut status = self.link.as_ref().map(|link| link.status().clone()).unwrap_or_default();
        if let Some(port) = self.launch_flags {
            status.launch_flags = true;
            status.port = Some(port);
        }
        status
    }

    /// The suite's `AI-MCP` flag: the Agents page points to the launcher's switch.
    pub fn mcp_flag(&self) -> bool {
        self.switch.as_ref().is_some_and(AgentSwitch::mcp_flag)
    }

    /// Whether the launcher's switch lets agents use FilmCraft now.
    pub fn allowed(&self) -> bool {
        // FilmCraft had no consent of its own before the switch.
        self.switch.as_ref().is_some_and(|switch| switch.allows(false))
    }

    /// Once per frame: brings the link in line with the switch and Settings ▸ AI Integrations (start,
    /// move, stop, or nothing while neither changed), then hands over the requests its server
    /// received, as the app's own control requests. A request whose client already gave up is dropped.
    pub(crate) fn sync(&mut self, settings: &AgentSettings, ctx: &egui::Context) -> Vec<ControlRequest> {
        let allowed = self.allowed();
        let Some(link) = self.link.as_mut() else { return Vec::new() };
        let update = link.sync(allowed.then_some(settings), &WindowHost::of(ctx));
        if update.stopped {
            self.requests = None;
        }
        if let Some(requests) = update.requests {
            self.requests = Some(requests);
        }
        let Some(requests) = &self.requests else { return Vec::new() };
        requests.try_iter().filter(|req| req.dispatch.start()).map(|req| ControlRequest { method: req.method, params: req.params, reply: req.reply }).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft_automation::agents::{TOKEN_FILE, read_connection};
    use craft_automation::client::ControlClient;
    use serde_json::json;
    use std::time::{Duration, Instant};

    /// The link follows the launcher's switch without a restart: on, it listens and publishes the
    /// connection, and a client's request reaches the app as one of its own control requests, its
    /// reply going back to that client; off, it stops and the connection file goes.
    #[test]
    fn the_link_follows_the_switch_and_hands_requests_to_the_app() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let settings = AgentSettings::default();
        let mut agents = Agents::new(AgentLink::new(Some(dir.path().to_path_buf()), "FilmCraft test"), AgentSwitch::fixed(true, true));
        assert!(agents.sync(&settings, &ctx).is_empty());
        let port = agents.status().port.expect("listening while the switch allows");
        assert!(read_connection(dir.path()).unwrap().is_some_and(|c| c.port == port));

        let token = std::fs::read_to_string(dir.path().join(TOKEN_FILE)).unwrap().trim().to_string();
        let client = std::thread::spawn(move || {
            ControlClient::connect(([127, 0, 0, 1], port).into(), &token).map_err(|e| format!("{e:?}"))?.call("ui.inspect", json!({}))
        });
        let deadline = Instant::now() + Duration::from_secs(20);
        let req = loop {
            if let Some(req) = agents.sync(&settings, &ctx).pop() {
                break req;
            }
            assert!(Instant::now() < deadline, "the request never reached the app");
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(req.method, "ui.inspect");
        req.reply.send(json!({"ok": true, "result": {"answered": true}})).unwrap();
        assert_eq!(client.join().unwrap(), Ok(json!({"answered": true})));

        agents.switch = Some(AgentSwitch::fixed(true, false));
        agents.sync(&settings, &ctx);
        assert_eq!(agents.status().port, None, "stopped when the switch turned off");
        assert!(read_connection(dir.path()).unwrap().is_none(), "and its connection file is gone");
    }

    /// Without the suite's `AI-MCP` flag FilmCraft takes no agents this way: it had no consent of
    /// its own before the launcher's switch.
    #[test]
    fn without_the_flag_nothing_listens() {
        let dir = tempfile::tempdir().unwrap();
        let mut agents = Agents::new(AgentLink::new(Some(dir.path().to_path_buf()), "FilmCraft test"), AgentSwitch::fixed(false, true));
        agents.sync(&AgentSettings::default(), &egui::Context::default());
        assert_eq!(agents.status().port, None);
        assert!(read_connection(dir.path()).unwrap().is_none());
    }
}
