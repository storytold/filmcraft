//! Headless UI test for copying caption track styles and saving reusable presets.

use std::sync::mpsc::{Sender, channel};

use egui_kittest::Harness;
use filmcraft_engine::Session;
use filmcraft_ui_egui::FilmcraftApp;
use filmcraft_ui_egui::control::ControlRequest;
use serde_json::{Value, json};

struct Driver {
    harness: Harness<'static, FilmcraftApp>,
    tx: Sender<ControlRequest>,
    // presets are saved in the app data directory; the test's own, removed with it
    _data: tempfile::TempDir,
}

impl Driver {
    fn demo() -> Self {
        let mut session = Session::default();
        session.execute("file.openDemoProject", json!({})).expect("demo project");
        let data = tempfile::tempdir().expect("temp data dir");
        session.caption_style_presets.set_dir(data.path());
        let (tx, rx) = channel();
        let app = FilmcraftApp::new(session).with_control(rx);
        let builder = Harness::builder().with_size(egui::vec2(1600.0, 980.0)).with_max_steps(10_000);
        let builder = if std::env::var_os("FILMCRAFT_UI_SNAPSHOT_DIR").is_some() { builder.wgpu() } else { builder };
        let harness = builder.build_eframe(move |cc| {
            filmcraft_ui_egui::framework::install_headless(&cc.egui_ctx);
            app
        });
        let mut d = Driver { harness, tx, _data: data };
        d.frames(4);
        d
    }

    fn frames(&mut self, n: usize) {
        for _ in 0..n {
            let ctx = self.harness.ctx.clone();
            let mut raw = std::mem::take(self.harness.input_mut());
            eframe::App::raw_input_hook(self.harness.state_mut(), &ctx, &mut raw);
            *self.harness.input_mut() = raw;
            self.harness.step();
        }
    }

    fn ok(&mut self, method: &str, params: Value) -> Value {
        let (req, reply) = ControlRequest::new(method, params.clone());
        self.tx.send(req).unwrap();
        for _ in 0..600 {
            self.frames(1);
            if let Ok(v) = reply.try_recv() {
                assert_eq!(v["ok"], json!(true), "{method} {params} failed: {v}");
                return v["result"].clone();
            }
        }
        panic!("no reply to {method} {params}");
    }

    fn ids(&mut self, prefix: &str) -> Vec<String> {
        let v = self.ok("ui.elements", json!({"prefix": prefix}));
        v.as_array().unwrap().iter().filter_map(|e| e["id"].as_str().map(str::to_string)).collect()
    }

    fn size(&mut self, track: u64) -> f64 {
        let r = self.ok("engine.execute", json!({"command": "captions.list", "params": {}}));
        r["tracks"].as_array().unwrap().iter().find(|t| t["id"] == json!(track)).expect("track")["style"]["size"].as_f64().unwrap()
    }
}

#[test]
fn caption_style_menu_copies_and_saves_reusable_styles() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    let track = d.ok("engine.execute", json!({"command": "captions.newTrack", "params": {"format": "Subtitle"}}))["track"].as_u64().unwrap();
    d.ok("engine.execute", json!({"command": "captions.setStyle", "params": {"track": track, "size": 42.0}}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "text.tab.Captions"}));
    d.frames(3);

    d.ok("ui.click", json!({"id": "text.captions.style.menu"}));
    d.frames(2);
    assert!(d.ids("text.captions.style.copy").iter().any(|id| id == "text.captions.style.copy"), "copy action appears in the style menu");
    d.ok("ui.click", json!({"id": "text.captions.style.copy"}));
    d.frames(2);
    d.ok("engine.execute", json!({"command": "captions.setStyle", "params": {"track": track, "size": 18.0}}));
    d.ok("ui.click", json!({"id": "text.captions.style.menu"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "text.captions.style.paste"}));
    d.frames(3);
    assert_eq!(d.size(track), 42.0, "paste restores the copied style");

    d.ok("ui.click", json!({"id": "text.captions.style.menu"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "text.captions.style.preset.openSave"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "text.captions.style.preset.name"}));
    d.ok("ui.type", json!({"text": "Broadcast Blue"}));
    d.frames(2);
    let elements = d.ok("ui.elements", json!({"prefix": "text.captions.style.preset."}));
    let rect = |id: &str| {
        let element = elements.as_array().unwrap().iter().find(|e| e["id"] == id).expect("dialog action");
        [0, 1, 2, 3].map(|i| element["rect"][i].as_f64().expect("action coordinate"))
    };
    let save = rect("text.captions.style.preset.save");
    let cancel = rect("text.captions.style.preset.cancel");
    assert!(save[0] + save[2] <= cancel[0], "primary Save precedes Cancel in the shared action row");
    if let Some(dir) = std::env::var_os("FILMCRAFT_UI_SNAPSHOT_DIR") {
        let dir = std::path::PathBuf::from(dir);
        d.frames(4);
        std::fs::create_dir_all(&dir).unwrap();
        d.harness.render().expect("render caption preset dialog").save(dir.join("caption-style-preset.png")).unwrap();
        std::fs::write(dir.join("caption-style-preset-accessibility.txt"), format!("{:#?}", d.harness.root())).unwrap();
    }
    d.ok("ui.click", json!({"id": "text.captions.style.preset.save"}));
    d.frames(3);
    d.ok("engine.execute", json!({"command": "captions.setStyle", "params": {"track": track, "size": 22.0}}));
    d.ok("ui.click", json!({"id": "text.captions.style.menu"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "text.captions.style.preset.0.apply"}));
    d.frames(3);
    assert_eq!(d.size(track), 42.0, "saved style can be applied again");
}
