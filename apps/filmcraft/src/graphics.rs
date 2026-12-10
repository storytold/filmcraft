//! User-facing descriptions of graphics startup failures.

use craft::gpu::startup::{LADDER, Mode};
use std::path::Path;

/// The English name of a graphics mode, translated by the notice.
pub fn label(mode: Mode) -> String {
    match mode {
        Mode::Default => "default graphics",
        Mode::Dx12 => "DirectX 12 only",
        Mode::LowPower => "integrated GPU",
        Mode::Software => "software rendering",
    }
    .to_string()
}

/// Describes the failed modes and how to select another one.
pub fn failure_message(error: &str, failed: &[(Mode, String)], log: Option<&Path>) -> String {
    failure_message_for(error, failed, log, LADDER)
}

fn failure_message_for(error: &str, failed: &[(Mode, String)], log: Option<&Path>, ladder: &[Mode]) -> String {
    let shorten = |text: &str| -> String {
        let text = text.trim();
        match text.char_indices().nth(400) {
            Some((end, _)) => format!("{}…", text.get(..end).unwrap_or(text)),
            None => text.to_string(),
        }
    };
    let mut msg = format!("FilmCraft could not start its window: {}\n", shorten(error));
    if !failed.is_empty() {
        msg.push_str("\nGraphics modes tried:\n");
        for (mode, err) in failed {
            msg.push_str(&format!("• {} (--graphics {}): {}\n", label(*mode), mode.name(), shorten(err)));
        }
    }
    msg.push_str("\nUpdating the graphics driver usually fixes this.");
    if ladder.len() > 1 {
        let names: Vec<String> = ladder.iter().map(|m| format!("--graphics {}", m.name())).collect();
        msg.push_str(&format!(" To choose a graphics mode yourself, start FilmCraft with {}.", names.join(", ")));
    }
    msg.push_str(&format!("\n\nFilmCraft {} ({} {})", env!("CARGO_PKG_VERSION"), std::env::consts::OS, std::env::consts::ARCH));
    if let Some(log) = log {
        msg.push_str(&format!("\nDetails are in {}", log.display()));
    }
    msg
}

#[cfg(test)]
mod tests;
