//! Colour profiles embedded in stills (ICC: Adobe RGB, Display P3 from iPhones, ProPhoto…), in the
//! form the renderer converts with (#5831): the profile's tone curve as a decode table and its
//! primaries as a matrix to linear Rec. 709. The decoders leave the stored numbers as they are; a
//! source decides its profile once, when it opens, and the renderer applies it unless Interpret
//! Footage sets a colour space.

use std::sync::{Arc, Mutex, PoisonError};

use filmcraft_color::spaces::Gamut;
use filmcraft_color::{DecodeTable, InputTransform};

/// Samples of the decode table (as [`DecodeTable::for_curve`] uses for display curves).
const TABLE: usize = 4096;
/// Largest difference (linear light) the sampled curves and the matrix may show from the exact
/// conversion before a profile counts as not a matrix/shaper one.
const TOLERANCE: f32 = 2e-3;

/// An RGB profile as one tone curve, the same for the three channels, and a 3 × 3 matrix: what
/// matrix/shaper profiles (every common photo profile) are.
#[derive(Debug)]
pub struct EmbeddedProfile {
    /// Stored value (0..1) → linear light in the profile's primaries.
    pub decode: DecodeTable,
    /// Linear RGB in the profile's primaries → linear Rec. 709 (sRGB primaries, D65 white; relative
    /// colorimetric), row-major. Colours outside Rec. 709 come out with negative components.
    pub to_rec709: [[f32; 3]; 3],
    /// The conversions into each working gamut asked for so far ([`Self::input_transform`]).
    transforms: Mutex<Vec<(Gamut, Arc<InputTransform>)>>,
}

impl EmbeddedProfile {
    /// The profile of tone curve `decode` and matrix `to_rec709` (see the fields).
    pub fn new(decode: DecodeTable, to_rec709: [[f32; 3]; 3]) -> EmbeddedProfile {
        EmbeddedProfile { decode, to_rec709, transforms: Mutex::default() }
    }

    /// The conversion of the stored numbers into the `working` gamut
    /// ([`InputTransform::from_table`]): made once per gamut, so its address stays the same while
    /// the profile lives (the GPU compositor keeps the decode table it uploads by it).
    pub fn input_transform(&self, working: Gamut) -> Arc<InputTransform> {
        let mut t = self.transforms.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, x)) = t.iter().find(|(g, _)| *g == working) {
            return x.clone();
        }
        let x = Arc::new(InputTransform::from_table(self.decode.clone(), self.to_rec709, working));
        t.push((working, x.clone()));
        x
    }

    /// The profile `icc` describes, when the stored numbers need converting. `None` for a profile
    /// that does not parse, is not RGB, has the colours of sRGB (what a still is read as without
    /// one), or is not a matrix/shaper profile with one curve for all channels: those keep today's
    /// reading, so a profile never fails an import.
    pub fn from_icc(icc: &[u8]) -> Option<EmbeddedProfile> {
        use craft_cms::{Builtin, ColorSpace, Intent, Transform, TransformOptions};
        let src = craft_cms::Profile::parse(icc).ok()?;
        if src.color_space != ColorSpace::Rgb || src.same_colors(Builtin::Srgb.profile()) {
            return None;
        }
        let opts = TransformOptions { intent: Intent::RelativeColorimetric, bpc: false, precise_float: true };
        let t = Transform::exact_with_options(&src, Builtin::LinearSrgb.profile(), opts).ok()?;
        let eval = |c: [f32; 3]| {
            let mut o = [0.0f32; 3];
            t.eval(&c, &mut o).ok().filter(|_| o.iter().all(|v| v.is_finite())).map(|_| o)
        };
        // each primary at full strength is a column of the matrix
        let cols = [eval([1.0, 0.0, 0.0])?, eval([0.0, 1.0, 0.0])?, eval([0.0, 0.0, 1.0])?];
        let norms = cols.map(|c| c.iter().map(|v| v * v).sum::<f32>());
        if norms.iter().any(|n| *n < 1e-6) {
            return None;
        }
        // the curve of channel `j` at `v`: the primary at `v` along its column
        let curve = |j: usize, v: f32| -> Option<f32> {
            let mut c = [0.0; 3];
            c[j] = v;
            let o = eval(c)?;
            Some((0..3).map(|i| o[i] * cols[j][i]).sum::<f32>() / norms[j])
        };
        // the shared curve is red's; green and blue are checked against it below
        let values = (0..TABLE).map(|i| curve(0, i as f32 / (TABLE - 1) as f32)).collect::<Option<Vec<f32>>>()?;
        let decode = DecodeTable { lo: 0.0, hi: 1.0, values };
        let to_rec709 = [0, 1, 2].map(|i| [cols[0][i], cols[1][i], cols[2][i]]);
        let p = EmbeddedProfile::new(decode, to_rec709);
        // each primary at every code of an 8-bit channel (the stills read through a profile are
        // RGBA8), through the shared table and the matrix as the renderer reads it, against the
        // exact conversion: a channel whose curve strays from red's between coarser probes fails
        for j in 0..3 {
            for code in 0..=255u8 {
                let mut c = [0.0f32; 3];
                c[j] = f32::from(code) / 255.0;
                let want = eval(c)?;
                if p.convert(c).iter().zip(want).any(|(g, w)| (g - w).abs() > TOLERANCE) {
                    return None;
                }
            }
        }
        // a profile with a colour table (or anything else) between curve and matrix is not this
        for c in [[0.8f32, 0.3, 0.1], [0.2, 0.6, 0.9], [0.5, 0.5, 0.2], [0.05, 0.9, 0.4]] {
            let want = eval(c)?;
            if p.convert(c).iter().zip(want).any(|(g, w)| (g - w).abs() > TOLERANCE) {
                return None;
            }
        }
        Some(p)
    }

    /// One stored colour (0..1) → linear Rec. 709.
    pub fn convert(&self, c: [f32; 3]) -> [f32; 3] {
        filmcraft_color::spaces::apply3(&self.to_rec709, c.map(|v| self.decode.lookup(v)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft_cms::{Builtin, Curve, Profile};

    /// An ICC profile with Adobe RGB's primaries and the tone curves `trc` (4096-sample tables).
    fn profile_with(trc: [Vec<f32>; 3]) -> Vec<u8> {
        let adobe = Builtin::AdobeRgbCompat.profile();
        let [r, g, b] = trc.map(|t| Curve::from_table(t).expect("a valid table"));
        Profile::matrix_shaper(adobe.white_point, adobe.matrix.expect("a matrix/TRC profile"), [r, g, b]).expect("a profile").to_bytes().to_vec()
    }

    fn gamma(v: f32) -> f32 {
        v.powf(2.2)
    }

    fn table(f: impl Fn(f32) -> f32) -> Vec<f32> {
        (0..TABLE).map(|i| f(i as f32 / (TABLE - 1) as f32)).collect()
    }

    /// The same curve tabulated for the three channels reads as one shared curve.
    #[test]
    fn three_equal_tabulated_curves_are_accepted() {
        let p = EmbeddedProfile::from_icc(&profile_with([table(gamma), table(gamma), table(gamma)])).expect("a matrix/shaper profile");
        assert!((p.decode.lookup(118.0 / 255.0) - gamma(118.0 / 255.0)).abs() < TOLERANCE);
    }

    /// #5921 review: a monotone green curve that leaves red's only around code 118, between the
    /// points a coarser check would probe, is not one shared curve: the profile keeps today's
    /// reading instead of decoding that green with red's curve.
    #[test]
    fn a_green_curve_differing_at_one_code_is_not_a_shared_curve() {
        let at = 118.0 / 255.0;
        let bump = |v: f32| 0.004 * (1.0 - (v - at).abs() / 0.005).max(0.0);
        let green = table(|v| gamma(v) + bump(v));
        assert!(green.windows(2).all(|w| w[1] >= w[0]), "the green curve stays monotone");
        // it matches red's at every 64th sample of the table and at the mixed-colour probes
        assert!((0..TABLE).step_by(64).all(|i| bump(i as f32 / (TABLE - 1) as f32) == 0.0));
        assert!(EmbeddedProfile::from_icc(&profile_with([table(gamma), green, table(gamma)])).is_none());
    }
}
