//! The Transcript tab of the Text panel (panels-w8 fills it).

/// Whether speech generation is available: the capture's hold first, and the live check
/// otherwise. `menus::command_states` answers `transcript.generate` through it.
#[allow(unused_imports)] // P3(panels-w8): pn.A2
pub(crate) use super::filmcraft_speech_available;
