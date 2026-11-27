//! Colour parameters in Effect Controls use sRGB components.
//!
//! Driven headless through the control channel, like the other UI tests.

use filmcraft_project::ClipId;
use serde_json::json;
#[path = "it/support.rs"]
mod support;
use support::{Drive, Launch, builder, demo_session, driver};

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
    /// Scrolls `panel` with the wheel until element `id` sits in the upper part of the panel, where
    /// the user sees it: next's dock gives a panel a shorter body than the old dock did. Stops
    /// when the element no longer moves (the list is at its end).
    fn reveal(&mut self, id: &str, panel: &str) {
        let p = self.find(panel).unwrap_or_else(|| panic!("no panel {panel}"));
        let mut last = None;
        for _ in 0..30 {
            let e = self.find(id).unwrap_or_else(|| panic!("no element {id}"));
            if e[1] + e[3] <= p[1] + p[3] * 0.6 || last == Some(e[1]) {
                return;
            }
            last = Some(e[1]);
            self.ok("ui.scroll", json!({"x": p[0] + p[2] / 4.0, "y": p[1] + p[3] / 2.0, "dy": -40.0}));
            self.frames(3);
        }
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
    d.reveal("effectControls.ultra_key.key_color.swatch", "panel.EffectControls");
    d.click("effectControls.ultra_key.key_color.swatch");
    let field = d.find_element("effectControls.ultra_key.key_color.hex").expect("the hex field");
    let shown = field["value"].as_str().expect("the hex value").to_ascii_lowercase();
    assert!(shown.contains("00cc33"), "the picker shows the stored sRGB colour: {shown}");
    assert!(!shown.contains("00e77c"), "the picker interpreted the colour as linear: {shown}");
}
