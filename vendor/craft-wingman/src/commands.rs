//! Small, typed allowlists for hosts that already own a document command registry.
use crate::Tool;
use serde_json::{Value, json};

/// One explicitly admitted host command. The action's schema and invocation guard share a declaration.
pub struct Action {
    pub id: &'static str,
    section: &'static str,
    writes: bool,
    fields: &'static str,
}

impl Action {
    /// Fields are space-separated `name:type` declarations; `name?:type` is optional.
    pub const fn new(id: &'static str, section: &'static str, writes: bool, fields: &'static str) -> Self {
        Self { id, section, writes, fields }
    }

    pub fn find<'a>(actions: &'a [Self], name: &str) -> Result<&'a Self, String> {
        actions.iter().find(|a| a.id.replace('.', "_") == name).ok_or_else(|| "Unknown tool".into())
    }

    pub fn tool(&self, description: &str) -> Tool {
        let mut properties = serde_json::Map::new();
        let mut required = Vec::new();
        for definition in self.fields.split_whitespace() {
            let (field, kind) = definition.split_once(':').unwrap_or((definition, "string"));
            let name = field.trim_end_matches('?');
            let schema = match kind {
                "rect" => json!({"type":"array","items":{"type":"number"},"minItems":4,"maxItems":4}),
                "series" => {
                    json!({"type":"array","maxItems":32,"items":{"type":"object","required":["name","values"],"additionalProperties":false,"properties":{"name":{"type":"string","maxLength":256},"values":{"type":"array","maxItems":256,"items":{"type":"number"}}}}})
                }
                "strings" => json!({"type":"array","items":{"type":"string","maxLength":1024},"maxItems":256}),
                "ids" => json!({"type":"array","items":{"type":"integer","minimum":0},"maxItems":256}),
                "index" => json!({"type":"integer","minimum":0}),
                "text" => json!({"type":"string","maxLength":65536}),
                "string" => json!({"type":"string","maxLength":1024}),
                _ => json!({"type":kind}),
            };
            properties.insert(name.to_owned(), schema);
            if !field.ends_with('?') {
                required.push(name);
            }
        }
        Tool::new(
            &self.id.replace('.', "_"),
            description,
            json!({
                "type":"object", "properties":properties, "required":required, "additionalProperties":false
            }),
            self.writes,
        )
        .section(self.section)
    }

    pub fn validate(&self, args: &Value) -> Result<(), String> {
        let values = args.as_object().ok_or("Expected named parameters")?;
        if values.keys().any(|k| !self.fields.split_whitespace().any(|f| f.split(':').next().unwrap_or("").trim_end_matches('?') == k)) {
            return Err("Unrecognized parameter".into());
        }
        for field in self.fields.split_whitespace() {
            let (key, kind) = field.split_once(':').unwrap_or((field, "string"));
            let Some(v) = values.get(key.trim_end_matches('?')) else {
                if key.ends_with('?') {
                    continue;
                }
                return Err(format!("Missing {key}"));
            };
            let valid = match kind {
                "rect" => v.as_array().is_some_and(|a| a.len() == 4 && a.iter().all(Value::is_number)),
                "series" => v.as_array().is_some_and(|a| {
                    a.len() <= 32
                        && a.iter().all(|s| {
                            s.as_object().is_some_and(|m| m.len() == 2)
                                && s["name"].as_str().is_some_and(|s| s.len() <= 256)
                                && s["values"].as_array().is_some_and(|n| n.len() <= 256 && n.iter().all(Value::is_number))
                        })
                }),
                "strings" => v.as_array().is_some_and(|a| a.len() <= 256 && a.iter().all(|s| s.as_str().is_some_and(|s| s.len() <= 1024))),
                "ids" => v.as_array().is_some_and(|a| a.len() <= 256 && a.iter().all(Value::is_u64)),
                "index" => v.as_u64().is_some_and(|n| u32::try_from(n).is_ok()),
                "integer" => v.is_i64(),
                "number" => v.is_number(),
                "boolean" => v.is_boolean(),
                "object" => v.is_object(),
                "text" => v.as_str().is_some_and(|s| s.len() <= 65536),
                _ => v.as_str().is_some_and(|s| s.len() <= 1024),
            };
            if !valid {
                return Err(format!("Invalid {key}"));
            }
        }
        Ok(())
    }
}

/// A compact, keyboard-accessible ribbon launcher using the suite artwork and the host's label.
pub fn launcher(ui: &mut egui::Ui, open: bool, label: &str) -> egui::Response {
    crate::install(ui.ctx());
    let image = egui::Image::new(crate::icon()).fit_to_exact_size(egui::vec2(21.0, 21.0));
    let button = ui.add(egui::Button::image(image).selected(open)).on_hover_text(label);
    button.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, button.enabled(), label));
    button
}
