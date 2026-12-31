//! Plug-in effects through the renderer: an instance saved before its plug-in gained parameters.

use std::sync::Arc;

use effectcraft_color::Label;
use effectcraft_effects::plugin::{EffectPlugin, PluginFrame, PluginManifest, PluginParam, PluginParamKind, PluginParams, register_plugin};
use effectcraft_project::build::{self, Ids};
use effectcraft_project::{Comp, GroupKind, ItemId, ItemKind, LayerSource, Project, Solid};
use effectcraft_time::{FrameRate, Tick};

/// Paints every pixel from its four parameters, so a frame shows what the plug-in read.
struct Painter {
    m: PluginManifest,
}

impl EffectPlugin for Painter {
    fn manifest(&self) -> &PluginManifest {
        &self.m
    }

    fn render(&self, frame: &mut PluginFrame, params: &PluginParams, _time: f64) -> Result<(), String> {
        let c = params.color("tint");
        // The point's x as a fraction of the frame width.
        let x = params.point("origin")[0] / f64::from(frame.width);
        let px = [params.f("gain") as f32, if params.b("enabled") { 0.25 } else { 0.0 }, c[2] as f32, 1.0];
        frame.pixels.fill(px);
        for p in frame.pixels.iter_mut() {
            p[3] = (x as f32).clamp(0.0, 1.0);
        }
        Ok(())
    }
}

fn manifest() -> PluginManifest {
    let param = |id: &str, name: &str, kind| PluginParam { id: id.into(), name: name.into(), group: String::new(), kind };
    let params = vec![
        param("gain", "Gain", PluginParamKind::Slider { default: 0.5, min: 0.0, max: 1.0, slider_min: None, slider_max: None, decimals: 2, integer: false }),
        param("enabled", "Enabled", PluginParamKind::Checkbox { default: true }),
        param("tint", "Tint", PluginParamKind::Color { default: [0.2, 0.4, 0.6, 1.0] }),
        param("origin", "Origin", PluginParamKind::Point { default: [0.5, 0.5] }),
    ];
    PluginManifest {
        api: 2,
        id: "org.test.render.new-params-4210".into(),
        name: "New Params".into(),
        category: "Test Plug-ins".into(),
        version: "2".into(),
        author: String::new(),
        description: String::new(),
        params,
    }
}

/// A white solid with one instance of the plug-in; `saved_before_the_parameters` drops every
/// parameter from the instance, as a project saved with an older version of the plug-in has it.
fn scene(saved_before_the_parameters: bool) -> (Project, ItemId) {
    let spec = effectcraft_effects::find("org.test.render.new-params-4210").unwrap();
    let mut p = Project::default();
    let comp = Comp::new(200, 100, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
    let cid = p.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.clone().into()));
    let sid = p.add_item("Solid", Label::Red, None, ItemKind::Solid(Solid { color: [1.0, 1.0, 1.0], width: 200, height: 100, pixel_aspect: 1.0 }));
    let mut l = build::layer(&mut p, &comp, "Solid", LayerSource::Solid { item: sid }, (200, 100), None);
    let mut next = p.next_id;
    let mut g = effectcraft_effects::instantiate(spec, &mut Ids(&mut next), spec.name, [200.0, 100.0]);
    if saved_before_the_parameters {
        g.children.clear();
    }
    assert!(matches!(g.kind, GroupKind::Effect { .. }));
    p.next_id = next;
    l.props.sub_mut("effects").unwrap().children.push(g.into());
    p.comp_mut(cid).unwrap().layers.push(l);
    (p, cid)
}

fn centre(p: &Project, cid: ItemId) -> [f32; 4] {
    let r = crate::Renderer::new(p, &crate::NoFootage, crate::RenderOpts::default());
    r.comp_frame(cid, Tick::ZERO).get(100, 50)
}

/// A parameter the saved instance does not have reads as the plug-in's default, not 0: a project
/// saved with an older helper renders like a freshly applied effect (#4210).
#[test]
fn plugin_parameters_missing_from_an_old_instance_render_with_their_defaults() {
    register_plugin(Arc::new(Painter { m: manifest() })).unwrap();
    let (fresh, c1) = scene(false);
    let (old, c2) = scene(true);
    let want = centre(&fresh, c1);
    assert!(want[0] > 0.0 && want[1] > 0.0 && want[2] > 0.0, "the defaults paint something: {want:?}");
    assert!((want[3] - 0.5).abs() < 0.01, "the point default is half the frame width: {want:?}");
    assert_eq!(centre(&old, c2), want);
}
