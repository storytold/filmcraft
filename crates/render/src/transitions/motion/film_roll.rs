//! Film Roll (#6363). A moving row of identical gates exposes the live shots.
//! The four stored direction indices move the strip without rotating the pictures.

use super::{Image, Tx, bell, mix, paint, scale4, shutter, smoothstep};

/// Signed distance to a rounded rectangle, converted to coverage over one pixel.
fn coverage(x: f32, y: f32, half_w: f32, half_h: f32, radius: f32) -> f32 {
    let a = x.abs() - half_w + radius;
    let b = y.abs() - half_h + radius;
    let outside = (a.max(0.).powi(2) + b.max(0.).powi(2)).sqrt();
    (0.5 + radius - outside - a.max(b).min(0.)).clamp(0., 1.)
}

pub(super) fn strip(t: &Tx) -> Image {
    let (dx, dy) = t.dir();
    let horizontal = dx != 0.;
    let (length, width) = if horizontal { (t.wf, t.hf) } else { (t.hf, t.wf) };
    let sign = dx + dy;
    let count = t.num("rolls").round().clamp(1., 30.);
    let dolly = t.frac("dolly").clamp(0., 1.);
    let roundness = t.frac("roundness").clamp(0., 1.);
    let sprocket = [t.frac("sprocket_opacity").clamp(0., 1.); 4];
    let (color, holes) = match t.choice("film_type") {
        2 => (t.color("film_color"), ["left_sprockets", "right_sprockets"].map(|id| t.num(id).round().clamp(0., 8.))),
        3 => ([0.; 4], [0.; 2]),
        _ => ([0., 0., 0., 1.], [4., 4.]),
    };
    // Film and perforations have independent premultiplied coverage. Neither
    // opacity applies to the picture in the gate.
    let film = scale4(color, t.frac("film_opacity").clamp(0., 1.));
    let (span, n) = shutter(t, 0.04);
    let samples: Vec<_> = (0..n)
        .map(|i| {
            let dt = if n == 1 { 0. } else { i as f32 / (n - 1) as f32 - 0.5 };
            let q = (t.p + dt * span * bell(t.p)).clamp(0., 1.);
            let edge = bell(q);
            // Bias smoothstep towards the incoming cells at the cut. This
            // polynomial stays monotone and comes to rest at both ends.
            let offset = count * (smoothstep(0., 1., q) + 2. * (q * (1. - q)).powi(2));
            let zoom = 1. / (1. + 2. * dolly * edge);
            let half = 0.5 * width * zoom;
            let period = length * zoom;
            let gate_w = half * (1. - 0.19 * edge);
            let gate_h = period * (0.5 - 0.04 * edge);
            let radius = gate_w.min(gate_h) * roundness * edge;
            (q, offset, half, period, gate_w, gate_h, radius)
        })
        .collect();
    paint(t.w, t.h, |x, y| {
        let (along, across) = if horizontal { (x, y) } else { (y, x) };
        let u = across - 0.5 * width;
        // The left rail becomes the bottom rail on a horizontal strip.
        // Changing travel direction never swaps the two rows.
        let side = usize::from(if horizontal { u < 0. } else { u > 0. });
        let mut sum = [0.; 4];
        for &(q, offset, half, period, gate_w, gate_h, radius) in &samples {
            let strip = (half + 0.5 - u.abs()).clamp(0., 1.);
            if strip == 0. {
                continue;
            }
            let pos = (along - 0.5 * length) / period - offset * sign;
            let cell = pos.round();
            let v = (pos - cell) * period;
            let image = coverage(u, v, gate_w, gate_h, radius);
            let mut pixel = film;
            if image < 1. && holes[side] > 0. {
                let pitch = period / holes[side];
                let band = half - gate_w;
                let half_w = band * 0.27;
                let half_h = (half_w * 0.8).min(pitch * 0.3);
                let hole = coverage(u.abs() - gate_w - band * 0.5, (v + 0.5 * period).rem_euclid(pitch) - 0.5 * pitch, half_w, half_h, half_h * 0.3);
                pixel = mix(film, sprocket, hole);
            }
            if image > 0. {
                let a = (0.5 + u / (2. * gate_w)) * width;
                let b = (0.5 + v / (2. * gate_h)) * length;
                let (sx, sy) = if horizontal { (b, a) } else { (a, b) };
                // Each gate carries its own exposure through the frame. Adjacent
                // pictures can be at different stages of the source change.
                // Blend over a quarter of the strip, advancing within each
                // gate as well so that a passing picture can finish dissolving.
                let blend = smoothstep(0.35, 0.475, (q - sign * cell / count) * 0.5);
                let shot = if blend == 0. {
                    t.sac(sx, sy)
                } else if blend == 1. {
                    t.sbc(sx, sy)
                } else {
                    mix(t.sac(sx, sy), t.sbc(sx, sy), blend)
                };
                pixel = mix(pixel, shot, image);
            }
            for (s, c) in sum.iter_mut().zip(pixel) {
                *s += c * strip;
            }
        }
        scale4(sum, 1. / n as f32)
    })
}
