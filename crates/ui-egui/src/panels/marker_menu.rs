//! The one builder for the Timeline's and the monitors' marker menus.

use craft::keymap::CommandRef;
use craft::menu::{Item, Node};
use filmcraft_project::Label;
use serde_json::json;

use super::marker_properties::Owner;
use super::{custom_colors, labels};
use crate::FilmcraftApp;

/// The nodes of a marker's menu (the Label submenu, Edit Marker…, Delete Marker) for `owner`, keyed under `prefix`.
pub fn owned_nodes(app: &FilmcraftApp, marker: &filmcraft_project::Marker, owner: Owner, prefix: &str) -> Vec<Node> {
    let params = || {
        let mut p = owner.params();
        p["marker"] = json!(marker.id.0);
        p
    };
    let color_params = |color: &str| {
        let mut p = params();
        p["color"] = json!(color);
        p
    };
    let light = labels::light_marks(app);
    let mut children: Vec<Node> = Label::MARKERS
        .into_iter()
        .map(|color| {
            Node::from(
                Item::new(CommandRef::with_params("markers.edit", color_params(color.name())), labels::marker_name(color))
                    .radio(marker.custom_color.is_none() && color == marker.color.as_marker())
                    .swatch(labels::marker_rgba(color, None, light))
                    .key(format!("{prefix}.color.{}", color.name())),
            )
        })
        .collect();
    children.push(Node::Separator);
    for color in custom_colors::available(app) {
        let hex = color.hex();
        children.push(Node::from(
            Item::new(CommandRef::with_params("markers.edit", color_params(&hex)), custom_colors::name(app, color))
                .radio(marker.custom_color == Some(color))
                .swatch(labels::marker_rgba(marker.color, Some(color), light))
                .key(format!("{prefix}.custom.{hex}")),
        ));
    }
    let mut custom = params();
    custom["customColor"] = json!(true);
    children.push(Node::from(
        Item::new(CommandRef::with_params("markers.properties", custom), tl!("Custom Color…").to_string()).key(format!("{prefix}.customColor")),
    ));
    vec![
        Node::submenu(tl!("Label").to_string(), children).keyed(format!("{prefix}.label")),
        Node::from(Item::new(CommandRef::with_params("markers.properties", params()), tl!("Edit Marker…").to_string()).key(format!("{prefix}.properties"))),
        Node::from(Item::new(CommandRef::with_params("markers.delete", params()), tl!("Delete Marker").to_string()).key(format!("{prefix}.delete"))),
    ]
}
