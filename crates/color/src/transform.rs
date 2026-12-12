//! Colour-managed conversions between sources, the working space and outputs.
//!
//! **Working units.** The compositor works in linear light where 1.0 is *reference white*: SDR
//! white for SDR media, and 203 cd/m² for HDR (ITU-R BT.2408 "HDR Reference White"). SDR media
//! therefore keeps its values when it is placed in an HDR sequence, and HDR highlights are
//! simply values above 1.0. Log media decodes to scene-linear reflectance (18 % grey = 0.18).
//!
//! **Input** ([`InputTransform`]): signal → per-channel decode table (curve) → HLG OOTF (BT.2100;
//! γ = 1.2 at the 1000 cd/m² reference peak into HDR working spaces, or the SDR display's
//! ≈ 0.846 system gamma straight to relative SDR light — the `HlgSdr` choice) → optional
//! BT.2446-1 A (the broadcast HLG → SDR choice) → 3×3 gamut matrix into the working primaries →
//! PQ tone mapping (when HDR enters SDR and Auto Tone Map is on) → gamut
//! compression (only when the source gamut is wider than the working gamut).
//!
//! **Output** ([`OutputTransform`]): working linear → display-referred SDR BT.709 for monitors
//! (tone mapping from HDR working spaces, gamut mapping from wide gamut), or → encoded PQ/HLG
//! signal for HDR exports. Out-of-gamut colours there are desaturated towards their luminance
//! just enough to fit ([`desaturate_into_gamut`]), so in-gamut colours (e.g. BT.709 content in a
//! BT.2020 working space) come back exactly.
//!
//! **Tone mapping** for HLG → SDR defaults to the BT.2100 OOTF at the SDR display's system
//! gamma (`HlgSdr::Ootf`, matching phones and Apple's own conversion); `HlgSdr::Bt2446`
//! instead runs ITU-R BT.2446-1 Method A (1000 → 100 cd/m², with its perceptual chroma
//! correction) in BT.2020 before the gamut matrix — the broadcast-delivery convention.
//! PQ uses the ITU-R BT.2390 EETF (Hermite knee in the PQ domain) applied to max(R,G,B).
//! **Gamut
//! compression** pulls out-of-gamut colours (negative components after the matrix) towards the
//! achromatic axis with a per-channel distance compression after the ACES Reference Gamut
//! Compression (threshold 0.8, limit 1.25, power 1.2); colours inside 80 % of the gamut boundary
//! are unchanged.

use crate::log::{Domain, normalized_from_signal, signal_from_normalized};
use crate::spaces::{ColorPipeline, ColorSpace, Curve, Gamut, gamut_matrix, to_f32};
use crate::{Range, hlg_inverse_oetf, hlg_oetf, linear_to_srgb, pq_eotf, pq_inverse_eotf, srgb_to_linear};

/// BT.2408 HDR reference white.
pub const REFERENCE_WHITE_NITS: f64 = 203.0;
/// Nominal peak of an HLG display (BT.2100 Note 5c) and the default mastering peak of PQ media
/// without metadata.
pub const HDR_PEAK_NITS: f64 = 1000.0;
/// Nominal peak of the SDR display HLG media is converted for (BT.2035 reference viewing).
pub const SDR_PEAK_NITS: f64 = 100.0;
const HLG_GAMMA: f64 = 1.2;

/// BT.2100 HLG system gamma for a display peaking at `nits` cd/m² — the extended form
/// (`1.2 · 1.111^log2(nits/1000)`, libplacebo and libjxl implement the same): 1.2 at the
/// 1000 cd/m² reference, ≈ 0.846 at [`SDR_PEAK_NITS`].
pub fn hlg_system_gamma(nits: f64) -> f64 {
    HLG_GAMMA * 1.111f64.powf((nits / HDR_PEAK_NITS).log2())
}
/// Source peak assumed when tone mapping log media: the curve's own peak, capped here so the
/// BT.2390 knee starts above mid grey (≈ 45 cd/m², i.e. 0.22 in working units).
pub const LOG_PEAK_NITS: f64 = 4000.0;

/// Decode one channel: decoder-normalised signal → working-linear (no OOTF, no matrix).
pub fn decode_channel(v: f64, curve: Curve, range: Range) -> f64 {
    match curve {
        Curve::Sdr | Curve::Srgb => {
            if v < 0.0 {
                -(srgb_to_linear((-v) as f32) as f64)
            } else {
                srgb_to_linear(v as f32) as f64
            }
        }
        Curve::Linear => v,
        Curve::Pq => pq_eotf(v as f32) as f64 * 10_000.0 / REFERENCE_WHITE_NITS,
        // scene light 0..1; the OOTF (which needs all three channels) runs in the pixel stage
        Curve::Hlg => hlg_inverse_oetf(v.clamp(0.0, 1.0) as f32) as f64,
        Curve::Log(c) => c.decode(signal_from_normalized(v, range, c.domain())),
    }
}

/// Encode one channel: working-linear → decoder-normalised signal (inverse of [`decode_channel`]).
pub fn encode_channel(l: f64, curve: Curve, range: Range) -> f64 {
    match curve {
        Curve::Sdr | Curve::Srgb => {
            if l < 0.0 {
                -(linear_to_srgb((-l) as f32) as f64)
            } else {
                linear_to_srgb(l as f32) as f64
            }
        }
        Curve::Linear => l,
        Curve::Pq => pq_inverse_eotf((l.max(0.0) * REFERENCE_WHITE_NITS / 10_000.0) as f32) as f64,
        Curve::Hlg => hlg_oetf(l.clamp(0.0, 1.0) as f32) as f64,
        Curve::Log(c) => normalized_from_signal(c.encode(l), range, c.domain()),
    }
}

/// A sampled signal → linear lookup with linear interpolation over `[lo, hi]` (values outside
/// clamp), so log footage keeps its super-whites.
#[derive(Clone, Debug)]
pub struct DecodeTable {
    pub lo: f32,
    pub hi: f32,
    pub values: Vec<f32>,
}

impl DecodeTable {
    pub fn new(lo: f32, hi: f32, n: usize, f: impl Fn(f64) -> f64) -> Self {
        let values = (0..n).map(|i| f(lo as f64 + (hi - lo) as f64 * i as f64 / (n - 1) as f64) as f32).collect();
        DecodeTable { lo, hi, values }
    }
    /// The decode table for a colour space's curve.
    pub fn for_curve(curve: Curve, range: Range) -> Self {
        match curve {
            Curve::Log(_) => DecodeTable::new(-0.1, 1.1, 8192, |v| decode_channel(v, curve, range)),
            _ => DecodeTable::new(0.0, 1.0, 4096, |v| decode_channel(v, curve, range)),
        }
    }
    #[inline]
    pub fn lookup(&self, v: f32) -> f32 {
        let n = self.values.len() - 1;
        let p = ((v - self.lo) / (self.hi - self.lo)).clamp(0.0, 1.0) * n as f32;
        let i = (p as usize).min(n - 1);
        let f = p - i as f32;
        self.values[i] + (self.values[i + 1] - self.values[i]) * f
    }
}

/// ITU-R BT.2390 EETF: maps `nits` from a display with peak `src_peak` to one with peak
/// `dst_peak` (black level 0). Identity when `dst_peak ≥ src_peak`.
pub fn bt2390_eetf(nits: f64, src_peak: f64, dst_peak: f64) -> f64 {
    if dst_peak >= src_peak || nits <= 0.0 {
        return nits.max(0.0).min(src_peak.max(dst_peak));
    }
    let pq = |n: f64| pq_inverse_eotf((n / 10_000.0).clamp(0.0, 1.0) as f32) as f64;
    let smax = pq(src_peak);
    let e1 = (pq(nits) / smax).min(1.0);
    let max_lum = pq(dst_peak) / smax;
    let ks = 1.5 * max_lum - 0.5;
    let e2 = if e1 < ks {
        e1
    } else {
        let t = (e1 - ks) / (1.0 - ks);
        let (t2, t3) = (t * t, t * t * t);
        (2.0 * t3 - 3.0 * t2 + 1.0) * ks + (t3 - 2.0 * t2 + t) * (1.0 - ks) + (-2.0 * t3 + 3.0 * t2) * max_lum
    };
    pq_eotf((e2 * smax) as f32) as f64 * 10_000.0
}

/// Tone-mapping operator in working units: BT.2390 on max(R,G,B), applied as a ratio.
#[derive(Clone, Debug)]
pub struct ToneMap {
    pub src_peak_nits: f64,
    pub dst_peak_nits: f64,
    /// max(R,G,B) (working units) → scale factor, sampled in the PQ domain.
    table: DecodeTable,
}

impl ToneMap {
    pub fn new(src_peak_nits: f64, dst_peak_nits: f64) -> Self {
        let (s, d) = (src_peak_nits, dst_peak_nits);
        // sample on a PQ-encoded axis so the shadows get enough resolution
        let table = DecodeTable::new(0.0, 1.0, 4096, |e| {
            let nits = pq_eotf(e as f32) as f64 * 10_000.0;
            if nits <= 1e-6 { 1.0 } else { bt2390_eetf(nits, s, d) / nits }
        });
        ToneMap { src_peak_nits, dst_peak_nits, table }
    }
    #[inline]
    pub fn apply(&self, c: [f32; 3]) -> [f32; 3] {
        let m = c[0].max(c[1]).max(c[2]);
        if m <= 0.0 {
            return c;
        }
        let nits = m * REFERENCE_WHITE_NITS as f32;
        let k = if nits >= self.src_peak_nits as f32 {
            // above the source peak: clip to the target peak
            (self.dst_peak_nits / REFERENCE_WHITE_NITS) as f32 / m
        } else {
            self.table.lookup(pq_inverse_eotf(nits / 10_000.0))
        };
        [c[0] * k, c[1] * k, c[2] * k]
    }
}

/// ITU-R BT.2446-1 (03/2021), §4.1 tables 2–3: 1000-nit BT.2020 HDR display light
/// → 100-nit BT.2020 SDR display light. Input uses HDR working units (203 nits = 1);
/// output uses relative SDR linear light (SDR peak = 1), ready for a gamut matrix and
/// sRGB monitor encoding. The method's intermediate R'G'B' uses gamma 2.4, not sRGB.
/// Negative/above-peak HDR components are bounded to the method's normalized domain;
/// NaN contributes black. Reconstructed SDR super-whites survive until display encoding.
#[inline]
pub fn bt2446a(c: [f32; 3]) -> [f32; 3] {
    let rgb = c.map(|v| {
        let normalized = if v.is_nan() { 0.0 } else { v * (REFERENCE_WHITE_NITS / HDR_PEAK_NITS) as f32 };
        normalized.clamp(0.0, 1.0).powf(1.0 / 2.4)
    });
    let y = 0.2627 * rgb[0] + 0.6780 * rgb[1] + 0.0593 * rgb[2];
    if y <= 0.0 {
        return [0.0; 3];
    }
    // rho = 1 + 32 * (peak / 10000)^(1/2.4), at peaks 1000 and 100 cd/m².
    // Rounded f32 constants also used by the shader; no per-pixel peak exponentiation.
    let yp = (1.0 + 12.259_798 * y).ln() / 2.584_736_8;
    let yc = if yp <= 0.7399 {
        1.0770 * yp
    } else if yp < 0.9909 {
        -1.1510 * yp * yp + 2.7811 * yp - 0.6302
    } else {
        0.5 * yp + 0.5
    };
    let sdr = ((yc * 1.739_932_3).exp() - 1.0) / 4.696_958;
    let scale = sdr / (1.1 * y);
    let cb = scale * (rgb[2] - y) / 1.8814;
    let cr = scale * (rgb[0] - y) / 1.4746;
    let luma = sdr - (0.1 * cr).max(0.0);
    let r = luma + 1.4746 * cr;
    let b = luma + 1.8814 * cb;
    let g = (luma - 0.2627 * r - 0.0593 * b) / 0.6780;
    [r, g, b].map(|v| v.max(0.0).powf(2.4))
}

/// HLG display light (working units, BT.2020 primaries) re-rendered for the SDR display: the
/// reference OOTF undone and the [`SDR_PEAK_NITS`] system gamma applied in one step,
/// `sdr = c·k·(Y·k)^e` with `k` the working unit on the 1000 cd/m² scale, `Y` the BT.2020
/// display luma and `e` = γ_sdr/γ_ref − 1 (`Y·k` is `Ys^γ_ref`, so the composition is exact
/// for every colour). The inverse of [`InputTransform`]'s `HlgSdr::Ootf` path on HLG media,
/// so monitoring an HLG sequence matches putting its media straight into an SDR sequence.
#[inline]
fn hlg_display_to_sdr(c: [f32; 3], exponent: f32) -> [f32; 3] {
    let k = (REFERENCE_WHITE_NITS / HDR_PEAK_NITS) as f32;
    let yd = (0.2627 * c[0] + 0.6780 * c[1] + 0.0593 * c[2]).max(0.0) * k;
    let g = if yd > 0.0 { k * yd.powf(exponent) } else { 0.0 };
    c.map(|v| v * g)
}

#[derive(Clone, Debug)]
enum SdrToneMap {
    Bt2390(ToneMap),
    Bt2446A,
    /// HLG working → SDR output (the exponent is γ_sdr/γ_ref − 1); input transforms never
    /// hold it — there `HlgSdr::Ootf` rides on the OOTF stage itself.
    HlgDisplay(f32),
}

impl SdrToneMap {
    fn apply(&self, c: [f32; 3]) -> [f32; 3] {
        match self {
            Self::Bt2390(t) => t.apply(c),
            Self::Bt2446A => bt2446a(c),
            Self::HlgDisplay(e) => hlg_display_to_sdr(c, *e),
        }
    }

    fn gpu_params(&self) -> Option<GpuToneMap> {
        match self {
            Self::Bt2390(t) => Some(GpuToneMap::Bt2390 { source_peak_nits: t.src_peak_nits as f32, target_peak_nits: t.dst_peak_nits as f32 }),
            Self::Bt2446A => Some(GpuToneMap::Bt2446A),
            // OutputTransform is CPU-only, and an input transform never holds this variant.
            Self::HlgDisplay(_) => None,
        }
    }
}

/// Compress out-of-gamut colours towards the achromatic axis (see module docs). Used on input,
/// where camera gamuts extend well beyond the working gamut.
#[inline]
pub fn gamut_compress(c: [f32; 3]) -> [f32; 3] {
    const TH: f32 = 0.8;
    const LIM: f32 = 1.25;
    const P: f32 = 1.2;
    let ach = c[0].max(c[1]).max(c[2]);
    if ach <= 1e-9 {
        return c.map(|v| v.max(0.0));
    }
    // scale so that LIM maps to exactly 1.0
    let s = (LIM - TH) / (((LIM - TH) / (1.0 - TH)).powf(P) - 1.0).powf(1.0 / P);
    c.map(|v| {
        let d = (ach - v) / ach;
        if d < TH {
            return v;
        }
        let x = (d - TH) / s;
        let dc = TH + s * x / (1.0 + x.powf(P)).powf(1.0 / P);
        ach - dc * ach
    })
}

/// Source → working-space conversion for one colour space.
#[derive(Clone, Debug)]
pub struct InputTransform {
    pub source: ColorSpace,
    pub table: DecodeTable,
    matrix: [[f32; 3]; 3],
    identity_matrix: bool,
    /// HLG OOTF luma weights (BT.2020), the scale into the output's units and the system
    /// gamma exponent (γ − 1).
    hlg: Option<([f32; 3], f32, f32)>,
    tone: Option<SdrToneMap>,
    compress: bool,
    /// Display-referred wide-gamut media (BT.2020 / P3 / HDR): desaturate into the working gamut
    /// with these luma weights instead of the camera-gamut compression.
    desaturate: Option<[f32; 3]>,
}

impl InputTransform {
    /// `src_peak_nits` is the mastering/content peak of PQ media when the file signals it.
    pub fn new(src: ColorSpace, range: Range, pipe: &ColorPipeline, src_peak_nits: Option<f64>) -> Self {
        let curve = src.curve();
        let wg = pipe.working_gamut();
        let m = gamut_matrix(src.gamut(), wg);
        let identity_matrix = src.gamut() == wg;
        // `HlgSdr::Ootf` puts the whole HLG → SDR conversion in the OOTF: its system gamma
        // for a 100 cd/m² display lands HLG 100 % on SDR white and 75 % at ≈ 0.33 linear,
        // what phones and Apple's own conversion produce. `HlgSdr::Bt2446` keeps the
        // 1000 cd/m² reference OOTF (γ = 1.2) and tone-maps with Method A instead.
        let sdr = src.is_hdr() && !pipe.working.is_hdr() && pipe.auto_tone_map;
        let ootf_sdr = sdr && curve == Curve::Hlg && pipe.hlg_sdr == crate::HlgSdr::Ootf;
        let hlg = (curve == Curve::Hlg).then(|| {
            let l = Gamut::Bt2020.luma();
            let w = [l[0] as f32, l[1] as f32, l[2] as f32];
            if ootf_sdr {
                (w, 1.0, (hlg_system_gamma(SDR_PEAK_NITS) - 1.0) as f32)
            } else {
                (w, (HDR_PEAK_NITS / REFERENCE_WHITE_NITS) as f32, (HLG_GAMMA - 1.0) as f32)
            }
        });
        let peak = match curve {
            Curve::Pq => src_peak_nits.unwrap_or(HDR_PEAK_NITS).clamp(REFERENCE_WHITE_NITS, 10_000.0),
            Curve::Hlg => HDR_PEAK_NITS,
            Curve::Log(c) => (c.peak_linear() * REFERENCE_WHITE_NITS).clamp(REFERENCE_WHITE_NITS, LOG_PEAK_NITS),
            _ => REFERENCE_WHITE_NITS,
        };
        let tone =
            (sdr && !ootf_sdr).then(|| if curve == Curve::Hlg { SdrToneMap::Bt2446A } else { SdrToneMap::Bt2390(ToneMap::new(peak, REFERENCE_WHITE_NITS)) });
        let wider = !identity_matrix && !gamut_within(src.gamut(), wg);
        // camera gamuts (log media) get the soft compression; display gamuts keep their in-gamut
        // colours exactly (BT.709 content in a BT.2020 file comes back unchanged)
        let compress = wider && src.is_log();
        let l = wg.luma();
        let desaturate = (wider && !src.is_log()).then(|| [l[0] as f32, l[1] as f32, l[2] as f32]);
        InputTransform { source: src, table: DecodeTable::for_curve(curve, range), matrix: to_f32(&m), identity_matrix, hlg, tone, compress, desaturate }
    }

    /// Whether anything happens after the per-channel table.
    pub fn has_pixel_stage(&self) -> bool {
        !self.identity_matrix || self.hlg.is_some() || self.tone.is_some() || self.compress || self.desaturate.is_some()
    }

    /// The per-pixel stage (input: the table's output).
    #[inline]
    pub fn apply(&self, mut c: [f32; 3]) -> [f32; 3] {
        if let Some((l, k, e)) = self.hlg {
            let ys = (l[0] * c[0] + l[1] * c[1] + l[2] * c[2]).max(0.0);
            // SDR gammas are < 1, so a non-positive luma must clamp to black, not infinity.
            let g = if ys > 0.0 { k * ys.powf(e) } else { 0.0 };
            c = c.map(|v| v * g);
        }
        // Method A's luma/chroma coefficients are BT.2020: run before the gamut matrix.
        if matches!(self.tone, Some(SdrToneMap::Bt2446A)) {
            c = bt2446a(c);
        }
        if !self.identity_matrix {
            c = crate::spaces::apply3(&self.matrix, c);
        }
        if let Some(SdrToneMap::Bt2390(t)) = &self.tone {
            c = t.apply(c);
        }
        if self.compress {
            c = gamut_compress(c);
        }
        if let Some(l) = self.desaturate {
            c = desaturate_into_gamut(c, l);
        }
        c
    }

    /// Signal → working linear for one RGB triple (table + pixel stage).
    pub fn convert(&self, rgb: [f32; 3]) -> [f32; 3] {
        self.apply(rgb.map(|v| self.table.lookup(v)))
    }

    /// The transform as plain numbers for a shader, which evaluates the curve and the tone
    /// mapping directly instead of sampling the tables. `None` for what a shader does not do: log
    /// curves and the camera-gamut compression.
    pub fn gpu_params(&self) -> Option<GpuInputParams> {
        let curve = match self.source.curve() {
            Curve::Sdr | Curve::Srgb => GpuCurve::Sdr,
            Curve::Linear => GpuCurve::Linear,
            Curve::Pq => GpuCurve::Pq,
            Curve::Hlg => GpuCurve::Hlg,
            Curve::Log(_) => return None,
        };
        if self.compress {
            return None;
        }
        Some(GpuInputParams {
            curve,
            hlg: self.hlg,
            matrix: (!self.identity_matrix).then_some(self.matrix),
            tone: self.tone.as_ref().and_then(SdrToneMap::gpu_params),
            desaturate: self.desaturate,
        })
    }
}

/// How a shader decodes a channel ([`decode_channel`] without the table): SDR with the sRGB curve,
/// linear, PQ in working units (cd/m² over [`REFERENCE_WHITE_NITS`]), HLG to scene light.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuCurve {
    Sdr,
    Linear,
    Pq,
    Hlg,
}

/// Tone-mapping method and its stage in the colour-managed shader. Method A runs in
/// BT.2020 before the gamut matrix; BT.2390 retains its existing post-matrix stage.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GpuToneMap {
    Bt2390 {
        source_peak_nits: f32,
        target_peak_nits: f32,
    },
    /// Fixed 1000-nit HDR → 100-nit SDR, BT.2446-1 §4.1.
    Bt2446A,
}

/// [`InputTransform`] for a shader ([`InputTransform::gpu_params`]), stage by stage as
/// [`InputTransform::apply`] runs them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GpuInputParams {
    pub curve: GpuCurve,
    /// HLG OOTF: BT.2020 luma weights, the scale into the output's units and the system
    /// gamma exponent (γ − 1).
    pub hlg: Option<([f32; 3], f32, f32)>,
    /// Into the working primaries (row-major), when they differ.
    pub matrix: Option<[[f32; 3]; 3]>,
    pub tone: Option<GpuToneMap>,
    /// Luma weights to desaturate into the working gamut with ([`desaturate_into_gamut`]).
    pub desaturate: Option<[f32; 3]>,
}

/// Whether gamut `a` lies inside gamut `b` (so no compression is needed going a → b).
fn gamut_within(a: Gamut, b: Gamut) -> bool {
    a == b || matches!((a, b), (Gamut::Bt709, _) | (Gamut::P3D65, Gamut::Bt2020))
}

/// Bring a colour with negative components into gamut by desaturating towards its luminance
/// (`luma` = the target gamut's Y weights) just enough that the smallest component is 0. In-gamut
/// colours are unchanged; hue and luminance are preserved.
#[inline]
pub fn desaturate_into_gamut(c: [f32; 3], luma: [f32; 3]) -> [f32; 3] {
    let mn = c[0].min(c[1]).min(c[2]);
    if mn >= 0.0 {
        return c;
    }
    let y = luma[0] * c[0] + luma[1] * c[1] + luma[2] * c[2];
    if y <= 0.0 {
        return [0.0; 3];
    }
    let t = y / (y - mn);
    c.map(|v| (y + (v - y) * t).max(0.0))
}

/// Target display dynamic range for monitor rendering.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum DisplayTarget {
    /// Standard dynamic range (linear BT.709, 1.0 = SDR white; HDR content tone-mapped to SDR).
    #[default]
    Sdr,
    /// Extended dynamic range linear scRGB (BT.709 primaries, 1.0 = reference white, negative
    /// wide-gamut channels preserved).
    ///
    /// When `headroom` is `None`, only the working→BT.709 gamut matrix runs and display highlight
    /// roll-off is left to the GPU presenter (`HdrPresentPipeline`), avoiding double roll-off and
    /// cache invalidation on display or slider changes. When `headroom` is `Some(h)`,
    /// [`roll_off_hdr`] also runs on the CPU for standalone callers.
    HdrScRgb { headroom: Option<f32> },
}

/// Dynamic-range and gamut classification of a rendered frame presented on an HDR/scRGB surface.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DisplayContent {
    /// Standard Rec. 709 SDR (linear BT.709 `0.0..=1.0`, clipped per-channel on presentation).
    #[default]
    Sdr,
    /// Wide-gamut SDR (Display P3, BT.2020 SDR, or a Rec. 709 sequence with `wide_gamut: true`):
    /// SDR white stays capped at `1.0`, while wide primaries (BT.2020/P3, including negative and
    /// `> 1.0` linear scRGB components) are preserved without clipping to Rec. 709.
    WideGamutSdr,
    /// HDR content (Rec. 2100 PQ or HLG): drives display headroom above `1.0` with smooth
    /// highlight roll-off (`roll_off_hdr`).
    Hdr,
}

impl DisplayContent {
    /// Classify a sequence's working colour pipeline for HDR surface presentation.
    #[inline]
    pub fn from_pipeline(pipe: &ColorPipeline) -> Self {
        if pipe.working.is_hdr() {
            Self::Hdr
        } else if pipe.wide_gamut {
            Self::WideGamutSdr
        } else {
            Self::Sdr
        }
    }

    /// Classify a decoded source media colour space for HDR Source monitor presentation.
    #[inline]
    pub fn from_color_space(cs: ColorSpace) -> Self {
        match cs {
            ColorSpace::Rec2100Pq | ColorSpace::Rec2100Hlg => Self::Hdr,
            ColorSpace::Rec2020 | ColorSpace::P3D65 => Self::WideGamutSdr,
            _ => Self::Sdr,
        }
    }
}

impl DisplayTarget {
    /// Whether this target produces linear scRGB HDR output rather than tone-mapped SDR.
    #[inline]
    pub fn is_hdr(self) -> bool {
        matches!(self, Self::HdrScRgb { .. })
    }

    /// Valid display headroom (`> 0.0` and finite) for optional CPU [`roll_off_hdr`], or `None`
    /// for SDR, GPU-owned roll-off (`HdrScRgb { headroom: None }`), or invalid values.
    #[inline]
    pub fn roll_off_headroom(self) -> Option<f32> {
        match self {
            Self::HdrScRgb { headroom: Some(h) } if h.is_finite() && h > 0.0 => Some(h),
            _ => None,
        }
    }
}

/// Parse the HDR Graphics White preference (cd/m²): clamps finite numbers to `80.0..=1000.0`,
/// falling back to [`REFERENCE_WHITE_NITS`] (`203.0`).
pub fn parse_hdr_graphics_white_nits(value: &str) -> f32 {
    value.trim().parse::<f32>().ok().filter(|v| v.is_finite()).map_or(REFERENCE_WHITE_NITS as f32, |v| v.clamp(80.0, 1000.0))
}

/// Softly roll off linear HDR highlights above a knee into `headroom` while keeping reference
/// white (`1.0`) exact for every `headroom >= 1.0` and preserving hue and negative wide-gamut
/// scRGB channels. Non-finite input channels are sanitised to `0.0`.
#[inline]
pub fn roll_off_hdr(rgb: [f32; 3], headroom: f32) -> [f32; 3] {
    let rgb = rgb.map(|v| if v.is_finite() { v } else { 0.0 });
    if !headroom.is_finite() || headroom <= 0.0 {
        return rgb;
    }
    let m = rgb[0].max(rgb[1]).max(rgb[2]);
    if m <= 0.0 {
        return rgb;
    }
    let k = (headroom * 0.8).max(1.0).min(headroom);
    if m <= k {
        return rgb;
    }
    let m_out = if headroom <= k {
        headroom
    } else {
        let r = headroom - k;
        let t = (m - k) / r;
        if t.is_finite() { k + r * (t / (1.0 + t)) } else { headroom }
    };
    let scale = m_out / m;
    rgb.map(|c| c * scale)
}

/// 3×3 row-major matrix converting `pipe`'s working linear primaries into linear BT.709 (scRGB)
/// primaries without gamut clipping.
pub fn hdr_gamut_matrix(pipe: &ColorPipeline) -> [[f32; 3]; 3] {
    let wg = pipe.working_gamut();
    if wg == Gamut::Bt709 { [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]] } else { to_f32(&gamut_matrix(wg, Gamut::Bt709)) }
}

/// Working space → monitor (display-referred SDR BT.709 or HDR scRGB) or → encoded export signal.
#[derive(Clone, Debug)]
pub struct OutputTransform {
    pub target: ColorSpace,
    matrix: [[f32; 3]; 3],
    identity_matrix: bool,
    tone: Option<SdrToneMap>,
    /// Target luma weights when the working gamut is wider than the target's.
    compress: Option<[f32; 3]>,
    /// When set, run [`roll_off_hdr`] to this display headroom (HDR scRGB output).
    hdr_roll_off: Option<f32>,
}

impl OutputTransform {
    /// For the monitors: SDR BT.709 linear (encode with the sRGB curve as usual).
    pub fn display(pipe: &ColorPipeline) -> Self {
        Self::new(pipe, ColorSpace::Rec709)
    }
    /// For HDR monitors (scRGB): working linear → linear BT.709 primaries without gamut clipping
    /// or SDR tone mapping, plus optional CPU [`roll_off_hdr`] when `headroom` is `Some(h)`
    /// (`h.is_finite() && h > 0.0`). Pass `None` when the GPU presenter owns display roll-off.
    pub fn hdr_scrgb(pipe: &ColorPipeline, headroom: Option<f32>) -> Self {
        let wg = pipe.working_gamut();
        OutputTransform {
            target: ColorSpace::Linear709,
            matrix: hdr_gamut_matrix(pipe),
            identity_matrix: wg == Gamut::Bt709,
            tone: None,
            compress: None,
            hdr_roll_off: headroom.filter(|h| h.is_finite() && *h > 0.0),
        }
    }
    /// For export/encode into `target` (Rec709, Rec2100Pq or Rec2100Hlg).
    pub fn new(pipe: &ColorPipeline, target: ColorSpace) -> Self {
        let wg = pipe.working_gamut();
        let tg = target.gamut();
        let tone = (pipe.working.is_hdr() && !target.is_hdr()).then(|| match pipe.working {
            crate::WorkingSpace::Rec2100Hlg => match pipe.hlg_sdr {
                crate::HlgSdr::Ootf => SdrToneMap::HlgDisplay((hlg_system_gamma(SDR_PEAK_NITS) / HLG_GAMMA - 1.0) as f32),
                crate::HlgSdr::Bt2446 => SdrToneMap::Bt2446A,
            },
            _ => SdrToneMap::Bt2390(ToneMap::new(HDR_PEAK_NITS, REFERENCE_WHITE_NITS)),
        });
        let l = tg.luma();
        let compress = (!gamut_within(wg, tg)).then(|| [l[0] as f32, l[1] as f32, l[2] as f32]);
        OutputTransform { target, matrix: to_f32(&gamut_matrix(wg, tg)), identity_matrix: wg == tg, tone, compress, hdr_roll_off: None }
    }
    pub fn is_identity(&self) -> bool {
        self.identity_matrix && self.tone.is_none() && self.hdr_roll_off.is_none()
    }
    /// Working linear → target linear (SDR: 1.0 = white; HDR: working units).
    #[inline]
    pub fn apply(&self, mut c: [f32; 3]) -> [f32; 3] {
        if let Some(t) = &self.tone {
            c = t.apply(c);
        }
        if !self.identity_matrix {
            c = crate::spaces::apply3(&self.matrix, c);
        }
        if let Some(l) = self.compress {
            c = desaturate_into_gamut(c, l);
        }
        if let Some(headroom) = self.hdr_roll_off {
            c = roll_off_hdr(c, headroom);
        }
        c
    }
    /// Working linear → encoded signal (0..1, full scale) of the target colour space.
    pub fn encode(&self, c: [f32; 3]) -> [f32; 3] {
        let l = self.apply(c);
        match self.target.curve() {
            Curve::Hlg => {
                // inverse OOTF (BT.2100): display light (normalised to the 1000 cd/m² peak) → scene
                let k = (REFERENCE_WHITE_NITS / HDR_PEAK_NITS) as f32;
                let fd = l.map(|v| (v * k).clamp(0.0, 1.0));
                let lm = Gamut::Bt2020.luma();
                let yd = (lm[0] as f32 * fd[0] + lm[1] as f32 * fd[1] + lm[2] as f32 * fd[2]).max(1e-9);
                let g = yd.powf(((1.0 - HLG_GAMMA) / HLG_GAMMA) as f32);
                fd.map(|v| hlg_oetf((v * g).clamp(0.0, 1.0)))
            }
            curve => l.map(|v| encode_channel(v as f64, curve, Range::Full).clamp(0.0, 1.0) as f32),
        }
    }
}

/// Convenience: a log colour space → display Rec. 709 (tone mapped), used for the built-in
/// camera conversion LUTs.
pub fn log_to_rec709(src: ColorSpace, rgb_signal: [f32; 3], range: Range) -> [f32; 3] {
    let t = InputTransform::new(src, range, &ColorPipeline::REC709, None);
    let l = t.convert(rgb_signal);
    l.map(|v| linear_to_srgb(v.clamp(0.0, 1.0)))
}

/// Decoder-normalised value of a curve-domain value — re-exported for callers that build their
/// own tables.
pub fn domain_value(v: f64, range: Range, d: Domain) -> f64 {
    signal_from_normalized(v, range, d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spaces::WorkingSpace;

    fn hdr(w: WorkingSpace) -> ColorPipeline {
        ColorPipeline { working: w, ..ColorPipeline::REC709 }
    }

    fn sdr(h: crate::HlgSdr) -> ColorPipeline {
        ColorPipeline { hlg_sdr: h, ..ColorPipeline::REC709 }
    }

    #[test]
    fn channel_roundtrips_every_curve() {
        for cs in ColorSpace::ALL {
            for range in [Range::Limited, Range::Full] {
                for i in 1..100 {
                    let v = i as f64 / 100.0;
                    if cs == ColorSpace::AppleLog && domain_value(v, range, Domain::Ire) < 0.0 {
                        continue; // Apple Log has no code values below its black floor
                    }
                    let l = decode_channel(v, cs.curve(), range);
                    let back = encode_channel(l, cs.curve(), range);
                    assert!((back - v).abs() < 2e-4, "{cs:?} {range:?}: {v} → {l} → {back}");
                }
            }
        }
    }

    #[test]
    fn pq_and_hlg_reference_white() {
        // PQ 58 % ≈ 203 cd/m² (BT.2408 table 1) → 1.0
        let pq203 = pq_inverse_eotf(203.0 / 10_000.0) as f64;
        assert!((pq203 - 0.58).abs() < 0.002, "{pq203}");
        assert!((decode_channel(pq203, Curve::Pq, Range::Full) - 1.0).abs() < 1e-3);
        // HLG 75 % on a 1000 cd/m² display ≈ 203 cd/m² (BT.2408) → ≈ 1.0 working
        let t = InputTransform::new(ColorSpace::Rec2100Hlg, Range::Full, &hdr(WorkingSpace::Rec2100Hlg), None);
        let w = t.convert([0.75, 0.75, 0.75]);
        assert!((w[0] - 1.0).abs() < 0.01, "{w:?}");
        // and back through the HLG output
        let o = OutputTransform::new(&hdr(WorkingSpace::Rec2100Hlg), ColorSpace::Rec2100Hlg);
        let e = o.encode(w);
        assert!((e[0] - 0.75).abs() < 1e-3, "{e:?}");
        let o = OutputTransform::new(&hdr(WorkingSpace::Rec2100Pq), ColorSpace::Rec2100Pq);
        assert!((o.encode([1.0; 3])[1] as f64 - pq203).abs() < 1e-4);
    }

    #[test]
    fn hlg_sdr_ootf_reproduces_the_sdr_display_gamma() {
        // `HlgSdr::Ootf` (the default): inverse OETF, then the BT.2100 OOTF on BT.2020
        // luminance at the system gamma of a 100 cd/m² display (≈ 0.846), no tone map.
        // Expected column: an independent f64 evaluation of that model.
        let t = InputTransform::new(ColorSpace::Rec2100Hlg, Range::Full, &sdr(crate::HlgSdr::Ootf), None);
        assert!((hlg_system_gamma(SDR_PEAK_NITS) - 0.846).abs() < 0.002, "extended formula at 100 cd/m²");
        let g = hlg_system_gamma(SDR_PEAK_NITS);
        for signal in [0.0, 0.1, 0.25, 0.5, 0.75, 0.9, 1.0] {
            let s = hlg_inverse_oetf(signal) as f64;
            let got = t.convert([signal; 3]);
            let expected = s.powf(g);
            assert!(got.iter().all(|v| (f64::from(*v) - expected).abs() < 2e-5), "HLG {signal}: {got:?}, expected {expected}");
            assert!((got[0] - got[1]).abs() < 1e-6 && (got[1] - got[2]).abs() < 1e-6, "neutral tint: {got:?}");
        }
        // Measured against AVFoundation's own HLG → SDR conversion on a generated
        // BT.2020 HLG pattern (11-step grey ramp, 8-bit sRGB): within two codes
        // everywhere, where BT.2446-1 A overshoots the highlights by up to 17.
        let apple = [(0.1, 23.0), (0.2, 45.0), (0.3, 65.0), (0.4, 81.0), (0.5, 98.0), (0.6, 116.0), (0.7, 140.0), (0.8, 172.0), (0.9, 209.0), (1.0, 253.0)];
        for (signal, code) in apple {
            let got = linear_to_srgb(t.convert([signal; 3])[0]) * 255.0;
            assert!((got - code).abs() <= 2.0, "HLG {signal}: {got} vs Apple {code}");
        }
        // Real-world patches (HLG R'G'B' → Apple's 8-bit sRGB).
        let patches = [
            ([0.68, 0.55, 0.47], [154.0, 97.0, 89.0]),
            ([0.81, 0.71, 0.56], [195.0, 134.0, 88.0]),
            ([0.40, 0.52, 0.30], [61.0, 103.0, 53.0]),
            ([0.28, 0.31, 0.45], [49.0, 62.0, 92.0]),
            ([0.76, 0.75, 0.71], [161.0, 152.0, 136.0]),
            ([0.94, 0.86, 0.74], [252.0, 183.0, 131.0]),
        ];
        for (rgb, code) in patches {
            let got = t.convert(rgb).map(|v| linear_to_srgb(v) * 255.0);
            assert!(got.iter().zip(code).all(|(g, e)| (g - e).abs() <= 8.0), "{rgb:?}: {got:?} vs Apple {code:?}");
        }
        // black and non-positive luma stay black (negative exponent would diverge)
        assert_eq!(t.convert([0.0; 3]), [0.0; 3]);
    }

    #[test]
    fn hlg_sdr_bt2446a_matches_reference_values() {
        // Independent double-precision evaluation of BT.2446-1 §4.1 tables 2–3,
        // after the BT.2100 HLG OOTF (1000 nits, gamma 1.2). These are SDR linear,
        // not the HLG signal or the HDR working values (203 nits = 1).
        let t = InputTransform::new(ColorSpace::Rec2100Hlg, Range::Full, &sdr(crate::HlgSdr::Bt2446), None);
        for (signal, expected) in [(0.0, 0.0), (0.25, 0.03021365), (0.5, 0.12797941), (0.75, 0.40618720), (1.0, 1.0)] {
            let got = t.convert([signal; 3]);
            assert!(got.iter().all(|v| (f64::from(*v) - expected).abs() < 2e-5), "HLG {signal}: {got:?}, expected {expected}");
        }
    }

    #[test]
    fn bt2446a_colour_correction_and_hostile_values() {
        // Independent f64 table 2–3 evaluation, in BT.2020 before gamut mapping.
        // Coloured triples catch missing chroma scaling / red-luma adjustment.
        let cases: [([f32; 3], [f64; 3]); 8] = [
            ([0.01; 3], [0.007405422; 3]),
            ([0.18; 3], [0.09680955; 3]),
            ([1.0; 3], [0.40595344; 3]),
            ([0.7, 0.2, 0.05], [0.31282763, 0.09613481, 0.02748413]),
            ([1.0, 2.0, 3.0], [0.36275853, 0.67754957, 0.98389431]),
            ([1000.0 / 203.0, 0.0, 0.0], [1.9606590, 0.0, 0.0]),
            ([0.0, 1000.0 / 203.0, 0.0], [0.002021509, 1.5104287, 0.002021509]),
            ([0.0, 0.0, 1000.0 / 203.0], [0.00001368824, 0.00001368824, 3.0702865]),
        ];
        for (input, expected) in cases {
            let got = bt2446a(input);
            assert!(got.iter().zip(expected).all(|(g, e)| (f64::from(*g) - e).abs() < 4e-6), "{input:?}: {got:?} != {expected:?}");
        }
        assert_eq!(bt2446a([0.0; 3]), [0.0; 3]);
        assert_eq!(bt2446a([-1.0, f32::NEG_INFINITY, f32::NAN]), [0.0; 3]);
        let peak = bt2446a([1000.0 / 203.0; 3]);
        assert_eq!(bt2446a([f32::INFINITY, f32::MAX, 100.0]), peak);
        for c in [[f32::NAN, 1.0, 2.0], [f32::MIN_POSITIVE; 3], [f32::MAX, -f32::MAX, 1.0]] {
            let got = std::panic::catch_unwind(|| bt2446a(c)).expect("hostile pixels never panic");
            assert!(got.iter().all(|v| v.is_finite() && *v >= 0.0), "{c:?}: {got:?}");
        }
        let mut previous = 0.0;
        for code in 0..=4096 {
            let c = code as f32 / 4096.0 * (1000.0 / 203.0);
            let grey = bt2446a([c; 3]);
            assert!(grey.iter().all(|v| v.is_finite() && *v >= previous - 2e-5 && *v <= 1.00001), "{code}: {grey:?}");
            assert!((grey[0] - grey[1]).abs() < 1e-6 && (grey[1] - grey[2]).abs() < 1e-6, "neutral tint: {grey:?}");
            previous = grey[0];
        }
        // The report's rounded knee coefficients introduce a small step. At either
        // boundary it must stay below half an 8-bit display code (not a visible jump).
        for yp in [0.7399f32, 0.9909] {
            let linear = |v: f32| (((v * 2.5847368).exp() - 1.0) / 12.259798).powf(2.4) * (1000.0 / 203.0);
            let a = bt2446a([linear(yp - 1e-6); 3])[0];
            let b = bt2446a([linear(yp + 1e-6); 3])[0];
            assert!((linear_to_srgb(a) - linear_to_srgb(b)).abs() * 255.0 < 0.5, "knee {yp}: {a} {b}");
        }
    }

    #[test]
    fn hlg_sdr_input_and_hdr_monitor_agree_without_double_mapping() {
        for mode in crate::HlgSdr::ALL {
            let pipe = ColorPipeline { working: WorkingSpace::Rec2100Hlg, hlg_sdr: mode, ..ColorPipeline::REC709 };
            let direct = InputTransform::new(ColorSpace::Rec2100Hlg, Range::Limited, &sdr(mode), None);
            let into_hdr = InputTransform::new(ColorSpace::Rec2100Hlg, Range::Limited, &pipe, None);
            let display = OutputTransform::display(&pipe);
            for rgb in [[0.0; 3], [0.5; 3], [0.75; 3], [1.0; 3], [0.8, 0.4, 0.2], [0.2, 0.9, 0.4]] {
                let a = direct.convert(rgb);
                let b = display.apply(into_hdr.convert(rgb));
                assert!(a.iter().zip(b).all(|(a, b)| (a - b).abs() < 5e-4), "{mode:?} {rgb:?}: direct {a:?}, HDR monitor {b:?}");
            }
        }
        let into_hdr = InputTransform::new(ColorSpace::Rec2100Hlg, Range::Limited, &hdr(WorkingSpace::Rec2100Hlg), None);
        let manual = ColorPipeline { auto_tone_map: false, ..ColorPipeline::REC709 };
        let t = InputTransform::new(ColorSpace::Rec2100Hlg, Range::Full, &manual, None);
        assert!(t.convert([0.75; 3])[0] > 0.99, "Auto Tone Map Off keeps HDR reference white");
        assert!(into_hdr.convert([1.0; 3])[0] > 4.9, "working/HDR output retains highlights");
    }

    #[test]
    fn eetf_properties() {
        // identity below the knee, continuous, monotone, hits the target peak
        let (s, d) = (1000.0, 203.0);
        assert!((bt2390_eetf(1.0, s, d) - 1.0).abs() < 1e-3);
        assert!((bt2390_eetf(s, s, d) - d).abs() < 0.5);
        let mut prev = 0.0;
        for i in 1..=1000 {
            let y = bt2390_eetf(i as f64, s, d);
            assert!(y >= prev - 1e-3 && y <= d + 0.05, "{i}: {y}");
            prev = y;
        }
        // reference white ends up at ≈ 0.8 of SDR white (≈ 90 % on the sRGB curve)
        let rw = bt2390_eetf(203.0, s, d) / 203.0;
        assert!((0.7..0.9).contains(&rw), "{rw}");
        assert_eq!(bt2390_eetf(500.0, 203.0, 1000.0), 500.0f64.min(1000.0));
    }

    #[test]
    fn tone_map_preserves_hue_and_maps_peak() {
        let tm = ToneMap::new(1000.0, 203.0);
        let c = [4.0f32, 2.0, 1.0];
        let o = tm.apply(c);
        assert!((o[0] / o[1] - 2.0).abs() < 1e-4 && (o[1] / o[2] - 2.0).abs() < 1e-4);
        let peak = tm.apply([1000.0 / 203.0; 3]);
        assert!((peak[0] - 1.0).abs() < 0.01, "{peak:?}");
        let dark = tm.apply([0.05; 3]);
        assert!((dark[0] - 0.05).abs() < 1e-3);
    }

    #[test]
    fn gamut_compression() {
        // in-gamut colours are untouched
        for c in [[0.5f32, 0.4, 0.3], [1.0, 0.25, 0.25], [0.2, 0.2, 0.2]] {
            assert_eq!(gamut_compress(c), c);
        }
        // anything up to the limit comes back inside, hue order kept
        let o = gamut_compress([1.0, -0.2, 0.3]);
        assert!(o.iter().all(|v| *v >= 0.0), "{o:?}");
        assert!(o[0] > o[2] && o[2] > o[1]);
        // continuity at the threshold
        let a = gamut_compress([1.0, 0.2001, 0.5]);
        assert!((a[1] - 0.2001).abs() < 1e-3);
    }

    #[test]
    fn log_sources_land_sensibly_in_rec709() {
        // mid grey stays mid grey; the S-Gamut3.Cine primaries map out of 709 and get compressed
        for cs in ColorSpace::ALL.into_iter().filter(|c| c.is_log()) {
            let Curve::Log(curve) = cs.curve() else { unreachable!() };
            let grey = normalized_from_signal(curve.encode(0.18), Range::Limited, curve.domain()) as f32;
            let t = InputTransform::new(cs, Range::Limited, &ColorPipeline::REC709, None);
            let g = t.convert([grey; 3]);
            assert!(g.iter().all(|v| (v - 0.18).abs() < 0.01), "{cs:?}: {g:?}");
            let red = t.convert([0.9, grey, grey]);
            assert!(red.iter().all(|v| *v >= -1e-6) && red.iter().all(|v| *v <= 1.0 + 1e-4), "{cs:?}: {red:?}");
            let disp = log_to_rec709(cs, [grey; 3], Range::Limited);
            assert!((disp[0] - linear_to_srgb(0.18)).abs() < 0.02);
        }
    }

    #[test]
    fn gpu_params_cover_display_referred_media_only() {
        // HLG / PQ / BT.2020 into Rec. 709: every stage the shader has (#965)
        let p = |cs| InputTransform::new(cs, Range::Limited, &ColorPipeline::REC709, None).gpu_params();
        let hlg = p(ColorSpace::Rec2100Hlg).unwrap();
        assert_eq!(hlg.curve, GpuCurve::Hlg);
        assert!(hlg.matrix.is_some() && hlg.desaturate.is_some());
        // `HlgSdr::Ootf` (default): the OOTF is the conversion — SDR scale, gamma ≈ 0.846,
        // no tone stage; `HlgSdr::Bt2446` keeps the 1000-nit OOTF plus Method A.
        let (l, scale, e) = hlg.hlg.unwrap();
        assert!(l.iter().all(|v| *v > 0.0));
        assert_eq!(scale, 1.0);
        assert!((e - (hlg_system_gamma(SDR_PEAK_NITS) as f32 - 1.0)).abs() < 1e-6);
        assert_eq!(hlg.tone, None);
        let a = InputTransform::new(ColorSpace::Rec2100Hlg, Range::Limited, &sdr(crate::HlgSdr::Bt2446), None).gpu_params().unwrap();
        let (_, scale, e) = a.hlg.unwrap();
        assert_eq!((scale, e), ((HDR_PEAK_NITS / REFERENCE_WHITE_NITS) as f32, 0.2));
        assert_eq!(a.tone, Some(GpuToneMap::Bt2446A));
        let pq = InputTransform::new(ColorSpace::Rec2100Pq, Range::Limited, &ColorPipeline::REC709, Some(4000.0)).gpu_params().unwrap();
        assert_eq!(
            (pq.curve, pq.hlg, pq.tone),
            (GpuCurve::Pq, None, Some(GpuToneMap::Bt2390 { source_peak_nits: 4000.0, target_peak_nits: REFERENCE_WHITE_NITS as f32 }))
        );
        let sdr2020 = p(ColorSpace::Rec2020).unwrap();
        assert_eq!((sdr2020.curve, sdr2020.tone), (GpuCurve::Sdr, None));
        assert!(sdr2020.matrix.is_some() && sdr2020.desaturate.is_some());
        // log curves and camera-gamut compression stay on the CPU
        for cs in ColorSpace::ALL.into_iter().filter(|c| c.is_log()) {
            assert_eq!(p(cs), None, "{cs:?}");
        }
    }

    #[test]
    fn sdr_in_hdr_keeps_values_and_display_tone_maps() {
        let pipe = hdr(WorkingSpace::Rec2100Pq);
        let t = InputTransform::new(ColorSpace::Rec709, Range::Limited, &pipe, None);
        let w = t.convert([1.0, 1.0, 1.0]);
        assert!(w.iter().all(|v| (v - 1.0).abs() < 1e-4), "709 white = reference white: {w:?}");
        let red = t.convert([1.0, 0.0, 0.0]);
        // 709 red in 2020 (BT.2087)
        assert!((red[0] - 0.6274).abs() < 1e-3 && (red[1] - 0.0691).abs() < 1e-3 && (red[2] - 0.0164).abs() < 1e-3);
        let d = OutputTransform::display(&pipe);
        let back = d.apply(red);
        assert!((back[0] - 0.8).abs() < 0.2 && back[1].abs() < 1e-4 && back[2].abs() < 1e-4, "{back:?}");
        // a BT.2020-only green is desaturated into 709 keeping its luminance
        let g = d.apply([0.0, 0.5, 0.0]);
        assert!(g.iter().all(|v| *v >= 0.0) && g[1] > g[0] && g[1] > g[2], "{g:?}");
        // a 1000-nit highlight comes back at SDR peak
        let hi = d.apply([1000.0 / 203.0; 3]);
        assert!((hi[0] - 1.0).abs() < 0.01);
        // plain pipeline is an identity
        assert!(OutputTransform::display(&ColorPipeline::REC709).is_identity());
    }

    #[test]
    fn display_target_headroom_validates_bounds() {
        assert_eq!(DisplayTarget::default(), DisplayTarget::Sdr);
        assert!(!DisplayTarget::Sdr.is_hdr());
        assert_eq!(DisplayTarget::Sdr.roll_off_headroom(), None);
        assert!(DisplayTarget::HdrScRgb { headroom: None }.is_hdr());
        assert_eq!(DisplayTarget::HdrScRgb { headroom: None }.roll_off_headroom(), None);
        for invalid in [0.0, -2.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let t = DisplayTarget::HdrScRgb { headroom: Some(invalid) };
            assert!(t.is_hdr());
            assert_eq!(t.roll_off_headroom(), None, "{invalid}");
        }
        assert_eq!(DisplayTarget::HdrScRgb { headroom: Some(1.0) }.roll_off_headroom(), Some(1.0));
        assert_eq!(DisplayTarget::HdrScRgb { headroom: Some(1.4286) }.roll_off_headroom(), Some(1.4286));
        assert_eq!(DisplayTarget::HdrScRgb { headroom: Some(4.0) }.roll_off_headroom(), Some(4.0));
    }

    #[test]
    fn roll_off_hdr_preserves_reference_white_hue_wide_gamut_and_monotonicity() {
        // Reference white 1.0 passes through EXACTLY unchanged for every headroom >= 1.0.
        for h in [1.0f32, 1.1, 1.4286, 4.0] {
            assert_eq!(roll_off_hdr([1.0, 1.0, 1.0], h), [1.0, 1.0, 1.0], "headroom={h}");
            assert_eq!(roll_off_hdr([0.5, 0.25, 0.1], h), [0.5, 0.25, 0.1], "below white headroom={h}");
        }
        // Monotonicity, below-knee identity, continuity at knee, and upper bound <= headroom.
        for h in [1.1f32, 1.4286, 4.0] {
            let k = (h * 0.8).max(1.0).min(h);
            assert_eq!(roll_off_hdr([k, k * 0.5, 0.0], h), [k, k * 0.5, 0.0], "exact at knee h={h}");
            let mut prev = 0.0f32;
            for step in 0..=500 {
                let v = step as f32 * 0.1;
                let out = roll_off_hdr([v; 3], h);
                assert!(out.iter().all(|c| c.is_finite() && *c >= prev - 1e-6 && *c <= h + 1e-6), "h={h} v={v}: {out:?}");
                assert!((out[0] - out[1]).abs() < 1e-6 && (out[1] - out[2]).abs() < 1e-6);
                prev = out[0];
            }
            // At h=4.0, knee is 3.2: 2.0 passes untouched and 4.0 rolls to 3.6.
            if (h - 4.0).abs() < 1e-6 {
                assert_eq!(roll_off_hdr([2.0; 3], h), [2.0; 3]);
                let at_peak = roll_off_hdr([4.0; 3], h);
                assert!((at_peak[0] - 3.6).abs() < 1e-5, "{at_peak:?}");
            }
        }
        // Hue & wide-gamut negative scRGB preservation above knee.
        let wide = [3.0f32, -0.3, 0.15];
        let rolled = roll_off_hdr(wide, 1.4286);
        assert!(rolled[0] > 1.14 && rolled[0] <= 1.4286, "{rolled:?}");
        assert!(rolled[1] < 0.0, "negative wide-gamut channel must survive: {rolled:?}");
        assert!((rolled[1] / rolled[0] - wide[1] / wide[0]).abs() < 1e-5, "hue/chroma ratio: {rolled:?}");
        assert!((rolled[2] / rolled[0] - wide[2] / wide[0]).abs() < 1e-5, "hue/chroma ratio: {rolled:?}");

        // Headroom <= 1.0 clamps max channel to headroom while keeping ratios.
        let low = roll_off_hdr([2.0, 1.0, 0.5], 0.5);
        assert!((low[0] - 0.5).abs() < 1e-6 && (low[1] - 0.25).abs() < 1e-6 && (low[2] - 0.125).abs() < 1e-6, "{low:?}");

        // Hostile non-finite and extreme inputs stay finite without panicking.
        assert_eq!(roll_off_hdr([f32::NAN, 0.5, f32::INFINITY], 2.0), [0.0, 0.5, 0.0]);
        assert_eq!(roll_off_hdr([f32::NEG_INFINITY, -0.1, 0.0], 2.0), [0.0, -0.1, 0.0]);
        assert_eq!(roll_off_hdr([2.0, f32::NAN, 1.0], 0.0), [2.0, 0.0, 1.0]);
        assert_eq!(roll_off_hdr([2.0, f32::INFINITY, 1.0], f32::NAN), [2.0, 0.0, 1.0]);
        let extreme = roll_off_hdr([f32::MAX, 1.0, -1.0], 4.0);
        assert!(extreme.iter().all(|c| c.is_finite()) && extreme[0] <= 4.0 + 1e-5 && extreme[0] >= 3.9, "{extreme:?}");
    }

    #[test]
    fn hdr_scrgb_output_preserves_highlights_hlg_white_and_wide_gamut() {
        // Identity gamut matrix for Rec. 709 working space.
        assert_eq!(hdr_gamut_matrix(&ColorPipeline::REC709), [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]);

        // PQ working space: 203 nits -> 1.0, 812 nits (4x) -> ~4.0 on headroom 5.0,
        // and unrolled (`None`) passes 1000 nits (~4.93) straight through without CPU roll-off.
        let pq_pipe = hdr(WorkingSpace::Rec2100Pq);
        let pq_in = InputTransform::new(ColorSpace::Rec2100Pq, Range::Full, &pq_pipe, None);
        let pq_out = OutputTransform::hdr_scrgb(&pq_pipe, Some(5.0));
        let pq_unrolled = OutputTransform::hdr_scrgb(&pq_pipe, None);
        let pq203 = pq_inverse_eotf(203.0 / 10_000.0);
        let pq812 = pq_inverse_eotf(812.0 / 10_000.0);
        let pq1000 = pq_inverse_eotf(1000.0 / 10_000.0);
        let white = pq_out.apply(pq_in.convert([pq203; 3]));
        assert!(white.iter().all(|v| (v - 1.0).abs() < 5e-3), "PQ 203 nits -> 1.0: {white:?}");
        let bright = pq_out.apply(pq_in.convert([pq812; 3]));
        assert!(bright.iter().all(|v| (v - 4.0).abs() < 2e-2), "PQ 812 nits -> ~4.0 on h=5.0: {bright:?}");
        let raw_1000 = pq_unrolled.apply(pq_in.convert([pq1000; 3]));
        assert!(raw_1000.iter().all(|v| (v - (1000.0 / 203.0)).abs() < 2e-2), "unrolled PQ 1000 nits: {raw_1000:?}");
        assert!(!pq_out.is_identity());
        assert!(!pq_unrolled.is_identity());
        assert!(OutputTransform::hdr_scrgb(&ColorPipeline::REC709, None).is_identity());

        // HLG 75% -> ~1.0 on HDR scRGB vs ~0.3245 on SDR OOTF display.
        let hlg_pipe = hdr(WorkingSpace::Rec2100Hlg);
        let hlg_in = InputTransform::new(ColorSpace::Rec2100Hlg, Range::Full, &hlg_pipe, None);
        let hlg75_work = hlg_in.convert([0.75; 3]);
        let hlg_hdr = OutputTransform::hdr_scrgb(&hlg_pipe, Some(5.0)).apply(hlg75_work);
        let hlg_sdr = OutputTransform::display(&hlg_pipe).apply(hlg75_work);
        assert!(hlg_hdr.iter().all(|v| (v - 1.0).abs() < 0.015), "HLG 75% HDR: {hlg_hdr:?}");
        assert!(hlg_sdr.iter().all(|v| (v - 0.3245).abs() < 0.015), "HLG 75% SDR: {hlg_sdr:?}");
        assert!(hlg_hdr[0] > hlg_sdr[0] * 2.5);

        // BT.2020 wide gamut: pure BT.2020 green keeps negative scRGB R/B (no desaturate_into_gamut).
        let green_hdr = pq_out.apply([0.0, 1.0, 0.0]);
        let green_sdr = OutputTransform::display(&pq_pipe).apply([0.0, 1.0, 0.0]);
        assert!(green_hdr[0] < -0.1 && green_hdr[2] < -0.05 && green_hdr[1] > 1.0, "wide gamut preserved: {green_hdr:?}");
        assert!(green_sdr.iter().all(|v| *v >= 0.0), "SDR display clips gamut: {green_sdr:?}");
    }

    #[test]
    fn parse_hdr_graphics_white_nits_clamps_and_falls_back() {
        assert_eq!(parse_hdr_graphics_white_nits("100"), 100.0);
        assert_eq!(parse_hdr_graphics_white_nits("203"), 203.0);
        assert_eq!(parse_hdr_graphics_white_nits("300"), 300.0);
        assert_eq!(parse_hdr_graphics_white_nits(" 250.5 "), 250.5);
        assert_eq!(parse_hdr_graphics_white_nits("50"), 80.0);
        assert_eq!(parse_hdr_graphics_white_nits("-100"), 80.0);
        assert_eq!(parse_hdr_graphics_white_nits("5000"), 1000.0);
        for bad in ["", "invalid", "NaN", "inf", "-inf"] {
            assert_eq!(parse_hdr_graphics_white_nits(bad), REFERENCE_WHITE_NITS as f32, "{bad}");
        }
    }
}
