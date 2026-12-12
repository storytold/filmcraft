//! Property and golden tests for every video transition.
//!
//! Golden fingerprints (`goldens.txt`): a 4×4 grid of mean 8-bit RGB values at p = 0.25 / 0.5 /
//! 0.75 on two procedural test frames. Re-bless after an intended change with
//! `FILMCRAFT_BLESS=1 cargo test -p filmcraft-render transitions::tests::golden_fingerprints`
//! and review the diff.

use filmcraft_geom::Vec2;
use filmcraft_project::{EffectDef, EffectKind, ParamKind, ParamValue, effect_defs};

use super::*;

const W: usize = 128;
const H: usize = 72;

/// Outgoing test frame: warm horizontal ramp with a checker overlay.
fn frame_a() -> Image {
    paint(W, H, |x, y| {
        let u = x / W as f32;
        let cell = W as f32 / 8.0;
        let chk = if ((x / cell).floor() as i32 + (y / cell).floor() as i32) % 2 == 0 { 0.15 } else { 0.0 };
        [0.2 + 0.7 * u + chk, 0.1 + 0.3 * (y / H as f32), 0.05 + chk, 1.0]
    })
}
/// Incoming test frame: cool vertical ramp with a bright disc.
fn frame_b() -> Image {
    paint(W, H, |x, y| {
        let v = y / H as f32;
        let d = ((x - W as f32 * 0.62).powi(2) + (y - H as f32 * 0.4).powi(2)).sqrt();
        let disc = if d < H as f32 * 0.22 { 0.6 } else { 0.0 };
        [0.05 + disc, 0.2 + 0.2 * v + disc, 0.4 + 0.5 * v, 1.0]
    })
}

fn transitions() -> impl Iterator<Item = &'static EffectDef> {
    effect_defs().iter().filter(|d| d.kind == EffectKind::VideoTransition)
}

fn mean_abs(a: &Image, b: &Image) -> f32 {
    a.px.iter().zip(&b.px).map(|(x, y)| (x - y).abs()).sum::<f32>() / a.px.len() as f32
}

#[test]
fn endpoints_are_exact_outgoing_and_incoming() {
    let (a, b) = (frame_a(), frame_b());
    for d in transitions() {
        let e = d.instance();
        assert_eq!(apply(&e, &a, &b, 0.0), a, "{} p=0 is A", d.id);
        assert_eq!(apply(&e, &a, &b, 1.0), b, "{} p=1 is B", d.id);
    }
}

#[test]
fn continuous_near_both_ends() {
    let (a, b) = (frame_a(), frame_b());
    for d in transitions() {
        let e = d.instance();
        let near_a = mean_abs(&apply(&e, &a, &b, 0.01), &a);
        let near_b = mean_abs(&apply(&e, &a, &b, 0.99), &b);
        assert!(near_a < 0.06, "{}: p=0.01 jumps away from A by {near_a}", d.id);
        assert!(near_b < 0.06, "{}: p=0.99 jumps away from B by {near_b}", d.id);
    }
}

#[test]
fn midpoint_is_a_real_transition_and_sane() {
    let (a, b) = (frame_a(), frame_b());
    for d in transitions() {
        let e = d.instance();
        for p in [0.3, 0.5, 0.7] {
            let m = apply(&e, &a, &b, p);
            assert_eq!((m.w, m.h), (W, H));
            assert!(m.px.iter().all(|v| v.is_finite()), "{} p={p}: non-finite", d.id);
            assert!(m.px.chunks(4).all(|c| (-1e-4..=1.0 + 1e-4).contains(&c[3])), "{} p={p}: alpha out of range", d.id);
            assert!(m.px.iter().all(|v| *v > -0.3 && *v < 50.0), "{} p={p}: wild values", d.id);
        }
        let m = apply(&e, &a, &b, 0.5);
        let (da, db) = (mean_abs(&m, &a), mean_abs(&m, &b));
        assert!(da > 0.005 && db > 0.005, "{}: midpoint equals one side (ΔA {da}, ΔB {db})", d.id);
    }
}

#[test]
fn deterministic() {
    let (a, b) = (frame_a(), frame_b());
    for d in transitions() {
        let e = d.instance();
        assert_eq!(apply(&e, &a, &b, 0.37), apply(&e, &a, &b, 0.37), "{}", d.id);
    }
}

#[test]
fn halftone_wipe_reveals_separate_dots_before_they_merge() {
    let outgoing = Image::filled(W, H, [1.0, 0.0, 0.0, 1.0]);
    let incoming = Image::filled(W, H, [0.0, 0.0, 1.0, 1.0]);
    let mut effect = filmcraft_project::find_effect("halftone_wipe").unwrap().instance();
    let spacing = 24;
    effect.params.get_mut("dot_spacing").unwrap().value = ParamValue::Float(spacing as f64);
    let middle = apply(&effect, &outgoing, &incoming, 0.5);
    let (x, y) = (W / 2, H / 2);
    assert_eq!(middle.get(x, y), incoming.get(x, y));
    assert_eq!(middle.get(x + spacing, y), incoming.get(x + spacing, y));
    assert_eq!(middle.get(x + spacing / 2, y), outgoing.get(x + spacing / 2, y));
    let late = apply(&effect, &outgoing, &incoming, 0.9);
    assert_eq!(late.get(x + spacing / 2, y), incoming.get(x + spacing / 2, y));

    effect.params.get_mut("dot_spacing").unwrap().value = ParamValue::Float(128.0);
    for (width, height, scale) in [(256, 128, 1.0), (16, 8, 1.0 / 16.0)] {
        let a = Image::filled(width, height, outgoing.get(0, 0));
        let b = Image::filled(width, height, incoming.get(0, 0));
        let early = apply_scaled(&effect, &a, &b, 0.18, scale);
        let [red, _, blue, _] = early.get(width / 2, height / 2);
        assert!(blue > red, "the central dot should have appeared at {width}×{height}");
    }
}

#[test]
fn no_nan_on_degenerate_inputs() {
    let clear = Image::new(W, H);
    let (a, b) = (frame_a(), frame_b());
    let tiny_a = Image::filled(1, 1, [1.0, 0.0, 0.0, 1.0]);
    let tiny_b = Image::filled(1, 1, [0.0, 0.0, 1.0, 1.0]);
    let odd_a = Image::filled(3, 2, [0.5, 0.5, 0.0, 1.0]);
    let odd_b = Image::filled(3, 2, [0.0, 0.5, 0.5, 1.0]);
    for d in transitions() {
        let e = d.instance();
        for p in [f32::NAN, -1.0, 1e-6, 0.25, 0.5, 0.999_999, 2.0] {
            for (x, y) in [(&a, &clear), (&clear, &b), (&tiny_a, &tiny_b), (&odd_a, &odd_b)] {
                let m = apply(&e, x, y, p);
                assert!(m.px.iter().all(|v| v.is_finite()), "{} p={p} {}x{}", d.id, x.w, x.h);
            }
        }
        // a single-sided fade from nothing ends exactly on B
        assert_eq!(apply(&e, &clear, &b, 1.0), b);
    }
}

/// A non-default value for a parameter (to check every parameter is wired).
fn changed(def: &filmcraft_project::ParamDef) -> Option<ParamValue> {
    Some(match (&def.kind, &def.default) {
        (ParamKind::Float { min, max, .. }, ParamValue::Float(v)) => {
            let hi = if *max > 1e5 { v * 2.0 + 10.0 } else { *max };
            let target = if (hi - v).abs() > (v - min).abs() { v + (hi - v) * 0.5 } else { v - (v - min) * 0.5 };
            // pixel sizes are authored for 1080p; keep them meaningful on the small test frame
            ParamValue::Float(if def.id == "border_width" {
                6.0
            } else if matches!(&def.kind, ParamKind::Float { unit: "px", .. }) && *v > 20.0 {
                v * 0.25
            } else {
                target
            })
        }
        (ParamKind::Choice(opts), ParamValue::Choice(c)) => ParamValue::Choice((c + 1) % opts.len() as u32),
        (_, ParamValue::Bool(v)) => ParamValue::Bool(!v),
        (_, ParamValue::Color(c)) => ParamValue::Color([1.0 - c[0], 0.5, c[2] * 0.3, 1.0]),
        (ParamKind::Point, _) => ParamValue::Vec2(Vec2::new(12.0, 9.0)),
        (ParamKind::Angle, ParamValue::Float(v)) => ParamValue::Float(v + 70.0),
        _ => return None,
    })
}

#[test]
fn every_parameter_changes_the_picture() {
    let (a, b) = (frame_a(), frame_b());
    let mut failures = Vec::new();
    for d in transitions() {
        let mut base = d.instance();
        // make shape/border parameters observable on the small test frame
        let mut set = |id: &str, v: ParamValue| {
            if let Some(p) = base.params.get_mut(id) {
                p.value = v;
            }
        };
        if d.id == "shape_dissolve" {
            set("size", ParamValue::Float(16.0));
            set("shape", ParamValue::Choice(3));
        }
        for pd in &d.params {
            let Some(v) = changed(pd) else { continue };
            let mut base = base.clone();
            if pd.id == "border_color"
                && let Some(bw) = base.params.get_mut("border_width")
            {
                bw.value = ParamValue::Float(6.0);
            }
            let base = base;
            let mut e = base.clone();
            e.params.get_mut(pd.id).unwrap().value = v;
            if pd.id == "border_width" {
                // a border only shows if it differs from the content
                if let Some(c) = e.params.get_mut("border_color") {
                    c.value = ParamValue::Color([0.0, 1.0, 0.0, 1.0]);
                }
            }
            let differs = [0.2, 0.35, 0.5, 0.65, 0.8].iter().any(|&p| mean_abs(&apply(&base, &a, &b, p), &apply(&e, &a, &b, p)) > 1e-4);
            if !differs {
                failures.push(format!("{}.{}", d.id, pd.id));
            }
        }
    }
    assert!(failures.is_empty(), "parameters with no visible effect: {failures:?}");
}

#[test]
fn directions_differ() {
    let (a, b) = (frame_a(), frame_b());
    for d in transitions().filter(|d| d.param("direction").is_some()) {
        let mut renders = Vec::new();
        for dir in 0..4 {
            let mut e = d.instance();
            e.params.get_mut("direction").unwrap().value = ParamValue::Choice(dir);
            renders.push(apply(&e, &a, &b, 0.4));
        }
        assert!(mean_abs(&renders[1], &renders[3]) > 1e-3, "{}: East vs West identical", d.id);
    }
}

#[test]
fn wipe_border_and_centre() {
    let (a, b) = (frame_a(), frame_b());
    let def = filmcraft_project::find_effect("iris_round").unwrap();
    let mut e = def.instance();
    e.params.get_mut("border_width").unwrap().value = ParamValue::Float(3.0);
    e.params.get_mut("border_color").unwrap().value = ParamValue::Color([0.0, 1.0, 0.0, 1.0]);
    let m = apply(&e, &a, &b, 0.4);
    let green = m.px.chunks(4).filter(|c| c[1] > 0.9 && c[0] < 0.1 && c[2] < 0.1).count();
    assert!(green > 20, "border drawn ({green} px)");
    // centre at the top-left: the incoming clip shows there first
    let mut e = def.instance();
    e.params.get_mut("center").unwrap().value = ParamValue::Vec2(Vec2::new(0.0, 0.0));
    let m = apply(&e, &a, &b, 0.2);
    assert_eq!(m.get(1, 1), b.get(1, 1));
    assert_eq!(m.get(W - 2, H - 2), a.get(W - 2, H - 2));
    // half-resolution parameters scale with the image
    let half = apply_scaled(&def.instance(), &a, &b, 0.5, 0.5);
    assert!(half.px.iter().all(|v| v.is_finite()));
}

#[test]
fn linear_wipe_reveals_from_the_trailing_side() {
    let (a, b) = (frame_a(), frame_b());
    let e = filmcraft_project::find_effect("linear_wipe").unwrap().instance(); // 90° = left → right
    let m = apply(&e, &a, &b, 0.5);
    assert_eq!(m.get(2, 10), b.get(2, 10));
    assert_eq!(m.get(W - 3, 10), a.get(W - 3, 10));
}

#[test]
fn push_moves_frames_by_the_eased_distance() {
    let (a, b) = (frame_a(), frame_b());
    let mut e = filmcraft_project::find_effect("push").unwrap().instance();
    e.params.get_mut("motion_blur").unwrap().value = ParamValue::Float(0.0);
    let m = apply(&e, &a, &b, 0.5); // eased 0.5 → half a frame, from the west
    for x in [4usize, 20, 28] {
        let want = b.get(x + W / 2, 12);
        let got = m.get(x, 12);
        assert!(want.iter().zip(got).all(|(p, q)| (p - q).abs() < 1e-3), "x={x}: {got:?} vs {want:?}");
    }
}

#[test]
fn modern_and_legacy_ids_are_distinct_renders() {
    let (a, b) = (frame_a(), frame_b());
    for (modern, legacy) in [("push", "push_legacy"), ("clock_wipe", "clock_wipe_legacy"), ("cross_zoom", "cross_zoom_legacy"), ("whip", "whip_legacy")] {
        let m = apply(&filmcraft_project::find_effect(modern).unwrap().instance(), &a, &b, 0.4);
        let l = apply(&filmcraft_project::find_effect(legacy).unwrap().instance(), &a, &b, 0.4);
        assert!(mean_abs(&m, &l) > 1e-4, "{modern} vs {legacy}");
    }
    // the legacy dissolves keep their exact maths
    let e = filmcraft_project::find_effect("cross_dissolve_legacy").unwrap().instance();
    let m = apply(&e, &a, &b, 0.25);
    let want = a.clone().lerp(&b, 0.25);
    assert!(mean_abs(&m, &want) < 1e-6);
}

/// A jump cut (256×144): a static background with a 64×72 subject whose left edge is at `x0`;
/// flat colours, or a smooth texture on both (the subject's own texture moves with it).
fn jump_cut_frame(x0: f32, textured: bool) -> Image {
    let tex = |u: f32, v: f32, k: f32| {
        0.35 + 0.15 * (u * 0.21 * k).sin() * (v * 0.17).cos() + 0.1 * ((u + v) * 0.11 * k).sin() + 0.05 * (u * 0.53 - v * 0.31 * k).cos()
    };
    paint(256, 144, |x, y| {
        let inside = (x0..x0 + 64.0).contains(&x) && (36.0..108.0).contains(&y);
        let l = match (textured, inside) {
            (false, true) => 0.95,
            (false, false) => 0.3,
            (true, true) => 0.4 + tex(x - x0, y, 0.6),
            (true, false) => 0.6 * tex(x, y, 1.0),
        };
        [l, l * 0.9, l * 0.8, 1.0]
    })
}

#[test]
fn morph_cut_moves_the_subject_instead_of_double_exposing() {
    // the subject jumps 12 px between the shots; at the midpoint Morph Cut shows it once, 6 px
    // along, where a cross dissolve shows two half-bright copies
    let (a, b) = (jump_cut_frame(96.0, false), jump_cut_frame(108.0, false));
    let want = jump_cut_frame(102.0, false);
    let morph = apply(&filmcraft_project::find_effect("morph_cut").unwrap().instance(), &a, &b, 0.5);
    let dissolve = apply(&filmcraft_project::find_effect("cross_dissolve").unwrap().instance(), &a, &b, 0.5);
    // mean red error down a column through the subject's rows
    let column_err = |img: &Image, x: usize| (40..104).map(|y| (img.get(x, y)[0] - want.get(x, y)[0]).abs()).sum::<f32>() / 64.0;
    // uncovered background, both edges, the middle, background still to be covered
    for x in [98usize, 103, 134, 165, 170] {
        let (m, d) = (column_err(&morph, x), column_err(&dissolve, x));
        assert!(m < 0.12, "x={x}: morph off by {m} (dissolve {d})");
    }
    for x in [98usize, 170] {
        assert!(column_err(&dissolve, x) > 0.3, "x={x}: the dissolve ghosts here");
    }
    let (e_morph, e_dissolve) = (mean_abs(&morph, &want), mean_abs(&dissolve, &want));
    assert!(e_morph * 10.0 < e_dissolve, "morph {e_morph} vs dissolve {e_dissolve}");
    // the background away from the subject is left alone
    for (x, y) in [(8, 8), (40, 70), (220, 130)] {
        assert!(morph.get(x, y).iter().zip(a.get(x, y)).all(|(p, q)| (p - q).abs() < 1e-4), "({x}, {y})");
    }
}

#[test]
fn morph_cut_tracks_textured_subjects_and_follows_the_progress() {
    // detail on the subject and behind it: the morph lands much closer than the dissolve, at
    // the midpoint and a quarter of the way through
    for (p, from, to, at) in [(0.5f32, 96.0f32, 108.0f32, 102.0f32), (0.25, 96.0, 112.0, 100.0)] {
        let (a, b) = (jump_cut_frame(from, true), jump_cut_frame(to, true));
        let want = jump_cut_frame(at, true);
        let morph = apply(&filmcraft_project::find_effect("morph_cut").unwrap().instance(), &a, &b, p);
        let dissolve = a.clone().lerp(&b, p);
        let (e_morph, e_dissolve) = (mean_abs(&morph, &want), mean_abs(&dissolve, &want));
        assert!(e_morph * 2.0 < e_dissolve, "p={p}: morph {e_morph} vs dissolve {e_dissolve}");
    }
}

// ---------------------------------------------------------------------------------------------
// Golden fingerprints

fn fingerprint(img: &Image) -> String {
    let mut s = String::new();
    for by in 0..4 {
        for bx in 0..4 {
            let mut acc = [0.0f32; 3];
            let (x0, x1, y0, y1) = (bx * W / 4, (bx + 1) * W / 4, by * H / 4, (by + 1) * H / 4);
            for y in y0..y1 {
                for x in x0..x1 {
                    let c = img.get(x, y);
                    for k in 0..3 {
                        acc[k] += c[k];
                    }
                }
            }
            let n = ((x1 - x0) * (y1 - y0)) as f32;
            for v in acc {
                s.push_str(&format!("{:02x}", ((v / n).clamp(0.0, 1.0) * 255.0).round() as u8));
            }
        }
    }
    s
}

fn golden_path() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/transitions/goldens.txt")
}

#[test]
fn golden_fingerprints() {
    let (a, b) = (frame_a(), frame_b());
    let mut lines = Vec::new();
    for d in transitions() {
        let e = d.instance();
        for p in [0.25f32, 0.5, 0.75] {
            lines.push(format!("{} {p:.2} {}", d.id, fingerprint(&apply(&e, &a, &b, p))));
        }
    }
    let path = golden_path();
    if std::env::var_os("FILMCRAFT_BLESS").is_some() {
        std::fs::write(&path, lines.join("\n") + "\n").unwrap();
        return;
    }
    let want = std::fs::read_to_string(&path).expect("goldens.txt (bless with FILMCRAFT_BLESS=1)");
    let want: std::collections::HashMap<(String, String), String> = want
        .lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            Some(((it.next()?.to_string(), it.next()?.to_string()), it.next()?.to_string()))
        })
        .collect();
    let mut bad = Vec::new();
    for l in &lines {
        let mut it = l.split_whitespace();
        let (id, p, got) = (it.next().unwrap(), it.next().unwrap(), it.next().unwrap());
        let Some(exp) = want.get(&(id.to_string(), p.to_string())) else {
            bad.push(format!("{id} {p}: no golden"));
            continue;
        };
        let bytes = |s: &str| (0..s.len() / 2).map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).unwrap_or(0) as i32).collect::<Vec<_>>();
        let (g, e) = (bytes(got), bytes(exp));
        let worst = g.iter().zip(&e).map(|(x, y)| (x - y).abs()).max().unwrap_or(255);
        if g.len() != e.len() || worst > 4 {
            bad.push(format!("{id} {p}: max Δ {worst}"));
        }
    }
    assert!(bad.is_empty(), "transition goldens differ: {bad:?}");
}

/// Contact sheets for eyeballing: `FILMCRAFT_TRANSITION_SHEETS=<dir> cargo test -p filmcraft-render
/// contact_sheets -- --ignored` writes one PNG per folder (rows = transitions, columns = p).
#[test]
#[ignore]
fn contact_sheets() {
    let Some(dir) = std::env::var_os("FILMCRAFT_TRANSITION_SHEETS") else { return };
    let (cw, chh) = (192usize, 108usize);
    let a = paint(cw, chh, |x, y| {
        let u = x / cw as f32;
        let cell = cw as f32 / 8.0;
        let chk = if ((x / cell).floor() as i32 + (y / cell).floor() as i32) % 2 == 0 { 0.15 } else { 0.0 };
        [0.2 + 0.7 * u + chk, 0.1 + 0.3 * (y / chh as f32), 0.05 + chk, 1.0]
    });
    let b = paint(cw, chh, |x, y| {
        let v = y / chh as f32;
        let d = ((x - cw as f32 * 0.62).powi(2) + (y - chh as f32 * 0.4).powi(2)).sqrt();
        let disc = if d < chh as f32 * 0.22 { 0.6 } else { 0.0 };
        [0.05 + disc, 0.2 + 0.2 * v + disc, 0.4 + 0.5 * v, 1.0]
    });
    let ps = [0.1f32, 0.25, 0.4, 0.5, 0.6, 0.75, 0.9];
    let key = |d: &EffectDef| d.category.join("-").replace([' ', '&'], "");
    let mut folders: Vec<String> = transitions().map(key).collect();
    folders.dedup();
    for f in folders {
        let defs: Vec<_> = transitions().filter(|d| key(d) == f).collect();
        let (sw, sh) = (cw * ps.len(), chh * defs.len());
        let mut sheet = ::image::RgbaImage::new(sw as u32, sh as u32);
        for (r, d) in defs.iter().enumerate() {
            for (c, &p) in ps.iter().enumerate() {
                let m = apply(&d.instance(), &a, &b, p);
                let px = m.over_black_rgba8();
                for y in 0..chh {
                    for x in 0..cw {
                        let i = (y * cw + x) * 4;
                        sheet.put_pixel((c * cw + x) as u32, (r * chh + y) as u32, ::image::Rgba([px[i], px[i + 1], px[i + 2], 255]));
                    }
                }
            }
            eprintln!("{f}: row {r} = {}", d.id);
        }
        sheet.save(std::path::Path::new(&dir).join(format!("{f}.png"))).unwrap();
    }
}

/// The disc blur as it was before #1871: offsets worked out for every pixel.
fn disc_blur_per_pixel(img: &Image, x: f32, y: f32, r: f32, n: usize) -> [f32; 4] {
    if r < 0.5 || n <= 1 {
        return img.sample_bilinear_clamped(x, y);
    }
    let mut acc = [0.0; 4];
    for i in 0..n {
        let rr = r * ((i as f32 + 0.5) / n as f32).sqrt();
        let a = i as f32 * 2.399_963;
        let p = img.sample_bilinear_clamped(x + rr * a.cos(), y + rr * a.sin());
        for k in 0..4 {
            acc[k] += p[k];
        }
    }
    scale4(acc, 1.0 / n as f32)
}

/// #1871: offsets worked out once per frame give exactly the pixels the per-pixel version gave.
#[test]
fn disc_blur_with_shared_offsets_is_bit_identical() {
    let img = frame_b();
    for (r, n) in [(0.0, 24), (0.4, 24), (3.0, 8), (30.0, 24), (75.5, 48), (200.0, 48), (12.0, 1)] {
        let offsets = disc_offsets(r, n);
        for y in (0..H).step_by(7) {
            for x in (0..W).step_by(5) {
                let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
                let a = disc_blur_per_pixel(&img, fx, fy, r, n);
                let b = disc_blur_with(&img, fx, fy, &offsets);
                assert_eq!(a.map(f32::to_bits), b.map(f32::to_bits), "r {r}, n {n}, at ({x}, {y})");
            }
        }
    }
}

/// `cargo test --release -p filmcraft-render --lib lens_blur_frame_time -- --ignored --nocapture`
#[test]
#[ignore]
fn lens_blur_frame_time() {
    let (w, h) = (1920, 1080);
    let img = paint(w, h, |x, y| [x / w as f32, y / h as f32, 0.5, 1.0]);
    let (r, n) = (30.0, 24);
    let time = |f: &dyn Fn() -> Image| {
        let t = std::time::Instant::now();
        let mut out = f();
        for _ in 0..4 {
            out = f();
        }
        (t.elapsed().as_secs_f64() * 1000.0 / 5.0, out)
    };
    let (before, a) = time(&|| paint(w, h, |x, y| disc_blur_per_pixel(&img, x, y, r, n)));
    let offsets = disc_offsets(r, n);
    let (after, b) = time(&|| paint(w, h, |x, y| disc_blur_with(&img, x, y, &offsets)));
    assert_eq!(a.px, b.px);
    eprintln!(
        "1080p disc blur of one picture, radius {r}, {n} samples: {before:.1} ms per pixel offsets, {after:.1} ms shared offsets ({:.2}x)",
        before / after
    );
}

/// #3086: on a text layer the typewriter grid and caret follow the text, not the whole frame.
#[test]
fn typewriter_cursor_stays_on_the_text_block() {
    let (x0, x1, y0, y1) = (40usize, 88usize, 30usize, 42usize);
    let layer = paint(W, H, |x, y| {
        let (xi, yi) = (x as usize, y as usize);
        if (x0..x1).contains(&xi) && (y0..y1).contains(&yi) { [0.3, 0.3, 0.3, 1.0] } else { [0.0; 4] }
    });
    let def = transitions().find(|d| d.id == "typewriter").unwrap();
    for rows in [1.0, 3.0] {
        let mut e = def.instance();
        e.params.get_mut("columns").unwrap().value = ParamValue::Float(8.0);
        e.params.get_mut("rows").unwrap().value = ParamValue::Float(rows);
        e.params.get_mut("cursor").unwrap().value = ParamValue::Bool(true);
        for p in [0.3, 0.6] {
            let m = apply(&e, &layer, &layer, p);
            let (mut cx0, mut cx1, mut cy0, mut cy1) = (usize::MAX, 0, usize::MAX, 0);
            for y in 0..H {
                for x in 0..W {
                    let i = (y * W + x) * 4;
                    let (o, s) = (&m.px[i..i + 4], &layer.px[i..i + 4]);
                    if s[3] == 0.0 {
                        assert!(o[3] == 0.0, "rows={rows} p={p}: transparent pixel ({x}, {y}) painted");
                    }
                    if o.iter().zip(s).any(|(a, b)| (a - b).abs() > 1e-4) {
                        (cx0, cx1, cy0, cy1) = (cx0.min(x), cx1.max(x + 1), cy0.min(y), cy1.max(y + 1));
                    }
                }
            }
            assert!(cx0 < cx1, "rows={rows} p={p}: no cursor visible");
            assert!(cx0 >= x0 && cx1 <= x1 && cy0 >= y0 && cy1 <= y1, "rows={rows} p={p}: cursor x{cx0}..{cx1} y{cy0}..{cy1} outside block");
            let max_h = ((y1 - y0) as f64 / rows).ceil() as usize;
            assert!(cy1 - cy0 <= max_h, "rows={rows} p={p}: cursor {} px tall, row is {max_h}", cy1 - cy0);
        }
    }
}

/// A white column one pixel wide at `x0` on opaque black, and an opaque black frame.
fn column_frames(w: usize, h: usize, x0: usize) -> (Image, Image) {
    let a = paint(w, h, |x, _| if x.floor() as usize == x0 { [1.0, 1.0, 1.0, 1.0] } else { [0.0, 0.0, 0.0, 1.0] });
    let b = paint(w, h, |_, _| [0.0, 0.0, 0.0, 1.0]);
    (a, b)
}

/// The lit pixels of row `y` (red above `floor`): first x, last x, and their values.
fn lit_run(img: &Image, y: usize, floor: f32) -> (usize, usize, Vec<f32>) {
    let lit: Vec<usize> = (0..img.w).filter(|&x| img.get(x, y)[0] > floor).collect();
    let (first, last) = (lit.first().copied().unwrap_or(0), lit.last().copied().unwrap_or(0));
    (first, last, (first..=last).map(|x| img.get(x, y)[0]).collect())
}

fn push_at(blur: f64) -> filmcraft_project::EffectInstance {
    let mut e = filmcraft_project::find_effect("push").unwrap().instance();
    e.params.get_mut("motion_blur").unwrap().value = ParamValue::Float(blur);
    e
}

#[test]
fn timed_push_at_50_spans_half_a_frame() {
    // From the west, the middle of an 18 frame push: the eased speed is three frame widths per
    // transition, so half a frame of shutter smears the column over 96 × 3 × 0.5 / 18 = 8 px.
    let (a, b) = column_frames(96, 54, 24);
    let e = push_at(50.0);
    let width = |frames: f32| {
        let m = apply_timed(&e, &a, &b, 0.5, 1.0, Some(frames));
        let (first, last, _) = lit_run(&m, 20, 0.02);
        (last - first + 1) as f32
    };
    let w18 = width(18.0);
    assert!((7.0..=10.0).contains(&w18), "18 frames: smear {w18} px, want about 8");
    assert!(width(36.0) < w18, "a push twice as long moves half as far in one shutter");
}

#[test]
fn timed_push_is_one_smear_not_copies() {
    let (a, b) = column_frames(480, 54, 120);
    let m = apply_timed(&push_at(50.0), &a, &b, 0.5, 1.0, Some(18.0));
    let (first, last, run) = lit_run(&m, 20, 0.002);
    assert!(last - first >= 30, "the smear is {} px long", last - first + 1);
    let inner = &run[2..run.len() - 2];
    let mean = inner.iter().sum::<f32>() / inner.len() as f32;
    let darkest = inner.iter().copied().fold(f32::INFINITY, f32::min);
    assert!(darkest > mean * 0.5, "gaps inside the smear: darkest {darkest}, mean {mean}");
}

#[test]
fn untimed_push_is_unchanged() {
    let (a, b) = (frame_a(), frame_b());
    let e = push_at(50.0);
    assert_eq!(apply_timed(&e, &a, &b, 0.4, 1.0, None).px, apply_scaled(&e, &a, &b, 0.4, 1.0).px);
}

#[test]
fn samples_follow_the_distance() {
    assert_eq!(samples_for(0.0), 2);
    assert_eq!(samples_for(63.2), 65);
    assert_eq!(samples_for(1e9), MAX_BLUR_SAMPLES);
    assert_eq!(samples_for(f32::NAN), MAX_BLUR_SAMPLES);
}

#[test]
fn zero_or_bad_length_falls_back() {
    let (a, b) = (frame_a(), frame_b());
    let e = push_at(50.0);
    let untimed = apply_timed(&e, &a, &b, 0.4, 1.0, None);
    for frames in [0.0, f32::NAN, -3.0, f32::INFINITY] {
        assert_eq!(apply_timed(&e, &a, &b, 0.4, 1.0, Some(frames)).px, untimed.px, "frames {frames}");
    }
    assert!(mean_abs(&apply_timed(&e, &a, &b, 0.4, 1.0, Some(18.0)), &untimed) > 1e-4, "a known length changes the blur");
}

#[test]
fn shutter_longer_than_the_transition_stays_in_range() {
    let (a, b) = (frame_a(), frame_b());
    let e = push_at(100.0);
    for p in [0.0, 0.5, 1.0] {
        let m = apply_timed(&e, &a, &b, p, 1.0, Some(1.0));
        assert!(m.px.iter().all(|v| v.is_finite()), "p {p}");
    }
}

/// The blur a transition takes in a full HD frame. It follows sizes and settings, not pictures.
fn blur_hd(id: &str, set: &[(&str, ParamValue)], p: f32, frames: f32) -> (f32, usize) {
    let mut e = filmcraft_project::find_effect(id).unwrap().instance();
    for (k, v) in set {
        e.params.get_mut(*k).unwrap().value = v.clone();
    }
    let blank = Image::new(0, 0);
    blur_at(&Tx { w: 1920, h: 1080, wf: 1920.0, hf: 1080.0, ..Tx::new(&e, &blank, &blank, p, 1.0, Some(frames)) })
}

#[test]
fn an_earthquake_samples_its_shake_not_the_frame() {
    let n = |shake: f64| blur_hd("earthquake", &[("shake", ParamValue::Float(shake))], 0.3, 18.0).1;
    // a picture that crossed the frame in the same time would move this far in one shutter
    let frame_wide = samples_for(0.5 / 18.0 * 3.0 * 1920.0);
    assert!(n(5.0) * 4 < frame_wide, "a 5 px shake takes {} samples, a frame-wide move {frame_wide}", n(5.0));
    assert!(n(5.0) < n(200.0), "5 px: {}, 200 px: {}", n(5.0), n(200.0));
}

#[test]
fn a_film_roll_samples_the_side_it_rolls_along() {
    // direction 0 rolls along the height (1080 px), direction 1 along the width (1920 px)
    let n = |direction: u32| blur_hd("film_roll", &[("direction", ParamValue::Choice(direction))], 0.5, 18.0).1;
    assert!(n(0) < n(1), "along 1080 px: {}, along 1920 px: {}", n(0), n(1));
}

#[test]
fn slices_take_samples_only_while_they_move() {
    let n = |p: f32| blur_hd("slice", &[], p, 18.0).1;
    assert!(n(0.03) < n(0.6), "barely moving: {}, at speed: {}", n(0.03), n(0.6));
}

#[test]
fn every_transition_keeps_its_contract_with_a_real_shutter() {
    let (a, b) = (frame_a(), frame_b());
    for d in transitions() {
        let e = d.instance();
        for frames in [Some(18.0), Some(2.0)] {
            let at = |p: f32| apply_timed(&e, &a, &b, p, 1.0, frames);
            assert_eq!(at(0.0), a, "{} {frames:?}: p=0 is A", d.id);
            assert_eq!(at(1.0), b, "{} {frames:?}: p=1 is B", d.id);
            for p in [1e-6, 0.3, 0.5, 0.7, 0.999_999] {
                let m = at(p);
                assert!(m.px.iter().all(|v| v.is_finite()), "{} {frames:?} p={p}: non-finite", d.id);
                assert!(m.px.chunks(4).all(|c| (-1e-4..=1.0 + 1e-4).contains(&c[3])), "{} {frames:?} p={p}: alpha out of range", d.id);
                assert!(m.px.iter().all(|v| *v > -0.3 && *v < 50.0), "{} {frames:?} p={p}: wild values", d.id);
            }
            assert_eq!(at(0.37), at(0.37), "{} {frames:?}: not deterministic", d.id);
            let m = at(0.5);
            let (da, db) = (mean_abs(&m, &a), mean_abs(&m, &b));
            assert!(da > 0.005 && db > 0.005, "{} {frames:?}: midpoint equals one side (ΔA {da}, ΔB {db})", d.id);
        }
        // the first and last frames of an 18 frame transition stay close to the clips
        let near_a = mean_abs(&apply_timed(&e, &a, &b, 0.01, 1.0, Some(18.0)), &a);
        let near_b = mean_abs(&apply_timed(&e, &a, &b, 0.99, 1.0, Some(18.0)), &b);
        assert!(near_a < 0.06 && near_b < 0.06, "{}: jumps at the ends (A {near_a}, B {near_b})", d.id);
    }
}

#[test]
fn a_timed_slide_is_one_smear_that_shortens_with_length() {
    // Slide moves only the incoming picture: a white column on B, black A.
    let (column, black) = column_frames(480, 54, 120);
    let mut e = filmcraft_project::find_effect("slide").unwrap().instance();
    e.params.get_mut("motion_blur").unwrap().value = ParamValue::Float(50.0);
    e.params.get_mut("direction").unwrap().value = ParamValue::Choice(1); // along x
    let run = |frames: f32| lit_run(&apply_timed(&e, &black, &column, 0.5, 1.0, Some(frames)), 20, 0.002);
    let (first, last, values) = run(18.0);
    assert!(last - first >= 20, "the smear is {} px long", last - first + 1);
    let inner = &values[2..values.len() - 2];
    let mean = inner.iter().sum::<f32>() / inner.len() as f32;
    let darkest = inner.iter().copied().fold(f32::INFINITY, f32::min);
    assert!(darkest > mean * 0.5, "gaps inside the smear: darkest {darkest}, mean {mean}");
    let (first36, last36, _) = run(36.0);
    assert!(last36 - first36 < last - first, "36 frames: {} px, 18 frames: {} px", last36 - first36 + 1, last - first + 1);
}

#[test]
fn a_spring_that_turns_back_leaves_no_gaps_in_its_smear() {
    // At a full bounce the spring is fast in one part of the shutter and turns back in another: samples spread for the
    // whole path's length lie too far apart in the fast part.
    let (column, black) = column_frames(480, 8, 250);
    let mut e = filmcraft_project::find_effect("spring_motion").unwrap().instance();
    e.params.get_mut("motion_blur").unwrap().value = ParamValue::Float(50.0);
    e.params.get_mut("bounce").unwrap().value = ParamValue::Float(100.0);
    for step in 4..15 {
        let p = step as f32 / 18.0;
        let (first, last, v) = lit_run(&apply_timed(&e, &black, &column, p, 1.0, Some(18.0)), 4, 1e-4);
        let peak = |r: std::ops::Range<usize>| v[r].iter().copied().fold(0.0f32, f32::max);
        let gaps: Vec<usize> = (3..v.len().saturating_sub(3)).filter(|&i| v[i] < 0.4 * peak(i - 3..i).min(peak(i + 1..i + 4))).map(|i| first + i).collect();
        assert!(gaps.is_empty(), "at {p}: gaps at {gaps:?} in {first}..={last}");
    }
}

#[test]
fn turning_cards_blur_more_in_a_shorter_transition() {
    let (a, b) = (frame_a(), frame_b());
    for id in ["flip_motion", "roll", "spin_motion"] {
        let def = filmcraft_project::find_effect(id).unwrap();
        let (mut sharp, mut blurred) = (def.instance(), def.instance());
        sharp.params.get_mut("motion_blur").unwrap().value = ParamValue::Float(0.0);
        blurred.params.get_mut("motion_blur").unwrap().value = ParamValue::Float(50.0);
        let still = apply_timed(&sharp, &a, &b, 0.4, 1.0, Some(9.0));
        let blur = |frames: f32| mean_abs(&apply_timed(&blurred, &a, &b, 0.4, 1.0, Some(frames)), &still);
        let (short, long) = (blur(9.0), blur(36.0));
        assert!(long > 0.0, "{id}: no blur at 36 frames");
        assert!(short > long * 1.5, "{id}: 9 frames differ from sharp by {short}, 36 frames by {long}");
    }
}
