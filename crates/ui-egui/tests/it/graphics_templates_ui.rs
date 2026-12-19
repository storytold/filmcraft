//! Essential Graphics ▸ Browse (Graphics Templates), the template properties in the Edit tab and
//! the Export As Motion Graphics Template / Replace Fonts dialogs, driven headless through the
//! control channel (like `graphics_ui.rs`). With `FILMCRAFT_UI_SHOTS=<dir>` it also renders the
//! UI with wgpu and writes PNGs there for review.

use crate::support::{Drive, builder, demo_session, driver, save_shot, start, with_shots};
use craft::host::Files;
use egui_kittest::kittest::{NodeT, Queryable};
use filmcraft_engine::project::{ClipId, graphic_design::RollMode};
use serde_json::json;

driver!(Driver);

impl Driver {
    fn demo(data: &str) -> Self {
        Self::demo_with_files(data).0
    }
    fn demo_with_files(data: &str) -> (Self, std::sync::Arc<craft::host::ScriptedFiles>) {
        let mut session = demo_session();
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("filmcraft-gfx-ui-{data}-{}-{nonce}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        session.prefs_path = Some(dir.join("prefs.json"));
        let (tx, rx) = std::sync::mpsc::channel();
        let app = filmcraft_ui_egui::FilmcraftApp::new(session, &egui::Context::default()).with_control(rx);
        let files = std::sync::Arc::new(craft::host::ScriptedFiles::held());
        let host_files = files.clone();
        let harness = with_shots(builder()).build_eframe(move |cc| {
            let mut services = filmcraft_ui_egui::framework::HostServices::headless();
            services.files = host_files;
            filmcraft_ui_egui::framework::install_headless_with(&cc.egui_ctx, std::sync::Arc::new(craft::window::system::NoWindows), services);
            app
        });
        (start(Driver { harness, tx }), files)
    }
    fn shot(&mut self, name: &str) {
        save_shot(self, 8, &format!("{name}.png"));
    }
    fn clips_named(&mut self, name: &str) -> Vec<u64> {
        let q = self.exec("sequence.inspect", json!({}));
        let mut out = Vec::new();
        for t in q["video"].as_array().cloned().unwrap_or_default() {
            for c in t["items"].as_array().cloned().unwrap_or_default() {
                if c["name"] == name {
                    out.push(c["clip"].as_u64().unwrap());
                }
            }
        }
        out
    }
}

#[test]
fn browse_search_apply_and_edit_template_properties() {
    let mut d = Driver::demo("browse");
    d.exec("playhead.set", json!({"seconds": 600}));
    let tagged = d.exec("graphics.newText", json!({"text": "Tagged"}));
    d.exec("graphics.template.export", json!({"clip": tagged["clip"], "name": "Unique Sample", "tags": ["quartzneedle"]}));
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.ok("ui.menu.invoke", json!({"id": "window.panel.EssentialGraphics"}));
    d.ok("ui.set", json!({"gfxTemplates": {"tab": "browse"}}));
    d.frames(4);
    let items = d.ids("gfxTemplates.item.");
    assert!(items.len() >= 8, "built-in templates listed: {items:?}");
    assert!(items.contains(&"gfxTemplates.item.builtin:end-credits-roll".to_string()));
    d.shot("templates-browse");
    // search narrows the list
    d.ok("ui.click", json!({"id": "gfxTemplates.search"}));
    d.ok("ui.type", json!({"text": "credits"}));
    d.frames(3);
    assert_eq!(d.ids("gfxTemplates.item."), vec!["gfxTemplates.item.builtin:end-credits-roll"]);
    d.ok("ui.click", json!({"id": "gfxTemplates.search"}));
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.ok("ui.type", json!({"text": "quartzneedle"}));
    d.frames(3);
    assert_eq!(d.ids("gfxTemplates.item."), vec!["gfxTemplates.item.user:unique-sample"]);
    d.ok("ui.click", json!({"id": "gfxTemplates.search"}));
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    // narrow again to the built-in, so the apply step below picks it from the filtered list
    d.ok("ui.type", json!({"text": "credits"}));
    d.frames(3);
    // select and apply
    d.exec("playhead.set", json!({"seconds": 300}));
    d.ok("ui.click", json!({"id": "gfxTemplates.item.builtin:end-credits-roll"}));
    d.ok("ui.click", json!({"id": "gfxTemplates.apply"}));
    d.frames(3);
    let clips = d.clips_named("End Credits – Roll");
    assert_eq!(clips.len(), 1, "applied once");
    // the Edit tab shows the template's properties; editing one runs graphics.template.set
    d.ok("ui.set", json!({"gfxTemplates": {"tab": "edit", "browser": {"filter": ""}}}));
    d.frames(3);
    let ctl = d.ids("gfxTemplates.control.");
    assert!(ctl.contains(&"gfxTemplates.control.heading".to_string()), "{ctl:?}");
    d.shot("templates-edit");
    d.ok("ui.click", json!({"id": "gfxTemplates.control.heading"}));
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.ok("ui.type", json!({"text": "THANKS"}));
    d.frames(2);
    let c = d.exec("graphics.template.controls", json!({"clip": clips[0]}));
    assert_eq!(c["controls"][0]["value"], "THANKS", "{c}");
    // the roll options are in Responsive Design - Time (no layer selected)
    d.exec("graphics.selectLayer", json!({"clip": clips[0], "layers": []}));
    d.frames(3);
    assert!(d.ids("graphics.roll.").contains(&"graphics.roll.startOffScreen".to_string()));
    assert!(d.ids("graphics.time.").contains(&"graphics.time.intro".to_string()));
}

#[test]
fn credits_roll_controls_remain_available_with_either_layer_selected() {
    let mut d = Driver::demo("credits-roll-layers");
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.ok("ui.menu.invoke", json!({"id": "window.panel.EssentialGraphics"}));
    d.ok("ui.set", json!({"gfxTemplates": {"tab": "browse", "browser": {"filter": "credits"}}}));
    d.frames(4);
    d.exec("playhead.set", json!({"seconds": 300}));
    d.ok("ui.click", json!({"id": "gfxTemplates.item.builtin:end-credits-roll"}));
    d.ok("ui.click", json!({"id": "gfxTemplates.apply"}));
    d.frames(3);
    let clips = d.clips_named("End Credits – Roll");
    assert_eq!(clips.len(), 1);
    let clip = clips[0];
    d.ok("ui.set", json!({"gfxTemplates": {"tab": "edit"}}));
    d.exec("graphics.setResponsiveTime", json!({"clip": clip, "introFrames": 7, "outroFrames": 11}));

    let sample_at = {
        let session = &d.app().session;
        let item = session.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1;
        item.start.0 + item.duration.0 / 2
    };
    d.exec("playhead.set", json!({"time": sample_at}));
    let authored_time = authored_roll(&mut d, clip).1;
    let rate = d.app().session.sequence_rate();
    assert_eq!([rate.frame_at(authored_time[0]), rate.frame_at(authored_time[1])], [7, 11]);

    let panel = "panel.EssentialGraphics";
    for (layer, control, changed, other, text) in [
        (0, "graphics.roll.startOffScreen", "startOffScreen", "endOffScreen", "Heading edited"),
        (1, "graphics.roll.endOffScreen", "endOffScreen", "startOffScreen", "Credits edited"),
    ] {
        d.exec("graphics.selectLayer", json!({"clip": clip, "layers": [layer]}));
        d.frames(3);
        let before = d.exec("graphics.list", json!({"clip": clip}));
        crate::support::reveal_in_graphics_panel(&mut d, panel, control);
        assert_eq!(d.exec("graphics.list", json!({"clip": clip})), before, "revealing the checkbox does not edit the graphic");
        let controls = d.ids("graphics.roll.");
        assert!(controls.contains(&"graphics.roll.startOffScreen".to_string()), "{controls:?}");
        assert!(controls.contains(&"graphics.roll.endOffScreen".to_string()), "{controls:?}");
        d.ok("ui.click", json!({"id": control}));
        d.frames(3);
        let after = d.exec("graphics.list", json!({"clip": clip}));
        assert_ne!(after["graphic"]["roll"][changed], before["graphic"]["roll"][changed]);
        assert_eq!(after["graphic"]["roll"][other], before["graphic"]["roll"][other]);
        // The default text target must still be the selected layer after editing clip metadata.
        d.exec("graphics.setText", json!({"clip": clip, "text": text}));
        let edited = d.exec("graphics.list", json!({"clip": clip}));
        assert_eq!(edited["layers"][layer]["text"], text, "{edited}");
        assert_eq!(edited["layers"][1 - layer]["text"], before["layers"][1 - layer]["text"], "{edited}");

        let (saved_roll, saved_time, saved_layers) = authored_roll(&mut d, clip);
        // Use the keyboard in Essential Graphics Edit; the Properties case selects the named options.
        for mode in [RollMode::Off, RollMode::Roll] {
            let before_picker = d.exec("graphics.list", json!({"clip": clip}));
            crate::support::reveal_in_graphics_panel(&mut d, panel, "graphics.roll.mode");
            assert_eq!(d.exec("graphics.list", json!({"clip": clip})), before_picker, "revealing the picker does not edit the graphic");
            d.ok("ui.click", json!({"id": "graphics.roll.mode"}));
            d.frames(2);
            d.ok("ui.key", json!({"key": "Home"}));
            if mode == RollMode::Roll {
                d.ok("ui.key", json!({"key": "ArrowDown"}));
            }
            d.ok("ui.key", json!({"key": "Enter"}));
            d.frames(3);
            // The list reports evaluated positions, and default Off has no serialized Roll field.
            let (roll, time, layers) = authored_roll(&mut d, clip);
            assert_eq!(roll.mode, mode, "the picker changes mode while layer {layer} stays selected");
            assert_eq!(time, saved_time, "changing mode preserves the clip's protected timing");
            assert_eq!(layers, saved_layers, "changing mode preserves the authored layers");
            if layer == 0 && mode == RollMode::Off {
                let shown = d.exec("graphics.list", json!({"clip": clip}));
                assert_ne!(shown["layers"][0]["position"][1], edited["layers"][0]["position"][1], "Off stops the rendered Roll offset");
            }
            assert_eq!(d.app().session.state.graphic_layers, [layer], "changing mode preserves the selected layer");
            assert!(d.ids("graphics.roll.").contains(&"graphics.roll.mode".to_string()));
            assert!(d.ids("graphics.time.").contains(&"graphics.time.intro".to_string()));
            assert!(d.ids("graphics.time.").contains(&"graphics.time.outro".to_string()));
        }
        assert_eq!(authored_roll(&mut d, clip).0, saved_roll, "Off and Roll preserve the saved roll settings");
        let restored = d.exec("graphics.list", json!({"clip": clip}));
        crate::support::reveal_in_graphics_panel(&mut d, panel, "graphics.roll.startOffScreen");
        assert_eq!(d.exec("graphics.list", json!({"clip": clip})), restored, "revealing Roll again leaves the saved values intact");
        assert!(d.ids("graphics.roll.").contains(&"graphics.roll.startOffScreen".to_string()));
        assert!(d.ids("graphics.roll.").contains(&"graphics.roll.endOffScreen".to_string()));
    }
    d.exec("graphics.setText", json!({"clip": clip, "text": "Still selected"}));
    let edited = d.exec("graphics.list", json!({"clip": clip}));
    assert_eq!(edited["layers"][1]["text"], "Still selected", "{edited}");
    assert_eq!(edited["layers"][0]["text"], "Heading edited", "{edited}");

    assert_properties_roll_controls(&mut d, clip, authored_time);
}

fn authored_roll(
    d: &mut Driver,
    clip: u64,
) -> (filmcraft_engine::project::graphic_design::Roll, [filmcraft_time::Tick; 4], Vec<filmcraft_engine::project::EffectInstance>) {
    let session = &d.app().session;
    let item = session.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1;
    let metadata = item.graphic.as_deref().unwrap();
    (metadata.roll.clone(), [metadata.intro, metadata.outro, metadata.design_in, metadata.design_duration], item.effects.clone())
}

fn assert_properties_roll_controls(d: &mut Driver, clip: u64, authored_time: [filmcraft_time::Tick; 4]) {
    // The adjacent dock tab renders the same inspector through its own panel entry point.
    d.ok("ui.panel.show", json!({"panel": "Properties"}));
    d.frames(3);
    let panel = "panel.Properties";
    for (layer, control, changed, other) in
        [(0, "graphics.roll.startOffScreen", "startOffScreen", "endOffScreen"), (1, "graphics.roll.endOffScreen", "endOffScreen", "startOffScreen")]
    {
        d.exec("graphics.selectLayer", json!({"clip": clip, "layers": [layer]}));
        d.frames(3);
        let (roll, time, layers) = authored_roll(d, clip);
        assert_eq!(roll.mode, RollMode::Roll);
        crate::support::reveal_in_graphics_panel(d, panel, "graphics.roll.mode");
        crate::support::reveal_in_graphics_panel(d, panel, control);
        let before = d.exec("graphics.list", json!({"clip": clip}));
        d.ok("ui.click", json!({"id": control}));
        d.frames(3);
        let after = d.exec("graphics.list", json!({"clip": clip}));
        assert_ne!(after["graphic"]["roll"][changed], before["graphic"]["roll"][changed]);
        assert_eq!(after["graphic"]["roll"][other], before["graphic"]["roll"][other]);
        assert_eq!(d.app().session.state.graphic_layers, [layer]);
        assert_eq!(authored_roll(d, clip).2, layers);
        d.ok("ui.click", json!({"id": control}));
        d.frames(3);
        for (key, mode) in [("graphics.roll.mode.option.off", RollMode::Off), ("graphics.roll.mode.option.roll", RollMode::Roll)] {
            let before_picker = d.exec("graphics.list", json!({"clip": clip}));
            crate::support::reveal_in_graphics_panel(d, panel, "graphics.roll.mode");
            assert_eq!(d.exec("graphics.list", json!({"clip": clip})), before_picker, "revealing Roll leaves the graphic intact");
            d.ok("ui.click", json!({"id": "graphics.roll.mode"}));
            d.frames(2);
            d.ok("ui.click", json!({"id": key}));
            d.frames(3);
            let (current, current_time, _) = authored_roll(d, clip);
            assert_eq!(current.mode, mode, "Properties changes Roll through {key}");
            assert_eq!(current_time, authored_time, "Properties preserves protected timing even while Roll is Off");
            assert_eq!(d.app().session.state.graphic_layers, [layer], "Properties keeps the selected layer");
        }
        assert_eq!(authored_roll(d, clip), (roll, time, layers), "Properties restores the same clip timing and layers");
    }
}

#[test]
fn basic_title_from_browse_creates_one_editable_text_layer() {
    let name = "Title – Basic";
    let mut d = Driver::demo("basic-title");
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.ok("ui.menu.invoke", json!({"id": "window.panel.EssentialGraphics"}));
    d.ok("ui.set", json!({"gfxTemplates": {"tab": "browse", "category": "Titles", "browser": {"filter": "basic"}}}));
    d.frames(4);
    assert_eq!(d.ids("gfxTemplates.item."), vec!["gfxTemplates.item.builtin:title-basic"]);
    d.exec("playhead.set", json!({"seconds": 300}));
    // The card is in the accessibility tree by its name, as a selectable option of the template list (the
    // framework's tile grid owns its role, focus and keyboard), and not selected yet.
    let selected =
        |harness: &crate::support::AppHarness, on: bool| harness.query_all_by_label_contains(name).any(|node| node.accesskit_node().is_selected() == Some(on));
    assert!(selected(&d.harness, false), "the card is listed, unselected");
    d.ok("ui.click", json!({"id": "gfxTemplates.item.builtin:title-basic"}));
    d.frames(2);
    assert!(selected(&d.harness, true), "the card says it is selected");
    d.shot("basic-title-browse");
    // Apply is reached and pressed by keyboard.
    d.harness.get_by_label("Apply").focus();
    d.frames(2);
    assert!(d.harness.get_by_label("Apply").is_focused());
    d.ok("ui.key", json!({"key": "Enter"}));
    d.frames(3);

    let clips = d.clips_named(name);
    assert_eq!(clips.len(), 1, "applied once");
    let clip = clips[0];
    let graphic = d.exec("graphics.list", json!({"clip": clip}));
    let layers = graphic["layers"].as_array().unwrap();
    assert_eq!(layers.len(), 1, "{graphic}");
    assert_eq!(layers[0]["kind"], "text", "{graphic}");
    assert_eq!(layers[0]["text"], "Title", "{graphic}");

    d.ok("ui.click", json!({"id": "gfxTemplates.control.title"}));
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.ok("ui.type", json!({"text": "Opening title"}));
    d.frames(2);
    let edited = d.exec("graphics.list", json!({"clip": clip}));
    assert_eq!(edited["layers"][0]["text"], "Opening title", "{edited}");
}

#[test]
fn drag_template_onto_the_timeline() {
    let mut d = Driver::demo("drag");
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.ok("ui.menu.invoke", json!({"id": "window.panel.EssentialGraphics"}));
    d.ok("ui.set", json!({"gfxTemplates": {"tab": "browse", "browser": {"filter": "tag"}}}));
    d.frames(4);
    let before = d.clips_named("Callout – Tag").len();
    d.ok("ui.drag", json!({"from": {"id": "gfxTemplates.item.builtin:callout-tag"}, "to": {"id": "timeline.tracks", "fx": 0.85, "fy": 0.08}, "steps": 16}));
    d.frames(4);
    assert_eq!(d.clips_named("Callout – Tag").len(), before + 1, "dropped on the timeline");
}

#[test]
fn export_dialog_and_install_round_trip() {
    let mut d = Driver::demo("export");
    d.exec("playhead.set", json!({"seconds": 300}));
    let r = d.exec("graphics.newText", json!({"text": "Exported Title"}));
    assert!(r["clip"].as_u64().is_some());
    // the menu item opens the dialog
    let v = d.exec("graphics.template.export", json!({}));
    assert_eq!(v["dialog"], "exportTemplate");
    d.frames(3);
    assert!(d.ids("exportTemplate.").contains(&"exportTemplate.ok".to_string()));
    let st = d.ok("ui.inspect", json!({}));
    assert!(st["dialogs"].as_array().unwrap().iter().any(|dialog| dialog["key"] == "exportTemplate"), "{st}");
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "name", "value": "UI Title"}));
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "control.0.name", "value": "Title text"}));
    d.ok("ui.click", json!({"id": "exportTemplate.ok"}));
    d.frames(3);
    let list = d.exec("graphics.template.list", json!({"source": "user"}));
    assert_eq!(list[0]["name"], "UI Title", "{list}");
    assert_eq!(list[0]["controls"][0]["kind"], "text");
    assert_eq!(list[0]["controls"][0]["name"], "Title text");
    // the new template shows in Browse
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.ok("ui.menu.invoke", json!({"id": "window.panel.EssentialGraphics"}));
    d.ok("ui.set", json!({"gfxTemplates": {"tab": "browse", "browser": {"filter": ""}}}));
    d.frames(4);
    assert!(d.ids("gfxTemplates.item.").contains(&"gfxTemplates.item.user:ui-title".to_string()));
    // Replace Fonts dialog
    let v = d.exec("file.replaceFonts", json!({}));
    assert_eq!(v["dialog"], "replaceFonts");
    d.frames(3);
    assert!(d.ids("replaceFonts.").contains(&"replaceFonts.ok".to_string()));
    d.ok("ui.dialog.set", json!({"dialog": "top", "fields": [{"field": "from", "value": "Inter"}, {"field": "to", "value": "Noto Serif"}]}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "replaceFonts.ok"}));
    d.frames(2);
    let used = d.exec("graphics.fonts.used", json!({}));
    assert!(used.as_array().unwrap().iter().any(|f| f["family"] == "Noto Serif"), "{used}");
}

/// #611: installing a file FilmCraft refuses (a ZIP — EffectCraft's template package renamed
/// to .fcgt) from the Browse panel must say why on the status bar, not do nothing.
#[test]
fn install_refused_shows_the_reason_on_the_status_bar() {
    let (mut d, files) = Driver::demo_with_files("install-refused");
    let file = std::env::temp_dir().join(format!("filmcraft-gfx-ui-zip-{}.fcgt", std::process::id()));
    std::fs::write(&file, [0x50u8, 0x4b, 0x03, 0x04]).unwrap();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.ok("ui.set", json!({"gfxTemplates": {"tab": "browse"}}));
    d.ok("ui.click", json!({"id": "gfxTemplates.install"}));
    files.answer_next(craft::host::Picked::Paths(vec![file.clone()])).unwrap();
    d.frames(3);
    let st = d.ok("ui.inspect", json!({}));
    let _ = std::fs::remove_file(&file);
    let msg = st["ui"]["status"].as_str().unwrap_or_default().to_lowercase();
    assert!(msg.contains("zip archive"), "the refused install left no visible reason: {:?}", st["ui"]["status"]);
}
