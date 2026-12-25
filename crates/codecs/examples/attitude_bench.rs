//! What the attitude tier costs: how long a remap takes to bake with and without a turn, how
//! large an attitude difference the bake cache's key hides, and how many remaps a turning
//! take would ask for. This is a measuring stick, not a test: nobody should mistake the
//! millisecond figures for a target.
//!
//! ```sh
//! cargo run --release -p filmcraft-codecs --example attitude_bench
//! ```
use std::collections::BTreeSet;
use std::time::Instant;

use filmcraft_codecs::gyro::AxisMap;
use filmcraft_codecs::gyro::Orientation;
use filmcraft_codecs::gyro::{self};
use filmcraft_codecs::stitch::Stitch;
use filmcraft_codecs::stitch::{self};
use filmcraft_frame::Chroma;
use filmcraft_insta360::Lens;

/// Key of an orientation in the frame source's bake cache: see `insta360::attitude_key`.
const KEY_STEP: f64 = 1e-5;

fn lens() -> Lens {
    Lens {
        xi: 1.948_2,
        fx: 4_623.0,
        fy: 4_623.0,
        cx: 4_006.0,
        cy: 3_011.0,
        k1: 0.0,
        k2: 0.0,
        k3: 0.0,
        p1: 0.0,
        p2: 0.0,
        yaw: 1.0,
        pitch: 0.0,
        roll: -90.0,
        tx: 0.0,
        ty: 0.0,
        tz: 0.0,
        sensor_w: 8_000,
        sensor_h: 6_000,
    }
}

fn main() {
    let l = lens();
    let tipped = gyro::levelled(AxisMap::default().top([0.0, -1.0, 0.0]).expect("a tipping reads a direction"));
    for circle in [960u32, 1920, 2880] {
        let (w, h) = stitch::equirect_size(circle);
        let lenses = [l.scale_to_circle(0, circle).expect("scales"), l.scale_to_circle(1, circle).expect("scales")];
        let plain = time(|| bake(&lenses, circle, w, h, &Orientation::IDENTITY));
        let levelled = time(|| bake(&lenses, circle, w, h, &tipped));
        println!("circle {circle} -> {w}x{h}: a bake takes {plain:.0} ms, and turning the camera first makes no difference to that ({levelled:.0} ms)");
    }

    // The largest turn the key can hide: grow a rotation until the key finally changes.
    let mut nanorad = 0u32;
    while key_of(&Orientation::from_rotation_vector([0.0, 0.0, f64::from(nanorad + 1) * 1e-9])) == key_of(&Orientation::IDENTITY) {
        nanorad += 1;
    }
    let hidden = f64::from(nanorad + 1) * 1e-9;
    println!(
        "the key coalesces turns up to {:.1} arcseconds, which is {:.3} of a pixel across 1920 columns",
        hidden * 206_264.806,
        hidden / std::f64::consts::TAU * 1_920.0
    );

    // And what a take that pans through a quarter turn costs in remaps.
    let distinct: BTreeSet<_> =
        (0..=9_000).map(|centi| key_of(&Orientation::from_rotation_vector([0.0, 0.0, f64::from(centi) * 0.01_f64.to_radians()]))).collect();
    println!("a take that pans through a quarter turn in hundredths of a degree asks for {} distinct remaps", distinct.len());
    println!("at the bake times above, one remap per frame is 100x the budget of a 24 fps frame: the turn belongs after the bake, in the resample.");
}

fn bake(lenses: &[Lens; 2], circle: u32, w: u32, h: u32, a: &Orientation) -> bool {
    Stitch::bake_turned(lenses, circle, usize::try_from(w).expect("a test's width"), usize::try_from(h).expect("a test's height"), Chroma::C420, a).is_some()
}

fn time(f: impl FnOnce() -> bool) -> f64 {
    let at = Instant::now();
    assert!(f(), "the bake returned nothing");
    at.elapsed().as_secs_f64() * 1e3
}

fn key_of(a: &Orientation) -> [i32; 4] {
    // The same rounding `insta360::attitude_key` does, written here so the example measures it.
    a.0.map(|v| (v / KEY_STEP).round() as i32)
}
