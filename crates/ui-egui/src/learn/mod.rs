//! In-app lessons (the tour engine's content). Lessons are TOML files bundled into the binary with
//! `include_str!`, so they load the same way on the desktop and on the web.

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
pub const LESSONS: &[(&str, &str)] = &[("basic/welcome.toml", include_str!("lessons/basic/welcome.toml"))];

#[cfg(test)]
mod lesson_tests;
#[cfg(test)]
mod panel_tests;
#[cfg(test)]
mod tour_tests;
