//! Shared transcript helpers for the Text panel (the tab itself is [`crate::panels::transcript`]).

use crate::FilmcraftApp;

/// Whether speech generation is available, including a held availability value.
pub(crate) fn filmcraft_speech_available(app: &FilmcraftApp) -> bool {
    app.holds.speech_available.unwrap_or_else(|| app.session.transcriber.is_some() || filmcraft_engine::transcript::speech_available())
}
