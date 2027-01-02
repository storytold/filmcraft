//! GPU-vs-CPU parity of the stabilizer analysis stages: the prefilter (`smooth_gray`) and the
//! ECC-like step refinement (`refine_similarity`) of `filmcraft_render` are the reference.
//!
//! Tolerances: the prefilter is a cascade of f32 sums (the GPU sums the 25-tap box directly, the
//! CPU slides a running sum), so values inside 0..1 may differ by a few 1e-5; the refinement
//! accumulates in f32 where the CPU uses f64, so the fitted similarity may differ by ~1e-3 px and
//! ~1e-6 rad / relative scale. Both are far below what the tracker can see (the step noise of the
//! tracker is ~0.02 px and ~1e-4 rad at the analysis size).

use super::blend_tests::device;
use super::stab::GpuStab;
use filmcraft_geom::{Affine, Vec2};
use filmcraft_render::stab_gpu::BlockFrame;
use filmcraft_render::track::{Gray, MAX_FEATURES, Prepared, features, refine_similarity, track_pairs_cpu};
use filmcraft_render::vfx::smooth_gray;

/// A deterministic textured frame: smooth blobs plus fine detail, like the interior footage the
/// analysis frames are taken from (values in 0..1).
fn texture(w: usize, h: usize) -> Gray {
    let mut px = vec![0.0f32; w * h];
    for y in 0..h {
        for x in 0..w {
            let (u, v) = (x as f32, y as f32);
            let t = (0.21 * u).sin() * (0.17 * v).cos() + 0.5 * (0.43 * (u + v)).sin() + 0.35 * ((0.9 * u - 0.6 * v).sin() * (0.75 * v).cos());
            px[y * w + x] = (0.5 + 0.3 * t + 0.05 * (1.3 * u + 2.1 * v).sin()).clamp(0.0, 1.0);
        }
    }
    Gray::new(w, h, px)
}

/// `src` sampled with a constant shift (frame B of a pair that moved by that shift).
fn shift(src: &Gray, dx: f32, dy: f32) -> Gray {
    let (w, h) = (src.w, src.h);
    let px: Vec<f32> = (0..w * h).map(|i| src.sample((i % w) as f32 - dx, (i / w) as f32 - dy)).collect();
    Gray::new(w, h, px)
}

fn frame(region: &[[f64; 2]]) -> Vec<Vec2> {
    region.iter().map(|p| Vec2::new(p[0], p[1])).collect()
}

#[test]
fn prefilter_ops_match_their_definition() {
    let Some((dev, q)) = device() else { return };
    let g = GpuStab::new(None, &dev, &q);
    let (w, h) = (8usize, 6usize);
    let src: Vec<f32> = (0..w * h).map(|i| (i as f32) * 0.37 - 3.0).collect();
    let k = [1.0 / 16.0, 4.0 / 16.0, 6.0 / 16.0, 4.0 / 16.0, 1.0 / 16.0];
    let at = |a: &[f32], x: i32, y: i32| a[(y.clamp(0, h as i32 - 1) * w as i32 + x.clamp(0, w as i32 - 1)) as usize];
    let mut exp_h = vec![0.0f32; w * h];
    for y in 0..h as i32 {
        for x in 0..w as i32 {
            exp_h[(y * w as i32 + x) as usize] = (0..5).map(|i| k[i] * at(&src, x + i as i32 - 2, y)).sum();
        }
    }
    let got_h = g.debug_op(1, w as u32, h as u32, [0.0; 4], &src, None, None);
    let dh: f32 = exp_h.iter().zip(&got_h).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
    eprintln!("[dbg] binom_h max diff {dh:.3e}  exp[0..3] {:?} got[0..3] {:?}", &exp_h[..3], &got_h[..3]);
    let got_sq = g.debug_op(5, w as u32, h as u32, [1.0, 0.0, 0.0, 0.0], &src, None, None);
    let mut exp_sq = vec![0.0f32; w * h];
    for y in 0..h as i32 {
        for x in 0..w as i32 {
            let mut s = 0.0f32;
            for i in -1..=1 {
                let v = at(&src, x + i, y);
                s += v * v;
            }
            exp_sq[(y * w as i32 + x) as usize] = s / 3.0;
        }
    }
    let dsq: f32 = exp_sq.iter().zip(&got_sq).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
    eprintln!("[dbg] box_h_sq max diff {dsq:.3e}  exp[0..3] {:?} got[0..3] {:?}", &exp_sq[..3], &got_sq[..3]);
    let got_hbox = g.debug_op(3, w as u32, h as u32, [1.0, 0.0, 0.0, 0.0], &src, None, None);
    let mut exp_hbox = vec![0.0f32; w * h];
    for y in 0..h as i32 {
        for x in 0..w as i32 {
            exp_hbox[(y * w as i32 + x) as usize] = (-1..=1).map(|i| at(&src, x + i, y)).sum::<f32>() / 3.0;
        }
    }
    let dbx: f32 = exp_hbox.iter().zip(&got_hbox).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
    eprintln!("[dbg] box_h max diff {dbx:.3e}  exp[0..3] {:?} got[0..3] {:?}", &exp_hbox[..3], &got_hbox[..3]);
    assert!(dh < 1e-5 && dsq < 1e-4 && dbx < 1e-5);
}

#[test]
fn prefilter_matches_cpu() {
    let Some((dev, q)) = device() else { return };
    let g = GpuStab::new(None, &dev, &q);
    let img = texture(211, 157);
    let cpu = smooth_gray(&img);
    let gpu = g.smooth_gray(&img).expect("gpu prefilter");
    assert_eq!((gpu.w, gpu.h), (img.w, img.h));
    let mut max = 0.0f32;
    let mut sum = 0.0f64;
    for (a, b) in cpu.px.iter().zip(&gpu.px) {
        let d = (a - b).abs();
        max = max.max(d);
        sum += d as f64;
    }
    let mean = sum / cpu.px.len() as f64;
    eprintln!("prefilter GPU vs CPU: max {max:.2e} mean {mean:.2e}");
    assert!(max < 1e-3, "max |GPU - CPU| {max:.3e}");
    assert!(mean < 1e-4, "mean |GPU - CPU| {mean:.3e}");
}

#[test]
fn features_match_cpu() {
    let Some((dev, q)) = device() else { return };
    let g = GpuStab::new(None, &dev, &q);
    let (w, h) = (801, 601); // the analysis grid's proportions: a 4 px grid, ~470k px
    // the analysis runs the features on the prefiltered frame
    let img = smooth_gray(&texture(w, h));
    let region = frame(&[[40.0, 30.0], [w as f64 - 60.0, 30.0], [w as f64 - 60.0, h as f64 - 40.0], [40.0, h as f64 - 40.0]]);
    let cpu = features(&img, &region, MAX_FEATURES, 5.0);
    let gpu = g.features(&img, &region, MAX_FEATURES, 5.0).expect("gpu features");
    // the same points: every GPU point has a CPU point within 0.01 px and back
    let nearest = |p: [f32; 2], set: &[[f32; 2]]| set.iter().map(|q| ((q[0] - p[0]).powi(2) + (q[1] - p[1]).powi(2)).sqrt()).fold(f32::INFINITY, f32::min);
    let d_gpu: Vec<f32> = gpu.iter().map(|p| nearest(*p, &cpu)).collect();
    let d_cpu: Vec<f32> = cpu.iter().map(|p| nearest(*p, &gpu)).collect();
    let worst = |v: &[f32]| v.iter().copied().fold(0.0f32, f32::max);
    let same = gpu.iter().filter(|p| cpu.contains(p)).count();
    eprintln!("features CPU {} GPU {} exact {}  worst GPU→CPU {:.3}  CPU→GPU {:.3}", cpu.len(), gpu.len(), same, worst(&d_gpu), worst(&d_cpu));
    assert!(!cpu.is_empty(), "cpu found nothing");
    assert_eq!(gpu.len(), cpu.len(), "gpu found {} points, cpu {}", gpu.len(), cpu.len());
    assert_eq!(same, cpu.len(), "gpu points differ from cpu");
}

#[test]
fn lk_matches_cpu() {
    let Some((dev, q)) = device() else { return };
    let g = GpuStab::new(None, &dev, &q);
    let (w, h) = (801, 601);
    let a = smooth_gray(&texture(w, h));
    // b(x) = a(truth⁻¹(x)): the same frame moved by a known similarity
    let (cx, cy) = (w as f64 / 2.0, h as f64 / 2.0);
    let (tx, ty, th, s): (f64, f64, f64, f64) = (0.7, -0.45, 0.0015, 1.0006);
    let (sn, cs) = th.sin_cos();
    let truth = Affine { a: s * cs, b: s * sn, c: -s * sn, d: s * cs, e: cx + tx - (s * cs * cx - s * sn * cy), f: cy + ty - (s * sn * cx + s * cs * cy) };
    let inv = truth.inverse().expect("invertible");
    let mut px = vec![0.0f32; w * h];
    for y in 0..h {
        for x in 0..w {
            let p = inv.apply(Vec2::new(x as f64, y as f64));
            px[y * w + x] = a.sample(p.x as f32, p.y as f32);
        }
    }
    let b = Gray::new(w, h, px);
    let region = frame(&[[40.0, 30.0], [w as f64 - 60.0, 30.0], [w as f64 - 60.0, h as f64 - 40.0], [40.0, h as f64 - 40.0]]);
    let feats = features(&a, &region, MAX_FEATURES, 5.0);
    let pa = Prepared::new(a.clone());
    let pb = Prepared::new(b.clone());
    let cpu = track_pairs_cpu(&pa, &pb, &feats);
    let gpu = g.lk_pairs(&pa, &pb, &feats).expect("gpu lk");
    // the same starting points on both sides: the largest |q_gpu − q_cpu|
    let key = |p: Vec2| (p.x.to_bits(), p.y.to_bits());
    let cpu_map: std::collections::HashMap<(u64, u64), Vec2> = cpu.iter().map(|(p, q)| (key(*p), *q)).collect();
    let gpu_map: std::collections::HashMap<(u64, u64), Vec2> = gpu.iter().map(|(p, q)| (key(*p), *q)).collect();
    let mut worst = 0.0f32;
    let mut same = 0usize;
    for (k, qg) in &gpu_map {
        if let Some(qc) = cpu_map.get(k) {
            same += 1;
            let d = (((qg.x - qc.x).powi(2) + (qg.y - qc.y).powi(2)) as f32).sqrt();
            worst = worst.max(d);
        }
    }
    let only_gpu = gpu.len() - same;
    let only_cpu = cpu.len() - same;
    eprintln!("lk CPU {} GPU {} same-start {} only-gpu {} only-cpu {}  worst |Δq| {:.2e} px", cpu.len(), gpu.len(), same, only_gpu, only_cpu, worst);
    assert!(cpu.len() > 300, "too few tracked features: {}", cpu.len());
    assert!(worst < 5e-3, "worst |Δq| {worst:.3e} px");
    assert!(only_gpu + only_cpu <= 4, "validity differs on {} features", only_gpu + only_cpu);
}

/// The block path of stage C: one call tracks several pairs whose frames share the block's
/// frame buffer (the pyramid is built on the GPU from the uploaded base levels), and gives the
/// same matches as the single-pair call and the CPU reference.
#[test]
fn lk_block_matches_single_pairs() {
    let Some((dev, q)) = device() else { return };
    let g = GpuStab::new(None, &dev, &q);
    let (w, h) = (801usize, 601usize);
    let a = smooth_gray(&texture(w, h));
    let shift = |src: &Gray, dx: f32, dy: f32| {
        let px: Vec<f32> = (0..w * h).map(|i| src.sample((i % w) as f32 - dx, (i / w) as f32 - dy)).collect();
        Gray::new(w, h, px)
    };
    let b = shift(&a, 0.6, -0.4);
    let c = shift(&b, 0.5, 0.3);
    let region = frame(&[[40.0, 30.0], [w as f64 - 60.0, 30.0], [w as f64 - 60.0, h as f64 - 40.0], [40.0, h as f64 - 40.0]]);
    let fa = features(&a, &region, MAX_FEATURES, 5.0);
    let fb = features(&b, &region, MAX_FEATURES, 5.0);
    let blk = g.lk_block(1, &[BlockFrame::Gray(&a), BlockFrame::Gray(&b), BlockFrame::Gray(&c)], &[(0, 1), (1, 2)], &[&fa, &fb]).expect("block lk");
    let one = g.lk_pairs(&Prepared::flat(a.clone()), &Prepared::flat(b.clone()), &fa).expect("single lk");
    assert_eq!(blk.len(), 2);
    assert!(!blk[0].is_empty() && !blk[1].is_empty(), "no matches");
    let mut worst = 0.0f32;
    let _same = blk[0].len().min(one.len());
    for (p, o) in blk[0].iter().zip(&one) {
        assert_eq!((p.0.x.to_bits(), p.0.y.to_bits()), (o.0.x.to_bits(), o.0.y.to_bits()), "start points differ");
        worst = worst.max((((p.1.x - o.1.x).powi(2) + (p.1.y - o.1.y).powi(2)) as f32).sqrt());
    }
    // the second pair against its single-pair call: same starting points, same count, same ends
    let two = g.lk_pairs(&Prepared::flat(b.clone()), &Prepared::flat(c.clone()), &fb).expect("single lk 2");
    assert_eq!(blk[1].len(), two.len(), "pair 2: block and single tracked different counts");
    let mut worst_second = 0.0f32;
    for (p, o) in blk[1].iter().zip(&two) {
        assert_eq!((p.0.x.to_bits(), p.0.y.to_bits()), (o.0.x.to_bits(), o.0.y.to_bits()), "pair 2: start points differ");
        worst_second = worst_second.max((((p.1.x - o.1.x).powi(2) + (p.1.y - o.1.y).powi(2)) as f32).sqrt());
    }
    let cpu = track_pairs_cpu(&Prepared::new(b.clone()), &Prepared::new(c.clone()), &fb);
    let mut worst_cpu = 0.0f32;
    let mut compared = 0usize;
    for (p, q1) in &blk[1] {
        if let Some((_, cq)) = cpu.iter().find(|(sp, _)| sp.x == p.x && sp.y == p.y) {
            compared += 1;
            worst_cpu = worst_cpu.max((((q1.x - cq.x).powi(2) + (q1.y - cq.y).powi(2)) as f32).sqrt());
        }
    }
    eprintln!(
        "[blk] pairs {} + {}  block-vs-single {:.2e} / {:.2e} px  block-vs-cpu {:.2e} px ({compared}/{} compared)",
        blk[0].len(),
        blk[1].len(),
        worst,
        worst_second,
        worst_cpu,
        blk[1].len()
    );
    assert_eq!(blk[0].len(), one.len(), "block and single tracked different counts");
    assert_eq!(cpu.len(), two.len(), "single and CPU tracked different counts");
    assert_eq!(compared, blk[1].len(), "every pair-2 start point is in the CPU result too");
    assert!(worst < 1e-6, "block vs single {worst:.3e} px");
    assert!(worst_second < 1e-6, "pair 2: block vs single {worst_second:.3e} px");
    assert!(worst_cpu < 5e-3, "block vs cpu {worst_cpu:.3e} px");
}

#[test]
fn refinement_matches_cpu() {
    let Some((dev, q)) = device() else { return };
    let g = GpuStab::new(None, &dev, &q);
    let (w, h) = (801, 601); // > 400 000 px: the 4 px grid, as on the 1560×1040 analysis frames
    let a = texture(w, h);
    // b(x) = a(truth⁻¹(x)): the same texture moved by a known similarity
    let (cx, cy) = (w as f64 / 2.0, h as f64 / 2.0);
    let (tx, ty, th, s): (f64, f64, f64, f64) = (0.7, -0.45, 0.0015, 1.0006);
    let (sn, cs) = th.sin_cos();
    let truth = Affine { a: s * cs, b: s * sn, c: -s * sn, d: s * cs, e: cx + tx - (s * cs * cx - s * sn * cy), f: cy + ty - (s * sn * cx + s * cs * cy) };
    let inv = truth.inverse().expect("invertible");
    let mut px = vec![0.0f32; w * h];
    for y in 0..h {
        for x in 0..w {
            let p = inv.apply(Vec2::new(x as f64, y as f64));
            px[y * w + x] = a.sample(p.x as f32, p.y as f32);
        }
    }
    let b = Gray::new(w, h, px);
    let region = frame(&[[8.0, 8.0], [w as f64 - 8.0, 8.0], [w as f64 - 8.0, h as f64 - 8.0], [8.0, h as f64 - 8.0]]);
    // start from the raw LK answer: identity nudged off the truth, as the sparse fit lands it
    let init = Affine { a: 1.0, b: 0.0, c: 0.0, d: 1.0, e: 0.62, f: -0.38 };
    let cpu = refine_similarity(&a, &b, &region, init).expect("cpu refinement");
    let gpu = g.refine_similarity(&a, &b, &region, init).expect("gpu refinement");
    let params = |m: &Affine| {
        let s = (m.a * m.a + m.b * m.b).sqrt();
        [m.e, m.f, m.b.atan2(m.a), s.ln()]
    };
    let (pc, pg, pt) = (params(&cpu), params(&gpu), params(&truth));
    eprintln!("refine CPU  tx {:.5} ty {:.5} th {:.6} ln s {:.6}", pc[0], pc[1], pc[2], pc[3]);
    eprintln!("refine GPU  tx {:.5} ty {:.5} th {:.6} ln s {:.6}", pg[0], pg[1], pg[2], pg[3]);
    eprintln!("refine truth tx {:.5} ty {:.5} th {:.6} ln s {:.6}", pt[0], pt[1], pt[2], pt[3]);
    // the refinement recovers the known motion from the nudged start
    assert!((pc[0] - pt[0]).abs() < 0.05 && (pc[1] - pt[1]).abs() < 0.05, "cpu refinement off the truth");
    // GPU against CPU
    assert!((pg[0] - pc[0]).abs() < 2e-3, "tx {:.5} vs {:.5}", pg[0], pc[0]);
    assert!((pg[1] - pc[1]).abs() < 2e-3, "ty {:.5} vs {:.5}", pg[1], pc[1]);
    assert!((pg[2] - pc[2]).abs() < 2e-5, "angle {:.7} vs {:.7}", pg[2], pc[2]);
    assert!((pg[3] - pc[3]).abs() < 2e-5, "ln scale {:.7} vs {:.7}", pg[3], pc[3]);
}

/// The resident path (D2): a frame prepared into a resident slot gives the same prefiltered gray
/// (`resident_gray`), the same features, LK and refinement as the plain gray block path.
#[test]
fn resident_frames_match_the_gray_path() {
    let Some((dev, q)) = device() else { return };
    let g = GpuStab::new(None, &dev, &q);
    let (w, h) = (801usize, 601usize);
    let raw_a = texture(w, h);
    let raw_b = shift(&smooth_gray(&raw_a), 0.6, -0.4);
    let ida = g.resident_prepare(&raw_a).expect("resident a");
    let idb = g.resident_prepare(&raw_b).expect("resident b");
    // the slot holds the prefiltered gray, equal to smooth_gray on the CPU
    let res_a = g.resident_gray(ida).expect("resident gray");
    let want = smooth_gray(&raw_a);
    let worst = res_a.px.iter().zip(&want.px).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
    assert!(worst < 1e-4, "resident gray vs cpu prefilter {worst:.3e}");
    let region = frame(&[[40.0, 30.0], [w as f64 - 60.0, 30.0], [w as f64 - 60.0, h as f64 - 40.0], [40.0, h as f64 - 40.0]]);
    let fr = [BlockFrame::Resident(ida), BlockFrame::Resident(idb)];
    let feats_res = g.features_block(1, &fr, &[(0, 1)], &region, MAX_FEATURES, 5.0).expect("features resident");
    let feats_gray = g.features(&res_a, &region, MAX_FEATURES, 5.0).expect("features gray");
    assert_eq!(feats_res[0], feats_gray, "features differ between resident and gray paths");
    let lk_res = g.lk_block(1, &fr, &[(0, 1)], &[feats_res[0].as_slice()]).expect("lk resident");
    let res_b = smooth_gray(&raw_b);
    let lk_gray = g.lk_block(1, &[BlockFrame::Gray(&res_a), BlockFrame::Gray(&res_b)], &[(0, 1)], &[feats_gray.as_slice()]).expect("lk gray");
    assert_eq!(lk_res[0].len(), lk_gray[0].len(), "lk counts differ");
    let mut worst_lk = 0.0f32;
    for (p, q2) in lk_res[0].iter().zip(&lk_gray[0]) {
        worst_lk = worst_lk.max((((p.1.x - q2.1.x).powi(2) + (p.1.y - q2.1.y).powi(2)) as f32).sqrt());
    }
    let init = Affine { a: 1.0, b: 0.0, c: 0.0, d: 1.0, e: 0.6, f: -0.4 };
    let rr = g.refine_block(1, &fr, &[(0, 1)], &region, &[init]).expect("refine resident");
    let rg = g.refine_similarity(&res_a, &smooth_gray(&raw_b), &region, init).expect("refine gray");
    let d = ((rr[0].expect("pair").e - rg.e).powi(2) + (rr[0].unwrap().f - rg.f).powi(2)).sqrt();
    eprintln!("[res] gray max {worst:.2e}  lk worst {worst_lk:.2e} px  refine d {d:.2e} px");
    assert!(worst_lk < 5e-3, "lk resident vs gray {worst_lk:.3e}");
    assert!(d < 1e-3, "refine resident vs gray {d:.3e}");
}

/// The prefilter straight from RGBA (D2): `smooth_rgba` matches the CPU chain `gray_of` +
/// `smooth_gray` (luma + sRGB curve of the shader against the `filmcraft_color` formulas).
#[test]
fn smooth_rgba_matches_gray_of_and_prefilter() {
    let Some((dev, q)) = device() else { return };
    let g = GpuStab::new(None, &dev, &q);
    let (w, h) = (801usize, 601usize);
    let base = texture(w, h);
    let mut px = vec![0.0f32; w * h * 4];
    for i in 0..w * h {
        let v = base.px[i];
        px[4 * i] = (v * 0.8).clamp(0.0, 1.0);
        px[4 * i + 1] = v;
        px[4 * i + 2] = (v * 0.6 + 0.1).clamp(0.0, 1.0);
        px[4 * i + 3] = 1.0;
    }
    let img = filmcraft_render::Image { w, h, px };
    let got = g.smooth_rgba(&img).expect("gpu rgba prefilter");
    let l2s = |v: f32| if v <= 0.003_130_8 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
    let gpx: Vec<f32> = img.px.as_chunks::<4>().0.iter().map(|p| l2s((0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2]).clamp(0.0, 1.0))).collect();
    let want = smooth_gray(&Gray::new(w, h, gpx));
    assert!(got.px.iter().all(|v| v.is_finite()), "the GPU prefilter returned a non-finite pixel");
    assert!(want.px.iter().all(|v| v.is_finite()), "the CPU prefilter returned a non-finite pixel");
    let worst = got.px.iter().zip(&want.px).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
    let mean = got.px.iter().zip(&want.px).map(|(a, b)| (a - b).abs() as f64).sum::<f64>() / (w * h) as f64;
    eprintln!("[rgba] smooth_rgba vs gray_of+smooth_gray: max {worst:.3e} mean {mean:.3e}");
    // the sRGB curve goes through the GPU `pow` (a few ulp off the CPU `powf`), which the contrast
    // normalisation of the prefilter then amplifies: up to ~4e-5 in gray (the tracker's step noise
    // is ~0.02 px, two orders above what that moves)
    assert!(worst < 1e-4, "worst {worst:.3e}");
}

/// The block features: one call over two frames/pairs gives the same picked points as the
/// single-pair calls and as the CPU reference.
#[test]
fn features_block_matches_single() {
    let Some((dev, q)) = device() else { return };
    let g = GpuStab::new(None, &dev, &q);
    let (w, h) = (801usize, 601usize);
    let a = smooth_gray(&texture(w, h));
    let b = shift(&a, 0.6, -0.4);
    let region = frame(&[[40.0, 30.0], [w as f64 - 60.0, 30.0], [w as f64 - 60.0, h as f64 - 40.0], [40.0, h as f64 - 40.0]]);
    let blk = g.features_block(7, &[BlockFrame::Gray(&a), BlockFrame::Gray(&b)], &[(0, 1), (1, 1)], &region, MAX_FEATURES, 5.0).expect("block features");
    let one_a = g.features(&a, &region, MAX_FEATURES, 5.0).expect("single a");
    let one_b = g.features(&b, &region, MAX_FEATURES, 5.0).expect("single b");
    let cpu_a = features(&a, &region, MAX_FEATURES, 5.0);
    assert_eq!(blk.len(), 2);
    assert_eq!(blk[0], one_a, "block and single differ on frame a");
    assert_eq!(blk[1], one_b, "block and single differ on frame b");
    assert_eq!(blk[0], cpu_a, "block and cpu differ on frame a");
    eprintln!("[fblk] pairs {} + {} points, equal to single and cpu", blk[0].len(), blk[1].len());
}

/// The block refinement: four pairs in one call give the same refinement as the single-pair
/// calls and the CPU loop (the same frames, two different initial affines each).
#[test]
fn refine_block_matches_single_and_cpu() {
    let Some((dev, q)) = device() else { return };
    let g = GpuStab::new(None, &dev, &q);
    let (w, h) = (401usize, 301usize);
    let a = smooth_gray(&texture(w, h));
    let b = shift(&a, 0.6, -0.4);
    let region = frame(&[[8.0, 8.0], [w as f64 - 8.0, 8.0], [w as f64 - 8.0, h as f64 - 8.0], [8.0, h as f64 - 8.0]]);
    let i1 = Affine { a: 1.0, b: 0.0, c: 0.0, d: 1.0, e: 0.6, f: -0.4 };
    let i2 = Affine { a: 1.0004, b: 0.0008, c: -0.0008, d: 1.0004, e: -0.3, f: 0.5 };
    let pairs = [(0usize, 1usize); 4];
    let inits = [i1, i2, i1, i2];
    let blk = g.refine_block(9, &[BlockFrame::Gray(&a), BlockFrame::Gray(&b)], &pairs, &region, &inits).expect("block refine");
    assert_eq!(blk.len(), 4);
    let params = |m: &Affine| {
        let s = (m.a * m.a + m.b * m.b).sqrt();
        [m.e, m.f, m.b.atan2(m.a), s.ln()]
    };
    let mut worst = 0.0f64;
    for (k, init) in inits.iter().enumerate() {
        let single = g.refine_similarity(&a, &b, &region, *init).expect("single refine");
        let cpu = refine_similarity(&a, &b, &region, *init).expect("cpu refine");
        let got = blk[k].expect("pair refined");
        let (p, ps, pc) = (params(&got), params(&single), params(&cpu));
        assert!((p[0] - ps[0]).abs() < 1e-4 && (p[1] - ps[1]).abs() < 1e-4, "block vs single tx/ty");
        worst = worst.max((p[0] - pc[0]).abs()).max((p[1] - pc[1]).abs());
        assert!((p[2] - pc[2]).abs() < 2e-5 && (p[3] - pc[3]).abs() < 2e-5, "block vs cpu angle/scale");
    }
    eprintln!("[rblk] 4 pairs refined, block==single, worst vs cpu {worst:.2e} px");
    assert!(worst < 2e-3, "block vs cpu {worst:.3e} px");
}

/// Per-call cost of the two GPU stages on the analysis working size (1560×1040, the `detailed`
/// analysis grid), printed for sizing the port: run with `--ignored --nocapture`.
#[test]
#[ignore = "timing probe, not a correctness test"]
fn stage_cost_on_analysis_size() {
    // The production path asks for HighPerformance, so time that adapter (in this crate's other
    // tests `device()` takes whatever the default preference gives, an iGPU here).
    let instance = crate::adapter::native_instance();
    let adapters = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::all()));
    let Ok(adapter) = crate::adapter::pick(&adapters, None, wgpu::PowerPreference::HighPerformance) else { return };
    eprintln!("[cost] adapter: {}", adapter.get_info().name);
    let limits = wgpu::Limits {
        max_storage_buffer_binding_size: adapter.limits().max_storage_buffer_binding_size,
        max_buffer_size: adapter.limits().max_buffer_size,
        ..Default::default()
    };
    let desc = wgpu::DeviceDescriptor { required_features: crate::optional_features(&adapter), required_limits: limits, ..Default::default() };
    let Ok((dev, q)) = pollster::block_on(adapter.request_device(&desc)) else { return };
    let g = GpuStab::new(None, &dev, &q);
    let (w, h) = (1560usize, 1040usize);
    let src: Vec<f32> = (0..w * h).map(|i| ((i % 9973) as f32 / 9973.0).sin().abs()).collect();
    let a = Gray::new(w, h, src.clone());
    let b = a.clone();
    let region = frame(&[[8.0, 8.0], [w as f64 - 8.0, 8.0], [w as f64 - 8.0, h as f64 - 8.0], [8.0, h as f64 - 8.0]]);
    let init = Affine { a: 1.0, b: 0.0, c: 0.0, d: 1.0, e: 0.1, f: 0.0 };
    // warm up the pools
    let _ = g.smooth_gray(&a);
    let _ = g.refine_similarity(&a, &b, &region, init);
    let feats = g.features(&a, &region, MAX_FEATURES, 5.0).expect("features");
    let pa = Prepared::new(a.clone());
    let pb = Prepared::new(b.clone());
    let _ = g.lk_pairs(&pa, &pb, &feats);
    let t = std::time::Instant::now();
    for _ in 0..20 {
        let _ = g.smooth_gray(&a).expect("prefilter");
    }
    let pre = t.elapsed().as_secs_f64() * 50.0;
    let img = filmcraft_render::Image { w, h, px: (0..w * h * 4).map(|i| ((i % 7919) as f32 / 7919.0).sin().abs()).collect() };
    let _ = g.smooth_rgba(&img).expect("prefilter rgba");
    let t = std::time::Instant::now();
    for _ in 0..10 {
        let _ = g.smooth_rgba(&img).expect("prefilter rgba");
    }
    let prergba = t.elapsed().as_secs_f64() * 100.0;
    let t = std::time::Instant::now();
    for _ in 0..20 {
        let _ = g.features(&a, &region, MAX_FEATURES, 5.0).expect("features");
    }
    let feat = t.elapsed().as_secs_f64() * 50.0;
    let t = std::time::Instant::now();
    for _ in 0..20 {
        let _ = g.lk_pairs(&pa, &pb, &feats).expect("lk");
    }
    let lk_ms = t.elapsed().as_secs_f64() * 50.0;
    // a block of 16 pairs (the same pair sixteen times): what one block submission costs
    let pairs16: Vec<(usize, usize)> = vec![(0, 1); 16];
    let feats16: Vec<&[[f32; 2]]> = vec![feats.as_slice(); 16];
    let _ = g.lk_block(1, &[BlockFrame::Gray(&a), BlockFrame::Gray(&b)], &pairs16, &feats16).expect("block");
    let t = std::time::Instant::now();
    for _ in 0..5 {
        let _ = g.lk_block(1, &[BlockFrame::Gray(&a), BlockFrame::Gray(&b)], &pairs16, &feats16).expect("block");
    }
    let blk = t.elapsed().as_secs_f64() * 200.0;
    let _ = g.features_block(2, &[BlockFrame::Gray(&a), BlockFrame::Gray(&b)], &pairs16, &region, MAX_FEATURES, 5.0).expect("fblock");
    let t = std::time::Instant::now();
    for _ in 0..5 {
        let _ = g.features_block(2, &[BlockFrame::Gray(&a), BlockFrame::Gray(&b)], &pairs16, &region, MAX_FEATURES, 5.0).expect("fblock");
    }
    let fblk = t.elapsed().as_secs_f64() * 200.0;
    // resident path (D2) on the analysis size: frames into slots, the three block stages on them
    let ida = g.resident_prepare(&a).expect("resident a");
    let idb = g.resident_prepare(&b).expect("resident b");
    let fr = [BlockFrame::Resident(ida), BlockFrame::Resident(idb)];
    let fr16 = g.features_block(5, &fr, &pairs16, &region, MAX_FEATURES, 5.0).expect("features resident");
    let fr_s = fr16[0].clone();
    let fr_refs: Vec<&[[f32; 2]]> = vec![fr_s.as_slice(); 16];
    let _ = g.lk_block(5, &fr, &pairs16, &fr_refs).expect("lk resident");
    let inits16: Vec<Affine> = vec![init; 16];
    let _ = g.refine_block(5, &fr, &pairs16, &region, &inits16).expect("refine resident");
    let _ = g.refine_block(3, &[BlockFrame::Gray(&a), BlockFrame::Gray(&b)], &pairs16, &region, &inits16).expect("rblock");
    let t = std::time::Instant::now();
    for _ in 0..5 {
        let _ = g.refine_block(3, &[BlockFrame::Gray(&a), BlockFrame::Gray(&b)], &pairs16, &region, &inits16).expect("rblock");
    }
    let rblk = t.elapsed().as_secs_f64() * 200.0;
    let t = std::time::Instant::now();
    for _ in 0..20 {
        let _ = g.refine_similarity(&a, &b, &region, init);
    }
    let refi = t.elapsed().as_secs_f64() * 50.0;
    // one dispatch round trip, to separate the fixed cost of a submit+readback from the work
    let t = std::time::Instant::now();
    for _ in 0..5 {
        let _ = g.debug_op(3, 1560, 1040, [12.0, 0.0, 0.0, 0.0], &src, None, None);
    }
    let one = t.elapsed().as_secs_f64() * 200.0;
    eprintln!(
        "[cost] smooth_gray {pre:.2} ms/call  smooth_rgba {prergba:.2} ms/call  features {feat:.2} ms/pair  lk {lk_ms:.2} ms/pair  lk_block(16) {blk:.2} ms\n[cost] features_block(16) {fblk:.2} ms  refine_block(16) {rblk:.2} ms  refine_similarity {refi:.2} ms/pair  single op {one:.2} ms  (1560×1040)"
    );
}
