//! Loopback control server with FilmCraft's explicit credential policy.

use craft::automation::{
    args::ControlOptions,
    server::{self, Listening},
};
use craft::ui::runtime::windows::WindowHost;
use filmcraft_ui_egui::ControlRequest;
use std::sync::mpsc::{Receiver, channel};

/// Why the requested control server is not serving.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DisabledWhy {
    /// No valid supplied token or token file.
    Token,
    /// The port could not be bound.
    Bind { port: u16, error: String },
}

/// The input-only session cannot be reached without a control server.
#[derive(Debug)]
pub struct ControlServerRequired(pub String);
impl std::fmt::Display for ControlServerRequired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "--control-input-only requires a running control server: {}", self.0)
    }
}
impl std::error::Error for ControlServerRequired {}
impl DisabledWhy {
    /// The reason as one line, for the log and status bar.
    pub fn reason(&self) -> String {
        match self {
            Self::Token => "FILMCRAFT_CONTROL_TOKEN must contain 64 random hex characters (see docs/control-protocol.md)".into(),
            Self::Bind { port, error } => format!("could not bind 127.0.0.1:{port}: {error}"),
        }
    }
}

/// Starts `craft::automation::server::listen` with FilmCraft's token policy (no valid token, no
/// server) through `ControlOptions::given_server_token`; an error gives `DisabledWhy::Token`
/// and nothing is generated or written. There is no ready gate: the wait for a UI reply is the
/// framework's `REPLY_DEADLINE`.
pub fn start(
    options: &craft::automation::args::ControlOptions,
    ctx: &egui::Context,
) -> (Receiver<ControlRequest>, Option<craft::automation::server::Listening>, Option<DisabledWhy>) {
    let _ = (options, ctx);
    todo!("pf.A6")
}

/// Start the server only when an existing valid credential was supplied.
pub fn start(options: &ControlOptions, ctx: &egui::Context) -> (Receiver<ControlRequest>, Option<Listening>, Option<DisabledWhy>) {
    let port = options.port.unwrap_or_default();
    let result = match options.given_server_token() {
        Ok(token) => server::listen(port, token, WindowHost::of(ctx)).map_err(|error| DisabledWhy::Bind { port, error: bind_error_text(&error) }),
        Err(_) => Err(DisabledWhy::Token),
    };
    match result {
        Ok((rx, listening)) => (rx, Some(listening), None),
        Err(why) => {
            log::warn!("control server disabled: {}", why.reason());
            let (_tx, rx) = channel();
            (rx, None, Some(why))
        }
    }
}

#[cfg(test)]
mod tests;
