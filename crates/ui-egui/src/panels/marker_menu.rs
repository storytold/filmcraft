//! The one builder for the Timeline's and the monitors' marker menus (tl.A13).

use super::marker_properties::Owner;
use crate::FilmcraftApp;

/// The nodes of a marker's menu (the Label submenu, Edit Marker…, Delete Marker) for `owner`, keyed under `prefix`.
#[allow(dead_code)] // P3(timeline-w15): tl.A13
pub fn owned_nodes(app: &FilmcraftApp, marker: &filmcraft_project::Marker, owner: Owner, prefix: &str) -> Vec<craft::menu::Node> {
    let _ = (app, marker, owner, prefix);
    todo!("tl.A13")
}
