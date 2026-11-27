use super::{ClipId, EffectInstance, FilmcraftApp, LayerView, ParamValue, Session, graphic, layer_display_name, layer_indices};

pub(super) fn layer_display_name_view(app: &FilmcraftApp, v: &LayerView) -> String {
    app.session
        .active_sequence()
        .and_then(|q| q.find_item(v.clip))
        .and_then(|(_, it)| layer_indices(&it.effects).get(v.layer).map(|&e| layer_display_name(&it.effects[e], v.layer)))
        .unwrap_or_default()
}

fn current_layer_effect(session: &Session, clip: u64, layer: usize) -> Option<&EffectInstance> {
    let seq = session.active_sequence()?;
    let (_, it) = seq.find_item(ClipId(clip))?;
    if !it.enabled {
        return None;
    }
    let &effect_index = layer_indices(&it.effects).get(layer)?;
    let effect = it.effects.get(effect_index)?;
    effect.enabled.then_some(effect)
}

/// Borrowed text of the enabled layer at the playhead.
pub(super) fn current_layer_text(session: &Session, clip: u64, layer: usize) -> Option<&str> {
    let seq = session.active_sequence()?;
    let t = session.playhead();
    let (_, it) = seq.find_item(ClipId(clip))?;
    if !it.enabled {
        return None;
    }
    let &effect_index = layer_indices(&it.effects).get(layer)?;
    let effect = it.effects.get(effect_index)?;
    if !effect.enabled || effect.effect != graphic::TEXT_LAYER {
        return None;
    }
    effect.params.get("text")?.text_ref_at(it.source_time_at(t))
}

/// Stable uid of the enabled layer, or zero when it has no uid.
pub(super) fn current_layer_uid(session: &Session, clip: u64, layer: usize) -> Option<u64> {
    current_layer_effect(session, clip, layer).map(|effect| effect.layer.as_ref().map_or(0, |x| x.uid))
}

/// Identity excluding editable text and animated values, for layers without a uid.
pub(super) fn layer_fingerprint(effect: &EffectInstance) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut hash = |bytes: &[u8]| {
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    hash(effect.effect.as_bytes());
    hash(&[u8::from(effect.enabled)]);
    hash(&effect.layer.as_ref().map_or(0, |x| x.uid).to_le_bytes());
    if let Some(name) = effect.params.get("name").and_then(|p| match &p.value {
        ParamValue::Text(s) => Some(s.as_str()),
        _ => None,
    }) {
        hash(name.as_bytes());
    }
    for id in ["position", "size", "box_width", "box_height", "shape", "sides", "corner_radius", "vertical"] {
        let Some(value) = effect.params.get(id).map(|p| &p.value) else { continue };
        match value {
            ParamValue::Float(v) => hash(&v.to_bits().to_le_bytes()),
            ParamValue::Vec2(v) => {
                hash(&v.x.to_bits().to_le_bytes());
                hash(&v.y.to_bits().to_le_bytes());
            }
            ParamValue::Choice(v) => hash(&u64::from(*v).to_le_bytes()),
            ParamValue::Bool(v) => hash(&[u8::from(*v)]),
            ParamValue::Text(s) => hash(s.as_bytes()),
            _ => {}
        }
    }
    h
}

/// Stable uid and identity fingerprint of the layer currently at `layer`.
pub(crate) fn current_layer_identity(session: &Session, clip: u64, layer: usize) -> Option<(u64, u64)> {
    current_layer_effect(session, clip, layer).map(|effect| (effect.layer.as_ref().map_or(0, |extra| extra.uid), layer_fingerprint(effect)))
}
