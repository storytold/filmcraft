//! Map FilmCraft's scope controls and selected picture to the shared GPU renderer.
use super::{ColorSpace, FilmcraftApp, FrameKey, LEVEL_ROWS, ParadeType, Rect, Scale, ScopeKind, ScopesState, WaveformType, frame_signal, hash_of, polar};
use craft_scopes::{
    self as shared,
    gpu::{Sampling, ScopeSettings},
};

pub(super) fn trace_key(shown: FrameKey, space: ColorSpace, kind: ScopeKind, st: &ScopesState) -> u64 {
    cache_key(hash_of(("preview", shown)), space, kind, st)
}

fn cache_key(source: u64, space: ColorSpace, kind: ScopeKind, st: &ScopesState) -> u64 {
    hash_of((source, space, kind, st.waveform_type, st.parade_type, st.scale, st.clamp, st.brightness.gain().to_bits()))
}

fn settings(kind: ScopeKind, space: ColorSpace, st: &ScopesState, pq: bool) -> ScopeSettings {
    let kind = match kind {
        ScopeKind::Waveform => shared::ScopeKind::Waveform,
        ScopeKind::Parade => shared::ScopeKind::Parade,
        ScopeKind::Histogram => shared::ScopeKind::Histogram,
        ScopeKind::VectorscopeHls => shared::ScopeKind::VectorscopeHls,
        ScopeKind::VectorscopeYuv => shared::ScopeKind::VectorscopeYuv,
    };
    let params = shared::Params {
        matrix: match space {
            ColorSpace::Rec601 => shared::Matrix::Bt601,
            ColorSpace::Rec2100 => shared::Matrix::Bt2020Ncl,
            ColorSpace::Rec709 | ColorSpace::Auto => shared::Matrix::Bt709,
        },
        rows: LEVEL_ROWS,
        clamp: st.clamp,
        waveform: match st.waveform_type {
            WaveformType::Rgb => shared::WaveformType::Rgb,
            WaveformType::Luma => shared::WaveformType::Luma,
            WaveformType::Yc => shared::WaveformType::Yc,
            WaveformType::YcNoChroma => shared::WaveformType::YcNoChroma,
        },
        parade: match st.parade_type {
            ParadeType::Rgb => shared::ParadeType::Rgb,
            ParadeType::Yuv => shared::ParadeType::Yuv,
            ParadeType::RgbWhite => shared::ParadeType::RgbWhite,
        },
        ..Default::default()
    };
    let mut settings = ScopeSettings::new(kind, params);
    settings.gain = st.brightness.gain();
    settings.sdr_to_pq = st.scale == Scale::Hdr && !pq;
    settings
}

pub(super) fn textures(
    app: &mut FilmcraftApp,
    ctx: &egui::Context,
    slot: &str,
    frame: i64,
    shown: &[ScopeKind],
    st: &ScopesState,
    prio: u32,
) -> Option<Vec<egui::TextureId>> {
    let hdr = app.session.active_sequence()?.settings.color.working.is_hdr();
    let space = st.color_space.resolve(hdr);
    let pq = hdr && space == ColorSpace::Rec2100;
    let reference = slot == "reference";
    let preview = (!pq).then(|| app.scope_preview_source(frame, reference)).flatten();
    let (source, size, monitor, signal_key) = if let Some((key, view, size)) = preview {
        (view, size, Some(key), 0)
    } else {
        // Wait only for a plan that Program actually requested. Trim, slip and
        // multicamera without preview can occupy its dock without requesting one. Until it
        // arrives, keep the traces this slot last drew instead of emptying the plot.
        if !pq && app.program_plan_requested == Some(frame) && (!reference || app.ui.panels.reference.ganged) {
            let names: Vec<&str> = shown.iter().map(|kind| kind.name()).collect();
            return app.scope_last_textures(slot, &names);
        }
        // A separately parked Reference, hidden monitor or working-space PQ signal
        // needs its own input. Upload it once, then render every trace on the GPU.
        let sf = frame_signal(app, ctx, slot, frame, st, prio);
        // Traces last drawn from Program's picture stay until a signal of this frame and
        // revision lands. An older signal kept for the slot would replace them with stale ones.
        // Program's picture is never PQ working-space data, so those scopes keep only a signal.
        if !pq && sf.as_ref().is_none_or(|sf| !sf.exact) {
            let names: Vec<&str> = shown.iter().map(|kind| kind.name()).collect();
            if let Some(kept) = app.scope_last_preview_textures(slot, &names) {
                return Some(kept);
            }
        }
        let sf = sf?;
        let (view, size) = app.scope_signal_source(slot, sf.key, &sf.signal)?;
        (view, size, None, hash_of(("signal", sf.key)))
    };
    shown
        .iter()
        .map(|&kind| {
            let mut settings = settings(kind, space, st, pq);
            let key = if let Some(shown) = monitor {
                trace_key(shown, space, kind, st)
            } else {
                settings.sampling = Sampling::AsIs;
                cache_key(signal_key, space, kind, st)
            };
            app.gpu_scope_texture(&format!("{slot}-{}", kind.name()), key, &source, size, settings)
        })
        .collect()
}

// The pinned VideoScopes takes counts. Keep its axes, labels, targets, menus and
// accessibility nodes, then composite the transparent textures into its plot wells.
// These two insets match LevelPlot and VectorscopePlot at the current craft-libs pin.
const LABEL_MARGIN_ROWS: f32 = 1.4;
const VECTOR_MARGIN: f32 = 14.0;

pub(super) fn paint(ui: &egui::Ui, area: Rect, shown: &[ScopeKind], textures: &[egui::TextureId], red: f32) {
    use craft::ui::{runtime::env::Env, style::StyleCx};
    let env = Env::of(ui);
    let cx = StyleCx::of_env(ui.ctx(), &env);
    let inset = egui::vec2(cx.control().height * LABEL_MARGIN_ROWS, env.tokens.space.pad.regular);
    let cells = craft::imaging::ui::video_scope_cells(area, shown.len());
    // Leave the graticule legible even under a solid histogram bar.
    let tint = egui::Color32::WHITE.gamma_multiply(0.8);
    for ((cell, &kind), &texture) in cells.into_iter().zip(shown).zip(textures) {
        let cell = cell.shrink(env.tokens.space.gap.tight.min(cell.width().min(cell.height()) * 0.5));
        if !cell.is_positive() {
            continue;
        }
        if matches!(kind, ScopeKind::VectorscopeHls | ScopeKind::VectorscopeYuv) {
            let square = Rect::from_center_size(cell.center(), egui::Vec2::splat(cell.width().min(cell.height())));
            let mesh = vector_mesh(square, red, texture, tint);
            ui.painter().with_clip_rect(square).add(egui::Shape::mesh(mesh));
        } else {
            let plot = cell.shrink2(inset);
            if plot.is_positive() {
                ui.painter().image(texture, plot, Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1., 1.)), tint);
            }
        }
    }
}

// Both GPU clouds use Cb right, Cr up with red at the matrix's red angle.
// Transform only the four texture corners, just like FilmCraft's target boxes.
// The first and last texel centres span ±VECTOR_EXTENT.
fn vector_mesh(square: Rect, red: f32, texture: egui::TextureId, tint: egui::Color32) -> egui::Mesh {
    let n = shared::Params::default().vector_size as f32;
    let extent = shared::VECTOR_EXTENT * n / (n - 1.);
    let mut mesh = egui::Mesh::with_texture(texture);
    for uv in [egui::pos2(0., 0.), egui::pos2(1., 0.), egui::pos2(1., 1.), egui::pos2(0., 1.)] {
        let (hue, saturation) = polar((2. * uv.x - 1.) * extent, (1. - 2. * uv.y) * extent, red);
        let pos = craft::imaging::ui::scope_point(square, VECTOR_MARGIN, false, hue, saturation);
        mesh.vertices.push(egui::epaint::Vertex { pos, uv, color: tint });
    }
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    mesh
}

#[cfg(test)]
mod tests {
    use super::*;
    use filmcraft_scopes as sc;

    #[test]
    fn both_vector_textures_align_with_the_shared_targets_for_each_matrix() {
        let square = Rect::from_center_size(egui::pos2(300., 200.), egui::Vec2::splat(350.));
        for space in [ColorSpace::Rec601, ColorSpace::Rec709, ColorSpace::Rec2100] {
            let matrix = space.matrix();
            let red = sc::red_angle(matrix);
            let mesh = vector_mesh(square, red, egui::TextureId::User(3), egui::Color32::WHITE);
            let [a, b, _, d] = mesh.vertices.as_slice() else { panic!("expected a textured quad") };
            let n = shared::Params::default().vector_size as f32;
            let to_plot = |cb: f32, cr: f32| {
                let step = (n - 1.) / (2. * shared::VECTOR_EXTENT * n);
                a.pos + (b.pos - a.pos) * (0.5 + cb * step) + (d.pos - a.pos) * (0.5 - cr * step)
            };
            assert!(to_plot(0., 0.).distance(square.center()) < 0.001);
            for target in sc::targets(matrix, 0.75) {
                let (hue, saturation) = polar(target.cb, target.cr, red);
                let expected = craft::imaging::ui::scope_point(square, VECTOR_MARGIN, false, hue, saturation);
                assert!(expected.distance(to_plot(target.cb, target.cr)) < 0.001);
            }
            for (index, (_, cb, cr)) in sc::hls_targets(matrix).into_iter().enumerate() {
                let expected = craft::imaging::ui::scope_point(square, VECTOR_MARGIN, false, index as f32 / 6., 1.);
                assert!(expected.distance(to_plot(cb, cr)) < 0.001);
            }
        }
    }

    #[test]
    fn live_scopes_keep_the_panel_modes_and_do_not_convert_pq_twice() {
        let st = ScopesState { scale: Scale::Hdr, clamp: false, waveform_type: WaveformType::Yc, parade_type: ParadeType::RgbWhite, ..Default::default() };
        for kind in ScopeKind::ALL {
            let gpu = settings(kind, ColorSpace::Rec601, &st, false);
            assert_eq!(gpu.kind.name(), kind.name());
            assert_eq!(gpu.params.matrix, shared::Matrix::Bt601);
            assert_eq!(gpu.params.waveform, shared::WaveformType::Yc);
            assert_eq!(gpu.params.parade, shared::ParadeType::RgbWhite);
            assert!(!gpu.params.clamp);
            assert!(gpu.sdr_to_pq);
            let hdr = settings(kind, ColorSpace::Rec2100, &st, true);
            assert_eq!(hdr.params.matrix, shared::Matrix::Bt2020Ncl);
            assert!(!hdr.sdr_to_pq);
        }
    }
}
