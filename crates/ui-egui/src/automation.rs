//! Automation registry: every interactive element registers a stable id and its screen rect each
//! frame, so agents can click/drag by id (`ui.click {id:"timeline.track.V1.lock"}`) and
//! `ui.inspect` can report the full on-screen widget tree.

use std::collections::HashMap;

use egui::Rect;
use serde::Serialize;

#[derive(Clone, Debug, Serialize)]
pub struct Element {
    pub id: String,
    pub label: String,
    pub rect: [f32; 4],
    /// Present only when this entry represents a real egui widget, rather than a click alias.
    #[serde(rename = "widgetId", skip_serializing_if = "Option::is_none")]
    pub widget_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focusable: Option<bool>,
    /// The floating window (`n` in `panel.float.<n>`) when the element is drawn in that window's
    /// own OS window; `rect` is then in that window's coordinates, not the main window's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window: Option<usize>,
    #[serde(skip)]
    pub(crate) response_id: Option<egui::Id>,
}

#[derive(Default)]
pub struct Registry {
    pub elements: Vec<Element>,
    /// Last frame's elements (for lookups from control handlers between frames).
    pub previous: Vec<Element>,
    /// The viewport `add` registers into: a native floating window's while its panel draws.
    pub(crate) viewport: egui::ViewportId,
    /// The floating window index drawn in each native viewport.
    pub(crate) windows: HashMap<egui::ViewportId, usize>,
}

impl Registry {
    pub fn add(&mut self, id: &str, rect: Rect, label: &str) {
        self.add_in(self.viewport, id, rect, label);
    }
    /// Register an element drawn in `viewport`.
    pub(crate) fn add_in(&mut self, viewport: egui::ViewportId, id: &str, rect: Rect, label: &str) {
        let window = if viewport == egui::ViewportId::ROOT { None } else { self.windows.get(&viewport).copied() };
        self.elements.push(Element {
            id: id.to_string(),
            label: label.to_string(),
            rect: [rect.min.x, rect.min.y, rect.width(), rect.height()],
            widget_id: None,
            enabled: None,
            focusable: None,
            window,
            response_id: None,
        });
    }
    /// Observe the widget without changing its accessibility role or input behavior.
    pub fn add_response(&mut self, id: &str, response: &egui::Response, label: &str) {
        // The automation label is also the name a screen reader and kittest use. Keep an
        // existing visible label/placeholder; this only fills a missing name.
        if response.ctx.has_accesskit_node(response.id) {
            response.ctx.accesskit_node_builder(response.id, |node| {
                if node.label().is_none_or(|current| current.trim().is_empty()) {
                    node.set_label(label);
                }
            });
        }
        self.add_in(response.ctx.viewport_id(), id, response.rect, label);
        if let Some(element) = self.elements.last_mut() {
            element.widget_id = Some(format!("{:016x}", response.id.value()));
            element.enabled = Some(response.enabled());
            element.focusable = Some(response.sense.is_focusable());
            element.response_id = Some(response.id);
        }
    }
    pub fn begin_frame(&mut self) {
        self.previous = std::mem::take(&mut self.elements);
    }
    /// Hand this frame's elements to the access tree, where `ui.elements` and `ui.click {id}` find them by key: a
    /// widget's own node takes the id as its automation key, a rect with no widget becomes an access region. The
    /// frame's elements then stand as the previous ones.
    pub fn publish(&mut self, ui: &egui::Ui) {
        let mut seen = std::collections::HashSet::new();
        let mut ours = HashMap::new();
        for element in &self.elements {
            if !seen.insert(element.id.clone()) {
                continue;
            }
            match element.response_id {
                Some(id) if ui.ctx().has_accesskit_node(id) => {
                    ui.ctx().accesskit_node_builder(id, |node| node.set_author_id(element.id.clone()));
                    ours.insert(element.id.clone(), craft::ui::runtime::egui::access::NodeKey::of(id).raw());
                }
                _ => {
                    let [x, y, w, h] = element.rect;
                    access_region(ui, &element.id, Rect::from_min_size(egui::pos2(x, y), egui::vec2(w, h)), &element.label);
                    ours.insert(
                        element.id.clone(),
                        craft::ui::runtime::egui::access::NodeKey::of(ui.scope_id().with(("access-region", element.id.as_str()))).raw(),
                    );
                }
            }
        }
        PUBLISHED.with(|p| *p.borrow_mut() = ours);
        self.begin_frame();
    }
    /// The entries of the last accepted UI pass, or the pass before it while the current pass is
    /// still being laid out (pass 0 clears `elements`; `drain_ui_requests` runs after the layout).
    pub fn all(&self) -> &[Element] {
        if self.elements.is_empty() { &self.previous } else { &self.elements }
    }
    /// A widget drawn in the current accepted pass. Unlike [`Self::find`] this never falls back to
    /// the previous pass, for callers that need fresh geometry (e.g. a screenshot crop).
    pub fn find_current(&self, id: &str) -> Option<&Element> {
        self.elements.iter().find(|e| e.id == id)
    }
    /// Look up a widget, preferring the layout just drawn. The previous pass is only used before
    /// this pass has registered anything (input handling runs before the panels draw).
    pub fn find(&self, id: &str) -> Option<&Element> {
        self.all().iter().find(|e| e.id == id)
    }
    /// Elements whose id starts with a prefix, from the current accepted pass when there is one.
    pub fn query(&self, prefix: &str) -> Vec<&Element> {
        self.all().iter().filter(|e| e.id.starts_with(prefix)).collect()
    }
}

thread_local! {
    /// The node each id of the last published frame names, by the node's raw id.
    static PUBLISHED: std::cell::RefCell<HashMap<String, u64>> = std::cell::RefCell::new(HashMap::new());
}

/// The node the app published for `key` (`Registry::publish`), if it did.
pub(crate) fn published_node(key: &str) -> Option<u64> {
    PUBLISHED.with(|p| p.borrow().get(key).copied())
}

/// An automation id over `rect` with no widget of its own (a painted mark, a region of a component): an access node
/// that `ui.click {id}` and `ui.elements` find, as they find a widget's automation key.
pub(crate) fn access_region(ui: &egui::Ui, id: &str, rect: Rect, label: &str) {
    let node = ui.scope_id().with(("access-region", id));
    ui.ctx().accesskit_node_builder(node, |builder| {
        builder.set_role(egui::accesskit::Role::GenericContainer);
        builder.set_author_id(id.to_owned());
        builder.set_label(label.to_owned());
        builder.set_bounds(egui::accesskit::Rect {
            x0: f64::from(rect.min.x),
            y0: f64::from(rect.min.y),
            x1: f64::from(rect.max.x),
            y1: f64::from(rect.max.y),
        });
    });
}

#[cfg(test)]
mod tests {
    use egui::{Rect, pos2, vec2};

    use super::Registry;

    /// Test helper: a 10×10 rect at `x` for pass-order fixtures.
    fn rect(x: f32) -> Rect {
        Rect::from_min_size(pos2(x, 0.0), vec2(10.0, 10.0))
    }

    /// Lookups and prefix queries must resolve the pass just drawn, not stale geometry.
    #[test]
    fn lookups_prefer_the_current_accepted_pass() {
        let mut registry = Registry::default();
        registry.add("panel.project", rect(1.0), "old");
        registry.begin_frame();
        registry.add("panel.project", rect(200.0), "new");
        assert_eq!(registry.find("panel.project").map(|e| e.rect[0]), Some(200.0));
        assert_eq!(registry.query("panel.").iter().map(|e| e.rect[0]).collect::<Vec<_>>(), vec![200.0]);
        assert_eq!(registry.find_current("panel.project").map(|e| e.rect[0]), Some(200.0));
    }

    /// Once the current pass registers an element, a removed id must not resolve from the previous pass.
    #[test]
    fn removed_elements_do_not_resolve_from_a_populated_current_pass() {
        let mut registry = Registry::default();
        registry.add("dialog.closed", rect(1.0), "old control");
        registry.begin_frame();
        assert!(registry.find("dialog.closed").is_some(), "before drawing, the previous pass remains usable");
        registry.add("panel.current", rect(200.0), "current control");
        assert!(registry.find("dialog.closed").is_none(), "a closed control cannot target stale coordinates");
        assert_eq!(registry.find("panel.current").map(|e| e.rect[0]), Some(200.0));
        assert!(registry.query("dialog.").is_empty());
    }

    /// The previous pass is usable only before the current pass draws; a discarded pass leaves exactly one entry.
    #[test]
    fn the_previous_pass_is_only_a_fallback_before_this_pass_draws() {
        let mut registry = Registry::default();
        registry.add("panel.project", rect(1.0), "old");
        registry.begin_frame();
        assert_eq!(registry.find("panel.project").map(|e| e.rect[0]), Some(1.0));
        assert_eq!(registry.query("panel.").len(), 1);
        assert!(registry.find_current("panel.project").is_none());

        // A discarded pass is cleared and redrawn, so exactly one entry per widget remains.
        registry.add("panel.project", rect(2.0), "discarded");
        registry.elements.clear();
        registry.add("panel.project", rect(3.0), "accepted");
        assert_eq!(registry.elements.len(), 1);
        assert_eq!(registry.find("panel.project").map(|e| e.rect[0]), Some(3.0));
    }
}
