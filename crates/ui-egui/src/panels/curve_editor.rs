//! Shared curve graph and coordinate conversion for the grading and Effect Controls panels.

use craft::behavior::EditEvent;

const LEVELS: f32 = 1000.0;

/// Show an editable graph without rounding stored coordinates of untouched points.
pub(super) fn show(ui: &mut egui::Ui, stored: &[[f32; 2]], curve: (&str, &str, bool), key: String, mut changed: impl FnMut(EditEvent<Vec<[f32; 2]>>)) {
    let (id, label, hue_family) = curve;
    use craft::imaging::ui::curve::{Curve, CurveChannel, CurveDomain, CurveGraph, CurvePlot, CurveSampler};
    use craft::imaging::ui::histogram::ChannelColor;
    use craft::ui::contract::{Bind, Props as _, Show as _};
    use craft::ui::style::DataChannel;

    let mut points = stored.to_vec();
    points.sort_by(|a, b| a[0].total_cmp(&b[0]));
    // The graph works in whole levels; each stored point keeps its own coordinates while the graph leaves it alone.
    let shown: Vec<([f32; 2], [f32; 2])> = points.into_iter().map(|p| ([(p[0] * LEVELS).round(), (p[1] * LEVELS).round()], p)).collect();
    let curve = Curve::smooth(shown.iter().map(|(level, _)| *level).collect());
    let domain = domain_for(id, hue_family);
    let color = ChannelColor::Channel(match id {
        "curve_red" => DataChannel::Red,
        "curve_green" => DataChannel::Green,
        "curve_blue" => DataChannel::Blue,
        _ => DataChannel::Luma,
    });
    let channels = [CurveChannel::new(label.to_string(), color)];
    let mut graph = CurveGraph::new(label.to_string(), Bind::given(curve.clone()))
        .channels(&channels)
        .levels(1000)
        .domain(domain)
        .plot(CurvePlot::Bare)
        .fill_width()
        .automation_key(key);
    if hue_family {
        let periodic = domain == CurveDomain::Hue;
        graph = graph.sampler(CurveSampler::new(move |points| {
            let points: Vec<_> = points.iter().map(|p| [p[0] / LEVELS, p[1] / LEVELS]).collect();
            let values = if periodic { filmcraft_render::effects::hue_lut(&points, 1001) } else { filmcraft_render::effects::vs_sat_lut(&points, 1001) };
            values.unwrap_or_else(|| vec![0.5; 1001]).into_iter().map(|v| v * LEVELS).collect()
        }));
    }
    // As wide as the panel, and as tall up to its size role's cap (`size.plot.grown`).
    let output = graph.show(ui);
    for event in output.edit.events {
        // Map every carried value, including the gesture's original value, so the
        // shared edit path retains Begin/Update/Commit/Cancel semantics.
        changed(event.map(|value| restore_points(value.points().unwrap_or_default(), &shown)));
    }
}

/// Restore each untouched stored point at most once, even when two points round
/// to the same graph coordinates. The graph returns points in host-list order.
fn restore_points(levels: &[[f32; 2]], shown: &[([f32; 2], [f32; 2])]) -> Vec<[f32; 2]> {
    let mut used = vec![false; shown.len()];
    levels
        .iter()
        .map(|p| {
            let original = shown.iter().enumerate().find(|(i, (level, _))| !used[*i] && level == p);
            match original {
                Some((i, (_, stored))) => {
                    used[i] = true;
                    *stored
                }
                None => [p[0] / LEVELS, p[1] / LEVELS],
            }
        })
        .collect()
}

/// Hue-input curves wrap at the colour-wheel seam. Other "vs" curves use a free domain.
fn domain_for(id: &str, hue_family: bool) -> craft::imaging::ui::curve::CurveDomain {
    use craft::imaging::ui::curve::CurveDomain;
    if id.starts_with("hue_vs_") {
        CurveDomain::Hue
    } else if hue_family {
        CurveDomain::Free
    } else {
        CurveDomain::Tone
    }
}

#[cfg(test)]
mod tests {
    use super::{domain_for, restore_points};
    use craft::imaging::ui::curve::CurveDomain;

    #[test]
    fn unrelated_edit_preserves_distinct_points_at_the_same_level() {
        let first = [0.23441, 0.76541];
        let second = [0.23444, 0.76544];
        let shown = [([234.0, 765.0], first), ([234.0, 765.0], second)];
        let levels = [[234.0, 765.0], [234.0, 765.0], [750.0, 250.0]];
        assert_eq!(restore_points(&levels, &shown), vec![first, second, [0.75, 0.25]]);
    }

    #[test]
    fn curve_families_use_their_existing_domains() {
        assert!(matches!(domain_for("curve_red", false), CurveDomain::Tone));
        for id in ["hue_vs_sat", "hue_vs_hue", "hue_vs_luma"] {
            assert!(matches!(domain_for(id, true), CurveDomain::Hue));
        }
        for id in ["luma_vs_sat", "sat_vs_sat"] {
            assert!(matches!(domain_for(id, true), CurveDomain::Free));
        }
    }
}
