//! Conversion between FilmCraft effect values and the shared timeline model.

use craft_timeline::interchange as shared;
use filmcraft_project as film;
use filmcraft_time::Tick;

fn to_value(value: &film::ParamValue) -> Result<shared::ParamValue, serde_json::Error> {
    Ok(match value {
        film::ParamValue::Float(v) => shared::ParamValue::Float(*v),
        film::ParamValue::Vec2(v) => shared::ParamValue::Vec2(shared::Vec2::new(v.x, v.y)),
        film::ParamValue::Color(v) => shared::ParamValue::Color(*v),
        film::ParamValue::Bool(v) => shared::ParamValue::Bool(*v),
        film::ParamValue::Choice(v) => shared::ParamValue::Choice(*v),
        film::ParamValue::Text(v) => shared::ParamValue::Text(v.clone()),
        film::ParamValue::Curve(_) | film::ParamValue::Path(_) => shared::ParamValue::Opaque(serde_json::to_string(value)?),
    })
}

fn from_value(value: &shared::ParamValue) -> Result<film::ParamValue, serde_json::Error> {
    Ok(match value {
        shared::ParamValue::Float(v) => film::ParamValue::Float(*v),
        shared::ParamValue::Vec2(v) => film::ParamValue::Vec2(filmcraft_geom::Vec2::new(v.x, v.y)),
        shared::ParamValue::Color(v) => film::ParamValue::Color(*v),
        shared::ParamValue::Bool(v) => film::ParamValue::Bool(*v),
        shared::ParamValue::Choice(v) => film::ParamValue::Choice(*v),
        shared::ParamValue::Text(v) => film::ParamValue::Text(v.clone()),
        shared::ParamValue::Opaque(v) => serde_json::from_str(v)?,
    })
}

fn to_interp(value: film::Interpolation) -> shared::Interpolation {
    match value {
        film::Interpolation::Linear => shared::Interpolation::Linear,
        film::Interpolation::Hold => shared::Interpolation::Hold,
        film::Interpolation::Bezier => shared::Interpolation::Bezier,
        film::Interpolation::AutoBezier => shared::Interpolation::AutoBezier,
        film::Interpolation::ContinuousBezier => shared::Interpolation::ContinuousBezier,
        film::Interpolation::EaseIn => shared::Interpolation::EaseIn,
        film::Interpolation::EaseOut => shared::Interpolation::EaseOut,
    }
}

fn from_interp(value: shared::Interpolation) -> film::Interpolation {
    match value {
        shared::Interpolation::Linear => film::Interpolation::Linear,
        shared::Interpolation::Hold => film::Interpolation::Hold,
        shared::Interpolation::Bezier => film::Interpolation::Bezier,
        shared::Interpolation::AutoBezier => film::Interpolation::AutoBezier,
        shared::Interpolation::ContinuousBezier => film::Interpolation::ContinuousBezier,
        shared::Interpolation::EaseIn => film::Interpolation::EaseIn,
        shared::Interpolation::EaseOut => film::Interpolation::EaseOut,
    }
}

fn to_effect(effect: &film::EffectInstance) -> Result<shared::EffectInstance, serde_json::Error> {
    let params = effect
        .params
        .iter()
        .map(|(name, param)| {
            let keyframes = param
                .keyframes
                .iter()
                .map(|k| {
                    Ok(shared::Keyframe {
                        time: craft_timeline::time::Tick(k.time.0),
                        value: to_value(&k.value)?,
                        interp: to_interp(k.interp),
                        out_influence: k.out_influence,
                        in_influence: k.in_influence,
                    })
                })
                .collect::<Result<Vec<_>, serde_json::Error>>()?;
            Ok((name.clone(), shared::Param { value: to_value(&param.value)?, keyframes }))
        })
        .collect::<Result<_, serde_json::Error>>()?;
    // Shared OTIO emits extension fields after the shared fields; retain FilmCraft's effect-only data.
    let ext = serde_json::json!({"masks": effect.masks, "post_fader": effect.post_fader, "essential": effect.essential, "layer": effect.layer});
    Ok(shared::EffectInstance { effect: effect.effect.clone(), enabled: effect.enabled, params, ext: Some(serde_json::to_string(&ext)?) })
}

fn from_effect(effect: &shared::EffectInstance) -> Result<film::EffectInstance, serde_json::Error> {
    let params: std::collections::BTreeMap<String, film::Param> = effect
        .params
        .iter()
        .map(|(name, param)| {
            let keyframes = param
                .keyframes
                .iter()
                .map(|k| {
                    Ok(film::Keyframe {
                        time: Tick(k.time.0),
                        value: from_value(&k.value)?,
                        interp: from_interp(k.interp),
                        out_influence: k.out_influence,
                        in_influence: k.in_influence,
                    })
                })
                .collect::<Result<Vec<_>, serde_json::Error>>()?;
            Ok((name.clone(), film::Param { value: from_value(&param.value)?, keyframes }))
        })
        .collect::<Result<_, serde_json::Error>>()?;
    let ext: serde_json::Value = effect.ext.as_deref().and_then(|s| serde_json::from_str(s).ok()).unwrap_or_else(|| serde_json::json!({}));
    Ok(film::EffectInstance {
        effect: effect.effect.clone(),
        enabled: effect.enabled,
        params,
        masks: ext.get("masks").and_then(|v| serde_json::from_value(v.clone()).ok()).unwrap_or_default(),
        post_fader: ext.get("post_fader").and_then(serde_json::Value::as_bool).unwrap_or(false),
        essential: ext.get("essential").and_then(serde_json::Value::as_bool).unwrap_or(false),
        layer: ext.get("layer").and_then(|v| serde_json::from_value(v.clone()).ok()),
    })
}

fn to_marker(marker: &film::Marker) -> Result<shared::Marker, serde_json::Error> {
    Ok(shared::Marker {
        id: shared::MarkerId(marker.id.0),
        start: craft_timeline::time::Tick(marker.start.0),
        duration: craft_timeline::time::Tick(marker.duration.0),
        name: marker.name.clone(),
        comment: marker.comment.clone(),
        kind: match marker.kind {
            film::MarkerKind::Comment => shared::MarkerKind::Comment,
            film::MarkerKind::Chapter => shared::MarkerKind::Chapter,
            film::MarkerKind::Segmentation => shared::MarkerKind::Segmentation,
            film::MarkerKind::WebLink => shared::MarkerKind::WebLink,
            film::MarkerKind::FlashCue => shared::MarkerKind::FlashCue,
        },
        color: shared::Label::from_name(marker.color.name()).unwrap_or(shared::Label::Green),
        url: marker.url.clone(),
        author: marker.author.clone(),
        ext: Some(serde_json::to_string(&serde_json::json!({"custom_color": marker.custom_color, "filmcraft_marker_id": marker.id.0}))?),
    })
}

fn from_marker(marker: &shared::Marker) -> Result<film::Marker, serde_json::Error> {
    let ext: serde_json::Value = match &marker.ext {
        Some(v) => serde_json::from_str(v)?,
        None => serde_json::json!({}),
    };
    // craft-prproj leaves the shared colour at Green and keeps Premiere's exact marker colour in
    // `ext` (none of Premiere's marker colours is one of our presets): keep it as the custom colour.
    let premiere = ext.pointer("/prproj/color").and_then(serde_json::Value::as_str).and_then(film::HexColor::parse);
    Ok(film::Marker {
        id: film::MarkerId(marker.id.0),
        start: Tick(marker.start.0),
        duration: Tick(marker.duration.0),
        name: marker.name.clone(),
        comment: marker.comment.clone(),
        kind: match marker.kind {
            shared::MarkerKind::Comment => film::MarkerKind::Comment,
            shared::MarkerKind::Chapter => film::MarkerKind::Chapter,
            shared::MarkerKind::Segmentation => film::MarkerKind::Segmentation,
            shared::MarkerKind::WebLink => film::MarkerKind::WebLink,
            shared::MarkerKind::FlashCue => film::MarkerKind::FlashCue,
        },
        color: film::Label::from_name(marker.color.name()).unwrap_or(film::Label::Green),
        url: marker.url.clone(),
        author: marker.author.clone(),
        custom_color: ext.get("custom_color").and_then(serde_json::Value::as_str).and_then(film::HexColor::parse).or(premiere),
    })
}

// The neutral interchange model carries only the settings common to timeline formats.
// The complete FilmCraft value is retained separately in item metadata by the adapter.
fn to_settings(settings: &film::SequenceSettings) -> shared::SequenceSettings {
    shared::SequenceSettings {
        width: settings.width,
        height: settings.height,
        frame_rate: settings.frame_rate,
        par: settings.par,
        sample_rate: settings.sample_rate,
        drop_frame: settings.drop_frame,
    }
}

fn from_settings(settings: &shared::SequenceSettings) -> film::SequenceSettings {
    film::SequenceSettings {
        width: settings.width,
        height: settings.height,
        frame_rate: settings.frame_rate,
        par: settings.par,
        sample_rate: settings.sample_rate,
        drop_frame: settings.drop_frame,
        ..film::SequenceSettings::default()
    }
}

fn to_channels(channels: film::AudioChannels) -> shared::AudioChannels {
    match channels {
        film::AudioChannels::Mono => shared::AudioChannels::Mono,
        film::AudioChannels::Stereo => shared::AudioChannels::Stereo,
        film::AudioChannels::Surround51 => shared::AudioChannels::Surround51,
        film::AudioChannels::Adaptive => shared::AudioChannels::Adaptive,
    }
}

fn from_channels(channels: shared::AudioChannels) -> film::AudioChannels {
    match channels {
        shared::AudioChannels::Mono => film::AudioChannels::Mono,
        shared::AudioChannels::Stereo => film::AudioChannels::Stereo,
        shared::AudioChannels::Surround51 => film::AudioChannels::Surround51,
        shared::AudioChannels::Adaptive => film::AudioChannels::Adaptive,
        // FilmCraft has no 7.1 track layout yet, although craft-fcproj-format's schema 22 already allows one in a
        // project file. Before the shared model learned it, a 7.1 layout was unknown and the track kept the default,
        // Stereo; keep that, and say so in the import report ([`report_surround71`]).
        shared::AudioChannels::Surround71 => film::AudioChannels::Stereo,
    }
}

fn to_track_kind(kind: film::TrackKind) -> shared::TrackKind {
    match kind {
        film::TrackKind::Video => shared::TrackKind::Video,
        film::TrackKind::Audio => shared::TrackKind::Audio,
    }
}
fn from_track_kind(kind: shared::TrackKind) -> film::TrackKind {
    match kind {
        shared::TrackKind::Video => film::TrackKind::Video,
        shared::TrackKind::Audio => film::TrackKind::Audio,
    }
}
fn to_align(align: film::TransitionAlign) -> shared::TransitionAlign {
    match align {
        film::TransitionAlign::CenterAtCut => shared::TransitionAlign::CenterAtCut,
        film::TransitionAlign::StartAtCut => shared::TransitionAlign::StartAtCut,
        film::TransitionAlign::EndAtCut => shared::TransitionAlign::EndAtCut,
    }
}
fn from_align(align: shared::TransitionAlign) -> film::TransitionAlign {
    match align {
        shared::TransitionAlign::CenterAtCut => film::TransitionAlign::CenterAtCut,
        shared::TransitionAlign::StartAtCut => film::TransitionAlign::StartAtCut,
        shared::TransitionAlign::EndAtCut => film::TransitionAlign::EndAtCut,
    }
}
fn to_track_item(item: &film::TrackItem) -> Result<shared::TrackItem, serde_json::Error> {
    Ok(shared::TrackItem {
        id: shared::ClipId(item.id.0),
        item: shared::ItemId(item.item.0),
        name: item.name.clone(),
        label: shared::Label::from_name(item.label.name()).unwrap_or(shared::Label::Iris),
        start: item.start,
        duration: item.duration,
        source_in: item.source_in,
        speed: item.speed,
        reverse: item.reverse,
        enabled: item.enabled,
        link: item.link,
        group: item.group,
        effects: item.effects.iter().map(to_effect).collect::<Result<_, _>>()?,
        markers: item.markers.iter().map(to_marker).collect::<Result<_, _>>()?,
        gain_db: item.gain_db,
        frame_hold: item.frame_hold,
        scale_to_frame: item.scale_to_frame,
        source_channels: item.source_channels.clone(),
        ext: Some(serde_json::json!({"custom_label_color":item.custom_label_color}).to_string()),
    })
}
fn to_transition(t: &film::Transition) -> Result<shared::Transition, serde_json::Error> {
    Ok(shared::Transition {
        id: shared::TransitionId(t.id.0),
        effect: to_effect(&t.effect)?,
        start: t.start,
        duration: t.duration,
        from: t.from.map(|id| shared::ClipId(id.0)),
        to: t.to.map(|id| shared::ClipId(id.0)),
        align: to_align(t.align),
        reverse: t.reverse,
        ext: None,
    })
}
fn to_track(t: &film::Track) -> Result<shared::Track, serde_json::Error> {
    Ok(shared::Track {
        id: shared::TrackId(t.id.0),
        kind: to_track_kind(t.kind),
        name: t.name.clone(),
        items: t.items.iter().map(to_track_item).collect::<Result<_, _>>()?,
        transitions: t.transitions.iter().map(to_transition).collect::<Result<_, _>>()?,
        locked: t.locked,
        enabled: t.enabled,
        channels: to_channels(t.channels),
        ext: Some(
            serde_json::json!({"sync_lock":t.sync_lock,"muted":t.muted,"solo":t.solo,"volume_db":t.volume_db,"pan":t.pan,"effects":t.effects}).to_string(),
        ),
    })
}
fn to_sequence(s: &film::Sequence) -> Result<shared::Sequence, serde_json::Error> {
    Ok(shared::Sequence {
        settings: to_settings(&s.settings),
        video_tracks: s.video_tracks.iter().map(to_track).collect::<Result<_, _>>()?,
        audio_tracks: s.audio_tracks.iter().map(to_track).collect::<Result<_, _>>()?,
        markers: s.markers.iter().map(to_marker).collect::<Result<_, _>>()?,
        start_timecode: s.start_timecode,
    })
}

fn from_track_item(item: &shared::TrackItem, kind: film::TrackKind, builder: &mut crate::common::Builder) -> Result<film::TrackItem, serde_json::Error> {
    let mut out = builder.clip(film::ItemId(item.item.0), kind, &item.name, item.start, item.duration, item.source_in);
    if let Some(meta) = legacy_or_ext(&item.ext) {
        out.custom_label_color = meta.get("custom_label_color").and_then(|v| serde_json::from_value(v.clone()).ok());
    }
    out.id = film::ClipId(item.id.0);
    out.item = film::ItemId(item.item.0);
    out.name = item.name.clone();
    out.label = film::Label::from_name(item.label.name()).unwrap_or(film::Label::Iris);
    out.start = item.start;
    out.duration = item.duration;
    out.source_in = item.source_in;
    out.speed = item.speed;
    out.reverse = item.reverse;
    out.enabled = item.enabled;
    out.link = item.link;
    out.group = item.group;
    out.effects = item.effects.iter().map(from_effect).collect::<Result<_, _>>()?;
    out.markers = item.markers.iter().map(from_marker).collect::<Result<_, _>>()?;
    out.gain_db = item.gain_db;
    out.frame_hold = item.frame_hold;
    out.scale_to_frame = item.scale_to_frame;
    out.source_channels = item.source_channels.clone();
    Ok(out)
}
fn from_transition(t: &shared::Transition) -> Result<film::Transition, serde_json::Error> {
    Ok(film::Transition {
        id: film::TransitionId(t.id.0),
        effect: from_effect(&t.effect)?,
        start: t.start,
        duration: t.duration,
        from: t.from.map(|id| film::ClipId(id.0)),
        to: t.to.map(|id| film::ClipId(id.0)),
        align: from_align(t.align),
        reverse: t.reverse,
    })
}
fn from_track(t: &shared::Track, builder: &mut crate::common::Builder) -> Result<film::Track, serde_json::Error> {
    let kind = from_track_kind(t.kind);
    let mut out = film::Track::new(film::TrackId(t.id.0), kind, t.name.clone());
    if let Some(meta) = legacy_or_ext(&t.ext) {
        out.sync_lock = meta.get("sync_lock").and_then(serde_json::Value::as_bool).unwrap_or(out.sync_lock);
        out.muted = meta.get("muted").and_then(serde_json::Value::as_bool).unwrap_or(out.muted);
        out.solo = meta.get("solo").and_then(serde_json::Value::as_bool).unwrap_or(out.solo);
        out.volume_db = meta.get("volume_db").and_then(serde_json::Value::as_f64).unwrap_or(out.volume_db);
        out.pan = meta.get("pan").and_then(serde_json::Value::as_f64).unwrap_or(out.pan);
        if let Some(effects) = meta.get("effects").and_then(|v| serde_json::from_value(v.clone()).ok()) {
            out.effects = effects;
        }
    }
    out.id = film::TrackId(t.id.0);
    out.kind = kind;
    out.name = t.name.clone();
    out.locked = t.locked;
    out.enabled = t.enabled;
    out.channels = from_channels(t.channels);
    out.items = t.items.iter().map(|item| from_track_item(item, kind, builder)).collect::<Result<_, _>>()?;
    out.transitions = t.transitions.iter().map(from_transition).collect::<Result<_, _>>()?;
    Ok(out)
}
fn from_sequence(seq: &shared::Sequence, ext: &shared::Ext, builder: &mut crate::common::Builder) -> Result<film::Sequence, serde_json::Error> {
    let mut out = crate::common::empty_sequence(from_settings(&seq.settings));
    if let Some(meta) = legacy_or_ext(ext) {
        if let Some(settings) = meta.get("filmcraft_settings").or_else(|| meta.get("settings")).and_then(|v| serde_json::from_value(v.clone()).ok()) {
            out.settings = settings;
        }
        out.master_volume_db = meta.get("master_volume_db").and_then(serde_json::Value::as_f64).unwrap_or(out.master_volume_db);
        if let Some(effects) = meta.get("master_effects").and_then(|v| serde_json::from_value(v.clone()).ok()) {
            out.master_effects = effects;
        }
    }
    out.settings.width = seq.settings.width;
    out.settings.height = seq.settings.height;
    out.settings.frame_rate = seq.settings.frame_rate;
    out.settings.par = seq.settings.par;
    out.settings.sample_rate = seq.settings.sample_rate;
    out.settings.drop_frame = seq.settings.drop_frame;
    out.video_tracks = seq.video_tracks.iter().map(|t| from_track(t, builder)).collect::<Result<_, _>>()?;
    out.audio_tracks = seq.audio_tracks.iter().map(|t| from_track(t, builder)).collect::<Result<_, _>>()?;
    out.markers = seq.markers.iter().map(from_marker).collect::<Result<_, _>>()?;
    out.start_timecode = seq.start_timecode;
    Ok(out)
}

fn to_generator(g: &filmcraft_media::Generator) -> Result<shared::Generator, serde_json::Error> {
    use filmcraft_media::Generator as F;
    Ok(match g {
        F::BarsAndTone => shared::Generator::BarsAndTone,
        F::BlackVideo => shared::Generator::BlackVideo,
        F::TransparentVideo => shared::Generator::TransparentVideo,
        F::CountingLeader => shared::Generator::CountingLeader,
        F::ColorMatte { color } => shared::Generator::ColorMatte { color: *color },
        _ => shared::Generator::Other { name: g.label(), data: serde_json::to_string(g)? },
    })
}
fn from_generator(g: &shared::Generator) -> filmcraft_media::Generator {
    use filmcraft_media::Generator as F;
    match g {
        shared::Generator::BarsAndTone => F::BarsAndTone,
        shared::Generator::BlackVideo => F::BlackVideo,
        shared::Generator::TransparentVideo => F::TransparentVideo,
        shared::Generator::CountingLeader => F::CountingLeader,
        shared::Generator::ColorMatte { color } => F::ColorMatte { color: *color },
        shared::Generator::Other { data, .. } => serde_json::from_str(data).unwrap_or(F::BlackVideo),
    }
}
fn to_media(m: &film::MediaClip) -> Result<shared::MediaClip, serde_json::Error> {
    use filmcraft_media::MediaKind as F;
    let info = &m.info;
    let kind = match info.kind {
        F::Movie => shared::MediaKind::Movie,
        F::AudioOnly => shared::MediaKind::AudioOnly,
        F::Still => shared::MediaKind::Still,
        F::ImageSequence => shared::MediaKind::ImageSequence,
        F::Synthetic => shared::MediaKind::Synthetic,
    };
    let media = match &m.media {
        film::MediaRef::File { path } => shared::MediaRef::File { path: path.clone() },
        film::MediaRef::Generator(g) => shared::MediaRef::Generator(to_generator(g)?),
    };
    Ok(shared::MediaClip {
        media,
        info: shared::MediaInfo {
            name: info.name.clone(),
            kind,
            duration: info.duration,
            video: info.video.as_ref().map(|v| shared::VideoStreamInfo { width: v.width, height: v.height, frame_rate: v.frame_rate, par: v.par }),
            audio_streams: info
                .audio_streams
                .iter()
                .map(|a| shared::AudioStreamInfo { sample_rate: a.sample_rate, channels: a.channels, bits_per_sample: a.bits_per_sample })
                .collect(),
            start_timecode: info.start_timecode,
        },
        interpret_frame_rate: m.interpret.frame_rate,
        markers: m.markers.iter().map(to_marker).collect::<Result<_, _>>()?,
        offline: m.offline,
    })
}
fn from_media(m: &shared::MediaClip, ext: &shared::Ext) -> Result<film::MediaClip, serde_json::Error> {
    let media = match &m.media {
        shared::MediaRef::File { path } => film::MediaRef::File { path: path.clone() },
        shared::MediaRef::Generator(g) => film::MediaRef::Generator(from_generator(g)),
    };
    let spec = crate::common::MediaSpec {
        duration: Some(m.info.duration),
        video: m.info.video.as_ref().map(|v| (v.width, v.height, v.frame_rate)),
        audio: m.info.audio().map(|a| (a.sample_rate, a.channels)),
        start_tc: m.info.start_timecode,
        kind: None,
    };
    let mut out = crate::common::media_clip(media.clone(), crate::common::media_info(&m.info.name, &spec));
    if let Some(info) =
        legacy_or_ext(ext).and_then(|meta| meta.get("filmcraft_info").or_else(|| meta.get("info")).and_then(|v| serde_json::from_value(v.clone()).ok()))
    {
        out.info = info;
    }
    out.media = media;
    out.info.name = m.info.name.clone();
    out.info.duration = m.info.duration;
    out.info.kind = match m.info.kind {
        shared::MediaKind::Movie => filmcraft_media::MediaKind::Movie,
        shared::MediaKind::AudioOnly => filmcraft_media::MediaKind::AudioOnly,
        shared::MediaKind::Still => filmcraft_media::MediaKind::Still,
        shared::MediaKind::ImageSequence => filmcraft_media::MediaKind::ImageSequence,
        shared::MediaKind::Synthetic => filmcraft_media::MediaKind::Synthetic,
    };
    if let Some(source) = &m.info.video {
        if out.info.video.is_none() {
            out.info.video = crate::common::media_info(&m.info.name, &spec).video;
        }
        if let Some(v) = &mut out.info.video {
            v.width = source.width;
            v.height = source.height;
            v.frame_rate = source.frame_rate;
            v.par = source.par;
        }
    } else {
        out.info.video = None;
    }
    out.info.audio_streams = m
        .info
        .audio_streams
        .iter()
        .enumerate()
        .map(|(index, a)| {
            let mut out = out.info.audio_streams.get(index).cloned().unwrap_or(filmcraft_media::AudioStreamInfo {
                sample_rate: a.sample_rate,
                channels: a.channels,
                codec: String::new(),
                bits_per_sample: a.bits_per_sample,
            });
            out.sample_rate = a.sample_rate;
            out.channels = a.channels;
            out.bits_per_sample = a.bits_per_sample;
            out
        })
        .collect();
    out.info.start_timecode = m.info.start_timecode;
    out.interpret.frame_rate = m.interpret_frame_rate;
    out.offline = m.offline;
    out.markers = m.markers.iter().map(from_marker).collect::<Result<_, _>>()?;
    Ok(out)
}

fn from_bin(bin: &shared::Bin) -> film::Bin {
    film::Bin {
        id: film::BinId(bin.id.0),
        name: bin.name.clone(),
        children: bin
            .children
            .iter()
            .map(|e| match e {
                shared::BinEntry::Item(id) => film::BinEntry::Item(film::ItemId(id.0)),
                shared::BinEntry::Bin(b) => film::BinEntry::Bin(from_bin(b)),
            })
            .collect(),
    }
}
fn to_project(project: &film::Project, root: film::ItemId) -> Result<shared::Project, serde_json::Error> {
    let mut out = shared::Project::new(&project.name);
    out.next_id = project.next_id;
    let mut pending = vec![root];
    let mut seen = std::collections::BTreeSet::new();
    while let Some(id) = pending.pop() {
        if !seen.insert(id) {
            continue;
        }
        let Some(item) = project.items.get(&id) else {
            continue;
        };
        match &item.kind {
            film::ItemKind::Sequence(seq) => pending.extend(seq.all_tracks().flat_map(|track| track.items.iter().map(|clip| clip.item))),
            film::ItemKind::Subclip { parent, .. } => pending.push(*parent),
            _ => {}
        }
        let (kind, ext) = match &item.kind {
            film::ItemKind::Media(m) => {
                (shared::ItemKind::Media(Box::new(to_media(m)?)), serde_json::json!({"filmcraft_info":m.info,"custom_label_color":item.custom_label_color}))
            }
            film::ItemKind::Sequence(seq) => (
                shared::ItemKind::Sequence(Box::new(to_sequence(seq)?)),
                serde_json::json!({"filmcraft_settings":seq.settings,"custom_label_color":item.custom_label_color,"master_volume_db":seq.master_volume_db,"master_effects":seq.master_effects,"custom_colors":project.custom_colors,"custom_color_names":project.custom_color_names}),
            ),
            film::ItemKind::Subclip { parent, range, .. } => {
                (shared::ItemKind::Subclip { parent: shared::ItemId(parent.0), range: *range }, serde_json::json!({}))
            }
            film::ItemKind::AdjustmentLayer { width, height, rate, duration } => (
                shared::ItemKind::Uncarried { what: "adjustment layer".into(), width: *width, height: *height, rate: *rate, duration: *duration },
                serde_json::json!({}),
            ),
            film::ItemKind::Graphic { width, height, rate } => (
                shared::ItemKind::Uncarried { what: "graphic clip".into(), width: *width, height: *height, rate: *rate, duration: Tick::ZERO },
                serde_json::json!({}),
            ),
            // Scripts are project documents and cannot appear as timeline media.
            film::ItemKind::Script(_) => continue,
        };
        out.items.insert(
            shared::ItemId(id.0),
            shared::ProjectItem {
                id: shared::ItemId(id.0),
                name: item.name.clone(),
                label: shared::Label::from_name(item.label.name()).unwrap_or(shared::Label::Iris),
                kind,
                metadata: item.metadata.clone(),
                ext: Some(ext.to_string()),
            },
        );
    }
    Ok(out)
}
/// Warns about the 7.1 audio tracks of `project`: FilmCraft has no 7.1 track, so each becomes a stereo track, the
/// layout an unknown one got before.
fn report_surround71(project: &shared::Project, report: &mut crate::Report) {
    let tracks = project
        .items
        .values()
        .filter_map(|item| match &item.kind {
            shared::ItemKind::Sequence(seq) => Some(seq.audio_tracks.iter().filter(|t| t.channels == shared::AudioChannels::Surround71).count()),
            _ => None,
        })
        .fold(0usize, usize::saturating_add);
    if tracks > 0 {
        report.push_n(
            crate::Level::Warning,
            "FilmCraft has no 7.1 audio track: a 7.1 track was imported as a stereo track.",
            u32::try_from(tracks).unwrap_or(u32::MAX),
        );
    }
}

fn from_project(project: &shared::Project) -> Result<film::Project, serde_json::Error> {
    let mut builder = crate::common::Builder::new(&project.name);
    let mut out = film::Project::new(&project.name);
    out.root = from_bin(&project.root);
    out.next_id = project.next_id;
    for (id, item) in &project.items {
        let kind = match &item.kind {
            shared::ItemKind::Media(m) => film::ItemKind::Media(Box::new(from_media(m, &item.ext)?)),
            shared::ItemKind::Sequence(seq) => film::ItemKind::Sequence(std::sync::Arc::new(from_sequence(seq, &item.ext, &mut builder)?)),
            shared::ItemKind::Subclip { parent, range } => film::ItemKind::Subclip { parent: film::ItemId(parent.0), range: *range, restrict_trims: false },
            shared::ItemKind::Uncarried { width, height, rate, duration, .. } => {
                film::ItemKind::AdjustmentLayer { width: *width, height: *height, rate: *rate, duration: *duration }
            }
        };
        let mut out_item = film::ProjectItem {
            id: film::ItemId(id.0),
            name: item.name.clone(),
            label: film::Label::from_name(item.label.name()).unwrap_or(film::Label::Iris),
            custom_label_color: None,
            kind,
            metadata: item.metadata.clone(),
            created: 0,
            split: Default::default(),
        };
        if let Some(meta) = legacy_or_ext(&item.ext) {
            out_item.custom_label_color = meta.get("custom_label_color").and_then(|v| serde_json::from_value(v.clone()).ok());
        }
        out.items.insert(out_item.id, out_item);
    }
    out.next_id = out.next_id.max(builder.p.next_id);
    Ok(out)
}

struct FilmCatalog;
impl FilmCatalog {
    fn convert(def: &film::effect::EffectDef) -> Option<shared::EffectDef> {
        use film::effect::EffectKind as F;
        let kind = match def.kind {
            F::Video => shared::EffectKind::Video,
            F::Audio => shared::EffectKind::Audio,
            F::VideoTransition => shared::EffectKind::VideoTransition,
            F::AudioTransition => shared::EffectKind::AudioTransition,
        };
        let params = def
            .params
            .iter()
            .map(|p| Some(shared::ParamDef { id: p.id.into(), label: p.label.into(), default: to_value(&p.default).ok()? }))
            .collect::<Option<Vec<_>>>()?;
        Some(shared::EffectDef {
            id: def.id.into(),
            name: film::effect::interchange_name(def).into(),
            kind,
            category: def.category.last().copied().unwrap_or("").into(),
            intrinsic: def.intrinsic,
            params,
        })
    }
}
impl shared::Catalog for FilmCatalog {
    fn effect(&self, id: &str) -> Option<shared::EffectDef> {
        film::find_effect(id).and_then(Self::convert)
    }
    fn effect_by_name(&self, name: &str) -> Option<shared::EffectDef> {
        film::effect::find_effect_by_name(name).and_then(Self::convert)
    }
    fn generator_by_name(&self, name: &str) -> Option<shared::Generator> {
        let scene = filmcraft_media::DemoScene::ALL.iter().find(|scene| scene.file_name().eq_ignore_ascii_case(name))?;
        to_generator(&filmcraft_media::Generator::Demo(*scene)).ok()
    }
    fn intrinsic(&self, kind: shared::TrackKind) -> Vec<shared::EffectInstance> {
        let values = match kind {
            shared::TrackKind::Video => film::effect::intrinsic_video(),
            shared::TrackKind::Audio => film::effect::intrinsic_audio(),
        };
        values.iter().filter_map(|v| to_effect(v).ok()).collect()
    }
}

fn preserve_legacy_metadata(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            if let Some(meta) = map.get_mut("metadata").and_then(|v| v.get_mut("filmcraft")).and_then(serde_json::Value::as_object_mut) {
                // Keep the old application's object before the shared reader consumes known keys.
                let mut original = meta.clone();
                original.remove("filmcraft_legacy_metadata");
                meta.insert("filmcraft_legacy_metadata".into(), serde_json::Value::Object(original));
            }
            for (key, child) in map.iter_mut() {
                if key != "metadata" {
                    preserve_legacy_metadata(child);
                }
            }
        }
        serde_json::Value::Array(values) => {
            for child in values {
                preserve_legacy_metadata(child);
            }
        }
        _ => {}
    }
}
fn restore_legacy_output(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            if let Some(meta) = map.get_mut("metadata").and_then(|v| v.get_mut("filmcraft")).and_then(serde_json::Value::as_object_mut) {
                if let Some(settings) = meta.remove("filmcraft_settings") {
                    meta.insert("settings".into(), settings);
                }
                if let Some(info) = meta.remove("filmcraft_info") {
                    meta.insert("info".into(), info);
                }
            }
            for (key, child) in map.iter_mut() {
                if key != "metadata" {
                    restore_legacy_output(child);
                }
            }
        }
        serde_json::Value::Array(values) => {
            for child in values {
                restore_legacy_output(child);
            }
        }
        _ => {}
    }
}
fn legacy_or_ext(ext: &shared::Ext) -> Option<serde_json::Value> {
    let outer: serde_json::Value = serde_json::from_str(ext.as_deref()?).ok()?;
    Some(outer.get("filmcraft_legacy_metadata").cloned().unwrap_or(outer))
}
fn merge_report(dst: &mut crate::Report, src: craft_timeline::Report) {
    for entry in src.entries {
        let level = match entry.level {
            craft_timeline::Level::Info => crate::Level::Info,
            craft_timeline::Level::Warning => crate::Level::Warning,
        };
        dst.push_n(level, entry.message, entry.count);
    }
}
fn convert_error(e: craft_timeline::Error) -> crate::Error {
    match e {
        craft_timeline::Error::Parse { format, message } => crate::Error::Parse { format, message },
        craft_timeline::Error::Empty => crate::Error::Empty,
        craft_timeline::Error::NoSequence(id) => crate::Error::NoSequence(film::ItemId(id.0)),
        craft_timeline::Error::Other(message) => crate::Error::Other(message),
    }
}
fn merge_otio_palette(project: &mut film::Project, meta: Option<&serde_json::Value>, report: &mut crate::Report) {
    use serde_json::Value;
    if let Some(colors) = meta.and_then(|m| m.get("custom_colors")).and_then(Value::as_array) {
        let mut overflow = false;
        for color in colors.iter().filter_map(Value::as_str).filter_map(filmcraft_project::HexColor::parse) {
            if project.custom_colors.contains(&color) {
                continue;
            }
            if project.custom_colors.len() >= 64 {
                overflow = true;
                break;
            }
            project.custom_colors.push(color);
        }
        if overflow {
            report.warn("OTIO saved palettes exceed the 64-color project limit; additional colors were not imported.");
        }
    }
    if let Some(names) = meta.and_then(|m| m.get("custom_color_names")).and_then(Value::as_object) {
        for (key, value) in names {
            if let (Some(color), Some(name)) = (filmcraft_project::HexColor::parse(key), value.as_str())
                && project.custom_colors.contains(&color)
                && name.len() <= 128
                && !name.chars().any(char::is_control)
            {
                project.custom_color_names.entry(color).or_insert_with(|| name.to_owned());
            }
        }
    }
}
/// Convert third-party clip controls to the same metadata the shared reader uses for FilmCraft
/// clips. Keep its time-warp handling and leave richer FilmCraft effects intact.
fn normalize_otio_clips(value: &mut serde_json::Value, kind: film::TrackKind, bananav_v1: bool, report: &mut crate::Report) {
    use serde_json::Value;

    let schema = value.get("OTIO_SCHEMA").and_then(Value::as_str).and_then(|s| s.split('.').next()).unwrap_or("");
    let mut kind = kind;
    let mut bananav_v1 = bananav_v1;
    match schema {
        "Timeline" => {
            bananav_v1 = value.pointer("/metadata/bananav/version").and_then(Value::as_u64) == Some(1);
            if let Some(tracks) = value.get_mut("tracks") {
                normalize_otio_clips(tracks, kind, bananav_v1, report);
            }
        }
        "Track" => {
            kind = if value.get("kind").and_then(Value::as_str) == Some("Audio") { film::TrackKind::Audio } else { film::TrackKind::Video };
        }
        "Clip" => {
            normalize_otio_clip(value, kind, bananav_v1, report);
        }
        _ => {}
    }
    for child in value.get_mut("children").and_then(Value::as_array_mut).into_iter().flatten() {
        normalize_otio_clips(child, kind, bananav_v1, report);
    }
}

fn normalize_otio_clip(clip: &mut serde_json::Value, kind: film::TrackKind, bananav_v1: bool, report: &mut crate::Report) {
    use film::effect::EffectKind;
    use serde_json::{Value, json};

    let audio = kind == film::TrackKind::Audio;
    let level = if bananav_v1 {
        clip.pointer("/metadata/bananav/event/level").and_then(|v| {
            let max = if audio { 10_f64.powf(12.0 / 20.0) } else { 1.0 };
            let level = v.as_f64().filter(|v| (0.0..=max).contains(v));
            if level.is_none() {
                report.warn("Invalid BananaV clip level; the imported level was left unchanged");
            }
            level
        })
    } else {
        None
    };

    // The shared importer uses the presence of this key to suppress its OTIO effect warnings.
    // An explicit null carries no native effects, so let its ordinary warning path run.
    if let Some(metadata) = clip.pointer_mut("/metadata/filmcraft").and_then(Value::as_object_mut)
        && metadata.get("effects").is_some_and(Value::is_null)
    {
        metadata.remove("effects");
    }

    let filmcraft = clip.pointer("/metadata/filmcraft");
    let own_effects = filmcraft.is_some_and(|m| m.get("effects").is_some());
    let mut effects = None;
    let mut unmatched = Vec::new();
    if !own_effects {
        let eligible_kind = if audio { EffectKind::Audio } else { EffectKind::Video };
        let mut named = Vec::new();
        for effect in clip.get("effects").and_then(Value::as_array).into_iter().flatten() {
            let schema = effect.get("OTIO_SCHEMA").and_then(Value::as_str).unwrap_or("");
            // The shared reader matches the schema name without its version suffix.
            if matches!(schema.split('.').next(), Some("LinearTimeWarp" | "FreezeFrame")) {
                continue;
            }
            let name = effect.get("effect_name").and_then(Value::as_str).unwrap_or("effect");
            if schema == "Effect.1"
                && let Some(def) = find_effect_of_kind(name, eligible_kind)
            {
                named.push((def, effect.get("enabled").and_then(Value::as_bool).unwrap_or(true)));
            } else {
                unmatched.push(name.to_owned());
            }
        }

        if !named.is_empty() || (!audio && level.is_some()) {
            let mut list = if audio { film::effect::intrinsic_audio() } else { film::effect::intrinsic_video() };
            if !audio
                && let Some(level) = level
                && let Some(opacity) = list.iter_mut().find(|e| e.effect == "opacity").and_then(|e| e.param_mut("opacity"))
            {
                opacity.value = film::ParamValue::Float(level * 100.0);
            }
            for (def, enabled) in named {
                if def.intrinsic
                    && let Some(intrinsic) = list.iter_mut().find(|e| e.effect == def.id)
                {
                    intrinsic.enabled = enabled;
                } else {
                    let mut instance = def.instance();
                    instance.enabled = enabled;
                    list.push(instance);
                }
            }
            effects = serde_json::to_value(list).ok();
        }
    }

    let gain = level.filter(|_| audio && filmcraft.and_then(|m| m.get("gain_db")).and_then(Value::as_f64).is_none());
    if effects.is_none() && gain.is_none() {
        return;
    }
    let Some(filmcraft) = otio_filmcraft_metadata(clip) else {
        // The shared reader reports every unsupported effect itself when nothing is written here.
        report.warn("OTIO clip metadata is not an object; the imported effects and level could not be kept");
        return;
    };
    if let Some(effects) = effects {
        // This step writes the effect list, so the shared reader stays quiet about unsupported effects.
        for name in unmatched {
            report.warn(format!("OTIO effect \"{name}\" is not supported"));
        }
        filmcraft.insert("effects".into(), effects);
    }
    if let Some(level) = gain {
        let db = (20.0 * level.log10()).max(film::mixer::FADER_MIN_DB);
        filmcraft.insert("gain_db".into(), json!(db));
    }
}

/// The named effect of one track kind. "Invert" and "Volume" exist for both video and audio, so
/// the first global match may belong to the other kind.
fn find_effect_of_kind(name: &str, kind: film::effect::EffectKind) -> Option<&'static film::effect::EffectDef> {
    film::effect::effect_defs()
        .iter()
        .find(|def| def.kind == kind && (def.id.eq_ignore_ascii_case(name) || def.name.eq_ignore_ascii_case(name)))
        .or_else(|| film::effect::find_effect_by_name(name).filter(|def| def.kind == kind))
}

/// The clip's `metadata.filmcraft` object. A `null` map or namespace becomes an empty object, as some
/// exporters write an empty metadata map as null. `None` when either holds another kind of value.
fn otio_filmcraft_metadata(clip: &mut serde_json::Value) -> Option<&mut serde_json::Map<String, serde_json::Value>> {
    use serde_json::{Value, json};

    let metadata = clip.as_object_mut()?.entry("metadata").or_insert(Value::Null);
    if metadata.is_null() {
        *metadata = json!({});
    }
    let filmcraft = metadata.as_object_mut()?.entry("filmcraft").or_insert(Value::Null);
    if filmcraft.is_null() {
        *filmcraft = json!({});
    }
    filmcraft.as_object_mut()
}

pub(crate) fn import_otio(text: &str, opts: &crate::ImportOptions, report: &mut crate::Report) -> crate::Result<crate::Imported> {
    let mut value: serde_json::Value = serde_json::from_str(text).map_err(|e| crate::Error::parse(crate::Format::Otio, e.to_string()))?;
    preserve_legacy_metadata(&mut value);
    normalize_otio_clips(&mut value, film::TrackKind::Video, false, report);
    let normalized = serde_json::to_string(&value).map_err(|e| crate::Error::Other(e.to_string()))?;
    drop(value);
    let catalog = FilmCatalog;
    let shared_opts =
        craft_timeline::ImportOptions { base_dir: opts.base_dir.as_deref(), name: opts.name.as_deref(), catalog: &catalog, namespace: "filmcraft" };
    let mut shared_report = craft_timeline::Report::default();
    let result = craft_timeline::otio::import_with_report_limit(&normalized, &shared_opts, &mut shared_report, Some(crate::MAX_REPORT_ENTRIES));
    merge_report(report, shared_report);
    let imported = result.map_err(convert_error)?;
    let mut project = from_project(&imported.project).map_err(|e| crate::Error::Other(e.to_string()))?;
    report_surround71(&imported.project, report);
    for id in &imported.sequences {
        merge_otio_palette(&mut project, imported.project.items.get(id).and_then(|item| legacy_or_ext(&item.ext)).as_ref(), report);
    }
    Ok(crate::Imported { project, sequences: imported.sequences.into_iter().map(|id| film::ItemId(id.0)).collect() })
}
pub(crate) fn export_otio(project: &film::Project, seq: film::ItemId, opts: &crate::ExportOptions, report: &mut crate::Report) -> crate::Result<String> {
    let project = to_project(project, seq).map_err(|e| crate::Error::Other(e.to_string()))?;
    let catalog = FilmCatalog;
    let shared_opts = craft_timeline::ExportOptions {
        relative_to: opts.relative_to.as_deref(),
        name: opts.name.as_deref(),
        catalog: &catalog,
        namespace: "filmcraft",
        xmeml_version: opts.xmeml_version,
        fcpxml_version: Default::default(),
    };
    let mut shared_report = craft_timeline::Report::default();
    let result =
        craft_timeline::otio::export_with_report_limit(&project, shared::ItemId(seq.0), &shared_opts, &mut shared_report, Some(crate::MAX_REPORT_ENTRIES));
    merge_report(report, shared_report);
    let text = result.map_err(convert_error)?;
    let mut value: serde_json::Value = serde_json::from_str(&text).map_err(|e| crate::Error::Other(e.to_string()))?;
    restore_legacy_output(&mut value);
    serde_json::to_string_pretty(&value).map_err(|e| crate::Error::Other(e.to_string()))
}

/// A shared timeline reader's signature (FCPXML, FCP7 XML).
type SharedImport = fn(&str, &craft_timeline::ImportOptions, &mut craft_timeline::Report, Option<usize>) -> craft_timeline::Result<craft_timeline::Imported>;
/// A shared timeline writer's signature (FCPXML, FCP7 XML).
type SharedExport =
    fn(&shared::Project, shared::ItemId, &craft_timeline::ExportOptions, &mut craft_timeline::Report, Option<usize>) -> craft_timeline::Result<String>;

/// Read `text` with a shared timeline reader, keeping its report notes, into FilmCraft's model.
fn import_shared(text: &str, opts: &crate::ImportOptions, report: &mut crate::Report, import: SharedImport) -> crate::Result<crate::Imported> {
    let catalog = FilmCatalog;
    let shared_opts =
        craft_timeline::ImportOptions { base_dir: opts.base_dir.as_deref(), name: opts.name.as_deref(), catalog: &catalog, namespace: "filmcraft" };
    let mut shared_report = craft_timeline::Report::default();
    let result = import(text, &shared_opts, &mut shared_report, Some(crate::MAX_REPORT_ENTRIES));
    merge_report(report, shared_report);
    into_film(result.map_err(convert_error)?, report)
}

/// Convert a shared reader's result into FilmCraft's model, reporting what it has no place for.
fn into_film(imported: craft_timeline::Imported, report: &mut crate::Report) -> crate::Result<crate::Imported> {
    let project = from_project(&imported.project).map_err(|e| crate::Error::Other(e.to_string()))?;
    report_surround71(&imported.project, report);
    Ok(crate::Imported { project, sequences: imported.sequences.into_iter().map(|id| film::ItemId(id.0)).collect() })
}

/// Read a Premiere Pro project (gzip or plain XML bytes) with `craft-prproj` into FilmCraft's model.
pub(crate) fn import_prproj(bytes: &[u8], opts: &crate::ImportOptions, report: &mut crate::Report) -> crate::Result<crate::Imported> {
    let catalog = FilmCatalog;
    let shared_opts =
        craft_timeline::ImportOptions { base_dir: opts.base_dir.as_deref(), name: opts.name.as_deref(), catalog: &catalog, namespace: "filmcraft" };
    let mut shared_report = craft_timeline::Report::default();
    let result = craft_prproj::import_with_report_limit(bytes, &shared_opts, &mut shared_report, Some(crate::MAX_REPORT_ENTRIES));
    merge_report(report, shared_report);
    let imported = result.map_err(|e| match e {
        craft_prproj::Error::Parse { format, message } => crate::Error::Parse { format, message },
        craft_prproj::Error::Empty => crate::Error::Empty,
    })?;
    into_film(imported, report)
}

/// Write `seq` with a shared timeline writer, after noting the marker details it cannot keep.
fn export_shared(
    project: &film::Project,
    seq: film::ItemId,
    opts: &crate::ExportOptions,
    fcpxml_version: craft_timeline::FcpxmlVersion,
    report: &mut crate::Report,
    export: SharedExport,
) -> crate::Result<String> {
    crate::warn_marker_metadata_loss(project, seq, report);
    let project = to_project(project, seq).map_err(|e| crate::Error::Other(e.to_string()))?;
    let catalog = FilmCatalog;
    let shared_opts = craft_timeline::ExportOptions {
        relative_to: opts.relative_to.as_deref(),
        name: opts.name.as_deref(),
        catalog: &catalog,
        namespace: "filmcraft",
        xmeml_version: opts.xmeml_version,
        fcpxml_version,
    };
    let mut shared_report = craft_timeline::Report::default();
    let result = export(&project, shared::ItemId(seq.0), &shared_opts, &mut shared_report, Some(crate::MAX_REPORT_ENTRIES));
    merge_report(report, shared_report);
    result.map_err(convert_error)
}

/// Warn when a connected clip's `lane` is not an `i32`.
///
/// `craft-timeline` still does `attribute("lane").and_then(|l| l.parse::<i32>().ok())` and
/// `continue`, so those clips vanish with a clean report. #2255 added the warning to FilmCraft's
/// legacy parser, but `import()` goes through this wrapper, and the pin cannot pick up a
/// craft-libs fix without jumping hundreds of commits. Scan the document here so the
/// already-landed interchange test, and a lossy import, see the warning.
fn report_unusable_fcpxml_lanes(text: &str, report: &mut crate::Report) {
    let Ok(document) = crate::xml::parse(text) else {
        return;
    };
    for node in document.descendants().filter(|node| node.is_element()) {
        let Some(lane) = node.attribute("lane") else {
            continue;
        };
        if lane.parse::<i32>().is_err() {
            let tag = node.tag_name().name();
            report.warn(format!("<{tag}> has lane \"{lane}\", which is not a lane a sequence can have; skipped"));
        }
    }
}

/// Warning #2300 / #2218 uses when FCPXML `adjust-conform type="fill"` is imported as fit.
const FCPXML_FILL_CONFORM_WARN: &str = "adjust-conform \"fill\" is not supported; the clip was fitted to the frame instead";

fn parse_fcpxml_doc(text: &str) -> Option<roxmltree::Document<'_>> {
    let opts = roxmltree::ParsingOptions { allow_dtd: true, ..roxmltree::ParsingOptions::default() };
    roxmltree::Document::parse_with_options(text, opts).ok()
}

fn xml_elements<'a, 'input>(n: roxmltree::Node<'a, 'input>) -> impl Iterator<Item = roxmltree::Node<'a, 'input>> {
    n.children().filter(|c| c.is_element())
}

/// Whether this element is a video clip on the timeline (`srcEnable="audio"` is not).
fn is_fcpxml_video_clip(n: roxmltree::Node<'_, '_>) -> bool {
    matches!(n.tag_name().name(), "asset-clip" | "clip" | "ref-clip") && n.attribute("srcEnable") != Some("audio")
}

/// `(scale_to_frame, warn_about_fill)` for one clip, including a `<clip>` that wraps an inner video.
///
/// Same rules as the legacy `#[cfg(test)]` parser: no `adjust-conform` means fit; `none` keeps
/// native pixels; `fill` is fitted and reported; a `<clip>`'s own element overrides its inner
/// `<video>` / `<asset-clip>`.
fn fcpxml_clip_conform(el: roxmltree::Node<'_, '_>) -> (bool, bool) {
    let mut fit = true;
    let mut warn_fill = false;
    if el.has_tag_name("clip")
        && let Some(inner) = xml_elements(el).find(|c| matches!(c.tag_name().name(), "video" | "asset-clip") && c.attribute("ref").is_some())
        && let Some(a) = xml_elements(inner).find(|a| a.has_tag_name("adjust-conform"))
    {
        let ty = a.attribute("type").unwrap_or("fit");
        fit = ty != "none";
        if ty == "fill" && !xml_elements(el).any(|c| c.has_tag_name("adjust-conform")) {
            warn_fill = true;
        }
    }
    if let Some(a) = xml_elements(el).find(|c| c.has_tag_name("adjust-conform")) {
        match a.attribute("type").unwrap_or("fit") {
            "none" => {
                fit = false;
                warn_fill = false;
            }
            "fill" => {
                fit = true;
                warn_fill = true;
            }
            _ => fit = true,
        }
    }
    (fit, warn_fill)
}

/// Video clips in the same order craft-timeline places them: primary spine first (lane 0), then
/// connected clips by their `lane` (V2 → 1). Unusable lanes are skipped, as the pin still drops them.
fn collect_fcpxml_video_conforms(spine: roxmltree::Node<'_, '_>, lane: i32, out: &mut Vec<(i32, bool, bool, std::ops::Range<usize>)>) {
    for child in xml_elements(spine) {
        let name = child.tag_name().name();
        if name == "transition" {
            continue;
        }
        if is_fcpxml_video_clip(child) {
            let (fit, warn_fill) = fcpxml_clip_conform(child);
            out.push((lane, fit, warn_fill, child.range()));
        }
        for c in xml_elements(child) {
            let Some(l) = c.attribute("lane").and_then(|l| l.parse::<i32>().ok()) else {
                continue;
            };
            let clane = if lane > 0 && l > 0 { lane.saturating_add(l) } else { l };
            if c.has_tag_name("spine") {
                collect_fcpxml_video_conforms(c, clane, out);
            } else if is_fcpxml_video_clip(c) {
                let (fit, warn_fill) = fcpxml_clip_conform(c);
                out.push((clane, fit, warn_fill, c.range()));
                collect_fcpxml_video_conforms(c, clane, out);
            }
        }
    }
}

/// After the live `craft-timeline` import, apply `adjust-conform` to the clips it built.
///
/// The pin still ignores the element, so `scale_to_frame` stays false and fill is not reported.
/// #2300 landed the behaviour and tests on the legacy parser, but `import()` uses this wrapper.
fn apply_fcpxml_adjust_conform(text: &str, imported: &mut crate::Imported, report: &mut crate::Report) {
    let Ok(doc) = crate::xml::parse(text) else {
        return;
    };
    let sequences: Vec<_> =
        doc.descendants().filter(|n| n.has_tag_name("sequence") && n.parent().is_some_and(|parent| parent.has_tag_name("project"))).collect();
    for (seq_id, seq_node) in imported.sequences.iter().copied().zip(sequences) {
        let Some(spine) = xml_elements(seq_node).find(|c| c.has_tag_name("spine")) else {
            continue;
        };
        let mut conforms = Vec::new();
        collect_fcpxml_video_conforms(spine, 0, &mut conforms);
        let Some(seq) = imported.project.sequence_mut(seq_id) else {
            continue;
        };
        let mut at_on_lane: std::collections::HashMap<i32, usize> = std::collections::HashMap::new();
        for (lane, fit, warn_fill, _) in conforms {
            if lane < 0 {
                continue;
            }
            let at = at_on_lane.entry(lane).or_insert(0);
            let Some(item) = seq.tracks_mut(film::TrackKind::Video).get_mut(lane as usize).and_then(|tr| tr.items.get_mut(*at)) else {
                continue;
            };
            item.scale_to_frame = fit;
            *at += 1;
            if warn_fill {
                report.warn(FCPXML_FILL_CONFORM_WARN);
            }
        }
    }
}

/// Insert `<adjust-conform type="none"/>` after the opening tag of the element at `range`.
fn insert_adjust_conform_none(text: &mut String, range: std::ops::Range<usize>) -> bool {
    let Some(open_end) = text.get(range.start..range.end).and_then(|el| {
        let mut in_quote: Option<u8> = None;
        for (i, b) in el.bytes().enumerate() {
            match (in_quote, b) {
                (None, b'"' | b'\'') => in_quote = Some(b),
                (Some(q), b) if b == q => in_quote = None,
                (None, b'>') => return Some(range.start + i),
                _ => {}
            }
        }
        None
    }) else {
        return false;
    };
    if open_end > range.start && text.as_bytes().get(open_end - 1) == Some(&b'/') {
        // `<asset-clip .../>` → `<asset-clip ...><adjust-conform type="none"/></asset-clip>`
        let Some(tag) = text[range.start + 1..open_end - 1].split(|c: char| c.is_whitespace() || c == '/' || c == '>').next() else {
            return false;
        };
        if tag.is_empty() {
            return false;
        }
        let close = format!("><adjust-conform type=\"none\"/></{tag}>");
        text.replace_range(open_end - 1..=open_end, &close);
        return true;
    }
    text.insert_str(open_end + 1, "<adjust-conform type=\"none\"/>");
    true
}

/// After the live exporter, write `adjust-conform type="none"` for clips that are not fitted.
///
/// An absent element means fit, so a FilmCraft clip that keeps its native pixels must say `none`
/// or a later import would scale it into the frame. The pin does not write the element.
fn write_fcpxml_adjust_conform(project: &film::Project, seq: film::ItemId, text: &mut String) {
    let Some(doc) = parse_fcpxml_doc(text) else {
        return;
    };
    let Some(seq_node) = doc.descendants().find(|n| n.has_tag_name("sequence")) else {
        return;
    };
    let Some(spine) = xml_elements(seq_node).find(|c| c.has_tag_name("spine")) else {
        return;
    };
    let Some(sequence) = project.sequence(seq) else {
        return;
    };
    let mut clips = Vec::new();
    collect_fcpxml_video_conforms(spine, 0, &mut clips);
    let mut at_on_lane: std::collections::HashMap<i32, usize> = std::collections::HashMap::new();
    let mut inserts: Vec<std::ops::Range<usize>> = Vec::new();
    for (lane, _, _, range) in clips {
        if lane < 0 {
            continue;
        }
        let at = at_on_lane.entry(lane).or_insert(0);
        let Some(item) = sequence.tracks(film::TrackKind::Video).get(lane as usize).and_then(|tr| tr.items.get(*at)) else {
            continue;
        };
        *at += 1;
        // Fitted clips stay absent (that means fit). Do not write a second `none`.
        if item.scale_to_frame || text[range.clone()].contains(r#"adjust-conform type="none""#) {
            continue;
        }
        inserts.push(range);
    }
    // Apply from the end so earlier ranges stay valid.
    inserts.sort_by_key(|r| r.start);
    inserts.dedup_by_key(|r| r.start);
    for range in inserts.into_iter().rev() {
        insert_adjust_conform_none(text, range);
    }
}

fn fcpxml_has_nested_media_refs(text: &str) -> crate::Result<bool> {
    let document = crate::xml::parse(text).map_err(|e| crate::Error::parse(crate::Format::Fcpxml, e))?;
    let nested_ids: std::collections::HashSet<_> = document
        .descendants()
        .filter(|node| node.has_tag_name("media") && node.children().any(|child| child.has_tag_name("sequence")))
        .filter_map(|node| node.attribute("id"))
        .collect();
    Ok(document.descendants().any(|node| node.has_tag_name("ref-clip") && node.attribute("ref").is_some_and(|id| nested_ids.contains(id))))
}

pub(crate) fn import_fcpxml(text: &str, opts: &crate::ImportOptions, report: &mut crate::Report) -> crate::Result<crate::Imported> {
    // The shared reader currently loses deferred audio when a nested media sequence is cut off
    // and then repaired later in the same import. Use FilmCraft's importer for nested media so
    // its retry pass can restore parent chains and audio-only references.
    // Use the shared bounded XML parser here. Besides enforcing the node ceiling during parsing,
    // it accepts the plain FCPXML DOCTYPE declaration used by normal exports.
    let nested_media_refs = fcpxml_has_nested_media_refs(text)?;
    let mut imported = if nested_media_refs {
        crate::fcpxml::import(text, opts, report)?
    } else {
        import_shared(text, opts, report, craft_timeline::fcpxml::import_with_report_limit)?
    };
    report_unusable_fcpxml_lanes(text, report);
    apply_fcpxml_adjust_conform(text, &mut imported, report);
    Ok(imported)
}
pub(crate) fn export_fcpxml(project: &film::Project, seq: film::ItemId, opts: &crate::ExportOptions, report: &mut crate::Report) -> crate::Result<String> {
    let version = match opts.fcpxml_version {
        crate::FcpxmlVersion::V1_9 => craft_timeline::FcpxmlVersion::V1_9,
        crate::FcpxmlVersion::V1_10 => craft_timeline::FcpxmlVersion::V1_10,
        crate::FcpxmlVersion::V1_11 => craft_timeline::FcpxmlVersion::V1_11,
    };
    let mut text = export_shared(project, seq, opts, version, report, craft_timeline::fcpxml::export_with_report_limit)?;
    write_fcpxml_adjust_conform(project, seq, &mut text);
    Ok(text)
}

pub(crate) fn import_fcp7(text: &str, opts: &crate::ImportOptions, report: &mut crate::Report) -> crate::Result<crate::Imported> {
    import_shared(text, opts, report, craft_timeline::fcp7::import_with_report_limit)
}
pub(crate) fn export_fcp7(project: &film::Project, seq: film::ItemId, opts: &crate::ExportOptions, report: &mut crate::Report) -> crate::Result<String> {
    export_shared(project, seq, opts, Default::default(), report, craft_timeline::fcp7::export_with_report_limit)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 7.1 track becomes a stereo one: the import warns once per track,
    /// and says nothing about the other layouts.
    #[test]
    fn surround71_tracks_are_reported() {
        let mut project = shared::Project::new("p");
        let mut seq = shared::Sequence::new(shared::SequenceSettings::default());
        for (n, channels) in [shared::AudioChannels::Surround71, shared::AudioChannels::Surround51, shared::AudioChannels::Surround71].into_iter().enumerate() {
            let mut track = shared::Track::new(shared::TrackId(n as u64 + 1), shared::TrackKind::Audio, format!("A{}", n + 1));
            track.channels = channels;
            seq.audio_tracks.push(track);
        }
        project.add_item("s", shared::Label::Iris, shared::ItemKind::Sequence(Box::new(seq)), None);
        let mut report = crate::Report::default();
        report_surround71(&project, &mut report);
        let warnings: Vec<_> = report.warnings().map(|w| (w.message.contains("7.1"), w.count)).collect();
        assert_eq!(warnings, [(true, 2)], "{report}");
        let converted = from_project(&project).unwrap();
        let tracks: Vec<_> = converted.items.values().filter_map(|i| i.as_sequence()).flat_map(|q| q.audio_tracks.iter().map(|t| t.channels)).collect();
        assert_eq!(tracks, [film::AudioChannels::Stereo, film::AudioChannels::Surround51, film::AudioChannels::Stereo]);

        let mut stereo = shared::Project::new("p");
        let mut seq = shared::Sequence::new(shared::SequenceSettings::default());
        seq.audio_tracks.push(shared::Track::new(shared::TrackId(1), shared::TrackKind::Audio, "A1".into()));
        stereo.add_item("s", shared::Label::Iris, shared::ItemKind::Sequence(Box::new(seq)), None);
        let mut quiet = crate::Report::default();
        report_surround71(&stereo, &mut quiet);
        assert!(quiet.is_empty(), "{quiet}");
    }

    #[test]
    fn unusable_fcpxml_lanes_are_reported() {
        let mut report = crate::Report::default();
        report_unusable_fcpxml_lanes(
            r#"<fcpxml><asset-clip lane="1.5"/><ref-clip lane='99999999999'/><asset-clip lane="x"/><asset-clip lane="1"/><title plane="x"/></fcpxml>"#,
            &mut report,
        );
        let msgs: Vec<_> = report.warnings().map(|w| w.message.as_str()).collect();
        assert_eq!(
            msgs,
            [
                r#"<asset-clip> has lane "1.5", which is not a lane a sequence can have; skipped"#,
                r#"<ref-clip> has lane "99999999999", which is not a lane a sequence can have; skipped"#,
                r#"<asset-clip> has lane "x", which is not a lane a sequence can have; skipped"#,
            ]
        );
    }

    #[test]
    fn lane_in_text_or_suffixed_attr_is_ignored() {
        let mut report = crate::Report::default();
        report_unusable_fcpxml_lanes(r#"<fcpxml><title name="lane=x"/><!-- lane="x" --><clip foo-lane="x"/></fcpxml>"#, &mut report);
        assert!(!report.has_warnings(), "{report}");
    }

    #[test]
    fn nested_fcpxml_selection_uses_the_bounded_dtd_aware_parser() {
        let text = r#"<!DOCTYPE fcpxml><fcpxml><resources><media id="m1"><sequence/></media></resources><ref-clip ref="m1"/></fcpxml>"#;
        assert!(fcpxml_has_nested_media_refs(text).unwrap());

        let mut oversized = String::from("<fcpxml>");
        for _ in 0..1_000_001 {
            oversized.push_str("<x/>");
        }
        oversized.push_str("</fcpxml>");
        assert!(fcpxml_has_nested_media_refs(&oversized).is_err());
    }

    #[test]
    fn doctype_nested_fcpxml_import_keeps_compound_audio() {
        let text = r#"<!DOCTYPE fcpxml><fcpxml version="1.10">
            <resources>
                <format id="f1" frameDuration="1/24s" width="1920" height="1080"/>
                <asset id="a1" name="Sound" duration="2s" hasAudio="1"><media-rep src="file:///sound.wav"/></asset>
                <media id="m1" name="Compound"><sequence format="f1"><spine>
                    <asset-clip ref="a1" name="Sound" duration="2s"/>
                </spine></sequence></media>
            </resources>
            <library><event name="Event"><project name="Parent"><sequence format="f1"><spine>
                <ref-clip ref="m1" name="Compound" duration="2s"/>
            </spine></sequence></project></event></library>
        </fcpxml>"#;

        let (imported, report) = crate::import(text.as_bytes(), crate::Format::Fcpxml, None).expect("DOCTYPE nested FCPXML imports");
        let parent = imported.project.sequence(imported.sequences[0]).expect("top-level project sequence");
        let audio: Vec<_> = parent.audio_tracks.iter().flat_map(|track| &track.items).collect();
        assert_eq!(audio.len(), 1, "the nested audio reference is retained on its parent sequence; {report}");
    }

    #[test]
    fn nested_fcpxml_reports_connected_clips_with_unusable_lanes() {
        let text = r#"<!DOCTYPE fcpxml><fcpxml version="1.10">
            <resources>
                <format id="f1" frameDuration="1/24s" width="1920" height="1080"/>
                <asset id="a1" name="Picture" duration="1s" hasVideo="1"><media-rep src="file:///picture.mov"/></asset>
                <media id="m1" name="Compound"><sequence format="f1"><spine>
                    <asset-clip ref="a1" name="Picture" duration="1s"/>
                </spine></sequence></media>
            </resources>
            <library><event name="Event"><project name="Parent"><sequence format="f1"><spine>
                <ref-clip ref="m1" name="Compound" lane="not-a-number" duration="1s"/>
            </spine></sequence></project></event></library>
        </fcpxml>"#;

        let (_, report) = crate::import(text.as_bytes(), crate::Format::Fcpxml, None).expect("nested FCPXML imports");
        assert!(
            report.warnings().any(|warning| warning.message.contains(r#"<ref-clip> has lane "not-a-number""#)),
            "unusable connected-clip lanes remain visible in the import report; {report}"
        );
    }

    #[test]
    fn compound_fcpxml_reference_keeps_fit_and_reports_unsupported_fill() {
        let text = r#"<!DOCTYPE fcpxml><fcpxml version="1.10">
            <resources>
                <format id="f1" frameDuration="1/24s" width="1920" height="1080"/>
                <asset id="a1" name="Picture" duration="1s" hasVideo="1"><media-rep src="file:///picture.mov"/></asset>
                <media id="m1" name="Compound"><sequence format="f1"><spine>
                    <asset-clip ref="a1" name="Picture" duration="1s"><adjust-conform type="none"/></asset-clip>
                </spine></sequence></media>
            </resources>
            <library><event name="Event"><project name="Parent"><sequence format="f1"><spine>
                <ref-clip ref="m1" name="Compound" duration="1s"><adjust-conform type="fit"/></ref-clip>
                <ref-clip ref="m1" name="Filled compound" offset="1s" duration="1s"><adjust-conform type="fill"/></ref-clip>
                <ref-clip ref="m1" name="Implicit fit" offset="2s" duration="1s"/>
            </spine></sequence></project></event></library>
        </fcpxml>"#;

        let (imported, report) = crate::import(text.as_bytes(), crate::Format::Fcpxml, None).expect("nested FCPXML imports");
        let parent = imported.project.sequence(imported.sequences[0]).expect("top-level project sequence");
        let compounds: Vec<_> = parent.video_tracks.iter().flat_map(|track| &track.items).collect();
        assert_eq!(compounds.len(), 3, "all compound references remain on the parent sequence; {report}");
        assert!(
            compounds.iter().all(|compound| compound.scale_to_frame),
            "implicit fit, explicit fit, and fallback-from-fill fit the compound to frame; {report}"
        );
        assert!(report.warnings().any(|warning| warning.message == FCPXML_FILL_CONFORM_WARN), "unsupported fill is reported; {report}");
    }

    #[test]
    fn doctype_import_rebuilds_truncated_nested_media_without_duplicate_audio() {
        let mut text = String::from("<!DOCTYPE fcpxml><fcpxml version=\"1.10\"><resources>");
        text.push_str(
            r#"<format id="f1" frameDuration="1/24s" width="1920" height="1080"/>
            <asset id="v1" name="Picture" duration="2s" hasVideo="1"><media-rep src="file:///picture.mov"/></asset>
            <asset id="a1" name="Sound" duration="2s" hasAudio="1"><media-rep src="file:///sound.wav"/></asset>"#,
        );
        for index in 0..crate::MAX_NESTING_DEPTH {
            text.push_str(&format!(
                "<media id=\"m{index}\" name=\"M{index}\"><sequence format=\"f1\"><spine><asset-clip ref=\"v1\" name=\"Picture\" duration=\"1s\"/>"
            ));
            if index + 1 < crate::MAX_NESTING_DEPTH {
                let source = if index + 2 == crate::MAX_NESTING_DEPTH { " srcEnable=\"audio\"" } else { "" };
                text.push_str(&format!("<ref-clip ref=\"m{}\" name=\"Nested\" duration=\"1s\"{source}/>", index + 1));
            } else {
                text.push_str(r#"<asset-clip ref="a1" name="Sound" duration="1s"/>"#);
            }
            text.push_str("</spine></sequence></media>");
        }
        text.push_str(
            r#"<media id="wrapper" name="Wrapper"><sequence format="f1"><spine>
            <asset-clip ref="v1" name="Picture" duration="1s"/>
            <ref-clip ref="m0" name="Deep compound" duration="1s"><timeMap><timept time="0s" value="1s"/><timept time="1s" value="1s"/></timeMap></ref-clip>
        </spine></sequence></media></resources>
        <library><event name="Event"><project name="Parent"><sequence format="f1"><spine>
            <ref-clip ref="wrapper" name="Wrapper" duration="1s"/>
            <ref-clip ref="m0" name="Shallower retry" offset="1s" duration="1s"/>
        </spine></sequence></project></event></library></fcpxml>"#,
        );

        let (imported, report) = crate::import(text.as_bytes(), crate::Format::Fcpxml, None).expect("deep DOCTYPE FCPXML imports");
        let parent = imported.project.sequence(imported.sequences[0]).expect("top-level project sequence");
        let wrapper = parent.video_tracks.iter().flat_map(|track| &track.items).next().expect("wrapper clip").item;
        let wrapper = imported.project.sequence(wrapper).expect("wrapper compound sequence");
        let recovered_audio: Vec<_> = wrapper.audio_tracks.iter().flat_map(|track| &track.items).collect();
        assert_eq!(recovered_audio.len(), 1, "rebuilding the truncated child replaces stale deferred audio; {report}");
        assert_eq!(
            recovered_audio[0].frame_hold,
            Some(filmcraft_time::Tick(filmcraft_time::TICKS_PER_SECOND)),
            "deferred audio recovery preserves the imported frame hold; {report}"
        );
        let audio_only_parent = imported
            .project
            .sequences()
            .find(|item| item.name == format!("M{}", crate::MAX_NESTING_DEPTH - 2))
            .expect("the parent of the audio-only deferred reference");
        let audio_only_parent = imported.project.sequence(audio_only_parent.id).expect("audio-only parent sequence");
        let parent_video_items: Vec<_> = audio_only_parent.video_tracks.iter().flat_map(|track| &track.items).collect();
        assert_eq!(parent_video_items.len(), 1, "the audio-only reference adds no video clip; {report}");
        let audio_only_items: Vec<_> = audio_only_parent.audio_tracks.iter().flat_map(|track| &track.items).collect();
        assert_eq!(audio_only_items.len(), 1, "rebuilding the parent must discard its stale audio-only deferral; {report}");
    }

    #[test]
    fn recursive_fcpxml_media_is_rejected_before_its_cached_item_is_returned() {
        let deepest = crate::MAX_NESTING_DEPTH - 1;
        let mut text =
            String::from("<!DOCTYPE fcpxml><fcpxml version=\"1.10\"><resources><format id=\"f1\" frameDuration=\"1/24s\" width=\"1920\" height=\"1080\"/>");
        for index in 0..=crate::MAX_NESTING_DEPTH {
            text.push_str(&format!("<media id=\"m{index}\" name=\"M{index}\"><sequence format=\"f1\"><spine>"));
            if index < crate::MAX_NESTING_DEPTH {
                text.push_str(&format!("<ref-clip ref=\"m{}\" name=\"Nested\" duration=\"1s\"/>", index + 1));
            }
            if index + 1 == crate::MAX_NESTING_DEPTH {
                text.push_str(&format!(r#"<ref-clip ref="m{deepest}" name="Recursive edge" duration="1s"/>"#));
            }
            text.push_str("</spine></sequence></media>");
        }
        text.push_str(&format!(
            r#"</resources><library><event name="Event"><project name="Parent"><sequence format="f1"><spine>
                <ref-clip ref="m0" name="Deep first import" duration="1s"/>
                <ref-clip ref="m{deepest}" name="Shallower retry" offset="1s" duration="1s"/>
            </spine></sequence></project></event></library></fcpxml>"#,
        ));

        let (imported, report) = crate::import(text.as_bytes(), crate::Format::Fcpxml, None).expect("the non-recursive portion imports");
        let parent = imported.project.sequence(imported.sequences[0]).expect("top-level project sequence");
        assert_eq!(parent.video_tracks.iter().map(|track| track.items.len()).sum::<usize>(), 2);
        let recursive_item = imported.project.sequences().find(|item| item.name == format!("M{deepest}")).expect("cached truncated compound is rebuilt");
        let recursive = imported.project.sequence(recursive_item.id).expect("recursive compound sequence");
        assert!(
            recursive.video_tracks.iter().flat_map(|track| &track.items).all(|clip| clip.item != recursive_item.id),
            "the shallower retry must not turn its cached compound into a self-reference; {report}"
        );
        assert!(report.mentions("recursive FCPXML media resource"), "{report}");
    }

    #[test]
    fn shallower_fcpxml_rebuild_does_not_close_a_cached_resource_cycle() {
        let count = crate::MAX_NESTING_DEPTH + 1;
        let mut text =
            String::from("<!DOCTYPE fcpxml><fcpxml version=\"1.10\"><resources><format id=\"f1\" frameDuration=\"1/24s\" width=\"1920\" height=\"1080\"/>");
        for index in 0..count {
            let next = (index + 1) % count;
            text.push_str(&format!(
                "<media id=\"m{index}\" name=\"M{index}\"><sequence format=\"f1\"><spine><ref-clip ref=\"m{next}\" name=\"Next\" duration=\"1s\"/></spine></sequence></media>"
            ));
        }
        text.push_str(&format!(
            r#"</resources><library><event><project name="Parent"><sequence format="f1"><spine>
                <ref-clip ref="m0" name="Deep first import" duration="1s"/>
                <ref-clip ref="m{}" name="Shallower rebuild" offset="1s" duration="1s"/>
            </spine></sequence></project></event></library></fcpxml>"#,
            crate::MAX_NESTING_DEPTH - 1
        ));

        let (imported, report) = crate::import(text.as_bytes(), crate::Format::Fcpxml, None).expect("the bounded portion imports");
        let sequences: std::collections::HashSet<_> = imported.project.sequences().map(|item| item.id).collect();
        let edges: std::collections::HashMap<_, Vec<_>> = imported
            .project
            .sequences()
            .filter_map(|item| {
                let sequence = imported.project.sequence(item.id)?;
                let children = sequence
                    .video_tracks
                    .iter()
                    .chain(&sequence.audio_tracks)
                    .flat_map(|track| &track.items)
                    .filter_map(|clip| sequences.contains(&clip.item).then_some(clip.item))
                    .collect();
                Some((item.id, children))
            })
            .collect();
        fn reaches_start(
            start: filmcraft_project::ItemId,
            current: filmcraft_project::ItemId,
            graph: &std::collections::HashMap<filmcraft_project::ItemId, Vec<filmcraft_project::ItemId>>,
            seen: &mut std::collections::HashSet<filmcraft_project::ItemId>,
        ) -> bool {
            if !seen.insert(current) {
                return false;
            }
            graph.get(&current).is_some_and(|next| next.iter().any(|child| *child == start || reaches_start(start, *child, graph, seen)))
        }
        assert!(
            edges.keys().all(|start| !reaches_start(*start, *start, &edges, &mut std::collections::HashSet::new())),
            "shallower cache retries leave every imported sequence graph acyclic; {report}"
        );
        assert!(report.mentions("reaches an active resource"), "the cached cycle edge is reported; {report}");
    }

    #[test]
    fn truncated_child_rebuild_restores_video_refs_but_removes_completed_audio_only_refs() {
        let depth = crate::MAX_NESTING_DEPTH;
        let mut text = String::from(
            "<!DOCTYPE fcpxml><fcpxml version=\"1.10\"><resources><format id=\"f1\" frameDuration=\"1/24s\" width=\"1920\" height=\"1080\"/><asset id=\"a1\" name=\"Sound\" duration=\"1s\" hasAudio=\"1\"><media-rep src=\"file:///sound.wav\"/></asset><asset id=\"v1\" name=\"Picture\" duration=\"1s\" hasVideo=\"1\"><media-rep src=\"file:///picture.mov\"/></asset>",
        );
        for index in 0..=depth {
            let child = format!("v{}", index + 1);
            let next = if index < depth {
                format!("<ref-clip ref=\"{child}\" name=\"Video chain\" duration=\"1s\"/>")
            } else {
                String::from("<asset-clip ref=\"v1\" name=\"Picture\" duration=\"1s\"/>")
            };
            text.push_str(&format!(
                "<media id=\"v{index}\" name=\"Video sequence {index}\"><sequence format=\"f1\"><spine><asset-clip ref=\"a1\" name=\"Sound\" duration=\"1s\"/>{next}</spine></sequence></media>"
            ));
            let audio_next =
                if index < depth { format!("<ref-clip ref=\"a{}\" name=\"Audio-only chain\" duration=\"1s\"/>", index + 1) } else { String::new() };
            text.push_str(&format!(
                "<media id=\"a{index}\" name=\"Audio-only sequence {index}\"><sequence format=\"f1\"><spine><asset-clip ref=\"a1\" name=\"Sound\" duration=\"1s\"/>{audio_next}</spine></sequence></media>"
            ));
        }
        text.push_str(
            r#"</resources><library><event><project name="Parent"><sequence format="f1"><spine>
                <ref-clip ref="v0" name="Video chain" duration="1s"/>
                <ref-clip ref="a0" name="Audio-only chain" offset="1s" duration="1s"/>
                <ref-clip ref="v62" name="Shallower video rebuild" offset="2s" duration="1s"/>
                <ref-clip ref="a62" name="Shallower audio-only rebuild" offset="3s" duration="1s"/>
            </spine></sequence></project></event></library></fcpxml>"#,
        );

        let (imported, report) = crate::import(text.as_bytes(), crate::Format::Fcpxml, None).expect("nested media imports");
        let parent = imported.project.sequence(imported.sequences[0]).expect("parent sequence");
        let video_rebuild = parent
            .video_tracks
            .iter()
            .flat_map(|track| &track.items)
            .find(|clip| clip.name == "Shallower video rebuild")
            .expect("video resource is referenced at a shallower depth");
        let audio_rebuild = parent
            .audio_tracks
            .iter()
            .flat_map(|track| &track.items)
            .find(|clip| clip.name == "Shallower audio-only rebuild")
            .expect("audio-only resource is referenced at a shallower depth");
        let video_child = imported.project.sequence(video_rebuild.item).expect("video resource sequence");
        let audio_child = imported.project.sequence(audio_rebuild.item).expect("audio-only resource sequence");
        assert!(
            video_child.video_tracks.iter().flat_map(|track| &track.items).any(|clip| clip.name == "Video chain"),
            "the reimported child restores its picture reference; {report}"
        );
        assert!(
            audio_child.video_tracks.iter().flat_map(|track| &track.items).all(|clip| clip.name != "Audio-only chain"),
            "completed audio-only children lose provisional picture references; {report}"
        );
    }

    #[test]
    fn adjust_conform_is_collected_from_a_clip_and_its_inner_video() {
        let xml = r#"<fcpxml><library><event><project><sequence><spine>
            <asset-clip name="missing"/>
            <asset-clip name="fit"><adjust-conform type="fit"/></asset-clip>
            <asset-clip name="none"><adjust-conform type="none"/></asset-clip>
            <asset-clip name="fill"><adjust-conform type="fill"/></asset-clip>
            <clip name="inner-none"><video ref="a1"><adjust-conform type="none"/></video></clip>
            <clip name="outer-fit"><adjust-conform type="fit"/><video ref="a1"><adjust-conform type="none"/></video></clip>
            <asset-clip name="v1" duration="2s"><asset-clip lane="1" name="v2"><adjust-conform type="none"/></asset-clip></asset-clip>
        </spine></sequence></project></event></library></fcpxml>"#;
        let doc = roxmltree::Document::parse(xml).unwrap();
        let spine = doc.descendants().find(|n| n.has_tag_name("spine")).unwrap();
        let mut got = Vec::new();
        collect_fcpxml_video_conforms(spine, 0, &mut got);
        let flags: Vec<(i32, bool, bool)> = got.iter().map(|(l, f, w, _)| (*l, *f, *w)).collect();
        assert_eq!(
            flags,
            [
                (0, true, false),  // missing → fit
                (0, true, false),  // fit
                (0, false, false), // none
                (0, true, true),   // fill
                (0, false, false), // inner none
                (0, true, false),  // outer fit overrides inner none
                (0, true, false),  // v1 missing → fit
                (1, false, false), // connected v2 none
            ]
        );
    }

    #[test]
    fn a_self_closing_clip_gets_a_none_conform_child() {
        let mut text = String::from(r#"<spine><asset-clip ref="a1" name="A" offset="0s" duration="2s"/></spine>"#);
        let range = {
            let doc = roxmltree::Document::parse(&text).unwrap();
            doc.descendants().find(|n| n.has_tag_name("asset-clip")).unwrap().range()
        };
        assert!(insert_adjust_conform_none(&mut text, range));
        assert!(text.contains(r#"<asset-clip ref="a1" name="A" offset="0s" duration="2s"><adjust-conform type="none"/></asset-clip>"#), "{text}");
    }

    #[test]
    fn effect_keyframes_and_app_fields_roundtrip() {
        let mut effect = film::EffectInstance {
            effect: "unknown".into(),
            enabled: true,
            params: Default::default(),
            masks: Vec::new(),
            post_fader: false,
            essential: false,
            layer: None,
        };
        effect.post_fader = true;
        let mut param = film::Param::new(film::ParamValue::Curve(vec![[0.25, 0.75]]));
        let mut key = film::Keyframe::new(Tick(123), film::ParamValue::Vec2(filmcraft_geom::Vec2::new(1.0, 2.0)));
        key.interp = film::Interpolation::Bezier;
        key.out_influence = 0.6;
        param.keyframes.push(key);
        effect.params.insert("curve".into(), param);
        let neutral = to_effect(&effect).unwrap();
        assert_eq!(from_effect(&neutral).unwrap(), effect);
    }
    #[test]
    fn marker_optional_custom_color_matches_legacy_tolerance() {
        for (value, expected) in [
            (serde_json::Value::Null, None),
            (serde_json::json!(123), None),
            (serde_json::json!("not-a-color"), None),
            (serde_json::json!("#12ABef"), film::HexColor::parse("#12ABef")),
        ] {
            let marker = shared::Marker {
                id: shared::MarkerId(1),
                start: Tick::ZERO,
                duration: Tick::ZERO,
                name: "marker".into(),
                comment: String::new(),
                kind: shared::MarkerKind::Comment,
                color: shared::Label::Green,
                url: String::new(),
                author: String::new(),
                ext: Some(serde_json::json!({"custom_color": value}).to_string()),
            };
            let converted = from_marker(&marker).expect("optional invalid color must not reject the marker");
            assert_eq!(converted.custom_color, expected);
            assert_eq!(converted.name, "marker");
        }
    }
    fn import_external_otio(
        version: u64,
        kind: &str,
        level: serde_json::Value,
        effects: serde_json::Value,
        filmcraft: serde_json::Value,
    ) -> (film::TrackItem, crate::Report) {
        use serde_json::json;
        let doc = json!({
            "OTIO_SCHEMA": "Timeline.1",
            "metadata": {"bananav": {"version": version}},
            "tracks": {"OTIO_SCHEMA": "Stack.1", "children": [{
                "OTIO_SCHEMA": "Track.1", "kind": kind, "children": [{
                    "OTIO_SCHEMA": "Clip.2", "name": "External clip",
                    "metadata": {"bananav": {"event": {"level": level}}, "filmcraft": filmcraft},
                    "effects": effects,
                    "source_range": {
                        "OTIO_SCHEMA": "TimeRange.1",
                        "start_time": {"OTIO_SCHEMA": "RationalTime.1", "rate": 25, "value": 0},
                        "duration": {"OTIO_SCHEMA": "RationalTime.1", "rate": 25, "value": 25}
                    },
                    "media_references": {"DEFAULT_MEDIA": {"OTIO_SCHEMA": "ExternalReference.1", "target_url": "file:///tmp/source.mov"}},
                    "active_media_reference_key": "DEFAULT_MEDIA"
                }]
            }]}
        });
        let (imported, report) = crate::import(doc.to_string().as_bytes(), crate::Format::Otio, None).unwrap();
        let seq = imported.project.sequence(imported.sequences[0]).unwrap();
        let track = if kind == "Audio" { &seq.audio_tracks[0] } else { &seq.video_tracks[0] };
        (track.items[0].clone(), report)
    }

    #[test]
    fn otio_import_keeps_named_effects_and_bananav_video_opacity() {
        use serde_json::json;
        let (clip, report) = import_external_otio(
            1,
            "Video",
            json!(0.5),
            json!([
                {"OTIO_SCHEMA": "Effect.1", "effect_name": "Gaussian Blur"},
                {"OTIO_SCHEMA": "Effect.1", "effect_name": "Unknown plugin"},
                {"OTIO_SCHEMA": "LinearTimeWarp.1", "time_scalar": 1.5}
            ]),
            json!({}),
        );
        assert!(clip.effect("gaussian_blur").is_some());
        assert_eq!(clip.effect("opacity").unwrap().f64_at("opacity", Tick::ZERO), 50.0);
        assert_eq!(clip.speed, 1.5);
        assert!(report.entries.iter().any(|e| e.message.contains("Unknown plugin")));
        assert!(!report.entries.iter().any(|e| e.message.contains("Gaussian Blur")));
    }

    #[test]
    fn otio_import_keeps_bypassed_effects_disabled() {
        use serde_json::json;
        for namespace in [json!({}), json!(null)] {
            let (clip, _) = import_external_otio(
                0,
                "Video",
                json!(null),
                json!([
                    {"OTIO_SCHEMA": "Effect.1", "effect_name": "Gaussian Blur", "enabled": false},
                    {"OTIO_SCHEMA": "Effect.1", "effect_name": "Opacity", "enabled": false}
                ]),
                namespace,
            );
            assert!(!clip.effect("gaussian_blur").unwrap().enabled);
            assert!(!clip.effect("opacity").unwrap().enabled);
            assert_eq!(clip.effects.iter().filter(|e| e.effect == "opacity").count(), 1);
        }
        // a clip whose metadata map is written as null keeps its named effects too
        let mut clip = json!({"metadata": null, "effects": [{"OTIO_SCHEMA": "Effect.1", "effect_name": "Gaussian Blur", "enabled": false}]});
        super::normalize_otio_clip(&mut clip, film::TrackKind::Video, false, &mut crate::Report::default());
        let effects = clip.pointer("/metadata/filmcraft/effects").and_then(serde_json::Value::as_array).expect("imported effects");
        assert!(effects.iter().any(|e| e["effect"] == "gaussian_blur" && e["enabled"] == false));
    }

    #[test]
    fn otio_import_reads_bananav_v1_audio_gain_and_keeps_native_values() {
        use serde_json::json;
        // an unsupported effect next to a BananaV gain is still reported
        let unknown = json!([{"OTIO_SCHEMA": "Effect.1", "effect_name": "Unknown plugin"}]);
        let (half, report) = import_external_otio(1, "Audio", json!(0.5), unknown, json!({}));
        assert!(report.entries.iter().any(|e| e.message.contains("Unknown plugin")));
        assert_eq!(half.gain_db, 20.0 * 0.5_f64.log10());
        let (silent, _) = import_external_otio(1, "Audio", json!(0.0), json!([]), json!({}));
        assert_eq!(silent.gain_db, film::mixer::FADER_MIN_DB);
        let (future, _) = import_external_otio(2, "Audio", json!(0.5), json!([]), json!({}));
        assert_eq!(future.gain_db, 0.0);
        let (invalid, report) = import_external_otio(1, "Audio", json!("0.5"), json!([]), json!({}));
        assert_eq!(invalid.gain_db, 0.0);
        assert!(report.entries.iter().any(|e| e.message.contains("Invalid BananaV clip level")));

        let (native, _) = import_external_otio(1, "Audio", json!(0.5), json!([]), json!({"gain_db": 4.0}));
        assert_eq!(native.gain_db, 4.0);
        let mut own_effects = film::effect::intrinsic_video();
        own_effects.iter_mut().find(|e| e.effect == "opacity").unwrap().param_mut("opacity").unwrap().value = film::ParamValue::Float(75.0);
        let (native, _) = import_external_otio(1, "Video", json!(0.5), json!([]), json!({"effects": own_effects}));
        assert_eq!(native.effect("opacity").unwrap().f64_at("opacity", Tick::ZERO), 75.0);
    }

    #[test]
    fn otio_import_treats_null_native_effects_as_absent() {
        use serde_json::json;
        let unknown = json!({"OTIO_SCHEMA": "Effect.1", "effect_name": "Unknown plugin"});
        let blur = json!({"OTIO_SCHEMA": "Effect.1", "effect_name": "Gaussian Blur"});
        for with_blur in [false, true] {
            let effects = if with_blur { json!([unknown, blur]) } else { json!([unknown]) };
            let (clip, report) = import_external_otio(0, "Video", json!(null), effects, json!({"effects": null}));
            assert_eq!(clip.effect("gaussian_blur").is_some(), with_blur);
            assert_eq!(report.entries.iter().filter(|e| e.message.contains("Unknown plugin")).map(|e| e.count).sum::<u32>(), 1);
        }
    }

    #[test]
    fn otio_import_uses_bananav_level_when_native_gain_is_not_numeric() {
        use serde_json::json;
        for gain in [json!(null), json!("4.0")] {
            let (clip, _) = import_external_otio(1, "Audio", json!(0.5), json!([]), json!({"gain_db": gain}));
            assert_eq!(clip.gain_db, 20.0 * 0.5_f64.log10());
        }
    }

    #[test]
    fn otio_import_resolves_shared_effect_names_within_the_track_kind() {
        use serde_json::json;
        let invert = json!([{"OTIO_SCHEMA": "Effect.1", "effect_name": "Invert"}]);
        let (audio, report) = import_external_otio(0, "Audio", json!(null), invert.clone(), json!({}));
        assert!(audio.effect("invert_a").is_some());
        assert!(audio.effect("invert").is_none());
        assert!(!report.entries.iter().any(|e| e.message.contains("Invert")));
        let (video, report) = import_external_otio(0, "Video", json!(null), invert, json!({}));
        assert!(video.effect("invert").is_some());
        assert!(video.effect("invert_a").is_none());
        assert!(!report.entries.iter().any(|e| e.message.contains("Invert")));
        // a video-only name on an audio clip stays unsupported
        let (audio, report) = import_external_otio(0, "Audio", json!(null), json!([{"OTIO_SCHEMA": "Effect.1", "effect_name": "Gaussian Blur"}]), json!({}));
        assert!(audio.effect("gaussian_blur").is_none());
        assert!(report.entries.iter().any(|e| e.message.contains("Gaussian Blur")));
    }

    #[test]
    fn otio_import_accepts_unversioned_time_warp_schemas_next_to_named_effects() {
        use serde_json::json;
        let (clip, report) = import_external_otio(
            0,
            "Video",
            json!(null),
            json!([
                {"OTIO_SCHEMA": "Effect.1", "effect_name": "Gaussian Blur"},
                {"OTIO_SCHEMA": "LinearTimeWarp", "time_scalar": 2.0}
            ]),
            json!({}),
        );
        assert!(clip.effect("gaussian_blur").is_some());
        assert_eq!(clip.speed, 2.0);
        assert!(!report.entries.iter().any(|e| e.message.contains("not supported")));
        let (clip, report) = import_external_otio(
            0,
            "Video",
            json!(null),
            json!([{"OTIO_SCHEMA": "Effect.1", "effect_name": "Opacity"}, {"OTIO_SCHEMA": "FreezeFrame"}]),
            json!({}),
        );
        assert!(clip.frame_hold.is_some());
        assert!(!report.entries.iter().any(|e| e.message.contains("not supported")));
    }

    #[test]
    fn otio_import_reports_clip_metadata_that_cannot_hold_imported_effects() {
        use serde_json::json;
        let effects = json!([{"OTIO_SCHEMA": "Effect.1", "effect_name": "Gaussian Blur"}, {"OTIO_SCHEMA": "Effect.1", "effect_name": "Unknown plugin"}]);
        let times = |report: &crate::Report, text: &str| report.entries.iter().filter(|e| e.message.contains(text)).map(|e| e.count).sum::<u32>();
        for metadata in [json!("text"), json!([1])] {
            let mut clip = json!({"OTIO_SCHEMA": "Clip.2", "metadata": metadata, "effects": effects});
            let mut report = crate::Report::default();
            super::normalize_otio_clip(&mut clip, film::TrackKind::Video, false, &mut report);
            assert_eq!(times(&report, "could not be kept"), 1);
            assert_eq!(times(&report, "Unknown plugin"), 0);
        }
        // the same for a FilmCraft namespace that is not an object
        let mut clip = json!({"OTIO_SCHEMA": "Clip.2", "metadata": {"filmcraft": "text"}, "effects": effects});
        let mut report = crate::Report::default();
        super::normalize_otio_clip(&mut clip, film::TrackKind::Video, false, &mut report);
        assert_eq!(times(&report, "could not be kept"), 1);
        // a clip that keeps its effects reports nothing as lost
        let mut clip = json!({"OTIO_SCHEMA": "Clip.2", "metadata": null, "effects": effects});
        let mut report = crate::Report::default();
        super::normalize_otio_clip(&mut clip, film::TrackKind::Video, false, &mut report);
        assert_eq!(times(&report, "could not be kept"), 0);
        assert_eq!(times(&report, "Unknown plugin"), 1);
    }

    #[test]
    fn an_otio_seven_one_audio_track_imports_as_an_unknown_layout_did() {
        let track = |channels: &str| {
            let meta = if channels.is_empty() { String::new() } else { format!(r#","metadata":{{"filmcraft":{{"channels":"{channels}"}}}}"#) };
            let doc = format!(
                r#"{{"OTIO_SCHEMA":"Timeline.1","name":"T","tracks":{{"OTIO_SCHEMA":"Stack.1","children":[{{"OTIO_SCHEMA":"Track.1","kind":"Audio","children":[]{meta}}}]}}}}"#
            );
            let imported = import_otio(&doc, &crate::ImportOptions::default(), &mut crate::Report::default()).unwrap();
            imported.project.sequence(imported.sequences[0]).unwrap().audio_tracks[0].channels
        };
        assert_eq!(track("Surround71"), track(""), "a 7.1 track keeps the layout an unnamed one gets");
        assert_eq!(track("Surround51"), film::AudioChannels::Surround51);
    }
    #[test]
    fn shared_reader_matches_legacy_plain_clip_timing() {
        let doc = r#"{"OTIO_SCHEMA":"Timeline.1","name":"T","tracks":{"OTIO_SCHEMA":"Stack.1","children":[{"OTIO_SCHEMA":"Track.1","kind":"Video","children":[{"OTIO_SCHEMA":"Clip.2","name":"A","source_range":{"OTIO_SCHEMA":"TimeRange.1","start_time":{"OTIO_SCHEMA":"RationalTime.1","rate":24,"value":12},"duration":{"OTIO_SCHEMA":"RationalTime.1","rate":24,"value":48}},"media_references":{"DEFAULT_MEDIA":{"OTIO_SCHEMA":"ExternalReference.1","target_url":"file:///tmp/a.mov"}},"active_media_reference_key":"DEFAULT_MEDIA"}]}]}}"#;
        let opts = crate::ImportOptions::default();
        let old = crate::otio::import(doc, &opts, &mut crate::Report::default()).unwrap();
        let new = import_otio(doc, &opts, &mut crate::Report::default()).unwrap();
        let old_clip = &old.project.sequence(old.sequences[0]).unwrap().video_tracks[0].items[0];
        let new_clip = &new.project.sequence(new.sequences[0]).unwrap().video_tracks[0].items[0];
        assert_eq!((new_clip.start, new_clip.duration, new_clip.source_in), (old_clip.start, old_clip.duration, old_clip.source_in));
    }
    #[test]
    fn shared_fcpxml_reader_matches_legacy_plain_clip_timing() {
        let doc = r#"<fcpxml version="1.10"><resources><format id="r1" frameDuration="1/24s" width="1920" height="1080"/><asset id="r2" name="A" hasVideo="1" duration="4s"><media-rep kind="original-media" src="file:///tmp/a.mov"/></asset></resources><library><event><project name="P"><sequence format="r1" duration="4s"><spine><asset-clip ref="r2" name="A" offset="0s" start="1s" duration="2s"/></spine></sequence></project></event></library></fcpxml>"#;
        let opts = crate::ImportOptions::default();
        let old = crate::fcpxml::import(doc, &opts, &mut crate::Report::default()).unwrap();
        let new = import_fcpxml(doc, &opts, &mut crate::Report::default()).unwrap();
        let old_clip = &old.project.sequence(old.sequences[0]).unwrap().video_tracks[0].items[0];
        let new_clip = &new.project.sequence(new.sequences[0]).unwrap().video_tracks[0].items[0];
        assert_eq!((new_clip.start, new_clip.duration, new_clip.source_in), (old_clip.start, old_clip.duration, old_clip.source_in));
    }
    #[test]
    fn shared_fcp7_reader_matches_legacy_plain_clip_timing() {
        let doc = r#"<xmeml version="4"><sequence id="s"><name>S</name><rate><timebase>24</timebase></rate><media><video><track><clipitem id="c"><name>A</name><start>0</start><end>48</end><in>12</in><out>60</out><file id="f"><name>a.mov</name><pathurl>file:///tmp/a.mov</pathurl><media><video/></media></file></clipitem></track></video></media></sequence></xmeml>"#;
        let opts = crate::ImportOptions::default();
        let old = crate::fcp7::import(doc, &opts, &mut crate::Report::default()).unwrap();
        let new = import_fcp7(doc, &opts, &mut crate::Report::default()).unwrap();
        let old_clip = &old.project.sequence(old.sequences[0]).unwrap().video_tracks[0].items[0];
        let new_clip = &new.project.sequence(new.sequences[0]).unwrap().video_tracks[0].items[0];
        assert_eq!((new_clip.start, new_clip.duration, new_clip.source_in), (old_clip.start, old_clip.duration, old_clip.source_in));
    }
    #[test]
    fn exported_metadata_keeps_legacy_settings_and_media_info() {
        let mut value = serde_json::json!({"metadata":{"filmcraft":{"settings":{"width":1},"filmcraft_settings":{"width":2,"preset":"legacy"},"info":{"name":"shared"},"filmcraft_info":{"name":"original","container":"mov"}}}});
        restore_legacy_output(&mut value);
        let meta = &value["metadata"]["filmcraft"];
        assert_eq!(meta["settings"]["preset"], "legacy");
        assert_eq!(meta["info"]["container"], "mov");
        assert!(meta.get("filmcraft_settings").is_none() && meta.get("filmcraft_info").is_none());
    }
}
