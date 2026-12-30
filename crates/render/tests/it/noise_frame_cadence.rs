use filmcraft_project::{EffectInstance, ParamValue, find_effect};
use filmcraft_render::{
    Image,
    effects::{FxCtx, apply},
};
use filmcraft_time::FrameRate;

fn render_noise(effect_id: &str, rate: FrameRate, frame: i64, amount: f64) -> Vec<f32> {
    let mut effect = find_effect(effect_id).unwrap().instance();
    effect.param_mut("amount").unwrap().value = ParamValue::Float(amount);
    render(&effect, rate, frame)
}

fn render(effect: &EffectInstance, rate: FrameRate, frame: i64) -> Vec<f32> {
    let mut image = Image::filled(16, 16, [0.5, 0.5, 0.5, 1.0]);
    let tick = rate.tick_of(frame);
    let context = FxCtx {
        t: tick,
        px_scale: 1.0,
        mask_scale: 1.0,
        seconds: tick.seconds(),
        timecode: "00:00:00:00",
        clip_name: "generated matte",
        project: None,
        env: None,
        frame_rate: 24.0,
        working: filmcraft_color::WorkingSpace::Rec709,
    };
    apply(&mut image, effect, &context);
    image.px
}

#[test]
fn legacy_noise_holds_each_switch_while_amount_interpolates() {
    let rate = FrameRate::FPS_29_97;
    let mut effect = find_effect("noise_legacy").unwrap().instance();
    for (param, frame) in [("color", 60), ("clip", 120)] {
        let p = effect.param_mut(param).unwrap();
        p.put_keyframe(rate.tick_of(0), ParamValue::Bool(true));
        p.put_keyframe(rate.tick_of(frame), ParamValue::Bool(false));
    }
    let amount = effect.param_mut("amount").unwrap();
    amount.put_keyframe(rate.tick_of(0), ParamValue::Float(0.0));
    amount.put_keyframe(rate.tick_of(120), ParamValue::Float(100.0));
    let reopened: EffectInstance = serde_json::from_slice(&serde_json::to_vec(&effect).unwrap()).unwrap();

    for frame in [0, 59, 60, 119, 120, 149] {
        let mut control = find_effect("noise_legacy").unwrap().instance();
        control.param_mut("amount").unwrap().value = ParamValue::Float(frame.min(120) as f64 * 100.0 / 120.0);
        control.param_mut("color").unwrap().value = ParamValue::Bool(frame < 60);
        control.param_mut("clip").unwrap().value = ParamValue::Bool(frame < 120);
        let pixels = render(&reopened, rate, frame);
        assert!(pixels == render(&control, rate, frame), "frame {frame} differs from its static controls");
        let colored = pixels.chunks_exact(4).any(|p| p[0] != p[1]);
        assert_eq!(colored, frame > 0 && frame < 60, "frame {frame}");
        assert_eq!(pixels.iter().any(|&v| v > 1.0), frame >= 120, "frame {frame}");
    }
}

#[test]
fn both_noise_variants_change_on_every_sequence_frame() {
    for effect_id in ["noise", "noise_legacy"] {
        for rate in [FrameRate::FPS_24, FrameRate::FPS_30, FrameRate::FPS_60, FrameRate::FPS_120] {
            for frame in 0..5 {
                let this = render_noise(effect_id, rate, frame, 100.0);
                let next = render_noise(effect_id, rate, frame + 1, 100.0);
                assert_ne!(this, next, "{effect_id} {rate:?} repeated frames {frame} and {}", frame + 1);
                assert_eq!(this, render_noise(effect_id, rate, frame, 100.0), "same timestamp must be deterministic");
            }
        }
        // Floating-point second-to-30Hz conversion also repeated frames 122/123 at 30 fps.
        assert_ne!(render_noise(effect_id, FrameRate::FPS_30, 122, 100.0), render_noise(effect_id, FrameRate::FPS_30, 123, 100.0));
        assert_eq!(render_noise(effect_id, FrameRate::FPS_60, 0, 0.0), [0.5, 0.5, 0.5, 1.0].repeat(16 * 16));
    }
}
