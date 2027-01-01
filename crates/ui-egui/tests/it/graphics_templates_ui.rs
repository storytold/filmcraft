//! Essential Graphics ▸ Browse (Graphics Templates), the template properties in the Edit tab and
//! the Export As Motion Graphics Template / Replace Fonts dialogs, driven headless through the
//! control channel (like `graphics_ui.rs`). With `FILMCRAFT_UI_SHOTS=<dir>` it also renders the
//! UI with wgpu and writes PNGs there for review.

use crate::support::{Drive, builder, demo_session, driver, save_shot, start, with_shots};
use craft::host::Files;
use egui_kittest::kittest::{NodeT, Queryable};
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
        session.animation_presets.set_dir(&dir);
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

/// The three animated built-in templates apply from Browse and bring their baked entrance
/// keyframes on every layer.
#[test]
fn animated_builtin_templates_apply_from_browse_with_entrance_keyframes() {
    let mut d = Driver::demo("animated-templates");
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.ok("ui.menu.invoke", json!({"id": "window.panel.EssentialGraphics"}));
    for (index, (id, name, layers, filter)) in [
        ("builtin:lower-third-reveal", "Lower Third – Reveal", 4, "reveal"),
        ("builtin:title-reveal", "Title – Reveal", 3, "reveal"),
        ("builtin:callout-pop", "Callout – Pop", 2, "pop"),
        ("builtin:title-neon", "Title – Neon", 2, "neon"),
        ("builtin:title-blur-backdrop", "Title – Blur Backdrop", 3, "blur"),
        ("builtin:title-cascade", "Title – Cascade", 3, "cascade"),
    ]
    .into_iter()
    .enumerate()
    {
        d.ok("ui.set", json!({"gfxTemplates": {"tab": "browse", "browser": {"filter": filter}}}));
        d.frames(4);
        let item = format!("gfxTemplates.item.{id}");
        assert!(d.has(&item), "{item} in filter `{filter}`: {:?}", d.ids("gfxTemplates.item."));
        d.exec("playhead.set", json!({"seconds": 600 + index * 30}));
        d.ok("ui.click", json!({"id": item}));
        d.ok("ui.click", json!({"id": "gfxTemplates.apply"}));
        d.frames(4);
        let clips = d.clips_named(name);
        assert_eq!(clips.len(), 1, "{name} applied once");
        let it = d.app().session.active_sequence().unwrap().find_item(filmcraft_project::ClipId(clips[0])).unwrap().1.clone();
        let indices = filmcraft_project::graphic::layer_indices(&it.effects);
        assert_eq!(indices.len(), layers, "{name} layers");
        for (layer, &ei) in indices.iter().enumerate() {
            assert!(it.effects[ei].params.values().any(|param| param.is_animated()), "{name} layer {layer} has entrance keyframes");
        }
    }
}

/// The counter template applies from Browse with its baked percentage count keyframes.
#[test]
fn counter_template_applies_from_browse_with_count_keyframes() {
    let mut d = Driver::demo("counter-template");
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.ok("ui.menu.invoke", json!({"id": "window.panel.EssentialGraphics"}));
    d.ok("ui.set", json!({"gfxTemplates": {"tab": "browse", "browser": {"filter": "counter"}}}));
    d.frames(4);
    assert!(d.has("gfxTemplates.item.builtin:counter-count-up"), "counter template found: {:?}", d.ids("gfxTemplates.item."));
    d.exec("playhead.set", json!({"seconds": 600}));
    d.ok("ui.click", json!({"id": "gfxTemplates.item.builtin:counter-count-up"}));
    d.ok("ui.click", json!({"id": "gfxTemplates.apply"}));
    d.frames(4);
    let clips = d.clips_named("Counter – Count Up");
    assert_eq!(clips.len(), 1, "counter applied once");
    let it = d.app().session.active_sequence().unwrap().find_item(filmcraft_project::ClipId(clips[0])).unwrap().1.clone();
    let indices = filmcraft_project::graphic::layer_indices(&it.effects);
    assert_eq!(indices.len(), 3, "caption, rule and counter layers");
    let counter = it
        .effects
        .iter()
        .find(|e| matches!(e.params.get("name").map(|p| &p.value), Some(filmcraft_project::ParamValue::Text(name)) if name == "Counter"))
        .expect("counter layer");
    let text = counter.params["text"].clone();
    assert!(text.keyframes.len() > 10, "the percentage counts through many keys");
    assert!(text.keyframes.iter().all(|key| key.interp == filmcraft_project::Interpolation::Hold));
    assert_eq!(text.value_at(filmcraft_time::Tick::from_seconds_f64(1.0)), filmcraft_project::ParamValue::Text("50%".into()));
}

#[test]
fn template_properties_groups_choices_presets_and_reset() {
    let mut d = Driver::demo("v2");
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.ok("ui.menu.invoke", json!({"id": "window.panel.EssentialGraphics"}));
    d.ok("ui.set", json!({"gfxTemplates": {"tab": "browse", "browser": {"filter": "slab"}}}));
    d.frames(4);
    assert_eq!(d.ids("gfxTemplates.item."), vec!["gfxTemplates.item.builtin:lower-third-slab"]);
    d.exec("playhead.set", json!({"seconds": 300}));
    d.ok("ui.click", json!({"id": "gfxTemplates.item.builtin:lower-third-slab"}));
    d.ok("ui.click", json!({"id": "gfxTemplates.apply"}));
    d.frames(3);
    let clips = d.clips_named("Lower Third – Slab");
    assert_eq!(clips.len(), 1, "applied once");
    let clip = clips[0];
    d.ok("ui.set", json!({"gfxTemplates": {"tab": "edit", "browser": {"filter": ""}}}));
    d.frames(3);
    // controls are grouped under collapsible headings
    let groups = d.ids("gfxTemplates.group.");
    assert!(groups.contains(&"gfxTemplates.group.text".to_string()), "{groups:?}");
    assert!(groups.contains(&"gfxTemplates.group.colors".to_string()), "{groups:?}");
    let controls = d.ids("gfxTemplates.control.");
    assert!(controls.contains(&"gfxTemplates.control.slab_color".to_string()), "{controls:?}");
    assert!(controls.contains(&"gfxTemplates.control.name_align".to_string()), "{controls:?}");
    d.shot("templates-v2-edit");
    // collapsing Colors hides its controls; expanding shows them again
    d.ok("ui.click", json!({"id": "gfxTemplates.group.colors"}));
    d.frames(2);
    assert!(!d.ids("gfxTemplates.control.").contains(&"gfxTemplates.control.slab_color".to_string()));
    assert!(d.ids("gfxTemplates.control.").contains(&"gfxTemplates.control.name".to_string()));
    d.ok("ui.click", json!({"id": "gfxTemplates.group.colors"}));
    d.frames(2);
    assert!(d.ids("gfxTemplates.control.").contains(&"gfxTemplates.control.slab_color".to_string()));

    // picking a preset from the list applies it in one step
    d.ok("ui.click", json!({"id": "gfxTemplates.preset"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "gfxTemplates.preset.midnight"}));
    d.frames(3);
    let ctl = d.exec("graphics.template.controls", json!({"clip": clip}));
    assert_eq!(ctl["preset"], "midnight", "{ctl}");
    let value = |ctl: &serde_json::Value, id: &str| ctl["controls"].as_array().unwrap().iter().find(|c| c["id"] == id).unwrap()["value"].clone();
    assert_eq!(value(&ctl, "slab_color"), "#111827", "{ctl}");

    // choosing an option in the choice control edits the layer
    d.ok("ui.click", json!({"id": "gfxTemplates.control.name_align"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "gfxTemplates.control.name_align.1"}));
    d.frames(3);
    let graphic = d.exec("graphics.list", json!({"clip": clip}));
    assert_eq!(value(&d.exec("graphics.template.controls", json!({"clip": clip})), "name_align"), 1);
    assert!(graphic["layers"].as_array().unwrap().iter().any(|l| l["name"] == "Name" || l["text"] == "Alex Morgan"), "{graphic}");

    // editing a control by hand turns the preset into Custom; Reset restores the defaults
    d.ok("ui.click", json!({"id": "gfxTemplates.control.name"}));
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.ok("ui.type", json!({"text": "Changed"}));
    d.frames(2);
    let ctl = d.exec("graphics.template.controls", json!({"clip": clip}));
    assert!(ctl["preset"].is_null(), "{ctl}");
    assert_eq!(value(&ctl, "name"), "Changed");
    d.ok("ui.click", json!({"id": "gfxTemplates.reset"}));
    d.frames(3);
    let ctl = d.exec("graphics.template.controls", json!({"clip": clip}));
    assert_eq!(value(&ctl, "name"), "Alex Morgan", "{ctl}");
    assert_eq!(value(&ctl, "slab_color"), "#1d4ed8", "{ctl}");
    assert_eq!(value(&ctl, "name_align"), 0, "{ctl}");
    assert!(ctl["preset"].is_null());
}

#[test]
fn browse_preset_and_style_palette_sections() {
    let mut d = Driver::demo("v2-extras");
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.ok("ui.menu.invoke", json!({"id": "window.panel.EssentialGraphics"}));
    d.ok("ui.set", json!({"gfxTemplates": {"tab": "browse", "browser": {"filter": "slab"}}}));
    d.frames(4);
    d.exec("playhead.set", json!({"seconds": 300}));
    d.ok("ui.click", json!({"id": "gfxTemplates.item.builtin:lower-third-slab"}));
    d.frames(2);
    // choose a preset in Browse before applying
    d.ok("ui.click", json!({"id": "gfxTemplates.browsePreset"}));
    d.frames(3);
    d.ok("ui.click", json!({"id": "gfxTemplates.browsePreset.midnight"}));
    d.frames(4);
    d.ok("ui.click", json!({"id": "gfxTemplates.apply"}));
    d.frames(4);
    let clips = d.clips_named("Lower Third – Slab");
    assert_eq!(clips.len(), 1, "applied once");
    let clip = clips[0];
    let ctl = d.exec("graphics.template.controls", json!({"clip": clip}));
    assert_eq!(ctl["preset"], "midnight", "{ctl}");

    // select the name layer: Graphic Styles and Linked Palette sections are shown
    d.ok("ui.set", json!({"gfxTemplates": {"tab": "edit", "browser": {"filter": ""}}}));
    d.exec("graphics.selectLayer", json!({"clip": clip, "layers": [2]}));
    d.frames(3);
    let ids = d.ids("graphics.styles.");
    assert!(ids.contains(&"graphics.styles.name".to_string()), "{ids:?}");
    assert!(ids.contains(&"graphics.styles.save".to_string()), "{ids:?}");
    let ids = d.ids("graphics.palettes.");
    assert!(ids.contains(&"graphics.palettes.name".to_string()), "{ids:?}");
    assert!(ids.contains(&"graphics.palettes.create".to_string()), "{ids:?}");
    d.shot("templates-v2-styles-palette");

    // save a style from the layer
    d.ok("ui.click", json!({"id": "graphics.styles.name"}));
    d.ok("ui.type", json!({"text": "Hero"}));
    d.ok("ui.click", json!({"id": "graphics.styles.save"}));
    d.frames(3);
    let styles = d.exec("graphics.styles.list", json!({}));
    assert_eq!(styles.as_array().unwrap().len(), 1, "{styles}");
    assert_eq!(styles[0]["name"], "Hero");
    assert_eq!(styles[0]["kind"], "text");

    // create a palette from the layer and link its colours
    d.ok("ui.click", json!({"id": "graphics.palettes.name"}));
    d.ok("ui.type", json!({"text": "Brand"}));
    d.ok("ui.click", json!({"id": "graphics.palettes.create"}));
    d.frames(4);
    let palettes = d.exec("graphics.palettes.list", json!({}));
    assert_eq!(palettes.as_array().unwrap().len(), 1, "{palettes}");
    assert_eq!(palettes[0]["name"], "Brand");
    assert!(palettes[0]["colors"].as_array().unwrap().iter().any(|c| c["id"] == "fill_color"), "{palettes}");
    let ids = d.ids("graphics.palettes.slot.");
    assert!(ids.contains(&"graphics.palettes.slot.fill_color".to_string()), "{ids:?}");
    // the layer now follows the palette
    let graphic = d.exec("graphics.list", json!({"clip": clip}));
    assert!(graphic["layers"].as_array().unwrap().iter().any(|l| l["name"] == "Brand" || l["kind"] == "text"), "{graphic}");
    d.shot("templates-v2-palette-created");
}

/// A placed template saves its current values as a preset from Template Properties, and a style
/// chosen in the Graphic Styles panel applies to every selected layer of the graphic.
#[test]
fn saved_template_presets_and_styles_apply_to_selected_layers() {
    let mut d = Driver::demo("v2-ui-multi");
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.ok("ui.menu.invoke", json!({"id": "window.panel.EssentialGraphics"}));
    d.ok("ui.set", json!({"gfxTemplates": {"tab": "browse", "browser": {"filter": "slab"}}}));
    d.frames(4);
    d.exec("playhead.set", json!({"seconds": 300}));
    d.ok("ui.click", json!({"id": "gfxTemplates.item.builtin:lower-third-slab"}));
    d.ok("ui.click", json!({"id": "gfxTemplates.apply"}));
    d.frames(3);
    let clip = d.clips_named("Lower Third – Slab")[0];
    d.ok("ui.set", json!({"gfxTemplates": {"tab": "edit", "browser": {"filter": ""}}}));
    d.exec("graphics.selectLayer", json!({"clip": clip, "layers": [2]}));
    d.frames(3);
    assert!(d.has("gfxTemplates.presetName"), "Preset name field is in Template Properties");
    assert!(d.has("gfxTemplates.savePreset"), "Save Preset button is in Template Properties");
    d.ok("ui.click", json!({"id": "gfxTemplates.presetName"}));
    d.ok("ui.type", json!({"text": "Saved Look"}));
    d.ok("ui.click", json!({"id": "gfxTemplates.savePreset"}));
    d.frames(3);
    let ctl = d.exec("graphics.template.controls", json!({"clip": clip}));
    assert!(ctl["presets"].as_array().unwrap().iter().any(|p| p["id"] == "saved-look"), "{ctl}");
    assert_eq!(ctl["preset"], "saved-look", "saving the preset makes it active");
    assert_eq!(d.ok("ui.elements", json!({"prefix": "gfxTemplates.presetName"})).as_array().unwrap()[0]["value"], json!(""), "the name field clears");

    // A text graphic with two layers: select both and apply a style from the Graphic Styles panel.
    d.exec("playhead.set", json!({"seconds": 300}));
    let first = d.exec("graphics.newText", json!({"text": "One"}));
    let clip2 = first["clip"].as_u64().unwrap();
    d.exec("graphics.newText", json!({"clip": clip2, "text": "Two"}));
    d.exec("graphics.styles.save", json!({"clip": clip2, "layer": 0, "name": "Multi UI", "params": {"fill_color": "#00ff00", "size": 33}}));
    d.ok("ui.menu.invoke", json!({"id": "window.panel.GraphicStyles"}));
    d.exec("graphics.selectLayer", json!({"clip": clip2, "layers": [0, 1]}));
    d.frames(4);
    d.ok("ui.click", json!({"id": "graphicStyles.select"}));
    d.frames(3);
    d.ok("ui.click", json!({"id": "graphicStyles.select.multi-ui"}));
    d.frames(4);
    let item = d.app().session.active_sequence().unwrap().find_item(filmcraft_project::ClipId(clip2)).unwrap().1.clone();
    let indices = filmcraft_project::graphic::layer_indices(&item.effects);
    assert_eq!(indices.len(), 2, "both text layers are present");
    for (i, &ei) in indices.iter().enumerate() {
        let effect = &item.effects[ei];
        assert_eq!(effect.params["size"].value, filmcraft_project::ParamValue::Float(33.0), "layer {i} got the style size");
        assert!(
            matches!(effect.params["fill_color"].value, filmcraft_project::ParamValue::Color(c) if c[1] > 0.9 && c[0] < 0.1),
            "layer {i} got the style colour"
        );
    }
}

/// Properties ▸ Text Animation lists the built-in presets, shows the direction only for Slide,
/// applies the preset as editable keyframes and clears every animation on the layer.
#[test]
fn text_animation_presets_apply_from_properties_and_clear() {
    let mut d = Driver::demo("text-anim-ui");
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.ok("ui.menu.invoke", json!({"id": "window.panel.EssentialGraphics"}));
    d.ok("ui.set", json!({"gfxTemplates": {"tab": "edit", "browser": {"filter": ""}}}));
    d.exec("playhead.set", json!({"seconds": 300}));
    let created = d.exec("graphics.newText", json!({"text": "Animated Title"}));
    let clip = created["clip"].as_u64().unwrap();
    d.exec("graphics.selectLayer", json!({"clip": clip, "layers": [0]}));
    d.frames(4);
    for id in [
        "graphics.section.TextAnimation",
        "graphics.animation.preset",
        "graphics.animation.duration",
        "graphics.animation.delay",
        "graphics.animation.easing",
        "graphics.animation.apply",
        "graphics.animation.clear",
    ] {
        assert!(d.has(id), "{id} is in Text Animation");
    }
    assert!(!d.has("graphics.animation.direction"), "Fade In has no direction");
    d.ok("ui.click", json!({"id": "graphics.animation.preset"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "graphics.animation.preset.slide-in"}));
    d.frames(3);
    assert!(d.has("graphics.animation.direction"), "Slide In shows the direction");
    d.ok("ui.click", json!({"id": "graphics.animation.apply"}));
    d.frames(4);
    let item = |d: &mut Driver| d.app().session.active_sequence().unwrap().find_item(filmcraft_project::ClipId(clip)).unwrap().1.clone();
    let it = item(&mut d);
    let indices = filmcraft_project::graphic::layer_indices(&it.effects);
    let position = it.effects[indices[0]].params["position"].clone();
    assert_eq!(position.keyframes.len(), 2, "Slide In writes two position keys");
    assert!(position.is_animated());
    assert_eq!(position.keyframes[0].interp, filmcraft_project::Interpolation::EaseOut, "easeInOut slows the start");
    assert_eq!(position.keyframes[1].interp, filmcraft_project::Interpolation::EaseIn, "easeInOut slows the end");

    d.ok("ui.click", json!({"id": "graphics.animation.preset"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "graphics.animation.preset.typewriter"}));
    d.frames(3);
    assert!(!d.has("graphics.animation.direction"), "Typewriter has no direction");
    d.ok("ui.click", json!({"id": "graphics.animation.apply"}));
    d.frames(4);
    let it = item(&mut d);
    let indices = filmcraft_project::graphic::layer_indices(&it.effects);
    let text = it.effects[indices[0]].params["text"].clone();
    assert!(text.keyframes.len() > 2, "Typewriter writes reveal keys");
    assert!(text.keyframes.iter().all(|key| key.interp == filmcraft_project::Interpolation::Hold));
    assert!(matches!(text.value_at(filmcraft_time::Tick::ZERO), filmcraft_project::ParamValue::Text(value) if value.is_empty()));

    d.ok("ui.click", json!({"id": "graphics.animation.preset"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "graphics.animation.preset.zoom-blur-in"}));
    d.frames(3);
    assert!(!d.has("graphics.animation.direction"), "Zoom Blur In has no direction");
    d.ok("ui.click", json!({"id": "graphics.animation.apply"}));
    d.frames(4);
    let it = item(&mut d);
    let indices = filmcraft_project::graphic::layer_indices(&it.effects);
    let blur = it.effects[indices[0]].params["blur"].clone();
    assert_eq!(blur.keyframes.len(), 2, "Zoom Blur In writes two blur keys");
    assert!(matches!(blur.value_at(filmcraft_time::Tick::ZERO), filmcraft_project::ParamValue::Float(value) if value > 0.0));

    d.ok("ui.click", json!({"id": "graphics.animation.clear"}));
    d.frames(4);
    let it = item(&mut d);
    let indices = filmcraft_project::graphic::layer_indices(&it.effects);
    assert!(it.effects[indices[0]].params.values().all(|param| !param.is_animated()), "Clear Animation removes the keyframes");
}

/// A text animation configuration saved from Properties is listed, applies its keyframes and can
/// be deleted from the same section.
#[test]
fn text_animation_custom_preset_saves_applies_and_deletes() {
    let mut d = Driver::demo("text-anim-custom");
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.ok("ui.menu.invoke", json!({"id": "window.panel.EssentialGraphics"}));
    d.ok("ui.set", json!({"gfxTemplates": {"tab": "edit", "browser": {"filter": ""}}}));
    d.exec("playhead.set", json!({"seconds": 300}));
    let created = d.exec("graphics.newText", json!({"text": "Custom Title"}));
    let clip = created["clip"].as_u64().unwrap();
    d.exec("graphics.selectLayer", json!({"clip": clip, "layers": [0]}));
    d.frames(4);
    d.ok("ui.click", json!({"id": "graphics.animation.preset"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "graphics.animation.preset.slide-in"}));
    d.frames(3);
    d.ok("ui.click", json!({"id": "graphics.animation.presetName"}));
    d.ok("ui.type", json!({"text": "My Slide"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "graphics.animation.savePreset"}));
    d.frames(4);
    let list = d.exec("graphics.animation.list", json!({}));
    let custom = list.as_array().unwrap().iter().find(|preset| preset["name"] == "My Slide").expect("custom preset listed").clone();
    assert_eq!(custom["custom"], json!(true));
    assert_eq!(custom["basedOn"], json!("slide-in"));
    let id = custom["id"].as_str().unwrap().to_string();
    d.ok("ui.click", json!({"id": "graphics.animation.apply"}));
    d.frames(4);
    let it = d.app().session.active_sequence().unwrap().find_item(filmcraft_project::ClipId(clip)).unwrap().1.clone();
    let indices = filmcraft_project::graphic::layer_indices(&it.effects);
    let position = it.effects[indices[0]].params["position"].clone();
    assert_eq!(position.keyframes.len(), 2, "the custom preset applies slide keyframes");
    d.ok("ui.click", json!({"id": "graphics.animation.deletePreset"}));
    d.frames(4);
    let list = d.exec("graphics.animation.list", json!({}));
    assert!(!list.as_array().unwrap().iter().any(|preset| preset["id"] == id), "the custom preset is removed");
    assert!(d.app().session.animation_presets.all().is_empty());
}

/// The keyframe builder saves a track as a free keyframe preset, selects it, applies its keys and
/// deletes it through the custom preset control.
#[test]
fn text_animation_builder_saves_and_applies_keyframe_preset() {
    let mut d = Driver::demo("text-anim-builder");
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.ok("ui.menu.invoke", json!({"id": "window.panel.EssentialGraphics"}));
    d.ok("ui.set", json!({"gfxTemplates": {"tab": "edit", "browser": {"filter": ""}}}));
    d.exec("playhead.set", json!({"seconds": 300}));
    let created = d.exec("graphics.newText", json!({"text": "Built Title"}));
    let clip = created["clip"].as_u64().unwrap();
    d.exec("graphics.selectLayer", json!({"clip": clip, "layers": [0]}));
    d.frames(4);
    d.ok(
        "ui.set",
        json!({"gfxTemplates": {
            "animation_preset_name": "My Builder Fade",
            "animation_builder_parameter": "opacity",
            "animation_builder_easing": "linear",
            "animation_builder_placement": "start",
            "animation_builder_keys": [
                {"time": 0.0, "value": {"kind": "float", "value": 0.0}},
                {"time": 0.5, "value": {"kind": "float", "value": 100.0}}
            ],
            "animation_builder_tracks": []
        }}),
    );
    d.frames(3);
    d.ok("ui.click", json!({"id": "graphics.animation.builder.addTrack"}));
    d.frames(3);
    d.ok("ui.click", json!({"id": "graphics.animation.builder.savePreset"}));
    d.frames(4);
    let list = d.exec("graphics.animation.list", json!({}));
    let custom = list.as_array().unwrap().iter().find(|preset| preset["name"] == "My Builder Fade").expect("builder preset listed").clone();
    assert_eq!(custom["keyframed"], json!(true));
    assert_eq!(custom["parameters"], json!(["opacity"]));
    assert_eq!(custom["durationSeconds"], json!(0.5));
    let id = custom["id"].as_str().unwrap().to_string();
    assert_eq!(d.app().ui.gfx_templates.animation_preset, id);
    d.ok("ui.click", json!({"id": "graphics.animation.apply"}));
    d.frames(4);
    let it = d.app().session.active_sequence().unwrap().find_item(filmcraft_project::ClipId(clip)).unwrap().1.clone();
    let indices = filmcraft_project::graphic::layer_indices(&it.effects);
    let opacity = it.effects[indices[0]].params["opacity"].clone();
    assert_eq!(opacity.keyframes.len(), 2);
    assert_eq!(opacity.keyframes[0].interp, filmcraft_project::Interpolation::Linear);
    assert_eq!(opacity.keyframes[0].value, filmcraft_project::ParamValue::Float(0.0));
    assert_eq!(opacity.keyframes[1].value, filmcraft_project::ParamValue::Float(100.0));
    d.ok("ui.click", json!({"id": "graphics.animation.deletePreset"}));
    d.frames(4);
    let list = d.exec("graphics.animation.list", json!({}));
    assert!(!list.as_array().unwrap().iter().any(|preset| preset["id"] == id), "the builder preset is removed");
    assert!(d.app().session.animation_presets.all().is_empty());
}

/// A saved keyframe preset loads into the builder, its track is edited with a per-key curve and saved
/// under the same name (same id), replacing the stored preset.
#[test]
fn text_animation_builder_loads_edits_and_resaves_keyframe_preset() {
    let mut d = Driver::demo("text-anim-edit");
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.ok("ui.menu.invoke", json!({"id": "window.panel.EssentialGraphics"}));
    d.ok("ui.set", json!({"gfxTemplates": {"tab": "edit", "browser": {"filter": ""}}}));
    d.exec("playhead.set", json!({"seconds": 300}));
    let created = d.exec("graphics.newText", json!({"text": "Editable Title"}));
    let clip = created["clip"].as_u64().unwrap();
    d.exec("graphics.selectLayer", json!({"clip": clip, "layers": [0]}));
    d.frames(4);
    let saved = d.exec(
        "graphics.animation.savePreset",
        json!({
            "name": "Editable Fade",
            "duration": 1.5,
            "delay": 0.25,
            "placement": "end",
            "easing": "linear",
            "tracks": [
                {"parameter": "opacity", "easing": "linear", "keys": [
                    {"time": 0.0, "value": 0.0, "easing": "easeInOut"},
                    {"time": 1.0, "value": 100.0}
                ]},
                {"parameter": "position", "easing": "linear", "keys": [
                    {"time": 0.0, "value": [500.0, 300.0]},
                    {"time": 1.0, "value": [500.0, 500.0]}
                ]}
            ]
        }),
    );
    let id = saved["preset"]["id"].as_str().unwrap().to_string();
    d.ok("ui.set", json!({"gfxTemplates": {"animation_preset": id, "animation_builder_tracks": []}}));
    d.frames(4);
    d.ok("ui.click", json!({"id": "graphics.animation.builder.loadPreset"}));
    d.frames(4);
    {
        let builder = &d.app().ui.gfx_templates;
        assert_eq!(builder.animation_preset_name, "Editable Fade");
        assert_eq!(builder.animation_builder_duration, 1.5);
        assert_eq!(builder.animation_delay, 0.25);
        assert_eq!(builder.animation_builder_placement, "end");
        assert_eq!(builder.animation_builder_tracks.len(), 2);
        assert!(builder.animation_builder_keys.is_empty());
        assert_eq!(builder.animation_builder_tracks[0].keys[0].easing.as_deref(), Some("easeInOut"));
    }
    d.ok("ui.click", json!({"id": "graphics.animation.builder.editTrack.0"}));
    d.frames(4);
    {
        let builder = &d.app().ui.gfx_templates;
        assert_eq!(builder.animation_builder_parameter, "opacity");
        assert_eq!(builder.animation_builder_keys.len(), 2);
        assert_eq!(builder.animation_builder_tracks.len(), 1);
    }
    d.ok(
        "ui.set",
        json!({"gfxTemplates": {
            "animation_builder_keys": [
                {"time": 0.0, "value": {"kind": "float", "value": 20.0}, "easing": "hold"},
                {"time": 0.75, "value": {"kind": "float", "value": 80.0}}
            ],
            "animation_builder_easing": "linear"
        }}),
    );
    d.frames(3);
    d.ok("ui.click", json!({"id": "graphics.animation.builder.addTrack"}));
    d.frames(3);
    d.ok("ui.click", json!({"id": "graphics.animation.builder.savePreset"}));
    d.frames(4);
    let list = d.exec("graphics.animation.list", json!({}));
    let entries = list.as_array().unwrap();
    let edited = entries.iter().find(|preset| preset["id"] == id).expect("same preset replaced by name");
    assert_eq!(edited["name"], json!("Editable Fade"));
    assert_eq!(edited["durationSeconds"], json!(1.5));
    assert_eq!(edited["delaySeconds"], json!(0.25));
    assert_eq!(edited["placement"], json!("end"));
    assert_eq!(edited["parameters"], json!(["position", "opacity"]));
    assert_eq!(edited["tracks"][1]["keys"][0]["easing"], json!("hold"));
    assert_eq!(edited["tracks"][1]["keys"][0]["value"], json!(20.0));
    assert_eq!(entries.iter().filter(|preset| preset["name"] == "Editable Fade").count(), 1);
    assert_eq!(d.app().session.animation_presets.all().len(), 1);
    d.ok("ui.click", json!({"id": "graphics.animation.apply"}));
    d.frames(4);
    let it = d.app().session.active_sequence().unwrap().find_item(filmcraft_project::ClipId(clip)).unwrap().1.clone();
    let indices = filmcraft_project::graphic::layer_indices(&it.effects);
    let opacity = it.effects[indices[0]].params["opacity"].clone();
    assert_eq!(opacity.keyframes.len(), 2);
    assert_eq!(opacity.keyframes[0].interp, filmcraft_project::Interpolation::Hold);
}

/// The builder saves Source Text, choice and boolean tracks as hold keys, applies them and loads
/// them back with their typed values.
#[test]
fn text_animation_builder_saves_source_text_choice_and_bool_presets() {
    let mut d = Driver::demo("text-anim-hold");
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.ok("ui.menu.invoke", json!({"id": "window.panel.EssentialGraphics"}));
    d.ok("ui.set", json!({"gfxTemplates": {"tab": "edit", "browser": {"filter": ""}}}));
    d.exec("playhead.set", json!({"seconds": 300}));
    let created = d.exec("graphics.newText", json!({"text": "Hold Title"}));
    let clip = created["clip"].as_u64().unwrap();
    d.exec("graphics.selectLayer", json!({"clip": clip, "layers": [0]}));
    d.frames(4);
    let set_builder = |d: &mut Driver, parameter: &str, keys: serde_json::Value| {
        d.ok(
            "ui.set",
            json!({"gfxTemplates": {
                "animation_preset_name": "Hold Reveal",
                "animation_builder_parameter": parameter,
                "animation_builder_easing": "linear",
                "animation_builder_placement": "start",
                "animation_builder_keys": keys,
                "animation_builder_tracks": []
            }}),
        );
        d.frames(3);
        d.ok("ui.click", json!({"id": "graphics.animation.builder.addTrack"}));
        d.frames(3);
    };
    set_builder(
        &mut d,
        "text",
        json!([
            {"time": 0.0, "value": {"kind": "text", "value": ""}},
            {"time": 0.5, "value": {"kind": "text", "value": "Hold"}},
            {"time": 1.0, "value": {"kind": "text", "value": "Hold Title"}}
        ]),
    );
    {
        let builder = &mut d.app().ui.gfx_templates;
        builder.animation_builder_tracks.extend(vec![
            filmcraft_ui_egui::panels::graphics_templates::AnimationBuilderTrack {
                parameter: "glyph_anim".into(),
                easing: "linear".into(),
                keys: vec![
                    filmcraft_ui_egui::panels::graphics_templates::AnimationBuilderKey {
                        time: 0.0,
                        value: filmcraft_ui_egui::panels::graphics_templates::AnimationBuilderValue::Choice { value: "None".into() },
                        easing: None,
                    },
                    filmcraft_ui_egui::panels::graphics_templates::AnimationBuilderKey {
                        time: 0.5,
                        value: filmcraft_ui_egui::panels::graphics_templates::AnimationBuilderValue::Choice { value: "Cascade".into() },
                        easing: None,
                    },
                ],
            },
            filmcraft_ui_egui::panels::graphics_templates::AnimationBuilderTrack {
                parameter: "underline".into(),
                easing: "linear".into(),
                keys: vec![
                    filmcraft_ui_egui::panels::graphics_templates::AnimationBuilderKey {
                        time: 0.0,
                        value: filmcraft_ui_egui::panels::graphics_templates::AnimationBuilderValue::Bool { value: false },
                        easing: None,
                    },
                    filmcraft_ui_egui::panels::graphics_templates::AnimationBuilderKey {
                        time: 0.5,
                        value: filmcraft_ui_egui::panels::graphics_templates::AnimationBuilderValue::Bool { value: true },
                        easing: None,
                    },
                ],
            },
        ]);
    }
    d.frames(3);
    d.ok("ui.click", json!({"id": "graphics.animation.builder.savePreset"}));
    d.frames(4);
    let list = d.exec("graphics.animation.list", json!({}));
    let custom = list.as_array().unwrap().iter().find(|preset| preset["name"] == "Hold Reveal").expect("builder preset listed").clone();
    assert_eq!(custom["keyframed"], json!(true));
    assert_eq!(custom["textOnly"], json!(true));
    assert_eq!(custom["parameters"], json!(["text", "glyph_anim", "underline"]));
    assert_eq!(custom["tracks"][0]["keys"][2]["value"], json!("Hold Title"));
    assert_eq!(custom["tracks"][1]["keys"][1]["value"], json!("Cascade"));
    assert_eq!(custom["tracks"][2]["keys"][1]["value"], json!(true));
    let id = custom["id"].as_str().unwrap().to_string();
    d.ok("ui.click", json!({"id": "graphics.animation.apply"}));
    d.frames(4);
    let it = d.app().session.active_sequence().unwrap().find_item(filmcraft_project::ClipId(clip)).unwrap().1.clone();
    let indices = filmcraft_project::graphic::layer_indices(&it.effects);
    let layer = &it.effects[indices[0]];
    let text = &layer.params["text"];
    assert_eq!(text.keyframes.len(), 3);
    assert!(text.keyframes.iter().all(|key| key.interp == filmcraft_project::Interpolation::Linear), "Source Text follows the builder's linear curve");
    assert_eq!(text.text_interpolation, filmcraft_project::keyframe::TextInterpolation::Characters);
    assert_eq!(text.keyframes[1].value, filmcraft_project::ParamValue::Text("Hold".into()));
    let between = filmcraft_time::Tick((text.keyframes[0].time.0 + text.keyframes[1].time.0) / 2);
    assert!(matches!(text.value_at(between), filmcraft_project::ParamValue::Text(t) if !t.is_empty() && t != "Hold"));
    let glyph = &layer.params["glyph_anim"];
    assert_eq!(glyph.keyframes.len(), 2);
    assert_eq!(glyph.keyframes[0].value, filmcraft_project::ParamValue::Choice(0));
    assert_eq!(glyph.keyframes[1].value, filmcraft_project::ParamValue::Choice(1));
    assert!(glyph.keyframes.iter().all(|key| key.interp == filmcraft_project::Interpolation::Hold));
    let underline = &layer.params["underline"];
    assert_eq!(underline.keyframes[1].value, filmcraft_project::ParamValue::Bool(true));
    assert!(underline.keyframes.iter().all(|key| key.interp == filmcraft_project::Interpolation::Hold));

    d.ok("ui.set", json!({"gfxTemplates": {"animation_preset": id, "animation_builder_tracks": []}}));
    d.frames(4);
    d.ok("ui.click", json!({"id": "graphics.animation.builder.loadPreset"}));
    d.frames(4);
    let tracks = &d.app().ui.gfx_templates.animation_builder_tracks;
    assert_eq!(tracks.len(), 3);
    assert_eq!(tracks[0].keys[2].value, filmcraft_ui_egui::panels::graphics_templates::AnimationBuilderValue::Text { value: "Hold Title".into() });
    assert_eq!(tracks[1].keys[1].value, filmcraft_ui_egui::panels::graphics_templates::AnimationBuilderValue::Choice { value: "Cascade".into() });
    assert_eq!(tracks[2].keys[1].value, filmcraft_ui_egui::panels::graphics_templates::AnimationBuilderValue::Bool { value: true });
}

/// The template library, Graphic Styles and Palettes are independent dockable panels: they open
/// from the Window menu, work on their own, and float/dock like every other panel.
#[test]
fn templates_styles_and_palettes_are_dockable_panels() {
    use filmcraft_ui_egui::dock::PanelKind;
    let mut d = Driver::demo("dockable");
    let menu = d.ok("ui.menu.list", json!({}));
    let window: Vec<String> =
        menu.as_array().unwrap().iter().filter_map(|m| m["id"].as_str()).filter(|id| id.starts_with("window.panel.")).map(str::to_string).collect();
    for id in ["window.panel.GraphicTemplates", "window.panel.GraphicStyles", "window.panel.GraphicPalettes"] {
        assert!(window.iter().any(|w| w == id), "{id} not in Window: {window:?}");
    }
    d.ok("ui.set", json!({"workspace": "All Panels"}));
    d.frames(4);
    for tab in ["GraphicTemplates", "GraphicStyles", "GraphicPalettes"] {
        assert!(d.has(&format!("panel.tab.{tab}")), "{tab} is a visible tab in All Panels");
    }
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.exec("playhead.set", json!({"seconds": 300}));
    d.ok("ui.set", json!({"gfxTemplates": {"browser": {"filter": "slab"}}}));
    d.ok("ui.menu.invoke", json!({"id": "window.panel.GraphicTemplates"}));
    d.frames(4);
    assert!(d.has("panel.tab.GraphicTemplates"), "Templates panel tab");
    let items = d.ids("graphicTemplates.item.");
    assert!(items.contains(&"graphicTemplates.item.builtin:lower-third-slab".to_string()), "{items:?}");
    d.ok("ui.click", json!({"id": "graphicTemplates.item.builtin:lower-third-slab"}));
    d.ok("ui.click", json!({"id": "graphicTemplates.apply"}));
    d.frames(3);
    let clip = d.clips_named("Lower Third – Slab")[0];
    d.exec("graphics.selectLayer", json!({"clip": clip, "layers": [2]}));
    d.ok("ui.set", json!({"gfxTemplates": {"browser": {"filter": ""}}}));

    d.ok("ui.menu.invoke", json!({"id": "window.panel.GraphicStyles"}));
    d.frames(3);
    assert!(d.has("panel.tab.GraphicStyles"), "Graphic Styles panel tab");
    assert!(d.ids("graphicStyles.").contains(&"graphicStyles.name".to_string()));
    d.ok("ui.click", json!({"id": "graphicStyles.name"}));
    d.ok("ui.type", json!({"text": "Dock Hero"}));
    d.ok("ui.click", json!({"id": "graphicStyles.save"}));
    d.frames(3);
    let styles = d.exec("graphics.styles.list", json!({}));
    assert!(styles.as_array().unwrap().iter().any(|s| s["name"] == "Dock Hero"), "{styles}");

    d.ok("ui.menu.invoke", json!({"id": "window.panel.GraphicPalettes"}));
    d.frames(3);
    assert!(d.has("panel.tab.GraphicPalettes"), "Palettes panel tab");
    assert!(d.ids("graphicPalettes.").contains(&"graphicPalettes.name".to_string()));
    d.ok("ui.click", json!({"id": "graphicPalettes.name"}));
    d.ok("ui.type", json!({"text": "Dock Brand"}));
    d.ok("ui.click", json!({"id": "graphicPalettes.create"}));
    d.frames(3);
    let palettes = d.exec("graphics.palettes.list", json!({}));
    assert!(palettes.as_array().unwrap().iter().any(|p| p["name"] == "Dock Brand"), "{palettes}");

    // float then dock the Templates panel next to the Program monitor
    d.ok("ui.menu.invoke", json!({"id": "window.floatPanel", "params": {"panel": "GraphicTemplates", "rect": [80, 90, 420, 300]}}));
    d.frames(2);
    assert!(d.app().ui.dock.floating.iter().any(|g| g.panels().any(|p| *p == PanelKind::GraphicTemplates)), "Templates floats");
    d.ok("ui.menu.invoke", json!({"id": "window.dockPanel", "params": {"panel": "GraphicTemplates", "anchor": "Program", "zone": "right"}}));
    d.frames(2);
    assert!(!d.app().ui.dock.floating.iter().any(|g| g.panels().any(|p| *p == PanelKind::GraphicTemplates)), "Templates docked again");
    assert!(d.app().ui.dock.contains(&PanelKind::GraphicTemplates));

    // with no selected layer the style panel still lists styles and enables Remove, while Save Style is disabled
    d.exec("graphics.selectLayer", json!({"clip": clip, "layers": []}));
    d.ok("ui.menu.invoke", json!({"id": "window.panel.GraphicStyles"}));
    d.frames(3);
    let ids = d.ids("graphicStyles.");
    assert!(ids.contains(&"graphicStyles.select".to_string()), "{ids:?}");
    assert!(ids.contains(&"graphicStyles.remove".to_string()), "{ids:?}");
    let save = d.ok("ui.elements", json!({"prefix": "graphicStyles.save"}));
    let save = save.as_array().unwrap().iter().find(|e| e["id"] == json!("graphicStyles.save")).expect("Save Style button");
    assert_eq!(save["enabled"], json!(false), "{save}");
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
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "control.0.group", "value": "Headlines"}));
    d.ok("ui.click", json!({"id": "exportTemplate.ok"}));
    d.frames(3);
    let list = d.exec("graphics.template.list", json!({"source": "user"}));
    assert_eq!(list[0]["name"], "UI Title", "{list}");
    assert_eq!(list[0]["controls"][0]["kind"], "text");
    assert_eq!(list[0]["controls"][0]["name"], "Title text");
    assert_eq!(list[0]["controls"][0]["group"], "Headlines");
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

/// The animation builder on a shape layer edits a curve-valued parameter (Path Points), adding
/// and removing control points; the saved custom preset applies and morphs the shape's points.
#[test]
fn shape_layer_animation_builder_edits_curve_keyframes() {
    use filmcraft_ui_egui::panels::graphics_templates::AnimationBuilderValue;
    let mut d = Driver::demo("shape-curve-builder");
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.ok("ui.menu.invoke", json!({"id": "window.panel.EssentialGraphics"}));
    d.ok("ui.set", json!({"gfxTemplates": {"tab": "edit", "browser": {"filter": ""}}}));
    d.exec("playhead.set", json!({"seconds": 300}));
    let shape = d.exec("graphics.newShape", json!({"shape": "path", "position": [500, 500], "points": [[-100.0, -50.0], [100.0, -50.0], [0.0, 80.0]]}))["clip"]
        .as_u64()
        .unwrap();
    d.exec("graphics.selectLayer", json!({"clip": shape, "layers": [0]}));
    d.frames(4);
    assert!(d.has("graphics.section.TextAnimation"), "shape layers show the animation section");
    assert!(d.has("graphics.section.TextAnimationBuilder"), "the builder is available on shape layers");
    d.ok(
        "ui.set",
        json!({"gfxTemplates": {
            "animation_preset_name": "Morph Builder",
            "animation_builder_parameter": "points",
            "animation_builder_easing": "linear",
            "animation_builder_placement": "start",
            "animation_builder_keys": [
                {"time": 0.0, "value": {"kind": "curve", "points": [[-100.0, -50.0], [100.0, -50.0], [0.0, 80.0]]}},
                {"time": 0.5, "value": {"kind": "curve", "points": [[-50.0, -100.0], [50.0, -100.0], [0.0, 100.0]]}}
            ],
            "animation_builder_tracks": []
        }}),
    );
    d.frames(4);
    for id in [
        "graphics.animation.builder.keyValue.0.point.0.x",
        "graphics.animation.builder.keyValue.0.point.0.y",
        "graphics.animation.builder.keyValue.1.point.2.x",
        "graphics.animation.builder.keyValue.0.addPoint",
        "graphics.animation.builder.easing",
    ] {
        assert!(d.has(id), "{id} is shown for curve keys");
    }
    assert!(d.has("graphics.animation.builder.keyCurve.1"), "curve keys show per-key curves");
    d.click("graphics.animation.builder.keyValue.0.addPoint");
    let point_count = |d: &mut Driver| match &d.app().ui.gfx_templates.animation_builder_keys[0].value {
        AnimationBuilderValue::Curve { points } => points.len(),
        other => panic!("expected curve value, got {other:?}"),
    };
    assert_eq!(point_count(&mut d), 4, "Add Point adds a control point");
    d.click("graphics.animation.builder.keyValue.0.point.3.remove");
    assert_eq!(point_count(&mut d), 3, "Remove point removes it");
    d.click("graphics.animation.builder.addTrack");
    d.click("graphics.animation.builder.savePreset");
    d.frames(4);
    let list = d.exec("graphics.animation.list", json!({}));
    let custom = list.as_array().unwrap().iter().find(|preset| preset["name"] == "Morph Builder").expect("builder curve preset listed").clone();
    assert_eq!(custom["keyframed"], json!(true));
    assert_eq!(custom["textOnly"], json!(false), "a shape curve preset applies to shape layers");
    assert_eq!(custom["parameters"], json!(["points"]));
    assert_eq!(custom["tracks"][0]["keys"][1]["value"], json!([[-50.0, -100.0], [50.0, -100.0], [0.0, 100.0]]));
    d.click("graphics.animation.builder.loadPreset");
    d.frames(4);
    {
        let builder = &d.app().ui.gfx_templates;
        assert_eq!(builder.animation_builder_tracks.len(), 1);
        match &builder.animation_builder_tracks[0].keys[0].value {
            AnimationBuilderValue::Curve { points } => assert_eq!(points, &vec![[-100.0, -50.0], [100.0, -50.0], [0.0, 80.0]]),
            other => panic!("loaded curve key, got {other:?}"),
        }
        assert_eq!(builder.animation_builder_tracks[0].keys[0].easing.as_deref(), None);
    }
    d.click("graphics.animation.apply");
    d.frames(4);
    let it = d.app().session.active_sequence().unwrap().find_item(filmcraft_project::ClipId(shape)).unwrap().1.clone();
    let indices = filmcraft_project::graphic::layer_indices(&it.effects);
    let points = it.effects[indices[0]].params["points"].clone();
    assert_eq!(points.keyframes.len(), 2);
    assert!(points.keyframes.iter().all(|key| key.interp == filmcraft_project::Interpolation::Linear));
    let span = points.keyframes[1].time - points.keyframes[0].time;
    match points.value_at(points.keyframes[0].time + filmcraft_time::Tick(span.0 / 2)) {
        filmcraft_project::ParamValue::Curve(curve) => {
            assert_eq!(curve.len(), 3);
            assert!((curve[0][0] + 75.0).abs() < 1e-3 && (curve[0][1] + 75.0).abs() < 1e-3, "{curve:?}");
            assert!((curve[2][1] - 90.0).abs() < 1e-3, "{curve:?}");
        }
        other => panic!("expected curve at midpoint, got {other:?}"),
    }
}

/// The animation builder edits a layer mask path (closed shape and vertex points with optional
/// tangents), saves it as a custom preset, reloads it and applies it to the layer's mask.
#[test]
fn animation_builder_edits_mask_path_keys() {
    use filmcraft_ui_egui::panels::graphics_templates::AnimationBuilderValue;
    let mut d = Driver::demo("mask-path-builder");
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.ok("ui.menu.invoke", json!({"id": "window.panel.EssentialGraphics"}));
    d.ok("ui.set", json!({"gfxTemplates": {"tab": "edit", "browser": {"filter": ""}}}));
    d.exec("playhead.set", json!({"seconds": 300}));
    let clip = d.exec("graphics.newText", json!({"text": "Masked Title", "position": [500, 500]}))["clip"].as_u64().unwrap();
    d.exec("masks.add", json!({"clip": clip, "effect": "graphic_text", "shape": "rectangle", "center": [200, 200], "size": [100, 80]}));
    d.exec("graphics.selectLayer", json!({"clip": clip, "layers": [0]}));
    d.frames(4);
    let path = |x: f64| {
        json!({"closed": true, "vertices": [
            {"p": [x, 100.0], "in": [-10.0, 0.0], "out": [10.0, 0.0]},
            {"p": [x + 200.0, 100.0]},
            {"p": [x + 100.0, 300.0]}
        ]})
    };
    d.ok(
        "ui.set",
        json!({"gfxTemplates": {
            "animation_preset_name": "Mask Slide",
            "animation_builder_parameter": "mask.0.path",
            "animation_builder_easing": "linear",
            "animation_builder_placement": "start",
            "animation_builder_keys": [
                {"time": 0.0, "value": {"kind": "path", "closed": true, "vertices": path(0.0)["vertices"]}},
                {"time": 0.5, "value": {"kind": "path", "closed": true, "vertices": path(100.0)["vertices"]}}
            ],
            "animation_builder_tracks": []
        }}),
    );
    d.frames(4);
    for id in [
        "graphics.animation.builder.keyValue.0.closed",
        "graphics.animation.builder.keyValue.0.vertex.0.x",
        "graphics.animation.builder.keyValue.0.vertex.0.y",
        "graphics.animation.builder.keyValue.0.vertex.0.in.x",
        "graphics.animation.builder.keyValue.0.vertex.0.in.y",
        "graphics.animation.builder.keyValue.0.vertex.0.out.x",
        "graphics.animation.builder.keyValue.0.vertex.0.out.y",
        "graphics.animation.builder.keyValue.1.vertex.2.x",
        "graphics.animation.builder.keyValue.0.addVertex",
        "graphics.animation.builder.keyValue.0.vertex.0.remove",
        "graphics.animation.builder.keyCurve.1",
    ] {
        assert!(d.has(id), "{id} is shown for mask path keys");
    }
    d.click("graphics.animation.builder.keyValue.0.vertex.0.in.x");
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.ok("ui.type", json!({"text": "-30"}));
    d.ok("ui.key", json!({"key": "Enter"}));
    d.frames(3);
    match &d.app().ui.gfx_templates.animation_builder_keys[0].value {
        AnimationBuilderValue::Path { vertices, .. } => assert_eq!(vertices[0].t_in, Some([-30.0, 0.0]), "the field edits the incoming tangent"),
        other => panic!("expected path value, got {other:?}"),
    }
    let vertices = |d: &mut Driver| match &d.app().ui.gfx_templates.animation_builder_keys[0].value {
        AnimationBuilderValue::Path { vertices, .. } => vertices.len(),
        other => panic!("expected path value, got {other:?}"),
    };
    d.click("graphics.animation.builder.keyValue.0.addVertex");
    assert_eq!(vertices(&mut d), 4, "Add Vertex adds a point");
    d.click("graphics.animation.builder.keyValue.0.vertex.3.remove");
    assert_eq!(vertices(&mut d), 3, "Remove vertex removes it");
    d.click("graphics.animation.builder.keyValue.0.closed");
    match &d.app().ui.gfx_templates.animation_builder_keys[0].value {
        AnimationBuilderValue::Path { closed, .. } => assert!(!closed, "Closed toggles the path"),
        other => panic!("expected path value, got {other:?}"),
    }
    d.click("graphics.animation.builder.keyValue.0.closed");
    d.click("graphics.animation.builder.addTrack");
    d.click("graphics.animation.builder.savePreset");
    d.frames(4);
    let list = d.exec("graphics.animation.list", json!({}));
    let custom = list.as_array().unwrap().iter().find(|preset| preset["name"] == "Mask Slide").expect("mask preset listed").clone();
    assert_eq!(custom["parameters"], json!(["mask.0.path"]));
    assert_eq!(custom["textOnly"], json!(false));
    assert_eq!(custom["tracks"][0]["keys"][1]["value"], path(100.0));
    assert_eq!(custom["tracks"][0]["keys"][0]["value"]["vertices"][0]["in"], json!([-30.0, 0.0]));
    d.click("graphics.animation.builder.loadPreset");
    d.frames(4);
    {
        let builder = &d.app().ui.gfx_templates;
        assert_eq!(builder.animation_builder_tracks.len(), 1);
        assert_eq!(builder.animation_builder_tracks[0].parameter, "mask.0.path");
        match &builder.animation_builder_tracks[0].keys[0].value {
            AnimationBuilderValue::Path { closed, vertices } => {
                assert!(*closed);
                assert_eq!(vertices.len(), 3);
                assert_eq!(vertices[0].t_in, Some([-30.0, 0.0]));
                assert_eq!(vertices[0].t_out, Some([10.0, 0.0]));
            }
            other => panic!("loaded path key, got {other:?}"),
        }
    }
    d.click("graphics.animation.apply");
    d.frames(4);
    let it = d.app().session.active_sequence().unwrap().find_item(filmcraft_project::ClipId(clip)).unwrap().1.clone();
    let indices = filmcraft_project::graphic::layer_indices(&it.effects);
    let mask = it.effects[indices[0]].masks[0].clone();
    assert_eq!(mask.path.keyframes.len(), 2);
    assert!(mask.path.keyframes.iter().all(|key| key.interp == filmcraft_project::Interpolation::Linear));
    let span = mask.path.keyframes[1].time - mask.path.keyframes[0].time;
    match mask.path.value_at(mask.path.keyframes[0].time + filmcraft_time::Tick(span.0 / 2)) {
        filmcraft_project::ParamValue::Path(shape) => {
            assert_eq!(shape.len(), 3);
            assert!((shape.vertices[0].p.x - 50.0).abs() < 1e-3 && (shape.vertices[0].p.y - 100.0).abs() < 1e-3, "{shape:?}");
            assert!((shape.vertices[0].t_in.x + 20.0).abs() < 1e-3, "incoming tangents interpolate: {shape:?}");
            assert!((shape.vertices[2].p.x - 150.0).abs() < 1e-3, "{shape:?}");
        }
        other => panic!("expected path at midpoint, got {other:?}"),
    }
}

/// A clip video effect (Opacity) takes mask path animation from the Keyframe Builder in the clip's
/// Properties inspector: choose the effect, build mask path keys, save and apply the preset, then
/// clear the mask animation.
#[test]
fn clip_effect_mask_animation_builder_saves_and_applies() {
    use filmcraft_ui_egui::panels::graphics_templates::AnimationBuilderValue;
    let mut d = Driver::demo("clip-mask-builder");
    d.ok("ui.panel.show", json!({"panel": "Properties"}));
    let seq = d.exec("sequence.inspect", json!({}));
    let clip = &seq["video"][0]["items"][0];
    let (id, start, duration) = (clip["clip"].as_u64().expect("clip id"), clip["start"].as_i64().expect("start"), clip["duration"].as_i64().expect("duration"));
    d.exec("playhead.set", json!({"time": start + duration / 2}));
    d.exec("timeline.select", json!({"clips": [id]}));
    let added = d.exec("masks.add", json!({"clip": id, "effect": "opacity", "shape": "rectangle", "center": [200, 200], "size": [100, 80]}));
    let effect = added["effect"].as_u64().expect("effect index");
    d.frames(4);
    assert!(d.has("graphics.animation.builder.effect"), "the clip effect selector is in Properties");
    assert!(d.has("properties.maskAnimation.clear"), "mask animation controls are in the Properties builder");
    let path = |x: f64| {
        json!({
            "kind": "path",
            "closed": true,
            "vertices": [
                {"p": [x, 100.0]},
                {"p": [x + 200.0, 100.0]},
                {"p": [x + 100.0, 300.0]}
            ]
        })
    };
    d.ok(
        "ui.set",
        json!({"gfxTemplates": {
            "animation_preset_name": "Clip Mask Slide",
            "animation_builder_effect": effect.to_string(),
            "animation_builder_parameter": "mask.0.path",
            "animation_builder_easing": "linear",
            "animation_builder_placement": "start",
            "animation_builder_keys": [
                {"time": 0.0, "value": path(0.0)},
                {"time": 0.5, "value": path(100.0)}
            ],
            "animation_builder_tracks": []
        }}),
    );
    d.frames(4);
    for id in [
        "graphics.animation.builder.keyValue.0.closed",
        "graphics.animation.builder.keyValue.0.vertex.0.x",
        "graphics.animation.builder.keyValue.1.vertex.2.y",
        "graphics.animation.builder.keyCurve.1",
    ] {
        assert!(d.has(id), "{id} is shown for the clip effect's mask keys");
    }
    match &d.app().ui.gfx_templates.animation_builder_keys[0].value {
        AnimationBuilderValue::Path { vertices, .. } => assert_eq!(vertices.len(), 3),
        other => panic!("expected a path value, got {other:?}"),
    }
    d.click("graphics.animation.builder.addTrack");
    d.click("graphics.animation.builder.savePreset");
    d.frames(4);
    let list = d.exec("graphics.animation.list", json!({}));
    let custom = list.as_array().unwrap().iter().find(|preset| preset["name"] == "Clip Mask Slide").expect("clip mask preset listed").clone();
    assert_eq!(custom["parameters"], json!(["mask.0.path"]));
    assert_eq!(custom["textOnly"], json!(false));
    d.click("properties.maskAnimation.apply");
    d.frames(4);
    let masks = d.exec("masks.list", json!({"clip": id}));
    assert_eq!(masks["masks"][0]["pathKeyframes"].as_array().map(Vec::len), Some(2), "apply wrote two mask path keys: {masks}");
    d.click("properties.maskAnimation.clear");
    d.frames(4);
    let masks = d.exec("masks.list", json!({"clip": id}));
    assert_eq!(masks["masks"][0]["pathKeyframes"].as_array().map(Vec::len), Some(0), "clear removed them: {masks}");
}
