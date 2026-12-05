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
    ("everything/editing/01-workspace.toml", include_str!("lessons/everything/editing/01-workspace.toml")),
    ("everything/editing/02-tools.toml", include_str!("lessons/everything/editing/02-tools.toml")),
    ("everything/editing/03-program.toml", include_str!("lessons/everything/editing/03-program.toml")),
    ("everything/editing/04-source.toml", include_str!("lessons/everything/editing/04-source.toml")),
    ("everything/editing/05-timeline.toml", include_str!("lessons/everything/editing/05-timeline.toml")),
    ("everything/editing/06-clip.toml", include_str!("lessons/everything/editing/06-clip.toml")),
    ("everything/editing/07-edit.toml", include_str!("lessons/everything/editing/07-edit.toml")),
    ("everything/editing/08-markers.toml", include_str!("lessons/everything/editing/08-markers.toml")),
    ("everything/editing/09-project.toml", include_str!("lessons/everything/editing/09-project.toml")),
    ("everything/editing/10-file.toml", include_str!("lessons/everything/editing/10-file.toml")),
    ("everything/editing/11-panels.toml", include_str!("lessons/everything/editing/11-panels.toml")),
    ("everything/editing/12-preferences-help.toml", include_str!("lessons/everything/editing/12-preferences-help.toml")),
    ("everything/assembly/01-workspace.toml", include_str!("lessons/everything/assembly/01-workspace.toml")),
    ("everything/assembly/02-utility-panels.toml", include_str!("lessons/everything/assembly/02-utility-panels.toml")),
    ("everything/color/01-grading.toml", include_str!("lessons/everything/color/01-grading.toml")),
    ("everything/color/02-scopes.toml", include_str!("lessons/everything/color/02-scopes.toml")),
    ("everything/effects/01-workspace.toml", include_str!("lessons/everything/effects/01-workspace.toml")),
    ("everything/audio/01-mixer.toml", include_str!("lessons/everything/audio/01-mixer.toml")),
    ("everything/audio/02-essential-sound.toml", include_str!("lessons/everything/audio/02-essential-sound.toml")),
    ("everything/audio/03-voiceover.toml", include_str!("lessons/everything/audio/03-voiceover.toml")),
    ("everything/audio/04-pitch.toml", include_str!("lessons/everything/audio/04-pitch.toml")),
    ("everything/captions_graphics/01-captions.toml", include_str!("lessons/everything/captions_graphics/01-captions.toml")),
    ("everything/captions_graphics/02-transcript.toml", include_str!("lessons/everything/captions_graphics/02-transcript.toml")),
    ("everything/captions_graphics/03-graphics.toml", include_str!("lessons/everything/captions_graphics/03-graphics.toml")),
    ("everything/captions_graphics/04-templates.toml", include_str!("lessons/everything/captions_graphics/04-templates.toml")),
    ("everything/captions_graphics/05-text-styles.toml", include_str!("lessons/everything/captions_graphics/05-text-styles.toml")),
    ("everything/lined_script/01-workspace.toml", include_str!("lessons/everything/lined_script/01-workspace.toml")),
    ("everything/vertical/01-workspace.toml", include_str!("lessons/everything/vertical/01-workspace.toml")),
    ("everything/review/01-workspace.toml", include_str!("lessons/everything/review/01-workspace.toml")),
    ("everything/hidden_gems/01-multicam.toml", include_str!("lessons/everything/hidden_gems/01-multicam.toml")),
    ("everything/hidden_gems/02-learning.toml", include_str!("lessons/everything/hidden_gems/02-learning.toml")),
];

/// Inventory ids the Everything session leaves out, each with a reason.
pub const EVERYTHING_EXCLUDED: &str = include_str!("lessons/everything/EXCLUDED.toml");

#[cfg(test)]
mod coverage_tests;
#[cfg(test)]
mod lesson_run_tests;
#[cfg(test)]
mod lesson_tests;
#[cfg(test)]
mod panel_tests;
#[cfg(test)]
mod tour_tests;
