//! ASC CDL v1.01 XML. A correction contains ten static numbers. Never guess a
//! collection member or bake an animated parameter at an arbitrary frame.
use super::{ClipId, ParamValue, Result, Session, TrackKind, Value, bad, clip_p, json, str_p};
use filmcraft_project::{EffectInstance, ParamKind, find_effect};
use roxmltree::Node;

const IMPORT: &str = "cdl.import";
const EXPORT: &str = "cdl.export";
const KEYS: [&str; 10] = ["r_slope", "g_slope", "b_slope", "r_offset", "g_offset", "b_offset", "r_power", "g_power", "b_power", "saturation"];
type Grade = [f64; 10];

fn child<'a, 'input>(node: Node<'a, 'input>, name: &str) -> Result<Node<'a, 'input>> {
    optional_child(node, name)?.ok_or_else(|| bad(IMPORT, format!("missing {name}")))
}

fn optional_child<'a, 'input>(node: Node<'a, 'input>, name: &str) -> Result<Option<Node<'a, 'input>>> {
    // Some CDL writers capitalize SAT. Count both spellings together so
    // conflicting corrections are rejected instead of choosing the first.
    let mut nodes = node.children().filter(|n| n.has_tag_name(name) || (name == "SatNode" && n.has_tag_name("SATNode")));
    let first = nodes.next();
    if nodes.next().is_some() {
        return Err(bad(IMPORT, format!("repeated {name}")));
    }
    Ok(first)
}

fn numbers(node: Node<'_, '_>, name: &str, out: &mut [f64]) -> Result<()> {
    let field = child(node, name)?;
    let count = out.len();
    let error = || bad(IMPORT, format!("expected {count} numbers in {name}"));
    let mut children = field.children();
    let text = children.next().filter(|n| n.is_text()).and_then(|n| n.text()).ok_or_else(error)?;
    if children.next().is_some() {
        return Err(error());
    }
    let mut words = text.split_ascii_whitespace();
    for slot in out {
        *slot = words.next().and_then(|t| t.parse().ok()).ok_or_else(error)?;
    }
    if words.next().is_some() {
        return Err(bad(IMPORT, format!("too many numbers in {name}")));
    }
    Ok(())
}

fn parse(xml: &str, id: Option<&str>) -> Result<Grade> {
    let options = roxmltree::ParsingOptions { nodes_limit: 100_000, ..Default::default() };
    let doc = roxmltree::Document::parse_with_options(xml, options).map_err(|e| bad(IMPORT, format!("invalid CDL XML: {e}")))?;
    let root = doc.root_element();
    let mut selected = None;
    let mut select = |cc| -> Result<()> {
        let cc: Node<'_, '_> = cc;
        if id.is_none_or(|wanted| cc.attribute("id") == Some(wanted)) && selected.replace(cc).is_some() {
            return Err(bad(IMPORT, "more than one correction matches. Specify a unique id"));
        }
        Ok(())
    };
    match root.tag_name().name() {
        "ColorCorrection" => select(root)?,
        "ColorCorrectionCollection" => {
            for cc in root.children().filter(|n| n.has_tag_name("ColorCorrection")) {
                select(cc)?;
            }
        }
        "ColorDecisionList" => {
            for decision in root.children().filter(|n| n.has_tag_name("ColorDecision")) {
                if let Some(cc) = optional_child(decision, "ColorCorrection")? {
                    select(cc)?;
                } else if id.is_none() || optional_child(decision, "ColorCorrectionRef")?.is_none() {
                    // Without an explicit id we cannot silently skip an external grade.
                    return Err(bad(IMPORT, "missing ColorCorrection"));
                }
            }
        }
        _ => return Err(bad(IMPORT, "expected a ColorCorrection, ColorCorrectionCollection or ColorDecisionList")),
    }
    let cc = selected.ok_or_else(|| bad(IMPORT, "no matching color correction"))?;
    let sop = optional_child(cc, "SOPNode")?;
    let sat = optional_child(cc, "SatNode")?;
    if sop.is_none() && sat.is_none() {
        return Err(bad(IMPORT, "expected SOPNode or SatNode"));
    }
    let mut grade = [1., 1., 1., 0., 0., 0., 1., 1., 1., 1.];
    if let Some(sop) = sop {
        numbers(sop, "Slope", &mut grade[..3])?;
        numbers(sop, "Offset", &mut grade[3..6])?;
        numbers(sop, "Power", &mut grade[6..9])?;
    }
    if let Some(sat) = sat {
        numbers(sat, "Saturation", &mut grade[9..])?;
    }
    validate(IMPORT, &grade)?;
    Ok(grade)
}

fn validate(cmd: &str, grade: &Grade) -> Result<()> {
    let def = find_effect("asc_cdl").ok_or_else(|| bad(cmd, "ASC CDL is unavailable"))?;
    for (key, &value) in KEYS.into_iter().zip(grade) {
        let Some(ParamKind::Float { min, max, .. }) = def.param(key).map(|p| &p.kind) else {
            return Err(bad(cmd, format!("missing ASC CDL parameter {key}")));
        };
        if !value.is_finite() || value < *min || value > *max || (key.ends_with("_power") && value == 0.0) {
            return Err(bad(cmd, format!("unsupported {key} value")));
        }
    }
    Ok(())
}

fn target<'a>(s: &'a Session, p: &Value, cmd: &str) -> Result<(ClipId, Option<&'a EffectInstance>)> {
    let clip = clip_p(p, "clip").ok_or_else(|| bad(cmd, "need a clip id"))?;
    let seq = s.active_sequence().ok_or(crate::EngineError::NoSequence)?;
    let (track, item) = seq.find_item(clip).ok_or_else(|| bad(cmd, "no such clip"))?;
    let track = seq.track(track).ok_or_else(|| bad(cmd, "no such track"))?;
    if track.kind != TrackKind::Video {
        return Err(bad(cmd, "need a video clip"));
    }
    if cmd == IMPORT && track.locked {
        return Err(bad(cmd, "the track is locked"));
    }
    let mut matches = item.effects.iter().filter(|e| e.effect == "asc_cdl");
    let effect = matches.next();
    if matches.next().is_some() {
        return Err(bad(cmd, "the clip has multiple ASC CDL effects"));
    }
    if effect.is_some_and(|e| !e.enabled) {
        return Err(bad(cmd, "enable the clip's ASC CDL effect before exchanging its grade"));
    }
    if effect.is_some_and(|e| e.params.values().any(|p| p.is_animated())) {
        return Err(bad(cmd, "CDL files require a static correction. This effect has keyframes"));
    }
    Ok((clip, effect))
}

fn file<'a>(p: &'a Value, cmd: &str) -> Result<(&'a str, String)> {
    let path = str_p(p, "path").ok_or_else(|| bad(cmd, "need a file path"))?;
    let ext = std::path::Path::new(path).extension().and_then(|s| s.to_str()).unwrap_or_default().to_ascii_lowercase();
    if !(ext == "cc" || ext == "cdl" || (cmd == IMPORT && ext == "ccc")) {
        return Err(bad(cmd, "expected .cc or .cdl (.ccc also supported on import)"));
    }
    Ok((path, ext))
}

pub(super) fn import(s: &mut Session, p: &Value) -> Result<Value> {
    let (clip, _) = target(s, p, IMPORT)?;
    let (path, _) = file(p, IMPORT)?;
    let id = match p.get("id") {
        Some(Value::String(id)) if !id.is_empty() => Some(id.as_str()),
        None | Some(Value::Null) => None,
        _ => return Err(bad(IMPORT, "id must be a nonempty string")),
    };
    let bytes = s.services.read_file_bounded(path, 4 * 1024 * 1024).map_err(|e| bad(IMPORT, format!("{path}: {e}")))?;
    let grade = parse(std::str::from_utf8(&bytes).map_err(|_| bad(IMPORT, "expected UTF-8 XML"))?, id)?;
    let mut effect = find_effect("asc_cdl").ok_or_else(|| bad(IMPORT, "ASC CDL is unavailable"))?.instance();
    for (key, value) in KEYS.into_iter().zip(grade) {
        effect.param_mut(key).ok_or_else(|| bad(IMPORT, format!("missing {key}")))?.value = ParamValue::Float(value);
    }
    s.edit_sequence("Import ASC CDL", |seq, _, _| {
        let (_, item) = seq.find_item_mut(clip).ok_or_else(|| bad(IMPORT, "no such clip"))?;
        if let Some(existing) = item.effects.iter_mut().find(|e| e.effect == "asc_cdl") {
            existing.params.extend(effect.params);
        } else {
            item.effects.push(effect);
        }
        Ok(())
    })?;
    Ok(json!({"clip":clip.0}))
}

pub(super) fn export(s: &mut Session, p: &Value) -> Result<Value> {
    let (clip, effect) = target(s, p, EXPORT)?;
    let effect = effect.ok_or_else(|| bad(EXPORT, "the clip has no ASC CDL effect"))?;
    let (path, ext) = file(p, EXPORT)?;
    let mut grade = [0.0; 10];
    for (key, slot) in KEYS.into_iter().zip(&mut grade) {
        let Some(ParamValue::Float(value)) = effect.param(key).map(|p| &p.value) else {
            return Err(bad(EXPORT, format!("missing numeric {key}")));
        };
        *slot = *value;
    }
    validate(EXPORT, &grade)?;
    let [sr, sg, sb, or, og, ob, pr, pg, pb, sat] = grade;
    let cc = format!(
        r#"<ColorCorrection xmlns="urn:ASC:CDL:v1.01" id="clip-{}">
  <SOPNode>
    <Slope>{sr} {sg} {sb}</Slope>
    <Offset>{or} {og} {ob}</Offset>
    <Power>{pr} {pg} {pb}</Power>
  </SOPNode>
  <SatNode><Saturation>{sat}</Saturation></SatNode>
</ColorCorrection>"#,
        clip.0
    );
    let xml = if ext == "cdl" {
        format!(
            r#"<ColorDecisionList xmlns="urn:ASC:CDL:v1.01"><ColorDecision>
{cc}
</ColorDecision></ColorDecisionList>"#
        )
    } else {
        cc
    };
    s.services.write_file_new(path, xml.as_bytes()).map_err(|e| bad(EXPORT, format!("{path}: {e}")))?;
    Ok(json!({"clip":clip.0,"path":path}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_cdl_decision_can_follow_an_external_reference() {
        let xml = r#"<ColorDecisionList>
            <ColorDecision><ColorCorrectionRef ref="outside"/></ColorDecision>
            <ColorDecision><ColorCorrection id="here"><SatNode><Saturation>0.7</Saturation></SatNode></ColorCorrection></ColorDecision>
        </ColorDecisionList>"#;
        assert_eq!(parse(xml, Some("here")).unwrap()[9], 0.7);
        assert!(parse(xml, None).is_err());
        assert!(parse(xml, Some("outside")).is_err());
        let broken = xml.replace(r#"<ColorCorrectionRef ref="outside"/>"#, "");
        assert!(parse(&broken, Some("here")).is_err());
    }

    #[test]
    fn partial_corrections_default_only_the_missing_node() {
        let cc = |nodes: &str| parse(&format!("<ColorCorrection>{nodes}</ColorCorrection>"), None);
        let sop = "<SOPNode><Slope>2 1 1</Slope><Offset>0 0 0</Offset><Power>1 1 1</Power></SOPNode>";
        let sat = "<SATNode><Saturation>0.5</Saturation></SATNode>";
        assert_eq!(cc(sop).unwrap()[9], 1.0);
        assert_eq!(cc(sat).unwrap(), [1., 1., 1., 0., 0., 0., 1., 1., 1., 0.5]);
        assert_eq!(cc(&format!("{sop}{sat}")).unwrap()[9], 0.5);
        assert!(cc(&format!("{sat}{}", sat.replace("SATNode", "SatNode"))).is_err());
        assert!(cc("<SOPNode/>").is_err());
        assert!(cc("<SatNode/>").is_err());
        assert!(cc("<NotACorrection/>").is_err());
    }

    #[test]
    fn malformed_corrections_are_bounded_and_never_panic() {
        let cc = "<ColorCorrection><SOPNode><Slope>1 1 1</Slope><Offset>0 0 0</Offset><Power>1 1 1</Power></SOPNode><SatNode><Saturation>1</Saturation></SatNode></ColorCorrection>";
        assert!(parse(cc, None).is_ok());
        for value in ["NaN", "inf", "-1", "11", "1 2 3 4", "1 2", "1 <!-- hidden --> 2 3"] {
            assert!(parse(&cc.replacen("1 1 1", value, 1), None).is_err());
        }
        for i in 0..cc.len() {
            assert!(std::panic::catch_unwind(|| parse(&cc[..i], None)).unwrap().is_err());
            let mut bytes = cc.as_bytes().to_vec();
            bytes[i] ^= 0x20;
            let changed = String::from_utf8_lossy(&bytes);
            assert!(std::panic::catch_unwind(|| parse(&changed, None)).is_ok());
        }
        let deep = format!("{}{}{}", "<a>".repeat(100_001), cc, "</a>".repeat(100_001));
        assert!(std::panic::catch_unwind(|| parse(&deep, None)).unwrap().is_err());
    }
}
