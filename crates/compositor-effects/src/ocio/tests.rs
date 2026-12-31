use super::*;
use crate::{EffectEnv, EffectHost, Image, LayerPixels, run_fx};

fn close(a: M3, b: M3, tol: f64) {
    for i in 0..3 {
        for j in 0..3 {
            assert!((a[i][j] - b[i][j]).abs() < tol, "{a:?} vs {b:?}");
        }
    }
}

#[test]
fn built_in_spaces_match_project_rgb_to_xyz() {
    // The same gamut can have several transfer curves. Compare in linear light,
    // both at the native white and at the D65 reference used for conversions.
    for (name, project) in [
        ("sRGB", ColorSpace::Srgb),
        ("Linear Rec.709 (sRGB)", ColorSpace::Rec709),
        ("Gamma 2.4 Rec.709", ColorSpace::Rec709),
        ("Linear Rec.2020", ColorSpace::Rec2020),
        ("Gamma 2.4 Rec.2020", ColorSpace::Rec2020),
        ("Linear P3-D65", ColorSpace::DisplayP3),
        ("Display P3", ColorSpace::DisplayP3),
        ("ACEScg", ColorSpace::AcesCg),
        ("ACEScct", ColorSpace::AcesCg),
        ("ACES2065-1", ColorSpace::Aces2065),
    ] {
        let ocio = space_by_name(name).expect(name);
        let native = rgb_to_xyz(project.primaries(), project.white());
        close(ocio.to_ref(false), native, 1e-9);
        close(ocio.to_ref(true), project.to_xyz(), 1e-9);
    }
}

#[test]
fn aces_matrices_match_published_values() {
    let ap0 = space_by_name("ACES2065-1").unwrap();
    let ap1 = space_by_name("ACEScg").unwrap();
    // Academy S-2014-004 AP0 → AP1.
    close(
        matrix(ap0, ap1),
        [
            [1.451_439_316_1, -0.236_510_746_9, -0.214_928_569_3],
            [-0.076_553_773_4, 1.176_229_699_8, -0.099_675_926_4],
            [0.008_316_148_4, -0.006_032_449_8, 0.997_716_301_4],
        ],
        2e-4,
    );
    // ACEScg → linear Rec.709 with Bradford adaptation (published ACES config value).
    let lin = space_by_name("Linear Rec.709 (sRGB)").unwrap();
    close(matrix(ap1, lin), [[1.705_05, -0.621_79, -0.083_26], [-0.130_26, 1.140_80, -0.010_55], [-0.024_00, -0.128_97, 1.152_97]], 2e-3);
    // White maps to white.
    let w = mul_vec(&matrix(ap1, lin), [1.0, 1.0, 1.0]);
    assert!(w.iter().all(|v| (v - 1.0).abs() < 1e-3), "{w:?}");
}

#[test]
fn transfer_functions_round_trip() {
    for tf in [Tf::Srgb, Tf::Gamma(2.4), Tf::AcesCct, Tf::Pq] {
        for v in [0.0, 0.001, 0.18, 0.5, 1.0, 4.0] {
            let r = tf.decode(tf.encode(v));
            assert!((r - v).abs() < 1e-6 * v.max(1.0), "{tf:?} {v} {r}");
        }
    }
    // ACEScct of 18 % grey (S-2016-001).
    assert!((Tf::AcesCct.encode(0.18) - 0.413_588).abs() < 1e-5);
    // PQ: 100 nits (1.0) encodes to ≈ 0.508.
    assert!((Tf::Pq.encode(1.0) - 0.508).abs() < 1e-3);
}

#[test]
fn color_space_transform_effect_round_trips() {
    let img = Image::filled(4, 4, [0.2, 0.5, 0.7, 1.0]);
    let srgb = SPACES.iter().position(|s| s.name == "sRGB").unwrap() as u32;
    let cg = SPACES.iter().position(|s| s.name == "ACEScg").unwrap() as u32;
    let a = run_fx("ec.color.ociocolorspace", &[("source", Value::Enum(srgb)), ("destination", Value::Enum(cg))], img.clone(), 0.0, EffectEnv::default());
    assert_ne!(a.img.data, img.data);
    let b = run_fx("ec.color.ociocolorspace", &[("source", Value::Enum(cg)), ("destination", Value::Enum(srgb))], a.img.clone(), 0.0, EffectEnv::default());
    let c = run_fx(
        "ec.color.ociocolorspace",
        &[("source", Value::Enum(srgb)), ("destination", Value::Enum(cg)), ("direction", Value::Enum(1))],
        a.img,
        0.0,
        EffectEnv::default(),
    );
    for (x, y) in b.img.data.iter().zip(&img.data).chain(c.img.data.iter().zip(&img.data)) {
        assert!((0..4).all(|k| (x[k] - y[k]).abs() < 1e-4), "{x:?} {y:?}");
    }
}

#[test]
fn cdl_math() {
    let cdl = Cdl { slope: [1.2, 1.0, 0.8], offset: [0.05, 0.0, -0.02], power: [1.1, 1.0, 0.9], sat: 0.8 };
    let c = [0.3, 0.5, 0.7];
    // Hand computation of the v1.2 formula.
    let sop = [(0.3f64 * 1.2 + 0.05).powf(1.1), 0.5, (0.7f64 * 0.8 - 0.02).powf(0.9)];
    let l = sop[0] * 0.2126 + sop[1] * 0.7152 + sop[2] * 0.0722;
    let want = sop.map(|v| l + 0.8 * (v - l));
    let got = cdl.apply(c, true);
    for k in 0..3 {
        assert!((got[k] - want[k]).abs() < 1e-12);
    }
    let back = cdl.invert(got, true);
    for k in 0..3 {
        assert!((back[k] - c[k]).abs() < 1e-9);
    }
    // v1.2 clamps, No Clamp keeps negatives.
    let neg = Cdl { offset: [-0.5; 3], ..Cdl::default() };
    assert_eq!(neg.apply([0.2; 3], true), [0.0; 3]);
    assert!((neg.apply([0.2; 3], false)[0] + 0.3).abs() < 1e-12);
    let img = Image::filled(2, 2, [0.3, 0.5, 0.7, 1.0]);
    let out = run_fx("ec.color.ociocdl", &[("slopeRed", num(1.2)), ("offsetRed", num(0.05)), ("powerRed", num(1.1))], img, 0.0, EffectEnv::default());
    let r = (0.3f64 * 1.2 + 0.05).powf(1.1);
    assert!((out.img.get(0, 0)[0] as f64 - r).abs() < 1e-5);
}

fn identity_lattice(n: usize, f: impl Fn([f32; 3]) -> [f32; 3]) -> Vec<[f32; 3]> {
    let mut v = vec![];
    for b in 0..n {
        for g in 0..n {
            for r in 0..n {
                let s = (n - 1) as f32;
                v.push(f([r as f32 / s, g as f32 / s, b as f32 / s]));
            }
        }
    }
    v
}

/// Sony Imageworks `.spi1d`, `.spi3d` and `.spimtx` (Blender's configs use them, #410), and
/// malformed ones rejected without panicking.
#[test]
fn spi_files_parse() {
    let spi1d = "Version 1\nFrom 0.0 2.0\nLength 3\nComponents 1\n{\n0.0\n0.25\n1.0\n}\n";
    let x = parse_file(spi1d, "spi1d").unwrap();
    let o = x.apply([1.0, 0.5, 2.0], 1, false, "");
    assert!((o[0] - 0.25).abs() < 1e-6 && (o[1] - 0.125).abs() < 1e-6 && (o[2] - 1.0).abs() < 1e-6, "{o:?}");
    let back = x.apply(o, 1, true, "");
    assert!((back[0] - 1.0).abs() < 1e-5 && (back[2] - 2.0).abs() < 1e-5, "{back:?}");
    let three = parse_spi1d("Version 1\nFrom 0 1\nLength 2\nComponents 3\n{\n0 0 0\n1 0.5 2\n}\n").unwrap();
    assert_eq!(three.d1, vec![[0.0; 3], [1.0, 0.5, 2.0]]);
    let eof = parse_spi1d("Length 2\nFrom -1 2\n{\n0 1").unwrap();
    assert_eq!(eof.n1, 2);
    assert_eq!(eof.dmin, [-1.0; 3]);
    assert_eq!(eof.dmax, [2.0; 3]);
    assert_eq!(eof.n3, 0);
    assert!(eof.d3.is_empty());
    assert!(parse_spi1d("Length 2\n{\n0 1 2").is_none());
    let mut spi3d = String::from("SPILUT 1.0\n3 3\n2 2 2\n");
    for (r, g, b) in (0..8).map(|i| (i & 1, (i >> 1) & 1, i >> 2)) {
        spi3d += &format!("{r} {g} {b} {} {} {}\n", r as f32 * 0.5, g, b);
    }
    let lattice = parse_spi3d(&spi3d).unwrap();
    assert_eq!(lattice.n1, 0);
    assert!(lattice.d1.is_empty());
    assert_eq!(lattice.n3, 2);
    assert_eq!(lattice.dmin, [0.0; 3]);
    assert_eq!(lattice.dmax, [1.0; 3]);
    assert!(parse_spimtx("1 0 0 0 0 1 0 0 0 0 1 0 extra").is_none());
    let x = parse_file(&spi3d, "spi3d").unwrap();
    let o = x.apply([1.0, 0.5, 0.25], 1, false, "");
    assert!((o[0] - 0.5).abs() < 1e-6 && (o[1] - 0.5).abs() < 1e-6 && (o[2] - 0.25).abs() < 1e-6, "{o:?}");
    let m = parse_file("2 0 0 6553.5\n0 1 0 0\n0 0 1 0\n", "spimtx").unwrap();
    let o = m.apply([0.25, 0.5, 1.0], 1, false, "");
    assert!((o[0] - 0.6).abs() < 1e-6 && o[1] == 0.5 && o[2] == 1.0, "{o:?}");
    assert!((m.apply(o, 1, true, "")[0] - 0.25).abs() < 1e-6);
    for bad in [
        "Version 1\nFrom 0 1\nLength 99999999999\nComponents 1\n{\n0\n}\n",
        "Version 1\nFrom 1 0\nLength 2\nComponents 1\n{\n0\n1\n}\n",
        "Version 1\nFrom 0 1\nLength 3\nComponents 1\n{\n0\n1\n}\n",
        "Version 1\nFrom 0 1\nLength 2\nComponents 2\n{\n0 0\n1 1\n}\n",
    ] {
        assert!(parse_spi1d(bad).is_none(), "{bad}");
    }
    assert!(parse_spi3d("SPILUT 1.0\n3 3\n4000 4000 4000\n").is_none());
    assert!(parse_spi3d("SPILUT 1.0\n3 3\n2 2 2\n9 0 0 1 1 1\n").is_none());
    assert!(parse_spi3d("SPILUT 1.0\n3 3\n2 2 2\n0 0 0 1 1 1\n").is_none(), "incomplete lattice");
    assert!(parse_spimtx("1 0 0\n0 1 0\n").is_none());
    assert!(parse_spimtx("NaN 0 0 0 0 1 0 0 0 0 1 0").is_none());
}

#[test]
fn combined_cube_uses_the_last_input_range_for_both_stages() {
    // EffectCraft has one input domain. With the wider range last, the identity
    // shaper halves the input and the red/blue swap halves it again.
    let curve = "LUT_1D_INPUT_RANGE 0 1";
    let grid = "LUT_3D_INPUT_RANGE 0 2";
    for (first, last, expected) in [(curve, grid, [0.25, 0.125, 0.0625]), (grid, curve, [1.0, 0.5, 0.25])] {
        let mut text = format!("LUT_1D_SIZE 2\nLUT_3D_SIZE 2\n{first}\n{last}\n0 0 0\n1 1 1\n");
        for [r, g, b] in identity_lattice(2, |c| c) {
            text += &format!("{b} {g} {r}\n");
        }
        let file = parse_file(&text, "cube").unwrap();
        assert_eq!(file.apply([0.25, 0.5, 1.0], 1, false, ""), expected, "{last}");
    }
}

#[test]
fn three_dl_declared_depth_overrides_the_node_peak() {
    // The same 10-bit peak means white without a header and about a quarter
    // of full scale in a 12-bit file. Blue changes fastest on disk.
    let mut rows = String::new();
    for r in [0, 512, 1023] {
        for g in [0, 512, 1023] {
            for b in [0, 512, 1023] {
                rows += &format!("{r} {g} {b}\n");
            }
        }
    }
    let sample = |text: &str| parse_file(text, "3dl").unwrap().apply([0.0, 0.5, 1.0], 1, false, "");
    assert_eq!(sample(&rows), [0.0, 512.0 / 1023.0, 1.0]);
    assert_eq!(sample(&format!("Mesh 1 12\n{rows}")), [0.0, 512.0 / 4095.0, 1023.0 / 4095.0]);
}

#[test]
fn lut_files_parse_and_interpolate() {
    // .cube with a non-linear lattice: trilinear between lattice points.
    let f = |c: [f32; 3]| [c[0] * c[0], c[1], 1.0 - c[2]];
    let mut cube = String::from("LUT_3D_SIZE 3\n");
    for r in identity_lattice(3, f) {
        cube += &format!("{} {} {}\n", r[0], r[1], r[2]);
    }
    let Some(FileXform::Lut { lut, .. }) = parse_file(&cube, "cube") else { panic!() };
    // Trilinear between 0.5 (0.25) and 1.0 (1.0) at 0.75 → 0.625.
    let o = lut.apply_interp([0.75, 0.3, 0.2], 1);
    assert!((o[0] - 0.625).abs() < 1e-6 && (o[1] - 0.3).abs() < 1e-6 && (o[2] - 0.8).abs() < 1e-6, "{o:?}");
    // Nearest snaps.
    assert_eq!(lut.apply_interp([0.74, 0.0, 0.0], 0)[0], 0.25);
    // .3dl (blue fastest, 10-bit integers, mesh line).
    let mut tdl = String::from("0 511 1023\n");
    for r in 0..3 {
        for g in 0..3 {
            for b in 0..3 {
                let v = [r, g, b].map(|i| i as f64 * 511.5);
                tdl += &format!("{} {} {}\n", v[0].round(), v[1].round(), (1023.0 - v[2]).round());
            }
        }
    }
    let Some(FileXform::Lut { lut, .. }) = parse_file(&tdl, "3dl") else { panic!() };
    let o = lut.apply_interp([0.25, 0.5, 0.25], 1);
    assert!((o[0] - 0.25).abs() < 2e-3 && (o[1] - 0.5).abs() < 2e-3 && (o[2] - 0.75).abs() < 2e-3, "{o:?}");
    // .csp with a squaring pre-LUT on red and an identity 2³ lattice.
    let mut csp = String::from("CSPLUTV100\n3D\n\n3\n0 0.5 1\n0 0.25 1\n2\n0 1\n0 1\n2\n0 1\n0 1\n\n2 2 2\n");
    for r in identity_lattice(2, |c| c) {
        csp += &format!("{} {} {}\n", r[0], r[1], r[2]);
    }
    let x = parse_file(&csp, "csp").unwrap();
    let o = x.apply([0.5, 0.4, 0.6], 2, false, "");
    assert!((o[0] - 0.25).abs() < 1e-6 && (o[1] - 0.4).abs() < 1e-6, "{o:?}");
    let inv = x.apply(o, 2, true, "");
    assert!((inv[0] - 0.5).abs() < 1e-4, "{inv:?}");
    // A .csp whose header claims a huge or fractional table is refused before anything is reserved.
    let head = "CSPLUTV100\n{k}\n\n2\n0 1\n0 1\n2\n0 1\n0 1\n2\n0 1\n0 1\n\n";
    for (k, size) in [("3D", "100000 100000 100000"), ("3D", "130 130 130"), ("3D", "2.5 2.5 2.5"), ("1D", "4000000000000")] {
        let text = head.replace("{k}", k) + size + "\n0 0 0\n";
        assert!(parse_file(&text, "csp").is_none(), "{k} {size}");
    }
    // A short file that claims a valid size is refused once its rows run out.
    assert!(parse_file(&(head.replace("{k}", "3D") + "129 129 129\n0 0 0\n"), "csp").is_none());
    // CDL collection: pick by id.
    let ccc = r#"<ColorCorrectionCollection><ColorCorrection id="a"><SOPNode><Slope>2 2 2</Slope><Offset>0 0 0</Offset><Power>1 1 1</Power></SOPNode></ColorCorrection>
            <ColorCorrection id='b'><SOPNode><Slope>0.5 0.5 0.5</Slope></SOPNode><SatNode><Saturation>1</Saturation></SatNode></ColorCorrection></ColorCorrectionCollection>"#;
    let x = parse_file(ccc, "ccc").unwrap();
    assert!((x.apply([0.4; 3], 2, false, "b")[0] - 0.2).abs() < 1e-6);
    assert!((x.apply([0.4; 3], 2, false, "a")[0] - 0.8).abs() < 1e-6);
    assert!((x.apply([0.4; 3], 2, false, "")[0] - 0.8).abs() < 1e-6);
    // Effect with inline content; inverse of a 3D lattice.
    let img = Image::filled(2, 2, [0.6, 0.3, 0.2, 1.0]);
    let out = run_fx("ec.color.ociofile", &[("file", Value::Str(cube.clone()))], img.clone(), 0.0, EffectEnv::default());
    let back = run_fx("ec.color.ociofile", &[("file", Value::Str(cube)), ("direction", Value::Enum(1))], out.img, 0.0, EffectEnv::default());
    assert!((back.img.get(0, 0)[0] - 0.6).abs() < 1e-3, "{:?}", back.img.get(0, 0));
    assert!(parse_file("garbage", "3dl").is_none());
}

#[test]
fn display_and_look_transforms() {
    // Linear 0.18 through the sRGB display / Standard view = sRGB encoding of 0.18.
    let img = Image::filled(2, 2, [0.18, 0.18, 0.18, 1.0]);
    let out = run_fx("ec.color.ociodisplay", &[], img.clone(), 0.0, EffectEnv::default());
    assert!((out.img.get(0, 0)[0] as f64 - Tf::Srgb.encode(0.18)).abs() < 1e-5);
    let back = run_fx("ec.color.ociodisplay", &[("direction", Value::Enum(1))], out.img, 0.0, EffectEnv::default());
    assert!((back.img.get(0, 0)[0] - 0.18).abs() < 1e-5);
    // Tone mapped view keeps highlights below 1.
    let hot = Image::filled(1, 1, [8.0, 8.0, 8.0, 1.0]);
    let tm = run_fx("ec.color.ociodisplay", &[("view", Value::Enum(1))], hot, 0.0, EffectEnv::default());
    assert!(tm.img.get(0, 0)[0] < 1.0);
    assert!((tonemap_inv(tonemap(3.0)) - 3.0).abs() < 1e-9);
    // Looks: Warm raises red over blue; its inverse undoes it.
    let grey = Image::filled(1, 1, [0.18, 0.18, 0.18, 1.0]);
    let w = run_fx("ec.color.ociolook", &[("looks", Value::Str("Warm".into()))], grey.clone(), 0.0, EffectEnv::default());
    let px = w.img.get(0, 0);
    assert!(px[0] > px[2]);
    let u = run_fx("ec.color.ociolook", &[("looks", Value::Str("-Warm".into()))], w.img, 0.0, EffectEnv::default());
    assert!((u.img.get(0, 0)[0] - 0.18).abs() < 1e-4 && (u.img.get(0, 0)[2] - 0.18).abs() < 1e-4);
    assert_eq!(parse_looks("Warm, -Cool, nope").len(), 2);
}

#[test]
fn profile_converter_converts_and_round_trips() {
    let img = Image::filled(2, 2, [0.8, 0.4, 0.1, 1.0]);
    // sRGB → Rec. 2020 (relative), then back.
    let a = run_fx(
        "ec.utility.colorprofileconverter",
        &[("inputProfile", Value::Enum(1)), ("outputProfile", Value::Enum(3))],
        img.clone(),
        0.0,
        EffectEnv::default(),
    );
    assert_ne!(a.img.data, img.data);
    let b =
        run_fx("ec.utility.colorprofileconverter", &[("inputProfile", Value::Enum(3)), ("outputProfile", Value::Enum(1))], a.img, 0.0, EffectEnv::default());
    assert!((0..3).all(|k| (b.img.get(0, 0)[k] - img.get(0, 0)[k]).abs() < 1e-4));
    // Same profile both sides: identity. Working space defaults to sRGB.
    let c = run_fx(
        "ec.utility.colorprofileconverter",
        &[("inputProfile", Value::Enum(0)), ("outputProfile", Value::Enum(1))],
        img.clone(),
        0.0,
        EffectEnv::default(),
    );
    assert_eq!(c.img.data, img.data);
    // Perceptual pulls out-of-gamut colours inside: saturated Rec.2020 green into sRGB.
    let g = Image::filled(1, 1, [0.0, 1.0, 0.0, 1.0]);
    let rel = run_fx(
        "ec.utility.colorprofileconverter",
        &[("inputProfile", Value::Enum(3)), ("outputProfile", Value::Enum(1))],
        g.clone(),
        0.0,
        EffectEnv::default(),
    );
    assert!(rel.img.get(0, 0)[0] < 0.0);
    let per = run_fx(
        "ec.utility.colorprofileconverter",
        &[("inputProfile", Value::Enum(3)), ("outputProfile", Value::Enum(1)), ("intent", Value::Enum(0))],
        g,
        0.0,
        EffectEnv::default(),
    );
    assert!(per.img.get(0, 0).iter().all(|v| *v >= -1e-6));
}

struct RefHost(Image);
impl EffectHost for RefHost {
    fn layer(&self, _: u64, _: bool) -> Option<LayerPixels> {
        None
    }
    fn audio(&self, _: u64, _: f64, _: usize, _: u32) -> Option<Vec<f32>> {
        None
    }
    fn self_at(&self, _: f64, _: usize) -> Option<Buf> {
        Some(Buf { img: self.0.clone(), offset: [0.0; 2], scale: 1.0 })
    }
}

#[test]
fn color_stabilizer_curves_keep_first_tie_ignore_near_endpoints_and_extrapolate() {
    let mut img = Image::new(4, 1);
    img.data.copy_from_slice(&[[0.75, 0.00005, 0.75, 1.0], [0.25, 0.5, 0.5, 1.0], [0.25, 0.99995, 0.25, 1.0], [-0.5, 1.5, 1.5, 1.0]]);
    let mut reference = Image::new(3, 1);
    reference.data.copy_from_slice(&[[0.5, 0.8, 0.875, 1.0], [0.125, 0.25, 0.5, 1.0], [0.75, 0.75, 0.125, 1.0]]);
    let host = RefHost(reference);
    let env = EffectEnv { host: Some(&host), ..Default::default() };
    let vals = [
        ("stabilize", Value::Enum(2)),
        ("sampleSize", num(1.0)),
        ("blackPoint", Value::Vec2([0.0, 0.0])),
        ("midPoint", Value::Vec2([1.0, 0.0])),
        ("whitePoint", Value::Vec2([2.0, 0.0])),
    ];
    let out = run_fx("ec.color.colorstabilizer", &vals, img.clone(), 0.0, env);
    assert_eq!(out.img.data[1], [0.125, 0.25, 0.5, 1.0]);
    assert_eq!(out.img.data[3], [-0.25, 1.75, 1.25, 1.0]);
    let none = run_fx("ec.color.colorstabilizer", &vals, img.clone(), 0.0, EffectEnv::default());
    assert_eq!(none.img.data, img.data);
}

#[test]
fn color_stabilizer_matches_the_reference_frame() {
    let mk = |k: f32, o: f32| {
        let mut img = Image::new(40, 40);
        for y in 0..40 {
            for x in 0..40 {
                let v = (x as f32 / 40.0) * k + o;
                img.set(x, y, [v, v * 0.9, v * 0.8, 1.0]);
            }
        }
        img
    };
    let reference = mk(1.0, 0.0);
    let flicker = mk(0.8, 0.1);
    let host = RefHost(reference.clone());
    let env = EffectEnv { host: Some(&host), ..Default::default() };
    let pts = [("blackPoint", Value::Vec2([5.0, 20.0])), ("midPoint", Value::Vec2([20.0, 20.0])), ("whitePoint", Value::Vec2([35.0, 20.0]))];
    let mut vals: Vec<(&str, Value)> = pts.to_vec();
    vals.push(("stabilize", Value::Enum(1)));
    vals.push(("sampleSize", num(1.0)));
    let out = run_fx("ec.color.colorstabilizer", &vals, flicker.clone(), 0.0, env);
    for x in [5i64, 20, 35] {
        let (o, r) = (out.img.get(x, 20), reference.get(x, 20));
        assert!((o[0] - r[0]).abs() < 0.01, "x {x}: {o:?} vs {r:?}");
    }
    // Deterministic, and a no-op without a host.
    let again = run_fx("ec.color.colorstabilizer", &vals, flicker.clone(), 0.0, env);
    assert_eq!(out.img.data, again.img.data);
    let none = run_fx("ec.color.colorstabilizer", &vals, flicker.clone(), 0.0, EffectEnv::default());
    assert_eq!(none.img.data, flicker.data);
    // Brightness mode corrects an offset at the black point.
    let lifted = mk(1.0, 0.1);
    let mut vals2: Vec<(&str, Value)> = pts.to_vec();
    vals2.push(("sampleSize", num(1.0)));
    let b = run_fx("ec.color.colorstabilizer", &vals2, lifted, 0.0, env);
    assert!((b.img.get(5, 20)[0] - reference.get(5, 20)[0]).abs() < 0.01);
}

/// After Effects 2026's 320 × 180 test card from our importer samples (2026-11-05): a black to
/// white ramp across, six 40 px colour squares at y 45 and a white 30 px square moving from
/// x 20 to 300 at y 130 over 2 s.
fn stabilizer_card(t: f64) -> Image {
    let mut img = Image::new(320, 180);
    let cols = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0], [1.0, 1.0, 0.0], [0.0, 1.0, 1.0], [1.0, 0.0, 1.0]];
    let mover = 20.0 + 140.0 * t;
    for y in 0..180 {
        for x in 0..320 {
            let (cx, cy) = (x as f64 + 0.5, y as f64 + 0.5);
            let mut c = [(cx / 320.0) as f32; 3];
            for (i, col) in cols.iter().enumerate() {
                if (cx - (30.0 + 52.0 * i as f64)).abs() < 20.0 && (cy - 45.0).abs() < 20.0 {
                    c = col.map(|v| v as f32);
                }
            }
            if (cx - mover).abs() < 15.0 && (cy - 130.0).abs() < 15.0 {
                c = [1.0; 3];
            }
            img.set(x, y, [c[0], c[1], c[2], 1.0]);
        }
    }
    img
}

/// The sample's keyframed points: Black Point (64, 90) → (151, 99) and Mid Point (160, 90) →
/// (188, 122) over the first second, White Point at (256, 90), Stabilize Levels.
struct KeyedCard;
impl EffectHost for KeyedCard {
    fn layer(&self, _: u64, _: bool) -> Option<LayerPixels> {
        None
    }
    fn audio(&self, _: u64, _: f64, _: usize, _: u32) -> Option<Vec<f32>> {
        None
    }
    fn self_at(&self, t: f64, _: usize) -> Option<Buf> {
        Some(Buf { img: stabilizer_card(t), offset: [0.0; 2], scale: 1.0 })
    }
    fn params_at(&self, t: f64) -> Option<crate::Params> {
        let mut p = crate::Params { values: Default::default() };
        let k = t.clamp(0.0, 1.0);
        let lerp = |a: [f64; 2], b: [f64; 2]| Value::Vec2([a[0] + (b[0] - a[0]) * k, a[1] + (b[1] - a[1]) * k]);
        p.values.insert("blackPoint".into(), lerp([64.0, 90.0], [151.0, 99.0]));
        p.values.insert("midPoint".into(), lerp([160.0, 90.0], [188.0, 122.0]));
        p.values.insert("whitePoint".into(), Value::Vec2([256.0, 90.0]));
        Some(p)
    }
}

/// #3125: with keyframed sample points After Effects samples the reference frame where the
/// points were at the reference time, so a static card is corrected. Its render at 0.5 s (Black
/// Point at (107.5, 94.5)) is a Levels map of the ramp: `out = a + b·v` with b 1.2935..1.2965
/// and a −0.2365..−0.2350 (fitted on our 26-level export). EffectCraft sampled both frames at
/// the current points and left the card unchanged.
#[test]
fn color_stabilizer_samples_the_reference_at_the_points_reference_positions() {
    let host = KeyedCard;
    let env = EffectEnv { host: Some(&host), ..Default::default() };
    let p = host.params_at(0.5).unwrap();
    let mut vals: Vec<(&str, Value)> = ["blackPoint", "midPoint", "whitePoint"].iter().map(|id| (*id, p.values[*id].clone())).collect();
    vals.push(("stabilize", Value::Enum(1)));
    vals.push(("sampleSize", num(3.0)));
    vals.push(("referenceFrame", num(0.0)));
    let out = run_fx("ec.color.colorstabilizer", &vals, stabilizer_card(0.5), 0.5, env);
    // The ramp row between the squares: fit out = a + b·v from two far-apart pixels.
    let v = |x: i64| (x as f64 + 0.5) / 320.0;
    let o = |x: i64| out.img.get(x, 90)[0] as f64;
    let b = (o(240) - o(80)) / (v(240) - v(80));
    let a = o(80) - b * v(80);
    assert!((b - 1.295).abs() < 0.005, "slope {b}");
    assert!((a + 0.2357).abs() < 0.005, "offset {a}");
    // Every ramp pixel of that row follows the line (no clamping in 32 bpc).
    for x in (0..320).step_by(7) {
        assert!((o(x) - (a + b * v(x))).abs() < 1e-3, "x {x}");
    }
}

/// After Effects 2026's Sample Size samples (#3125): a horizontal ramp, Stabilize Levels, and a
/// 6 px white square centred at `square` that appears after the reference frame (the card at
/// `square: None` is the reference).
fn sample_size_card(w: u32, h: u32, square: Option<[f64; 2]>) -> Image {
    let mut img = Image::new(w, h);
    for y in 0..h {
        for x in 0..w {
            let (cx, cy) = (x as f64 + 0.5, y as f64 + 0.5);
            let mut v = (cx / w as f64) as f32;
            if square.is_some_and(|s| (cx - s[0]).abs() < 3.0 && (cy - s[1]).abs() < 3.0) {
                v = 1.0;
            }
            img.set(x, y, [v, v, v, 1.0]);
        }
    }
    img
}

/// Whether Color Stabilizer (Levels, Black Point at `bp`, Sample Size `size`) changes the
/// `w` × `h` card when the square at `square` appears: the change is read on the right half of
/// the layer, far from the square.
fn stabilizer_reacts(w: u32, h: u32, square: [f64; 2], bp: [f64; 2], size: f64) -> bool {
    let host = RefHost(sample_size_card(w, h, None));
    let env = EffectEnv { host: Some(&host), ..Default::default() };
    let vals = [
        ("stabilize", Value::Enum(1)),
        ("blackPoint", Value::Vec2(bp)),
        ("whitePoint", Value::Vec2([w as f64 * 0.85, h as f64 * 0.5])),
        ("sampleSize", num(size)),
    ];
    let input = sample_size_card(w, h, Some(square));
    let out = run_fx("ec.color.colorstabilizer", &vals, input.clone(), 0.0, env);
    let (x, y) = (w as i64 * 7 / 8, h as i64 / 4);
    (out.img.get(x, y)[0] - input.get(x, y)[0]).abs() > 1e-5
}

/// #3125: Sample Size is the full width of the sampled square in layer pixels, at any layer
/// size. After Effects 2026 (320 × 180 and 640 × 360, Black Point at 25 % width, mid-height)
/// reacts to a square whose near edge is 7 px to the right of the point from Sample Size 13.5
/// (not at 13), to one 17 px away by 35, and never to one 37 px away up to 50. EffectCraft used
/// Sample Size as the half-width and reacted at 12 and 30.
#[test]
fn color_stabilizer_sample_size_is_the_full_width_in_pixels() {
    for (w, h) in [(320u32, 180u32), (640, 360)] {
        let (bx, by) = (w as f64 * 0.25, h as f64 * 0.5);
        let r = |dx: f64, size: f64| stabilizer_reacts(w, h, [bx + dx, by], [bx, by], size);
        assert!(r(10.0, 13.5), "{w}x{h}: d 10 at 13.5");
        assert!(!r(10.0, 13.0), "{w}x{h}: d 10 at 13");
        assert!(!r(10.0, 12.0), "{w}x{h}: d 10 at 12");
        assert!(r(20.0, 35.0), "{w}x{h}: d 20 at 35");
        assert!(!r(20.0, 33.0), "{w}x{h}: d 20 at 33");
        assert!(!r(20.0, 30.0), "{w}x{h}: d 20 at 30");
        for size in [1.0, 5.0, 12.0, 25.0, 40.0, 50.0] {
            assert!(!r(40.0, size), "{w}x{h}: d 40 at {size}");
        }
    }
}

/// #3125: the sampled area is a square centred on the middle of the pixel the point names, half a
/// pixel right of and below EffectCraft's layer point. After Effects 2026 with the Black Point at
/// (80, 90) on a 320 × 180 card: a square 7 px to the right or below reacts from 13.5 (not at
/// 13), one 7 px to the left or above only from 15.5 (not at 15). Diagonally, with the square's
/// near corner 7, 10 and 14 px away on both axes, it reacts at 16, 26 and 38 and not at 13, 19
/// and 27: a square area (a circle of that width would first react at 18.4, 26.9 and 38.2).
#[test]
fn color_stabilizer_samples_a_square_centred_on_the_pixel() {
    let r = |square: [f64; 2], size: f64| stabilizer_reacts(320, 180, square, [80.0, 90.0], size);
    for (square, no, yes) in [
        ([90.0, 90.0], 13.0, 13.5),
        ([80.0, 100.0], 13.0, 13.5),
        ([70.0, 90.0], 15.0, 15.5),
        ([80.0, 80.0], 15.0, 15.5),
        ([90.0, 100.0], 13.0, 16.0),
        ([93.0, 103.0], 19.0, 26.0),
        ([97.0, 107.0], 27.0, 38.0),
    ] {
        assert!(!r(square, no), "{square:?} at {no}");
        assert!(r(square, yes), "{square:?} at {yes}");
    }
}

/// #3125: sub-pixel Black Points. After Effects 2026, square near edge at x 87 (or y 97): with
/// the point at x (or y) + 0.25 it reacts from 13 (not 12.5), + 0.5 from 12.5 (not 12), + 0.75
/// already at 12; each pixel counts with the share of it the area covers.
#[test]
fn color_stabilizer_sub_pixel_points_cover_partial_pixels() {
    for (f, no, yes) in [(0.25, Some(12.5), 13.0), (0.5, Some(12.0), 12.5), (0.75, None, 12.0)] {
        for (square, bp) in [([90.0, 90.0], [80.0 + f, 90.0]), ([80.0, 100.0], [80.0, 90.0 + f])] {
            let r = |size: f64| stabilizer_reacts(320, 180, square, bp, size);
            if let Some(no) = no {
                assert!(!r(no), "{bp:?} at {no}");
            }
            assert!(r(yes), "{bp:?} at {yes}");
        }
    }
}

/// Writes `text` to `dir/name` with modification time `secs` (so an edit within the file system's
/// time resolution still moves the stamp), returning the path.
fn write_dated(dir: &std::path::Path, name: &str, text: &str, secs: u64) -> String {
    let path = dir.join(name);
    std::fs::write(&path, text).unwrap();
    let f = std::fs::File::options().write(true).open(&path).unwrap();
    f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs)).unwrap();
    path.to_string_lossy().into_owned()
}

/// #3538: OCIO File Transform read a file once per process; created, repaired or
/// deleted files were never followed.
#[test]
fn an_ocio_transform_file_is_read_again_once_it_changes() {
    const BLACK: &str = "LUT_1D_SIZE 2\n0 0 0\n0 0 0\n";
    const WHITE: &str = "LUT_1D_SIZE 2\n1 1 1\n1 1 1\n";
    let dir = std::env::temp_dir().join(format!("ec-fx-3538-file-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let at = |src: &str| load_file(src).map(|x| x.apply([0.5; 3], 1, false, ""));
    let created = dir.as_path().join("created.cube").to_string_lossy().into_owned();
    assert_eq!(at(&created), None);
    write_dated(dir.as_path(), "created.cube", WHITE, 1_000);
    assert_eq!(at(&created), Some([1.0; 3]), "a file created after a failed load");
    let repaired = write_dated(dir.as_path(), "repaired.cube", "not a lut", 1_000);
    assert_eq!(at(&repaired), None);
    write_dated(dir.as_path(), "repaired.cube", WHITE, 2_000);
    assert_eq!(at(&repaired), Some([1.0; 3]), "a repaired file");
    std::fs::remove_file(&repaired).unwrap();
    assert_eq!(at(&repaired), None, "a deleted file");
    // Inline text is its own content: the same text is the same transform.
    let inline = load_file(BLACK).unwrap();
    assert!(Arc::ptr_eq(&inline, &load_file(BLACK).unwrap()));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_3dl_with_a_hostile_mesh_is_refused_without_overflow() {
    // #3830: 2 642 246³ is past usize::MAX, so cubing the mesh length overflowed.
    let huge = "0 ".repeat(2_642_246) + "\n0 0 0\n";
    assert!(parse_file(&huge, "3dl").is_none());
    // A mesh whose rows run out.
    let short = (0..17).map(|i| (i * 64).to_string()).collect::<Vec<_>>().join(" ") + "\n0 0 0\n1 1 1\n";
    assert!(parse_file(&short, "3dl").is_none());
    // A normal small table still loads.
    let mut ok = String::from("0 511 1023\n");
    for k in 0..27 {
        ok += &format!("{} {} {}\n", k * 30, k * 30, k * 30);
    }
    assert!(matches!(parse_file(&ok, "3dl"), Some(FileXform::Lut { lut, .. }) if lut.n3 == 3 && lut.d3.len() == 27));
}

/// A complete `.3dl` table of side `n`, with its input mesh line or without one.
fn table_3dl(n: usize, mesh: bool) -> String {
    let mut text = if mesh { (0..n).map(|i| (i * 1023 / (n - 1)).to_string()).collect::<Vec<_>>().join(" ") + "\n" } else { String::new() };
    for k in 0..n * n * n {
        text += &format!("{} {} {}\n", k % 1024, k % 1024, k % 1024);
    }
    text
}

#[test]
fn a_3dl_lattice_is_capped_at_the_largest_side() {
    // #3830: a complete table at the cap loads, and one a side larger is refused, with or without
    // its mesh line (without one, row collection stops at the cap's volume).
    for mesh in [true, false] {
        let at = lut::parse_3dl_limited(&table_3dl(4, mesh), 4);
        assert!(at.is_some_and(|l| l.n3 == 4 && l.d3.len() == 64), "mesh {mesh}");
        assert!(lut::parse_3dl_limited(&table_3dl(5, mesh), 4).is_none(), "mesh {mesh}");
        assert!(lut::parse_3dl_limited(&table_3dl(5, mesh), 5).is_some(), "mesh {mesh}");
    }
    // A 3-entry mesh reads as a 28th row until the count separates it, and a four-value row is
    // still refused at the smallest limit.
    assert!(lut::parse_3dl_limited(&table_3dl(3, true), 3).is_some_and(|l| l.n3 == 3));
    let four = table_3dl(2, false).replacen("7 7 7", "7 7 7 7", 1);
    assert!(lut::parse_3dl_limited(&four, 2).is_none());
}
