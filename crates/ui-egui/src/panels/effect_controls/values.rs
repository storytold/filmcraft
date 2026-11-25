//! The value cells of an Effect Controls row.

#![allow(dead_code)] // P3(effects-w10): ef.A5, no reader yet

use filmcraft_project::{ClipId, ParamDef, ParamValue, TransitionId};

use crate::FilmcraftApp;

/// What a value cell edits: a parameter of an effect (or of one of its masks), or of a transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ParamTarget {
    /// A parameter of effect `idx` on `clip`, or of its mask `mask`.
    Effect {
        /// The clip.
        clip: ClipId,
        /// The effect's index on the clip.
        idx: usize,
        /// The mask the parameter belongs to, when it is a mask's.
        mask: Option<usize>,
    },
    /// A parameter of a transition.
    Transition {
        /// The transition.
        id: TransitionId,
    },
}

/// The value cell for `pd` showing `value`.
pub(crate) fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, target: &ParamTarget, pd: &ParamDef, value: &ParamValue) {
    let _ = (app, ui, target, pd, value);
    todo!("ef.A5")
}
