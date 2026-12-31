//! "Recover" rebuilds what the sensor clipped from what it did not.

use filmcraft_dng::tiff::tags;
use filmcraft_dng::writer::{Options, Value, write};
use filmcraft_dng::{Dng, Highlights, Image, ProcessOptions};

/// How the made camera sees a white surface.
const NEUTRAL: [f64; 3] = [0.5, 1.0, 2.0 / 3.0];
const WHITE: f64 = 4000.0;

/// An RGGB DNG of `w` x 16 whose column x shows the camera values `scene(x)` times `WHITE`, cut at
/// `WHITE` as a sensor cuts them.
fn sensor(w: usize, scene: impl Fn(usize) -> [f64; 3], extra: Vec<(u16, Value)>) -> Vec<u8> {
    let h = 16;
    let pattern = [0usize, 1, 1, 2];
    let px: Vec<u16> = (0..w * h).map(|i| (scene(i % w)[pattern[(i / w % 2) * 2 + i % w % 2]] * WHITE).round().min(WHITE) as u16).collect();
    let mut main_tags = vec![(tags::AS_SHOT_NEUTRAL, Value::rationals(&NEUTRAL))];
    main_tags.extend(extra);
    let o = Options { width: w, height: h, bits: 12, raw_tags: vec![(tags::WHITE_LEVEL, Value::Short(vec![WHITE as u16]))], main_tags, ..Default::default() };
    write(&px, &o)
}

/// A grey that brightens from half of the display white to past the level at which every channel
/// is clipped (twice the display white).
fn grey_ramp() -> Vec<u8> {
    sensor(256, |x| NEUTRAL.map(|n| n * (0.5 + 2.0 * x as f64 / 255.0)), vec![])
}

fn develop(bytes: &[u8], o: ProcessOptions) -> Image {
    Dng::parse(bytes).unwrap().develop_with(&o).unwrap()
}

/// The pixel in the middle row at column `x`.
fn at(img: &Image, x: usize) -> [f32; 3] {
    let i = (img.height / 2 * img.width + x) * 4;
    [img.rgba[i], img.rgba[i + 1], img.rgba[i + 2]]
}

fn neutral_within_2_percent(p: [f32; 3]) -> bool {
    let (lo, hi) = (p[0].min(p[1]).min(p[2]), p[0].max(p[1]).max(p[2]));
    hi - lo <= 0.02 * hi
}

#[test]
fn recover_keeps_a_grey_rising_past_the_clip_point_and_neutral() {
    let bytes = grey_ramp();
    let recover = ProcessOptions { highlights: Highlights::Recover, ..Default::default() };
    for target_size in [None, Some((128, 8))] {
        let clipped = develop(&bytes, ProcessOptions { target_size, ..Default::default() });
        let recovered = develop(&bytes, ProcessOptions { target_size, ..recover });
        let w = recovered.width;
        // the display white is reached a quarter of the way along, the sensor's last channel at three quarters
        let (white, end) = (w / 4 + 2, w * 3 / 4 - 2);
        for x in 2..w - 2 {
            assert!(neutral_within_2_percent(at(&recovered, x)), "{target_size:?} column {x}: {:?}", at(&recovered, x));
        }
        for x in (white..end).step_by(w / 32) {
            assert!((at(&clipped, x)[1] - 1.0).abs() < 1e-3, "{target_size:?}: clip is flat at {x}: {:?}", at(&clipped, x));
            assert!(at(&recovered, x + w / 32)[1] > at(&recovered, x)[1], "{target_size:?}: recover rises at {x}");
        }
        for x in 2..w - 3 {
            assert!(at(&recovered, x + 1)[1] >= at(&recovered, x)[1] - 0.01, "{target_size:?}: falls at {x}");
        }
        assert!(at(&recovered, w - 3)[1] > 1.9, "{target_size:?}: {:?}", at(&recovered, w - 3));
    }
}

#[test]
fn recover_changes_nothing_where_nothing_reaches_the_display_white() {
    let bytes = sensor(64, |x| NEUTRAL.map(|n| n * (0.1 + 0.8 * x as f64 / 63.0)), vec![]);
    let clipped = develop(&bytes, ProcessOptions::default());
    let recovered = develop(&bytes, ProcessOptions { highlights: Highlights::Recover, ..Default::default() });
    assert!(clipped.rgba == recovered.rgba);
}

#[test]
fn recover_leaves_a_saturated_light_its_colour() {
    // red is clipped, green and blue are far from it
    let bytes = sensor(32, |_| [1.0, 0.2, 0.1], vec![]);
    let p = at(&develop(&bytes, ProcessOptions { highlights: Highlights::Recover, ..Default::default() }), 16);
    assert!(p[0] >= 1.99 && (p[1] - 0.2).abs() < 0.01 && (p[2] - 0.15).abs() < 0.01, "{p:?}");
}

#[test]
fn recover_knows_what_the_sensor_clipped_after_an_opcode_lowered_it() {
    // LinearRaw, a grey of 1.5 times the display white: red and blue hold it, green is clipped
    let (w, h) = (16, 8);
    let px: Vec<u16> = (0..w * h).flat_map(|_| [3000u16, 4000, 3000]).collect();
    // ScalePerRow 0.5 on the three planes of every row
    let params = [0u32, 0, h as u32, w as u32, 0, 3, 1, 1, h as u32];
    let mut data: Vec<u8> = params.iter().flat_map(|v| v.to_be_bytes()).collect();
    data.extend((0..h).flat_map(|_| 0.5f32.to_be_bytes()));
    let list = filmcraft_dng::opcode::encode(&[(12, 0, data)]).unwrap();
    let o = Options {
        width: w,
        height: h,
        samples_per_pixel: 3,
        bits: 12,
        cfa: None,
        raw_tags: vec![(tags::WHITE_LEVEL, Value::Short(vec![WHITE as u16; 3])), (tags::OPCODE_LIST_2, Value::Undefined(list))],
        main_tags: vec![(tags::AS_SHOT_NEUTRAL, Value::rationals(&[0.5, 1.0, 0.5]))],
        ..Default::default()
    };
    let p = at(&develop(&write(&px, &o), ProcessOptions { highlights: Highlights::Recover, apply_opcodes: true, ..Default::default() }), w / 2);
    assert!(neutral_within_2_percent(p) && (p[1] - 0.75).abs() < 0.01, "{p:?}");
}

#[test]
fn recover_keeps_what_an_opcode_put_in_place_of_a_stuck_pixel() {
    // a red light on an RGGB sensor, and one green sample stuck at white, named in FixBadPixelsList
    let (w, h) = (16, 8);
    let light: Vec<u16> = (0..w * h).map(|i| [3000u16, 400, 400, 200][(i / w % 2) * 2 + i % w % 2]).collect();
    let mut stuck = light.clone();
    stuck[4 * w + 5] = WHITE as u16;
    // Bayer phase 0, one point (row 4, column 5), no rectangles
    let data: Vec<u8> = [0u32, 1, 0, 4, 5].iter().flat_map(|v| v.to_be_bytes()).collect();
    let list = filmcraft_dng::opcode::encode(&[(5, 0, data)]).unwrap();
    let developed = |px: &[u16]| {
        let o = Options {
            width: w,
            height: h,
            bits: 12,
            raw_tags: vec![(tags::WHITE_LEVEL, Value::Short(vec![WHITE as u16])), (tags::OPCODE_LIST_2, Value::Undefined(list.clone()))],
            main_tags: vec![(tags::AS_SHOT_NEUTRAL, Value::rationals(&[0.5, 1.0, 0.5]))],
            ..Default::default()
        };
        at(&develop(&write(px, &o), ProcessOptions { highlights: Highlights::Recover, apply_opcodes: true, ..Default::default() }), 5)
    };
    let (repaired, clean) = (developed(&stuck), developed(&light));
    assert!(repaired.iter().zip(clean).all(|(a, b)| (a - b).abs() < 0.01), "{repaired:?} instead of {clean:?}");
}
