//! Colour parameters in Effect Controls use sRGB components.
//!
//! Driven headless through the control channel, like the other UI tests.

use filmcraft_project::ClipId;
use serde_json::json;
#[path = "it/support.rs"]
mod support;
use support::{Drive, Launch, builder, demo_session, driver, reveal_in_effect_controls};

driver!(Driver);

impl Driver {
    /// The demo project with its first video clip selected and Effect Controls showing.
    fn demo() -> (Self, u64) {
        let mut d = Driver::open(demo_session(), builder());
        let seq = d.exec("sequence.inspect", json!({}));
        let clip = seq["video"][0]["items"][0]["clip"].as_u64().expect("a clip in the demo sequence");
        d.exec("timeline.select", json!({"clips": [clip]}));
        d.ok("ui.panel.show", json!({"panel": "EffectControls"}));
        d.frames(3);
        (d, clip)
    }
    fn find(&mut self, id: &str) -> Option<[f64; 4]> {
        self.frames(2);
        self.element_rect(id)
    }
    fn click(&mut self, id: &str) {
        self.find(id).unwrap_or_else(|| panic!("no element {id}"));
        self.ok("ui.click", json!({"id": id}));
        self.frames(3);
    }
    fn rect(&mut self, id: &str) -> [f64; 4] {
        self.find(id).unwrap_or_else(|| panic!("no element {id}"))
    }
    /// A colour parameter of `clip`, as it is stored: sRGB components and alpha.
    fn color(&self, clip: u64, effect: &str, param: &str) -> [f32; 4] {
        let s = &self.harness.state().session;
        let it = s.active_sequence().expect("a sequence").find_item(ClipId(clip)).expect("the clip").1;
        it.effect(effect).expect("the effect").param(param).expect("the parameter").value.as_color().expect("a colour")
    }
    /// The same parameter as the eight-bit values the hex field shows.
    fn rgb(&self, clip: u64, effect: &str, param: &str) -> [u8; 3] {
        let c = self.color(clip, effect, param);
        [0, 1, 2].map(|i| (c[i].clamp(0.0, 1.0) * 255.0).round() as u8)
    }
    /// Everything the accessibility tree exposes inside the smallest foreground area — the colour
    /// picker's popup while it is open.
    fn popup_text(&mut self) -> String {
        self.frames(2);
        let areas: Vec<egui::Rect> = self.harness.ctx.memory(|m| {
            m.areas()
                .visible_layer_ids()
                .into_iter()
                .filter(|l| l.order == egui::Order::Foreground)
                .filter_map(|l| m.area_rect(l.id))
                .filter(|r| r.is_positive())
                .collect()
        });
        let r = areas.into_iter().min_by(|a, b| a.area().total_cmp(&b.area())).expect("the colour picker opened");
        self.harness
            .query_all(By::new())
            // the tree's root carries no bounds, and `rect()` panics without them
            .filter(|n| n.accesskit_node().bounding_box().is_some())
            .filter(|n| r.contains(n.rect().center()))
            .map(|n| {
                let node = n.accesskit_node();
                format!("{} {}", node.label().unwrap_or_default(), node.value().unwrap_or_default())
            })
            .collect::<Vec<_>>()
            .join(" | ")
    }
}

#[test]
fn the_hex_field_takes_typing_a_character_at_a_time() {
    let (mut d, clip) = Driver::demo();
    d.exec("effects.apply", json!({"clips": [clip], "effect": "ultra_key"}));
    d.frames(3);

    let before = d.rgb(clip, "ultra_key", "key_color");
    let alpha = d.color(clip, "ultra_key", "key_color")[3];
    d.reveal("effectControls.ultra_key.key_color.hex", "panel.EffectControls");
    d.click("effectControls.ultra_key.key_color.hex");
    d.ok("ui.key", json!({"key": "Cmd+A"}));

    // Not a colour yet: the field keeps what was typed and the parameter stays put.
    d.ok("ui.type", json!({"text": "#12ab"}));
    d.frames(2);
    assert_eq!(d.rgb(clip, "ultra_key", "key_color"), before, "a half-typed colour must not be applied");

    // The sixth digit completes it, and it lands.
    d.ok("ui.type", json!({"text": "34"}));
    d.frames(2);
    assert_eq!(d.rgb(clip, "ultra_key", "key_color"), [0x12, 0xab, 0x34]);

    // Deleting a character leaves the last valid colour in place.
    d.ok("ui.key", json!({"key": "Backspace"}));
    d.frames(2);
    assert_eq!(d.rgb(clip, "ultra_key", "key_color"), [0x12, 0xab, 0x34]);
    d.ok("ui.type", json!({"text": "5"}));
    d.frames(2);
    assert_eq!(d.rgb(clip, "ultra_key", "key_color"), [0x12, 0xab, 0x35]);

    // Six digits say nothing about alpha, so the parameter keeps the one it had.
    assert_eq!(d.color(clip, "ultra_key", "key_color")[3], alpha, "typing rrggbb must leave alpha alone");
}

#[test]
fn color_parameters_are_stored_srgb_encoded() {
    // `ultra_key` encodes each pixel with `effects::enc` (linear → sRGB) before comparing it with
    // the key colour, which it uses exactly as stored, so the stored components are sRGB. Ultra
    // Key's default is `[0.0, 0.8, 0.2]`, which is `#00cc33`; reading it as linear would give
    // `#00e77c` instead. The swatch, the picker and the hex field all depend on this.
    let (mut d, clip) = Driver::demo();
    d.exec("effects.apply", json!({"clips": [clip], "effect": "ultra_key"}));
    d.frames(3);
    assert_eq!(d.rgb(clip, "ultra_key", "key_color"), [0x00, 0xcc, 0x33]);
}

#[test]
fn the_picker_opens_on_the_parameter_read_as_srgb() {
    let (mut d, clip) = Driver::demo();
    d.exec("effects.apply", json!({"clips": [clip], "effect": "ultra_key"}));
    d.frames(3);
    reveal_in_effect_controls(&mut d, "effectControls.ultra_key.key_color.swatch", Driver::rect);
    d.click("effectControls.ultra_key.key_color.swatch");
    let field = d.find_element("effectControls.ultra_key.key_color.hex").expect("the hex field");
    let shown = field["value"].as_str().expect("the hex value").to_ascii_lowercase();
    assert!(shown.contains("00cc33"), "the picker shows the stored sRGB colour: {shown}");
    assert!(!shown.contains("00e77c"), "the picker interpreted the colour as linear: {shown}");
}
