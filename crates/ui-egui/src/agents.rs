//! Agents in the open window. While agents may use FilmCraft, the app serves its control channel on loopback for them, with a token kept in its
//! data folder, and publishes where in `agent-connection.json` beside it; `filmcraft-cli mcp` reads
//! that file on every tool call. Who lets agents in: without the suite's `AI-MCP` flag FilmCraft's
//! own Settings ▸ AI Integrations (`connectAgents`, off by default); with the flag only the ArtCraft
//! Launcher's switch (Settings › AI agents). When that turns off, the server stops and the file goes, without a
//! restart. The link, the switch and the Agents page are the framework's
//! (`craft::automation::agents`, `craft::automation::ui::agents`): while the link runs, its server's requests are
//! the app's control channel, run through FilmCraft's own control methods ([`crate::control::handle`]).
//!
//! `filmcraft --control` manages its own server for the whole run instead; the Agents page then says
//! the launch options manage the connection.

use craft::automation::agents::{AgentLink, AgentLinkStatus, AgentSwitch, LinkUpdate};
use craft::ui::runtime::windows::WindowHost;

use filmcraft_engine::autosave::Integrations;

/// The agent link and the switch it follows.
#[derive(Default)]
pub struct Agents {
    link: Option<AgentLink>,
    switch: Option<AgentSwitch>,
    /// `--control` runs a server of its own: the page names the launch options.
    launch_flags: Option<u16>,
}

impl Agents {
    /// The link the app runs while `switch` lets agents in.
    pub fn new(link: AgentLink, switch: AgentSwitch) -> Self {
        Agents { link: Some(link), switch: Some(switch), launch_flags: None }
    }

    /// `filmcraft --control <port>` serves the control channel for the whole run: no agent link.
    pub fn managed_by_launch(port: u16, switch: AgentSwitch) -> Self {
        Agents { link: None, switch: Some(switch), launch_flags: Some(port) }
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

    /// Whether this window can take agents at all: it runs the agent link, or `--control` serves
    /// one. A Nightly launch has neither, so turning agents on would connect nothing.
    pub fn can_take_agents(&self) -> bool {
        self.link.is_some() || self.launch_flags.is_some()
    }

    /// The suite's `AI-MCP` flag: the Agents page points to the launcher's switch.
    pub fn mcp_flag(&self) -> bool {
        self.switch.as_ref().is_some_and(AgentSwitch::mcp_flag)
    }

    /// Whether agents may use FilmCraft now, with `settings` as Settings ▸ AI Integrations: with the
    /// `AI-MCP` flag the launcher's switch, without it FilmCraft's own consent (`connectAgents`).
    pub fn allowed(&self, settings: &Integrations) -> bool {
        let own = settings.connect_agents;
        self.switch.as_ref().map_or(own, |switch| switch.allows(own))
    }

    /// Once per frame: brings the link in line with who lets agents in and Settings ▸ AI Integrations
    /// (start, move, stop, or nothing while neither changed). A server that started hands over its
    /// requests (`LinkUpdate::requests`), which the app drains as its control channel; one that stopped
    /// says so (`LinkUpdate::stopped`), and the app drops that channel.
    pub(crate) fn sync(&mut self, settings: &Integrations, ctx: &egui::Context) -> LinkUpdate {
        let allowed = self.allowed(settings);
        let Some(link) = self.link.as_mut() else { return LinkUpdate::default() };
        link.sync(allowed.then_some(&settings.agents), &WindowHost::of(ctx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft::automation::agents::{TOKEN_FILE, read_connection};
    use craft::automation::client::ControlClient;
    use serde_json::json;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    /// A link whose file work is done when `sync` returns.
    fn link(dir: &std::path::Path) -> AgentLink {
        AgentLink::new(Some(dir.to_path_buf()), "FilmCraft test").jobs(Arc::new(craft::host::InlineJobs))
    }

    /// The link follows the launcher's switch without a restart: on, it listens and publishes the
    /// connection, and a client's request reaches the app as one of its own control requests, its
    /// reply going back to that client; off, it stops and the connection file goes.
    #[test]
    fn the_link_follows_the_switch_and_hands_requests_to_the_app() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let settings = Integrations::default();
        let mut agents = Agents::new(link(dir.path()), AgentSwitch::fixed(true, true));
        let requests = agents.sync(&settings, &ctx).requests.expect("the started server hands over its requests");
        let port = agents.status().port.expect("listening while the switch allows");
        assert!(read_connection(dir.path()).unwrap().is_some_and(|c| c.port == port));

        let token = std::fs::read_to_string(dir.path().join(TOKEN_FILE)).unwrap().trim().to_string();
        let client = std::thread::spawn(move || {
            ControlClient::connect(([127, 0, 0, 1], port).into(), &token).map_err(|e| format!("{e:?}"))?.call("ui.inspect", json!({}))
        });
        let deadline = Instant::now() + Duration::from_secs(20);
        let req = loop {
            let update = agents.sync(&settings, &ctx);
            assert!(!update.stopped && update.requests.is_none(), "the link keeps its server while nothing changes");
            if let Ok(req) = requests.try_recv() {
                break req;
            }
            assert!(Instant::now() < deadline, "the request never reached the app");
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(req.dispatch.start(), "the client still waits for it");
        assert_eq!(req.method, "ui.inspect");
        req.reply.send(json!({"ok": true, "result": {"answered": true}})).unwrap();
        assert_eq!(client.join().unwrap(), Ok(json!({"answered": true})));

        agents.switch = Some(AgentSwitch::fixed(true, false));
        assert!(agents.sync(&settings, &ctx).stopped, "the app hears that its channel closed");
        assert_eq!(agents.status().port, None, "stopped when the switch turned off");
        assert!(read_connection(dir.path()).unwrap().is_none(), "and its connection file is gone");
    }

    /// Without the suite's `AI-MCP` flag the launcher's switch means nothing: FilmCraft's own
    /// Settings ▸ AI Integrations (`connectAgents`) lets agents in and keeps them out again, without
    /// a restart; nothing listens by default.
    #[test]
    fn without_the_flag_the_apps_own_setting_lets_agents_in() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut agents = Agents::new(link(dir.path()), AgentSwitch::fixed(false, true));
        let mut settings = Integrations::default();
        agents.sync(&settings, &ctx);
        assert_eq!(agents.status().port, None, "nothing listens by default, whatever the launcher says");
        assert!(read_connection(dir.path()).unwrap().is_none());

        settings.connect_agents = true;
        agents.sync(&settings, &ctx);
        let port = agents.status().port.expect("listening once agents are on in FilmCraft");
        assert!(read_connection(dir.path()).unwrap().is_some_and(|c| c.port == port), "and plain `mcp` can find the window");

        settings.connect_agents = false;
        agents.sync(&settings, &ctx);
        assert_eq!(agents.status().port, None, "off again stops it");
        assert!(read_connection(dir.path()).unwrap().is_none());
    }
}
