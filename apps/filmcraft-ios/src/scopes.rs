//! Video scope images (waveform, RGB parade, vectorscope, histogram) of the frame the Program
//! monitor shows. The counting is `filmcraft-scopes`'; this module paints the counts into RGBA8 for
//! a Metal texture.

use filmcraft_scopes::{ColorSpace, ParadeType, Params, ScopeKind, Signal, WaveformType};
use serde::Deserialize;

/// What to draw.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ScopeRequest {
    /// `waveform`, `parade`, `vectorscopeYuv`, `vectorscopeHls` or `histogram`.
    pub kind: String,
    /// `rgb`, `luma`, `yc` or `ycNoChroma`.
    pub waveform_type: String,
    /// `rgb`, `yuv` or `rgbWhite`.
    pub parade_type: String,
    /// `auto`, `601`, `709` or `2100`.
    pub color_space: String,
    /// Trace brightness, 0.25 to 4.
    pub gain: f32,
}

impl Default for ScopeRequest {
    fn default() -> Self {
        ScopeRequest { kind: "waveform".into(), waveform_type: "luma".into(), parade_type: "rgb".into(), color_space: "auto".into(), gain: 1.0 }
    }
}

const RED: [f32; 3] = [1.0, 0.3, 0.3];
const GREEN: [f32; 3] = [0.3, 1.0, 0.35];
const BLUE: [f32; 3] = [0.35, 0.55, 1.0];
const LUMA: [f32; 3] = [0.75, 1.0, 0.8];

fn trace_color(name: &str) -> [f32; 3] {
    match name {
        "R" | "r" | "red" => RED,
        "G" | "g" | "green" => GREEN,
        "B" | "b" | "blue" => BLUE,
        "Cb" | "U" | "cb" => BLUE,
        "Cr" | "V" | "cr" => RED,
        _ => LUMA,
    }
}

/// The scope of an RGBA8 frame as (width, height, premultiplied RGBA8), `None` for an empty frame
/// or an unknown scope.
pub fn render(w: usize, h: usize, px: &[u8], req: &ScopeRequest) -> Option<(usize, usize, Vec<u8>)> {
    if w == 0 || h == 0 || px.len() < w * h * 4 {
        return None;
    }
    let kind = ScopeKind::from_name(&req.kind)?;
    let signal = Signal::from_rgba8_max(w, h, px, 480, 270);
    let space = ColorSpace::from_name(&req.color_space).unwrap_or_default().resolve(false);
    let params = Params { matrix: space.matrix(), ..Params::default() };
    let gain = req.gain.clamp(0.25, 4.0);
    let wt = WaveformType::from_name(&req.waveform_type).unwrap_or_default();
    let pt = ParadeType::from_name(&req.parade_type).unwrap_or_default();
    match filmcraft_scopes::compute(kind, &signal, &params, wt, pt) {
        filmcraft_scopes::Computed::Waveform(wf) => {
            let layers: Vec<_> = wf.traces.iter().map(|g| (g, trace_color(g.name))).collect();
            let (w, h, rgba) = filmcraft_scopes::paint::grids(&layers, filmcraft_scopes::paint::waveform_reference(wf.per_column), gain);
            Some((w, h, rgba))
        }
        filmcraft_scopes::Computed::Parade(wf) => {
            // the traces side by side, each in its own colour
            let reference = filmcraft_scopes::paint::waveform_reference(wf.per_column);
            let panels: Vec<(usize, usize, Vec<u8>)> =
                wf.traces.iter().map(|g| filmcraft_scopes::paint::grids(&[(g, trace_color(g.name))], reference, gain)).collect();
            let ph = panels.iter().map(|p| p.1).max()?;
            let pw: usize = panels.iter().map(|p| p.0).sum();
            let mut out = vec![0u8; pw * ph * 4];
            let mut x0 = 0;
            for (w, h, rgba) in &panels {
                for y in 0..*h {
                    let src = &rgba[y * w * 4..(y + 1) * w * 4];
                    let at = (y * pw + x0) * 4;
                    out[at..at + w * 4].copy_from_slice(src);
                }
                x0 += w;
            }
            Some((pw, ph, out))
        }
        filmcraft_scopes::Computed::Vectorscope(v) => Some(filmcraft_scopes::paint::vectorscope(&v, LUMA, gain, kind == ScopeKind::VectorscopeYuv)),
        filmcraft_scopes::Computed::Histogram(hist) => Some(histogram(&hist, gain)),
    }
}

/// Histogram bars: R, G and B added up, luma as a light outline.
fn histogram(hist: &filmcraft_scopes::Histogram, gain: f32) -> (usize, usize, Vec<u8>) {
    let (w, h) = (filmcraft_scopes::BINS, 160usize);
    let mut acc = vec![[0f32; 3]; w * h];
    let peak = hist.r.iter().chain(&hist.g).chain(&hist.b).copied().max().unwrap_or(1).max(1) as f32;
    let height = |count: u32| (((count as f32 / peak).sqrt() * gain.min(1.5) * h as f32) as usize).min(h);
    for (bins, col) in [(&hist.r, RED), (&hist.g, GREEN), (&hist.b, BLUE)] {
        for (x, c) in bins.iter().enumerate().take(w) {
            for y in 0..height(*c) {
                let a = &mut acc[(h - 1 - y) * w + x];
                for k in 0..3 {
                    a[k] += col[k] * 0.55;
                }
            }
        }
    }
    let mut out = vec![0u8; w * h * 4];
    for (i, a) in acc.iter().enumerate() {
        let alpha = a.iter().cloned().fold(0f32, f32::max).min(1.0);
        if alpha > 0.0 {
            out[i * 4] = (a[0].min(1.0) * 255.0) as u8;
            out[i * 4 + 1] = (a[1].min(1.0) * 255.0) as u8;
            out[i * 4 + 2] = (a[2].min(1.0) * 255.0) as u8;
            out[i * 4 + 3] = (alpha * 255.0) as u8;
        }
    }
    for (x, c) in hist.y.iter().enumerate().take(w) {
        let y = height(*c);
        if y > 0 {
            let i = ((h - y) * w + x) * 4;
            out[i..i + 4].copy_from_slice(&[230, 230, 230, 255]);
        }
    }
    (w, h, out)
}
