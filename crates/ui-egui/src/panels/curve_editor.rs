//! Shared curve graph and coordinate conversion for the grading and Effect Controls panels.

use craft::behavior::EditEvent;

// Scaling by a power of two preserves every normalized f32 coordinate on round trip.
const GRAPH_LEVELS: u32 = 1024;
const GRAPH_SCALE: f32 = GRAPH_LEVELS as f32;
const FIELD_LEVELS: u32 = 1000;

/// Show an editable graph without rounding stored coordinates of untouched points.
pub(super) fn show(ui: &mut egui::Ui, stored: &[[f32; 2]], curve: (&str, &str, bool), key: String, mut changed: impl FnMut(EditEvent<Vec<[f32; 2]>>)) {
    let (id, label, hue_family) = curve;
    use craft::imaging::ui::curve::{Curve, CurveChannel, CurveDomain, CurveGraph, CurvePlot, CurveSampler};
    use craft::imaging::ui::histogram::ChannelColor;
    use craft::ui::contract::{Bind, Props as _, Show as _};
    use craft::ui::style::DataChannel;

    let mut points: Vec<_> = stored.iter().copied().map(to_graph_point).collect();
    points.sort_by(|a, b| a[0].total_cmp(&b[0]));
    let curve = Curve::smooth(points);
    let domain = domain_for(id, hue_family);
    let color = ChannelColor::Channel(match id {
        "curve_red" => DataChannel::Red,
        "curve_green" => DataChannel::Green,
        "curve_blue" => DataChannel::Blue,
        _ => DataChannel::Luma,
    });
    let channels = [CurveChannel::new(label.to_string(), color)];
    let mut graph = CurveGraph::new(label.to_string(), Bind::given(curve))
        .channels(&channels)
        .levels(GRAPH_LEVELS)
        .field_levels(FIELD_LEVELS)
        .domain(domain)
        .plot(CurvePlot::Bare)
        .fill_width()
        .automation_key(key);
    if hue_family {
        let periodic = domain == CurveDomain::Hue;
        graph = graph.sampler(CurveSampler::new(move |points| {
            let points: Vec<_> = points.iter().copied().map(from_graph_point).collect();
            let samples = GRAPH_LEVELS as usize + 1;
            let values = if periodic { filmcraft_render::effects::hue_lut(&points, samples) } else { filmcraft_render::effects::vs_sat_lut(&points, samples) };
            values.unwrap_or_else(|| vec![0.5; samples]).into_iter().map(|v| v * GRAPH_SCALE).collect()
        }));
    }
    // As wide as the panel, and as tall up to its size role's cap (`size.plot.grown`).
    let output = graph.show(ui);
    for event in output.edit.events {
        // Map every carried value, including the gesture's original value, so the
        // shared edit path retains Begin/Update/Commit/Cancel semantics.
        changed(event.map(|value| value.points().unwrap_or_default().iter().copied().map(from_graph_point).collect()));
    }
}

fn to_graph_point(point: [f32; 2]) -> [f32; 2] {
    point.map(|coordinate| coordinate * GRAPH_SCALE)
}

fn from_graph_point(point: [f32; 2]) -> [f32; 2] {
    point.map(|level| level / GRAPH_SCALE)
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
    use super::{GRAPH_SCALE, domain_for, from_graph_point, to_graph_point};
    use craft::imaging::ui::curve::{CurveDomain, CurveRules};

    #[test]
    fn deleting_or_moving_a_nearby_point_preserves_the_other_point() {
        let first = [0.23441, 0.76541];
        let second = [0.23444, 0.76544];
        let stored = [[0.0, 0.0], first, second, [1.0, 1.0]];
        let graph = stored.map(to_graph_point);
        assert_ne!(graph[1], graph[2]);
        assert_eq!(graph.map(from_graph_point), stored);

        let rules = CurveRules::new(GRAPH_SCALE, stored.len());
        let mut deleted = graph.to_vec();
        assert!(rules.delete_point(&mut deleted, 1));
        assert_eq!(deleted.into_iter().map(from_graph_point).collect::<Vec<_>>(), vec![stored[0], second, stored[3]]);

        let mut moved = graph;
        assert!(rules.move_to(&mut moved, 1, [233.0, 800.0]));
        assert_eq!(moved.map(from_graph_point), [stored[0], from_graph_point([233.0, 800.0]), second, stored[3]]);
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
