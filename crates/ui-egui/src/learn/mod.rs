//! In-app lessons (the tour engine's content). Lessons are TOML files bundled into the binary with
//! `include_str!`, so they load the same way on the desktop and on the web.

pub mod coverage;
pub mod lesson;
mod overlay;
pub mod panel;
pub mod progress;
pub mod tour;

pub use lesson::{Done, Lesson, Reveal, Session, Step, load_all};
pub use panel::LearnState;
pub use progress::Progress;
pub use tour::{Tour, TourEvent};

/// Every bundled lesson: (file name, TOML source).
pub const LESSONS: &[(&str, &str)] = &[
    ("basic/welcome.toml", include_str!("lessons/basic/welcome.toml")),
    ("basic/02-import.toml", include_str!("lessons/basic/02-import.toml")),
    ("basic/03-timeline.toml", include_str!("lessons/basic/03-timeline.toml")),
    ("basic/04-cutting.toml", include_str!("lessons/basic/04-cutting.toml")),
    ("basic/05-music.toml", include_str!("lessons/basic/05-music.toml")),
    ("basic/06-sfx.toml", include_str!("lessons/basic/06-sfx.toml")),
    ("basic/07-overlay.toml", include_str!("lessons/basic/07-overlay.toml")),
    ("basic/08-captions.toml", include_str!("lessons/basic/08-captions.toml")),
    ("basic/08b-text-styles.toml", include_str!("lessons/basic/08b-text-styles.toml")),
    ("basic/09-speed.toml", include_str!("lessons/basic/09-speed.toml")),
    ("basic/10-pitch.toml", include_str!("lessons/basic/10-pitch.toml")),
    ("basic/11-shortcuts.toml", include_str!("lessons/basic/11-shortcuts.toml")),
    ("basic/12-export.toml", include_str!("lessons/basic/12-export.toml")),
    ("basic/13-keyframes.toml", include_str!("lessons/basic/13-keyframes.toml")),
];

/// Inventory ids the Everything session leaves out, each with a reason.
pub const EVERYTHING_EXCLUDED: &str = include_str!("lessons/everything/EXCLUDED.toml");

#[cfg(test)]
mod basic_run_tests;
#[cfg(test)]
mod coverage_tests;
#[cfg(test)]
mod lesson_tests;
#[cfg(test)]
mod panel_tests;
#[cfg(test)]
mod tour_tests;
