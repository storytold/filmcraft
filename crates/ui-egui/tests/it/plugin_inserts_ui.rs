//! Audio plug-ins in the UI: the Audio Track Mixer's insert menu, the Track Fx Editor on a plug-in
//! insert and the Parameters section of Effect Controls. A stand-in host offers one plug-in, only
//! while [`Listed`] is held (the host slot and the scanned list are process-wide).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use filmcraft_project::plugin::{PluginDescriptor, PluginFormat, PluginParam, PluginParamKind};
use filmcraft_render::plugins::{PluginHost, PluginInstance, ScanReport};
use serde_json::{Value, json};

use crate::support::{Drive, driver, painted_texts};

driver!(Driver);

static LISTED: AtomicBool = AtomicBool::new(false);

struct StandIn;

struct Silent;

impl PluginInstance for Silent {
    fn set_param(&mut self, _: usize, _: f64) {}
    fn process(&mut self, _: &mut [&mut [f32]]) {}
    fn reset(&mut self) {}
}

impl PluginHost for StandIn {
    fn formats(&self) -> Vec<PluginFormat> {
        if LISTED.load(Ordering::SeqCst) { vec![PluginFormat::Clap] } else { Vec::new() }
    }
    fn default_folders(&self) -> Vec<(PluginFormat, std::path::PathBuf)> {
        Vec::new()
    }
    fn scan(&self, _: &[(PluginFormat, std::path::PathBuf)]) -> ScanReport {
        ScanReport::default()
    }
    fn instantiate(&self, _: &PluginDescriptor, _: f32, _: usize, _: usize) -> Result<Box<dyn PluginInstance>, String> {
        Ok(Box::new(Silent))
    }
}

/// The one plug-in, listed until dropped. Its own name, its parameter's and its choice are
/// "Shape", which the Italian catalog translates.
struct Listed(String);

impl Listed {
    fn new() -> Self {
        let plugin = PluginDescriptor {
            format: PluginFormat::Clap,
            uid: "test.ui-inserts".into(),
            name: "Shape".into(),
            vendor: String::new(),
            version: String::new(),
            path: "/nonexistent/ui-inserts.clap".into(),
            params: vec![PluginParam {
                id: "0".into(),
                name: "Shape".into(),
                min: 0.0,
                max: 1.0,
                default: 0.0,
                kind: PluginParamKind::Choice { options: vec![("Shape".into(), 0.0), ("Other".into(), 1.0)] },
                display: Vec::new(),
            }],
            inputs: 2,
            outputs: 2,
            native_layout: String::new(),
        };
        let id = plugin.effect_id();
        LISTED.store(true, Ordering::SeqCst);
        filmcraft_render::plugins::install(Arc::new(StandIn));
        filmcraft_project::plugin::set_scanned(vec![plugin]);
        Listed(id)
    }
}

impl Drop for Listed {
    fn drop(&mut self) {
        LISTED.store(false, Ordering::SeqCst);
        filmcraft_project::plugin::set_scanned(Vec::new());
    }
}

impl Driver {
    fn inserts(&mut self, strip: &str) -> Vec<Value> {
        let m = self.exec("mixer.inspect", json!({}));
        let strip = m["strips"].as_array().unwrap().iter().find(|s| s["ref"] == strip).unwrap();
        strip["inserts"].as_array().cloned().unwrap_or_default()
    }

    /// Picks `effect` in the empty first slot of `strip`, through the Audio Plug-ins submenu.
    fn pick_plugin(&mut self, strip: &str, effect: &str) {
        let slot = format!("mixer.{strip}.fx.0");
        self.click(&slot);
        self.click(&format!("{slot}.plugins"));
        self.click(&format!("{slot}.plugins.clap"));
        self.click(&format!("{slot}.{effect}"));
        self.frames(2);
    }
}

#[test]
fn a_plugin_is_picked_for_inserts_edited_and_its_clip_parameters_start_folded() {
    let listed = Listed::new();
    let id = listed.0.as_str();
    // frames 1/60 s apart, so two clicks are a double click
    let mut d = <Driver as crate::support::Launch>::demo_snap_off();
    d.ok("ui.set", json!({"workspace": "Audio"}));
    d.frames(3);
    d.click("mixer.showEffects");
    for strip in ["A1", "Mix"] {
        d.pick_plugin(strip, id);
        let inserts = d.inserts(strip);
        assert_eq!(inserts.first().map(|e| &e["effect"]), Some(&json!(id)), "{strip}: {inserts:?}");
    }

    // double-clicking the insert opens the generic editor, with the vendor's words untranslated
    d.ok("ui.menu.invoke", json!({"id": "app.language.italian"}));
    d.frames(3);
    let slot = d.element("mixer.A1.fx.0").expect("the filled slot");
    d.ok("ui.click", json!({"x": slot[0] + slot[2] / 2.0, "y": slot[1] + slot[3] / 2.0, "count": 2}));
    d.frames(3);
    let editor = d.elements(&format!("fxEditor.{id}."));
    let choice = editor.iter().find(|e| e["id"] == format!("fxEditor.{id}.choice.0")).unwrap_or_else(|| panic!("{editor:?}"));
    let shown = choice.to_string();
    assert!(shown.contains("Shape") && !shown.contains("Forma"), "{shown}");
    // nor in anything painted, the editor's title and the slot included
    let painted: Vec<String> = painted_texts(&d.harness).iter().map(|t| t.galley.text().to_owned()).collect();
    assert!(painted.iter().any(|t| t.contains("Shape")) && !painted.iter().any(|t| t.contains("Forma")), "{painted:?}");
    d.click(&format!("fxEditor.{id}.close"));
    d.ok("ui.menu.invoke", json!({"id": "app.language.english"}));

    // on a clip, Effect Controls folds the parameters away until asked
    d.ok("ui.set", json!({"workspace": "Effects"}));
    let clip = d.exec("sequence.inspect", json!({}))["audio"][0]["items"][0]["clip"].as_u64().unwrap();
    d.exec("sequence.linkedSelection", json!({"on": false}));
    d.exec("timeline.select", json!({"clips": [clip]}));
    d.exec("effects.apply", json!({"clips": [clip], "effect": id}));
    d.frames(3);
    for fx in ["volume", "channel_volume", "panner"] {
        d.click(&format!("effectControls.effect.{fx}.twirl"));
    }
    let section = format!("effectControls.effect.{id}.parameters");
    let row = format!("effectControls.{id}.0");
    assert!(d.has(&section), "{:?}", d.ids("effectControls."));
    assert!(!d.has(&row), "closed by default");
    d.click(&format!("{section}.twirl"));
    assert!(d.has(&row), "{:?}", d.ids("effectControls."));
    // and it stays open for this instance after the selection leaves and returns
    d.exec("timeline.select", json!({"clips": []}));
    d.frames(3);
    assert!(!d.has(&section));
    d.exec("timeline.select", json!({"clips": [clip]}));
    d.frames(3);
    assert!(d.has(&row), "remembered");
}
