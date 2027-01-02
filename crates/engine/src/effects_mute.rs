//! Mute All Effects: the Program and Reference monitors, the scopes and `render_frame` leave out
//! every standard video effect, so heavy grades don't slow editing down (#6184). It is a switch of
//! the session: the clips, exports, render files and `file.exportFrame` keep their effects.

use std::sync::{Arc, Mutex, PoisonError};

use filmcraft_project::{EffectInstance, ItemKind, Project, Sequence, graphic};
use serde_json::json;

use crate::Session;
use crate::commands::{CommandSpec, NamedKeys, always, bool_p};

/// Set in [`Session::monitor_revision`] while effects are muted (JSON numbers are exact to 2^53).
const MUTED: u64 = 1 << 52;

/// The [`Session::render_revision`] a [`Session::monitor_revision`] was made from.
pub fn render_revision_of(monitor_revision: u64) -> u64 {
    monitor_revision & !MUTED
}

/// The switch, and the last project shown with its copy without effects.
#[derive(Default)]
pub struct EffectsMute {
    on: bool,
    shown: Mutex<Option<(Arc<Project>, Arc<Project>)>>,
}

impl Session {
    pub fn effects_muted(&self) -> bool {
        self.effects_mute.on
    }

    /// The project as the monitors show it: without its standard video effects while they are muted.
    pub fn monitor_project(&self) -> Arc<Project> {
        if !self.effects_muted() {
            return self.project.clone();
        }
        let mut shown = self.effects_mute.shown.lock().unwrap_or_else(PoisonError::into_inner);
        match &*shown {
            Some((project, muted)) if Arc::ptr_eq(project, &self.project) => muted.clone(),
            _ => {
                let muted = Arc::new(without_effects(&self.project));
                *shown = Some((self.project.clone(), muted.clone()));
                muted
            }
        }
    }

    /// `project` as the monitors show it, for a picture of an altered copy of the project.
    pub fn as_monitored(&self, project: Project) -> Project {
        if self.effects_muted() { without_effects(&project) } else { project }
    }

    /// [`Session::render_revision`] of [`Session::monitor_project`]. Muted frames have their own
    /// revisions, so they are never shown where effects belong (the export preview).
    pub fn monitor_revision(&self) -> u64 {
        self.render_revision() | if self.effects_muted() { MUTED } else { 0 }
    }

    fn mute_effects(&mut self, on: bool) {
        self.effects_mute = EffectsMute { on, ..Default::default() };
    }
}

/// `project` with the standard effects taken off the video clips of every sequence. Motion,
/// Opacity and the layers of titles stay: they place the picture.
fn without_effects(project: &Project) -> Project {
    let mut project = project.clone();
    for item in project.items.values_mut() {
        // A sequence with nothing to leave out stays shared with `project`.
        if let ItemKind::Sequence(sequence) = &mut item.kind
            && has_standard_effects(sequence)
        {
            for clip in Arc::make_mut(sequence).video_tracks.iter_mut().flat_map(|track| &mut track.items) {
                clip.effects.retain(|effect| !is_standard(effect));
            }
        }
    }
    project
}

fn has_standard_effects(sequence: &Sequence) -> bool {
    sequence.video_tracks.iter().flat_map(|track| &track.items).any(|clip| clip.effects.iter().any(is_standard))
}

fn is_standard(effect: &EffectInstance) -> bool {
    effect.def().is_some_and(|def| !def.intrinsic) && !graphic::is_layer(effect)
}

pub fn commands() -> Vec<CommandSpec> {
    vec![CommandSpec {
        id: "effects.muteAll",
        label: "Mute All Effects",
        menu: &["View"],
        shortcut: None,
        params: r#"{"on":bool?}"#,
        enabled: always,
        run: |s, p| {
            let on = bool_p(p, "on").unwrap_or(!s.effects_muted());
            s.mute_effects(on);
            Ok(json!({"muted": on}))
        },
        journal: false,
        named: NamedKeys::NONE,
    }]
}
