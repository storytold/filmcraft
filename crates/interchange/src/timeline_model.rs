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
    let ext = serde_json::json!({"masks": effect.masks, "post_fader": effect.post_fader, "essential": effect.essential, "layer": effect.layer, "analysis": effect.analysis});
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
        analysis: ext.get("analysis").and_then(|v| serde_json::from_value(v.clone()).ok()),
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
/// The audio streams of `info` when it is an MXF that has more than one.
pub(crate) fn mxf_streams(info: &filmcraft_media::MediaInfo) -> Option<&[filmcraft_media::AudioStreamInfo]> {
    (info.container.starts_with("MXF ") && info.audio_streams.len() > 1).then_some(info.audio_streams.as_slice())
}

/// `info` as a timeline document describes the file: a multi-stream MXF has one stream with every channel of the
/// file, as the clips' channel numbers run through all its sound tracks.
fn file_wide_info(info: &filmcraft_media::MediaInfo) -> std::borrow::Cow<'_, filmcraft_media::MediaInfo> {
    let Some(streams) = mxf_streams(info) else { return std::borrow::Cow::Borrowed(info) };
    let total = streams.iter().fold(0u32, |sum, a| sum.saturating_add(a.channels));
    let mut out = info.clone();
    out.audio_streams.truncate(1);
    if let Some(a) = out.audio_streams.first_mut() {
        a.channels = total;
    }
    std::borrow::Cow::Owned(out)
}

/// The channels an audio clip with no channel pick plays of `count` source channels on a track of layout `track`, as
/// the renderer picks them: all six of a six-channel source (on a 5.1 track, the first six of a larger one too), else
/// the first two.
fn default_channels(count: u32, track: film::AudioChannels) -> Vec<u16> {
    let six = count == 6 || (count > 6 && track == film::AudioChannels::Surround51);
    (0..if six { 6 } else { count.min(2) as u16 }).collect()
}

/// An audio clip of an MXF as a timeline document numbers it.
struct MxfClip {
    media: film::ItemId,
    /// The channels of all the file's sound tracks.
    total: u32,
    /// The file-wide channels the clip plays; empty = no pick.
    channels: Vec<u16>,
}

/// `item`, on a track of layout `track`, when its media is an MXF. With more than one audio stream its stream-relative
/// `source_channels` (empty = [`default_channels`] of the stream) move past the channels of the streams before
/// `stream`, and a picked channel past the stream's end plays its first, as in the renderer. With one stream they are
/// file-wide already.
fn mxf_clip(project: &film::Project, item: &film::TrackItem, track: film::AudioChannels) -> Option<MxfClip> {
    let (media, source, _) = project.resolve_media(item.item)?;
    if !source.info.container.starts_with("MXF ") {
        return None;
    }
    let total = source.info.audio_streams.iter().fold(0u32, |sum, a| sum.saturating_add(a.channels));
    let Some(streams) = mxf_streams(&source.info) else {
        return Some(MxfClip { media, total, channels: item.source_channels.clone() });
    };
    let first = streams.iter().take(item.audio_stream).fold(0u32, |sum, a| sum.saturating_add(a.channels));
    let own = streams.get(item.audio_stream).map_or(0, |a| a.channels);
    let relative = if item.source_channels.is_empty() { default_channels(own, track) } else { item.source_channels.clone() };
    let mapped = relative.into_iter().map(|c| if u32::from(c) < own { u32::from(c) } else { 0 });
    let channels = mapped.map(|c| u16::try_from(first.saturating_add(c)).unwrap_or(u16::MAX)).collect();
    Some(MxfClip { media, total, channels })
}

/// The clips of MXFs whose channels FCPXML (no channel pick) or FCP7 XML (one channel per clip) cannot hold: read
/// back, where the file is one stream and a clip with no pick plays its [`default_channels`], they would play others.
/// [`write_source_channels`] keeps theirs, and the report says that other applications do not read them.
fn mxf_clips_to_carry(project: &film::Project, seq: film::ItemId, fcpxml: bool, report: &mut crate::Report) -> std::collections::BTreeSet<u64> {
    let mut carry = std::collections::BTreeSet::new();
    for q in written_sequences(project, seq).into_iter().filter_map(|id| project.sequence(id)) {
        let clips: Vec<_> = q
            .audio_tracks
            .iter()
            .flat_map(|t| t.items.iter().filter_map(|i| Some((i.id, mxf_clip(project, i, t.channels)?, t.channels))))
            // every pick of a one-channel file plays the same
            .filter(|(_, c, _)| c.total > 1)
            .collect();
        // FCP7's reader takes channel 1 as a pick for a file some clip of the sequence plays a later channel of.
        let split: std::collections::BTreeSet<_> =
            clips.iter().filter(|(_, c, _)| c.channels.first().is_some_and(|&n| n > 0)).map(|(_, c, _)| c.media).collect();
        for (id, clip, track) in &clips {
            let unpicked = default_channels(clip.total, *track);
            let kept = match clip.channels.as_slice() {
                [] => fcpxml || !split.contains(&clip.media),
                _ if fcpxml => clip.channels == unpicked,
                [0] => split.contains(&clip.media) || clip.channels == unpicked,
                [_] => true,
                _ => !split.contains(&clip.media) && clip.channels == unpicked,
            };
            if !kept {
                carry.insert(id.0);
            }
        }
    }
    if !carry.is_empty() {
        let message = if fcpxml {
            "FCPXML cannot name the channels of an MXF a clip plays: they are kept in a FilmCraft filter, which other applications do not read."
        } else {
            "FCP7 XML names one source channel per clip: the channels of some MXF clips are kept in a FilmCraft filter, which other applications do not read."
        };
        report.push_n(crate::Level::Warning, message, u32::try_from(carry.len()).unwrap_or(u32::MAX));
    }
    carry
}

/// The audio filter that carries a clip's channels through FCPXML and FCP7 XML, which the shared writers and readers
/// take like any other effect of the catalog. No clip of a project ever has it: [`from_track_item`] turns it back
/// into `source_channels`.
const SOURCE_CHANNELS_EFFECT: &str = "filmcraft.source_channels";
const SOURCE_CHANNELS_NAME: &str = "FilmCraft Source Channels";
/// The renderer plays at most this many picked channels.
const CARRIED_CHANNELS: usize = 6;

fn source_channels_def() -> shared::EffectDef {
    // NaN: the file does not carry this one
    let param = |id: String| shared::ParamDef { label: id.clone(), id, default: shared::ParamValue::Float(f64::NAN) };
    shared::EffectDef {
        id: SOURCE_CHANNELS_EFFECT.into(),
        name: SOURCE_CHANNELS_NAME.into(),
        kind: shared::EffectKind::Audio,
        category: String::new(),
        intrinsic: false,
        params: (0..CARRIED_CHANNELS).map(|n| param(format!("c{n}"))).chain([param("pan".into())]).collect(),
    }
}

/// Put [`SOURCE_CHANNELS_EFFECT`] on the audio clips `carry` names; with no channels it says "no pick". `pan` also
/// keeps the clip's balance, which FCP7's reader replaces when it takes the clip for half of a split stereo file.
fn write_source_channels(project: &mut shared::Project, carry: &std::collections::BTreeSet<u64>, pan: bool) {
    for item in project.items.values_mut() {
        let shared::ItemKind::Sequence(seq) = &mut item.kind else { continue };
        for clip in seq.audio_tracks.iter_mut().flat_map(|t| &mut t.items).filter(|c| carry.contains(&c.id.0)) {
            let float = |x: f64| shared::Param::new(shared::ParamValue::Float(x));
            let mut effect = source_channels_def().instance();
            effect.params = clip.source_channels.iter().take(CARRIED_CHANNELS).enumerate().map(|(n, &c)| (format!("c{n}"), float(c.into()))).collect();
            if pan {
                let balance = clip.effects.iter().find(|e| e.effect == "panner").and_then(|e| e.param("balance"));
                let balance = match balance.map(|p| &p.value) {
                    Some(shared::ParamValue::Float(x)) => *x,
                    _ => 0.0,
                };
                effect.params.insert("pan".into(), float(balance));
            }
            clip.effects.push(effect);
        }
    }
}

/// What [`SOURCE_CHANNELS_EFFECT`] says, put back on the imported clip.
fn read_source_channels(effect: &shared::EffectInstance, clip: &mut film::TrackItem) {
    let float = |id: &str| match effect.param(id).map(|p| &p.value) {
        Some(shared::ParamValue::Float(x)) if x.is_finite() => Some(*x),
        _ => None,
    };
    clip.source_channels = (0..CARRIED_CHANNELS).map_while(|n| float(&format!("c{n}"))).map(|c| c.clamp(0.0, f64::from(u16::MAX)) as u16).collect();
    if let Some(balance) = float("pan")
        && let Some(p) = clip.effect_mut("panner").and_then(|e| e.param_mut("balance"))
        && !p.is_animated()
    {
        p.value = film::ParamValue::Float(balance.clamp(-100.0, 100.0));
    }
}

fn to_track_item(project: &film::Project, item: &film::TrackItem, track: &film::Track) -> Result<shared::TrackItem, serde_json::Error> {
    let mxf = if track.kind == film::TrackKind::Audio { mxf_clip(project, item, track.channels) } else { None };
    let mut ext = serde_json::json!({"custom_label_color":item.custom_label_color});
    // The shared OTIO writer has no channel pick of its own, so these travel in FilmCraft's clip metadata.
    if let Some(clip) = mxf.as_ref().filter(|c| !c.channels.is_empty()) {
        ext["source_channels"] = serde_json::json!(clip.channels);
    }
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
        source_channels: mxf.map_or_else(|| item.source_channels.clone(), |c| c.channels),
        ext: Some(ext.to_string()),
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
fn to_track(project: &film::Project, t: &film::Track) -> Result<shared::Track, serde_json::Error> {
    Ok(shared::Track {
        id: shared::TrackId(t.id.0),
        kind: to_track_kind(t.kind),
        name: t.name.clone(),
        items: t.items.iter().map(|item| to_track_item(project, item, t)).collect::<Result<_, _>>()?,
        transitions: t.transitions.iter().map(to_transition).collect::<Result<_, _>>()?,
        locked: t.locked,
        enabled: t.enabled,
        channels: to_channels(t.channels),
        ext: Some(
            serde_json::json!({"sync_lock":t.sync_lock,"muted":t.muted,"solo":t.solo,"volume_db":t.volume_db,"pan":t.pan,"effects":t.effects}).to_string(),
        ),
    })
}
fn to_sequence(project: &film::Project, s: &film::Sequence) -> Result<shared::Sequence, serde_json::Error> {
    Ok(shared::Sequence {
        settings: to_settings(&s.settings),
        video_tracks: s.video_tracks.iter().map(|t| to_track(project, t)).collect::<Result<_, _>>()?,
        audio_tracks: s.audio_tracks.iter().map(|t| to_track(project, t)).collect::<Result<_, _>>()?,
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
    out.effects = item.effects.iter().filter(|e| e.effect != SOURCE_CHANNELS_EFFECT).map(from_effect).collect::<Result<_, _>>()?;
    out.markers = item.markers.iter().map(from_marker).collect::<Result<_, _>>()?;
    out.gain_db = item.gain_db;
    out.frame_hold = item.frame_hold;
    out.scale_to_frame = item.scale_to_frame;
    out.source_channels = item.source_channels.clone();
    if out.source_channels.is_empty()
        && kind == film::TrackKind::Audio
        && let Some(channels) = legacy_or_ext(&item.ext).and_then(|meta| serde_json::from_value(meta.get("source_channels")?.clone()).ok())
    {
        out.source_channels = channels;
    }
    if kind == film::TrackKind::Audio
        && let Some(effect) = item.effects.iter().find(|e| e.effect == SOURCE_CHANNELS_EFFECT)
    {
        read_source_channels(effect, &mut out);
    }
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
            audio_streams: file_wide_info(info)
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
            film::ItemKind::Media(m) => (
                shared::ItemKind::Media(Box::new(to_media(m)?)),
                serde_json::json!({"filmcraft_info":file_wide_info(&m.info),"custom_label_color":item.custom_label_color}),
            ),
            film::ItemKind::Sequence(seq) => (
                shared::ItemKind::Sequence(Box::new(to_sequence(project, seq)?)),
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
        if id == SOURCE_CHANNELS_EFFECT {
            return Some(source_channels_def());
        }
        film::find_effect(id).and_then(Self::convert)
    }
    fn effect_by_name(&self, name: &str) -> Option<shared::EffectDef> {
        if name.eq_ignore_ascii_case(SOURCE_CHANNELS_NAME) {
            return Some(source_channels_def());
        }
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
fn import_shared(
    text: &str,
    opts: &crate::ImportOptions,
    report: &mut crate::Report,
    catalog: &dyn shared::Catalog,
    import: SharedImport,
) -> crate::Result<crate::Imported> {
    let shared_opts = craft_timeline::ImportOptions { base_dir: opts.base_dir.as_deref(), name: opts.name.as_deref(), catalog, namespace: "filmcraft" };
    let mut shared_report = craft_timeline::Report::default();
    let result = import(text, &shared_opts, &mut shared_report, Some(crate::MAX_REPORT_ENTRIES));
    merge_report(report, shared_report);
    into_film(result.map_err(convert_error)?, report)
}

/// Convert a shared reader's result into FilmCraft's model, reporting what it has no place for.
fn into_film(imported: craft_timeline::Imported, report: &mut crate::Report) -> crate::Result<crate::Imported> {
    let mut project = from_project(&imported.project).map_err(|e| crate::Error::Other(e.to_string()))?;
    read_reference_signs(&mut project);
    read_reference_fade(&mut project);
    read_reference_bars(&mut project);
    read_reference_brighter(&mut project);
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

#[derive(Clone, Copy)]
enum XmlFormat {
    Fcpxml,
    Fcp7,
}

/// Write `seq` with a shared timeline writer, after noting the marker details it cannot keep.
fn export_shared(
    project: &film::Project,
    seq: film::ItemId,
    opts: &crate::ExportOptions,
    fcpxml_version: craft_timeline::FcpxmlVersion,
    format: XmlFormat,
    report: &mut crate::Report,
    export: SharedExport,
) -> crate::Result<String> {
    crate::warn_marker_metadata_loss(project, seq, report);
    warn_mono_convolution_reverb(project, seq, report);
    warn_saved_convolution_room_size(project, seq, report);
    warn_saved_light_leaks(project, seq, report);
    warn_saved_fft_curves(project, seq, report);
    let fcpxml = matches!(format, XmlFormat::Fcpxml);
    let carry = mxf_clips_to_carry(project, seq, fcpxml, report);
    let mut project = to_project(project, seq).map_err(|e| crate::Error::Other(e.to_string()))?;
    write_reference_signs(&mut project);
    write_source_channels(&mut project, &carry, !fcpxml);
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

/// FCP7 XML and FCPXML hold the reference's directions (`film::effect::REFERENCE_SIGN`), as files
/// from the reference do. An instance saved before FilmCraft took them (no flag) is written with
/// its affected values negated, keyframes included, so the file turns the same way (for Lens
/// Distortion the strength and decentering also differ, which the export warns about). Such a Lens
/// Distortion is written with Fill Alpha off, as it renders. The flag
/// itself is not written: these formats carry declared parameters only. OTIO keeps the whole
/// instance, flag and all, and does not come through here.
fn write_reference_signs(project: &mut shared::Project) {
    for item in project.items.values_mut() {
        let shared::ItemKind::Sequence(seq) = &mut item.kind else { continue };
        for track in seq.video_tracks.iter_mut().chain(seq.audio_tracks.iter_mut()) {
            for e in track.items.iter_mut().flat_map(|it| it.effects.iter_mut()) {
                if matches!(e.params.get(film::effect::REFERENCE_SIGN).map(|p| &p.value), Some(shared::ParamValue::Bool(true))) {
                    continue;
                }
                if e.effect == "lens_distortion" {
                    e.params.entry("fill_alpha".to_string()).or_insert_with(|| shared::Param::new(shared::ParamValue::Bool(false)));
                }
                for id in film::effect::reference_sign_params(&e.effect) {
                    let Some(p) = e.params.get_mut(*id) else { continue };
                    for v in std::iter::once(&mut p.value).chain(p.keyframes.iter_mut().map(|k| &mut k.value)) {
                        if let shared::ParamValue::Float(x) = v {
                            *x = -*x;
                        }
                    }
                }
            }
        }
    }
}

/// The other half of [`write_reference_signs`]: FCP7 XML, FCPXML and Premiere projects hold the
/// reference's directions, so every instance read from them carries the flag. Convolution Reverb
/// and Light Leaks also load with their current processing model.
fn read_reference_signs(project: &mut film::Project) {
    for item in project.items.values_mut() {
        let film::ItemKind::Sequence(seq) = &mut item.kind else { continue };
        for track in std::sync::Arc::make_mut(seq).all_tracks_mut() {
            for e in track.items.iter_mut().flat_map(|it| it.effects.iter_mut()) {
                if !film::effect::reference_sign_params(&e.effect).is_empty() {
                    e.params.insert(film::effect::REFERENCE_SIGN.to_string(), film::Param::new(film::ParamValue::Bool(true)));
                }
                // the reference keeps the channels of a Convolution Reverb apart (#6503)
                if e.effect == "convolution_reverb" {
                    e.params.insert(film::effect::REFERENCE_STEREO.to_string(), film::Param::new(film::ParamValue::Bool(true)));
                    e.params.insert(film::effect::CONVOLUTION_ROOM_DECAY.to_string(), film::Param::new(film::ParamValue::Bool(true)));
                }
                if e.effect == "light_leaks" {
                    e.params.insert(film::effect::REFERENCE_LIGHT_LEAKS.to_string(), film::Param::new(film::ParamValue::Bool(true)));
                }
                if e.effect == "fft_filter" {
                    e.params.insert(film::effect::FFT_LINEAR_HZ.to_string(), film::Param::new(film::ParamValue::Bool(true)));
                }
            }
        }
    }
}

/// FCP7 XML, FCPXML and Premiere projects name the reference's transitions, so a transition read
/// from them draws the reference's curve (`film::effect::REFERENCE_FADE`). The shared readers
/// build instances from the declared parameters only, without the hidden flag.
fn read_reference_fade(project: &mut film::Project) {
    for item in project.items.values_mut() {
        let film::ItemKind::Sequence(seq) = &mut item.kind else { continue };
        for track in std::sync::Arc::make_mut(seq).all_tracks_mut() {
            for e in track.transitions.iter_mut().map(|t| &mut t.effect) {
                if film::effect::has_reference_fade(&e.effect) {
                    e.params.insert(film::effect::REFERENCE_FADE.to_string(), film::Param::new(film::ParamValue::Bool(true)));
                }
            }
        }
    }
}

/// FCP7 XML, FCPXML and Premiere projects name the reference's transitions, so an Iris Cross read
/// from them draws the reference's full-length bars (`film::effect::REFERENCE_BARS`). The shared
/// readers build instances from the declared parameters only, without the hidden flag.
fn read_reference_bars(project: &mut film::Project) {
    for item in project.items.values_mut() {
        let film::ItemKind::Sequence(seq) = &mut item.kind else { continue };
        for track in std::sync::Arc::make_mut(seq).all_tracks_mut() {
            for e in track.transitions.iter_mut().map(|t| &mut t.effect) {
                if film::effect::has_reference_bars(&e.effect) {
                    e.params.insert(film::effect::REFERENCE_BARS.to_string(), film::Param::new(film::ParamValue::Bool(true)));
                }
            }
        }
    }
}

/// FCP7 XML, FCPXML and Premiere projects name the reference's transitions, so a Non-Additive
/// Dissolve read from them keeps the brighter clip as the reference does
/// (`film::effect::REFERENCE_BRIGHTER`). The shared readers build instances from the declared
/// parameters only, without the hidden flag.
fn read_reference_brighter(project: &mut film::Project) {
    for item in project.items.values_mut() {
        let film::ItemKind::Sequence(seq) = &mut item.kind else { continue };
        for track in std::sync::Arc::make_mut(seq).all_tracks_mut() {
            for e in track.transitions.iter_mut().map(|t| &mut t.effect) {
                if film::effect::has_reference_brighter(&e.effect) {
                    e.params.insert(film::effect::REFERENCE_BRIGHTER.to_string(), film::Param::new(film::ParamValue::Bool(true)));
                }
            }
        }
    }
}

/// A Convolution Reverb saved before FilmCraft kept the channels apart (no `reference_stereo` flag)
/// sums its input to mono. These formats have no place for the flag, and their readers keep the
/// channels apart, so the reverb comes back different. One note covers all of them.
fn warn_mono_convolution_reverb(project: &film::Project, seq: film::ItemId, report: &mut crate::Report) {
    let mono = crate::written_sequences(project, seq).into_iter().any(|q| {
        q.all_tracks().flat_map(|t| &t.items).flat_map(|it| &it.effects).any(|e| {
            e.effect == "convolution_reverb" && !matches!(e.params.get(film::effect::REFERENCE_STEREO).map(|p| &p.value), Some(film::ParamValue::Bool(true)))
        })
    });
    if mono {
        report.warn("A Convolution Reverb in this project sums its input to mono. This format cannot keep that: the file's reader keeps the channels apart. Use a FilmCraft project or OTIO to retain the mono sum.");
    }
}

fn warn_saved_convolution_room_size(project: &film::Project, seq: film::ItemId, report: &mut crate::Report) {
    let legacy = written_sequences(project, seq).into_iter().filter_map(|id| project.sequence(id)).any(|q| {
        q.all_tracks().flat_map(|t| &t.items).flat_map(|it| &it.effects).any(|e| {
            e.effect == "convolution_reverb"
                && !e.uses_convolution_room_decay()
                && e.param("room_size").is_some_and(|p| {
                    p.value.as_f64().is_some_and(|size| size < 100.0) || p.keyframes.iter().any(|key| key.value.as_f64().is_some_and(|size| size < 100.0))
                })
        })
    });
    if legacy {
        report.warn("A saved Convolution Reverb changes the timing of its reflections with Room Size. This format will use the setting for decay. Use a FilmCraft project or OTIO to keep the original timing.");
    }
}

fn warn_saved_light_leaks(project: &film::Project, seq: film::ItemId, report: &mut crate::Report) {
    let legacy = written_sequences(project, seq)
        .into_iter()
        .filter_map(|id| project.sequence(id))
        .any(|q| q.all_tracks().flat_map(|t| &t.items).flat_map(|it| &it.effects).any(|e| e.effect == "light_leaks" && !e.uses_light_leak_washes()));
    if legacy {
        report.warn("A saved Light Leaks effect will look different when this file is opened. Use a FilmCraft project or OTIO to keep its original look.");
    }
}

fn warn_saved_fft_curves(project: &film::Project, seq: film::ItemId, report: &mut crate::Report) {
    let legacy = written_sequences(project, seq).into_iter().filter_map(|id| project.sequence(id)).any(|q| {
        q.all_tracks().flat_map(|t| &t.items).flat_map(|it| &it.effects).any(|e| {
            e.effect == "fft_filter"
                && !e.uses_linear_fft_hz()
                && e.param("interp")
                    .is_none_or(|p| p.value == film::ParamValue::Choice(0) || p.keyframes.iter().any(|key| key.value == film::ParamValue::Choice(0)))
        })
    });
    if legacy {
        report.warn("A saved FFT Filter curve may change when this file is opened. Use a FilmCraft project or OTIO to keep its original sound.");
    }
}

/// `root` and every sequence its clips reach (nested sequence items, subclip parents), each once,
/// in a stable order. A sequence no clip reaches is not written, so it is not listed. Cycle-safe
/// through the visited set alone, with no depth cap: `to_project` writes a nested child at any depth.
/// Same signature and semantics as `written_sequences` in PR #6488, so the two merge to one.
fn written_sequences(project: &film::Project, root: film::ItemId) -> Vec<film::ItemId> {
    let mut seen = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    let mut level = vec![root];
    while !level.is_empty() {
        let mut next = Vec::new();
        for id in level {
            if !seen.insert(id) {
                continue;
            }
            match project.items.get(&id).map(|i| &i.kind) {
                Some(film::ItemKind::Sequence(q)) => {
                    out.push(id);
                    next.extend(q.all_tracks().flat_map(|t| t.items.iter().map(|c| c.item)));
                }
                Some(film::ItemKind::Subclip { parent, .. }) => next.push(*parent),
                _ => {}
            }
        }
        level = next;
    }
    out
}

/// Warn when a connected clip's `lane` is not an `i32`.
///
/// `craft-timeline` still does `attribute("lane").and_then(|l| l.parse::<i32>().ok())` and
/// `continue`, so those clips vanish with a clean report. #2255 added the warning to FilmCraft's
/// legacy parser, but `import()` goes through this wrapper, and the pin cannot pick up a
/// craft-libs fix without jumping hundreds of commits. Scan the document here so the
/// already-landed interchange test, and a lossy import, see the warning.
fn report_unusable_fcpxml_lanes(text: &str, report: &mut crate::Report) {
    let mut search_from = 0;
    while let Some(rel) = text[search_from..].find("lane=") {
        let attr_at = search_from + rel;
        search_from = attr_at + 5;
        let before = &text[..attr_at];
        let Some(lt) = before.rfind('<') else {
            continue;
        };
        if before[lt + 1..].contains('>') {
            continue;
        }
        // `plane="` / `foo-lane="` should not count as the `lane` attribute.
        if attr_at > 0 {
            let prev = text[..attr_at].chars().next_back();
            if prev.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == ':') {
                continue;
            }
        }
        let tag_body = &before[lt + 1..];
        if tag_body.starts_with('!') || tag_body.starts_with('?') || tag_body.starts_with('/') {
            continue;
        }
        let tag = tag_body.split(|c: char| c.is_whitespace() || c == '>').next().unwrap_or("");
        if tag.is_empty() {
            continue;
        }
        let after = &text[search_from..];
        let Some(&q) = after.as_bytes().first() else {
            continue;
        };
        if q != b'"' && q != b'\'' {
            continue;
        }
        let Some(end) = after[1..].find(q as char) else {
            continue;
        };
        let lane_attr = &after[1..1 + end];
        search_from += 1 + end + 1;
        if lane_attr.parse::<i32>().is_ok() {
            continue;
        }
        report.warn(format!("<{tag}> has lane \"{lane_attr}\", which is not a lane a sequence can have; skipped"));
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
    let Some(doc) = parse_fcpxml_doc(text) else {
        return;
    };
    let sequences: Vec<_> = doc.descendants().filter(|n| n.has_tag_name("sequence")).collect();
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

/// The catalog FCPXML is read with. The shared reader takes only the values of parameters that
/// default to a number, so an effect's on/off switches are declared as numbers here, with NaN for
/// "the file doesn't carry this one"; [`read_fcpxml_toggles`] turns them back into switches.
struct FcpxmlCatalog;
impl FcpxmlCatalog {
    fn toggles_as_numbers(mut def: shared::EffectDef) -> shared::EffectDef {
        if !def.intrinsic {
            for p in &mut def.params {
                if matches!(p.default, shared::ParamValue::Bool(_)) {
                    p.default = shared::ParamValue::Float(f64::NAN);
                }
            }
        }
        def
    }
}
impl shared::Catalog for FcpxmlCatalog {
    fn effect(&self, id: &str) -> Option<shared::EffectDef> {
        FilmCatalog.effect(id).map(Self::toggles_as_numbers)
    }
    fn effect_by_name(&self, name: &str) -> Option<shared::EffectDef> {
        FilmCatalog.effect_by_name(name).map(Self::toggles_as_numbers)
    }
    fn generator_by_name(&self, name: &str) -> Option<shared::Generator> {
        FilmCatalog.generator_by_name(name)
    }
    fn intrinsic(&self, kind: shared::TrackKind) -> Vec<shared::EffectInstance> {
        FilmCatalog.intrinsic(kind)
    }
}

/// The other half of [`FcpxmlCatalog`]. A switch the file doesn't carry (files from older builds
/// carry none) takes the definition's default, except Dynamics', which takes the value a saved
/// instance without the field has (its Compressor switch started on).
fn read_fcpxml_toggles(project: &mut film::Project) {
    for item in project.items.values_mut() {
        let film::ItemKind::Sequence(seq) = &mut item.kind else { continue };
        for track in std::sync::Arc::make_mut(seq).all_tracks_mut() {
            for e in track.items.iter_mut().flat_map(|it| it.effects.iter_mut()).chain(track.transitions.iter_mut().map(|t| &mut t.effect)) {
                let Some(def) = e.def() else { continue };
                for pd in def.params.iter().filter(|pd| matches!(pd.default, film::ParamValue::Bool(_))) {
                    // Only Dynamics' Compressor switch changed its default here, and main's exports
                    // carry none, so every other switch keeps the definition's default as on main
                    // (the Notch Filter's `_on` and Lens Distortion's `fill_alpha` have saved-instance
                    // fallbacks that must not apply to a file).
                    let missing = if e.effect == "dynamics_rack" { e.missing_value(pd).clone() } else { pd.default.clone() };
                    if let Some(p) = e.param_mut(pd.id)
                        && let film::ParamValue::Float(x) = p.value
                    {
                        p.value = if x.is_nan() { missing } else { film::ParamValue::Bool(x >= 0.5) };
                    }
                }
            }
        }
    }
}

/// The shared FCPXML writer writes numeric parameters only, so declared on/off switches go to it
/// as 0 and 1.
fn write_fcpxml_with_toggles(
    project: &shared::Project,
    seq: shared::ItemId,
    opts: &craft_timeline::ExportOptions,
    report: &mut craft_timeline::Report,
    limit: Option<usize>,
) -> craft_timeline::Result<String> {
    let mut project = project.clone();
    for item in project.items.values_mut() {
        let shared::ItemKind::Sequence(seq) = &mut item.kind else { continue };
        for track in seq.video_tracks.iter_mut().chain(seq.audio_tracks.iter_mut()) {
            for e in track.items.iter_mut().flat_map(|it| it.effects.iter_mut()) {
                let Some(def) = film::find_effect(&e.effect).filter(|d| !d.intrinsic) else { continue };
                for pd in def.params.iter().filter(|pd| matches!(pd.default, film::ParamValue::Bool(_))) {
                    let Some(p) = e.params.get_mut(pd.id) else { continue };
                    for v in std::iter::once(&mut p.value).chain(p.keyframes.iter_mut().map(|k| &mut k.value)) {
                        if let shared::ParamValue::Bool(b) = *v {
                            *v = shared::ParamValue::Float(f64::from(u8::from(b)));
                        }
                    }
                }
            }
        }
    }
    craft_timeline::fcpxml::export_with_report_limit(&project, seq, opts, report, limit)
}

pub(crate) fn import_fcpxml(text: &str, opts: &crate::ImportOptions, report: &mut crate::Report) -> crate::Result<crate::Imported> {
    let mut imported = import_shared(text, opts, report, &FcpxmlCatalog, craft_timeline::fcpxml::import_with_report_limit)?;
    read_fcpxml_toggles(&mut imported.project);
    report_unusable_fcpxml_lanes(text, report);
    apply_fcpxml_adjust_conform(text, &mut imported, report);
    Ok(imported)
}
/// The sequences an export of `root` writes: `root` and the sequences nested in it, each once. The XML
/// writers write a nested child at any depth, so the visited set is the only limit. A sequence nothing
/// reachable uses is not written.
fn lens_export_sequences(project: &film::Project, root: film::ItemId) -> Vec<&film::Sequence> {
    let mut seen = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    let mut level = vec![root];
    while !level.is_empty() {
        let mut next = Vec::new();
        for id in level {
            if !seen.insert(id) {
                continue;
            }
            let Some(film::ItemKind::Sequence(s)) = project.item(id).map(|i| &i.kind) else { continue };
            next.extend(s.all_tracks().flat_map(|t| &t.items).map(|it| it.item));
            out.push(&**s);
        }
        level = next;
    }
    out
}

/// Warns about what a Lens Distortion loses in an FCP7 XML or FCPXML export of `seq` (#6510), in every
/// sequence the file holds. An instance saved before the reference model has no flag: the file carries
/// its values, but a file read back is a new instance, which bends and decentres by the reference
/// model, so the picture differs. FCPXML also carries number parameters only, so Fill Alpha and Fill
/// Color do not come through: a file read back has Fill Alpha on with a white fill. A missing Fill
/// Alpha counts as off, as it renders.
fn warn_lens_export_loss(project: &film::Project, seq: film::ItemId, fcpxml: bool, report: &mut crate::Report) {
    let (mut picture, mut fill, mut animated_fill) = (0u32, 0u32, 0u32);
    for e in lens_export_sequences(project, seq).into_iter().flat_map(|s| s.all_tracks()).flat_map(|t| &t.items).flat_map(|it| &it.effects) {
        if e.effect != "lens_distortion" {
            continue;
        }
        let used = |id: &str| e.param(id).is_some_and(|p| p.is_animated() || p.value.as_f64().is_some_and(|v| v != 0.0));
        let old = !e.has_reference_flag();
        let moves = ["curvature", "v_decentering", "h_decentering"].into_iter().any(used);
        picture += u32::from(old && moves);
        let alpha_off = e.param("fill_alpha").map_or(old, |p| p.value.as_bool() == Some(false));
        // the stored colour and every key: a colour animated from white to red is tinted though its stored value is white
        let tinted = e
            .param("fill_color")
            .is_some_and(|p| std::iter::once(&p.value).chain(p.keyframes.iter().map(|k| &k.value)).any(|v| v.as_color().is_some_and(|c| c != [1.0; 4])));
        fill += u32::from(if old { moves } else { alpha_off || tinted });
        animated_fill += u32::from(!old && tinted && e.param("fill_color").is_some_and(|p| p.is_animated()));
    }
    if picture > 0 {
        report.push_n(
            crate::Level::Warning,
            "A Lens Distortion saved before FilmCraft matched the reference keeps its values in this file, but a file read back bends and decentres by the reference model: the picture differs.",
            picture,
        );
    }
    if fcpxml && fill > 0 {
        report.push_n(crate::Level::Warning, "FCPXML cannot hold Lens Distortion's Fill Alpha or Fill Color: they come back as on and white.", fill);
    }
    // FCP7 XML keeps a static Fill Color, but writes no keys for a colour: it comes back as the stored value, not animated
    if !fcpxml && animated_fill > 0 {
        report.push_n(
            crate::Level::Warning,
            "FCP7 XML cannot hold Lens Distortion's animated Fill Color: the file keeps the stored colour without its keyframes.",
            animated_fill,
        );
    }
}

pub(crate) fn export_fcpxml(project: &film::Project, seq: film::ItemId, opts: &crate::ExportOptions, report: &mut crate::Report) -> crate::Result<String> {
    // the FCPXML writer keeps V1's transitions only
    crate::warn_saved_bars(crate::written_sequences(project, seq).into_iter().flat_map(|q| q.video_tracks.first()), report, true);
    crate::warn_saved_brighter(crate::written_sequences(project, seq).into_iter().flat_map(|q| q.video_tracks.first()), report, true);
    let version = match opts.fcpxml_version {
        crate::FcpxmlVersion::V1_9 => craft_timeline::FcpxmlVersion::V1_9,
        crate::FcpxmlVersion::V1_10 => craft_timeline::FcpxmlVersion::V1_10,
        crate::FcpxmlVersion::V1_11 => craft_timeline::FcpxmlVersion::V1_11,
    };
    warn_lens_export_loss(project, seq, true, report);
    let mut text = export_shared(project, seq, opts, version, XmlFormat::Fcpxml, report, write_fcpxml_with_toggles)?;
    write_fcpxml_adjust_conform(project, seq, &mut text);
    Ok(text)
}

pub(crate) fn import_fcp7(text: &str, opts: &crate::ImportOptions, report: &mut crate::Report) -> crate::Result<crate::Imported> {
    import_shared(text, opts, report, &FilmCatalog, craft_timeline::fcp7::import_with_report_limit)
}
pub(crate) fn export_fcp7(project: &film::Project, seq: film::ItemId, opts: &crate::ExportOptions, report: &mut crate::Report) -> crate::Result<String> {
    crate::warn_saved_fades(crate::written_sequences(project, seq).into_iter().flat_map(film::Sequence::all_tracks), report, true);
    crate::warn_saved_bars(crate::written_sequences(project, seq).into_iter().flat_map(|q| &q.video_tracks), report, true);
    crate::warn_saved_brighter(crate::written_sequences(project, seq).into_iter().flat_map(|q| &q.video_tracks), report, true);
    warn_lens_export_loss(project, seq, false, report);
    export_shared(project, seq, opts, Default::default(), XmlFormat::Fcp7, report, craft_timeline::fcp7::export_with_report_limit)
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
    fn mxf_audio_streams_export_as_file_wide_channels() {
        use filmcraft_media::AudioStreamInfo;
        let mut b = crate::common::Builder::new("p");
        let spec = crate::common::MediaSpec { audio: Some((48_000, 1)), ..Default::default() };
        let id = b.file_media("a.mxf", "a", "a.mxf", &spec, None);
        let plain = b.file_media("b.wav", "b", "b.wav", &spec, None);
        let stream = |channels| AudioStreamInfo { sample_rate: 48_000, channels, codec: String::new(), bits_per_sample: None };
        let media = b.p.item_mut(id).and_then(|i| i.as_media_mut()).unwrap();
        media.info.container = "MXF OP1a".into();
        media.info.audio_streams = vec![stream(1), stream(2), stream(1)];
        let seq = b.p.new_sequence("s", Default::default(), 0, 4, None);
        let mut clips = Vec::new();
        for (track, (item, audio_stream, source_channels)) in
            [(id, 0, vec![]), (id, 1, vec![]), (id, 1, vec![1]), (id, 2, vec![]), (plain, 0, vec![])].into_iter().enumerate()
        {
            let mut clip = b.clip(item, film::TrackKind::Audio, "c", Tick::ZERO, Tick::from_seconds_f64(1.0), Tick::ZERO);
            clip.audio_stream = audio_stream;
            clip.source_channels = source_channels;
            clips.push(clip.id);
            let seq = b.p.sequence_mut(seq).unwrap();
            if track >= seq.audio_tracks.len() {
                seq.audio_tracks.push(film::Track::new(film::TrackId(100 + track as u64), film::TrackKind::Audio, "A".into()));
            }
            seq.audio_tracks[track].items.push(clip);
        }
        let converted = to_project(&b.p, seq).unwrap();
        let Some(shared::ItemKind::Sequence(out)) = converted.items.get(&shared::ItemId(seq.0)).map(|i| &i.kind) else { panic!("no sequence") };
        let channels: Vec<Vec<u16>> = out.audio_tracks.iter().map(|t| t.items[0].source_channels.clone()).collect();
        // Each stream's channels follow those of the streams before it; a mono stream plays on both sides with one
        // channel; a file that is not a multi-stream MXF keeps its map.
        assert_eq!(channels, [vec![0], vec![1, 2], vec![2], vec![3], vec![]]);
        let Some(shared::ItemKind::Media(m)) = converted.items.get(&shared::ItemId(id.0)).map(|i| &i.kind) else { panic!("no media") };
        assert_eq!(m.info.audio_streams.iter().map(|a| a.channels).collect::<Vec<_>>(), [4]);
        let Some(shared::ItemKind::Media(w)) = converted.items.get(&shared::ItemId(plain.0)).map(|i| &i.kind) else { panic!("no media") };
        assert_eq!(w.info.audio_streams.len(), 1);
    }

    #[test]
    fn mxf_six_channel_tracks_survive_otio_and_the_xml_exports_say_what_they_lose() {
        use filmcraft_media::AudioStreamInfo;
        let mut b = crate::common::Builder::new("p");
        let spec = crate::common::MediaSpec { audio: Some((48_000, 6)), ..Default::default() };
        let id = b.file_media("/m/a.mxf", "a", "/m/a.mxf", &spec, None);
        let stream = |channels| AudioStreamInfo { sample_rate: 48_000, channels, codec: String::new(), bits_per_sample: None };
        let media = b.p.item_mut(id).and_then(|i| i.as_media_mut()).unwrap();
        media.info.container = "MXF OP1a".into();
        media.info.audio_streams = vec![stream(6), stream(2)];
        let seq = b.p.new_sequence("s", Default::default(), 0, 3, None);
        // the six-channel stream with no pick on a 5.1 and on a stereo track, then a pick past the stereo stream's end
        for (track, (audio_stream, pick)) in [(0, vec![]), (0, vec![]), (1, vec![7])].into_iter().enumerate() {
            let mut clip = b.clip(id, film::TrackKind::Audio, "c", Tick::ZERO, Tick::from_seconds_f64(1.0), Tick::ZERO);
            clip.audio_stream = audio_stream;
            clip.source_channels = pick;
            let track = &mut b.p.sequence_mut(seq).unwrap().audio_tracks[track];
            track.items.push(clip);
        }
        b.p.sequence_mut(seq).unwrap().audio_tracks[0].channels = film::AudioChannels::Surround51;

        let read_back = |format| {
            let (bytes, exported) = crate::export(&b.p, seq, format, &Default::default()).unwrap();
            let (back, _) = crate::import_with(&bytes, format, &Default::default()).unwrap();
            (back, exported)
        };
        let raw = |p: &film::Project, seq| p.sequence(seq).unwrap().audio_tracks.iter().map(|t| t.items[0].source_channels.clone()).collect::<Vec<Vec<u16>>>();
        // FCPXML leaves the clip on the 5.1 track with no pick, which plays its first six channels there
        let picks = |p: &film::Project, seq| {
            let mut tracks = raw(p, seq);
            if tracks[0].is_empty() {
                tracks[0] = (0..6).collect();
            }
            tracks
        };
        // Beside the later channel, FCP7 reads channel 1 of the 5.1 clip as a mono pick; FCPXML needs no pick for it.
        let expected: [Vec<u16>; 3] = [(0..6).collect(), (0..6).collect(), vec![6]];
        for (format, carried) in [(crate::Format::Fcp7Xml, Some(2)), (crate::Format::Fcpxml, Some(2)), (crate::Format::Otio, None)] {
            let (back, exported) = read_back(format);
            assert_eq!(picks(&back.project, back.sequences[0]), expected, "{format:?}");
            // what other applications cannot read is said, with the number of clips
            let counts: Vec<u32> = exported.warnings().filter(|w| w.message.contains("FilmCraft filter")).map(|w| w.count).collect();
            assert_eq!(counts, carried.into_iter().collect::<Vec<_>>(), "{exported}");
            assert!(back.project.sequence(back.sequences[0]).unwrap().audio_tracks.iter().all(|t| t.items[0].effect(SOURCE_CHANNELS_EFFECT).is_none()));
        }
        let (back, _) = read_back(crate::Format::Otio);
        assert_eq!(raw(&back.project, back.sequences[0]), expected);
        let streams: Vec<u32> = back.project.items.values().filter_map(|i| i.as_media()).flat_map(|m| &m.info.audio_streams).map(|a| a.channels).collect();
        assert_eq!(streams, [8], "one stream, so the file-wide numbers hold when the file is linked later");
        // Read back and linked, the file is one MXF stream and the clips hold picks: a second export keeps them too.
        let mut again = back.project.clone();
        for m in again.items.values_mut().filter_map(|i| i.as_media_mut()) {
            m.info.container = "MXF OP1a".into();
        }
        for format in [crate::Format::Fcp7Xml, crate::Format::Fcpxml, crate::Format::Otio] {
            let (bytes, _) = crate::export(&again, back.sequences[0], format, &Default::default()).unwrap();
            let (twice, _) = crate::import_with(&bytes, format, &Default::default()).unwrap();
            assert_eq!(picks(&twice.project, twice.sequences[0]), picks(&again, back.sequences[0]), "{format:?}");
        }
    }

    #[test]
    fn unusable_fcpxml_lanes_are_reported() {
        let mut report = crate::Report::default();
        report_unusable_fcpxml_lanes(
            r#"<asset-clip lane="1.5"/><ref-clip lane='99999999999'/><asset-clip lane="x"/><asset-clip lane="1"/><title plane="x"/>"#,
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
        report_unusable_fcpxml_lanes(r#"<title name="lane=x"/><!-- lane="x" --><clip foo-lane="x"/>"#, &mut report);
        assert!(!report.has_warnings(), "{report}");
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
            analysis: None,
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
    fn otio_import_preserves_plain_clip_timing() {
        let doc = r#"{"OTIO_SCHEMA":"Timeline.1","name":"T","tracks":{"OTIO_SCHEMA":"Stack.1","children":[{"OTIO_SCHEMA":"Track.1","kind":"Video","children":[{"OTIO_SCHEMA":"Clip.2","name":"A","source_range":{"OTIO_SCHEMA":"TimeRange.1","start_time":{"OTIO_SCHEMA":"RationalTime.1","rate":24,"value":12},"duration":{"OTIO_SCHEMA":"RationalTime.1","rate":24,"value":48}},"media_references":{"DEFAULT_MEDIA":{"OTIO_SCHEMA":"ExternalReference.1","target_url":"file:///tmp/a.mov"}},"active_media_reference_key":"DEFAULT_MEDIA"}]}]}}"#;
        let imported = import_otio(doc, &crate::ImportOptions::default(), &mut crate::Report::default()).unwrap();
        let clip = &imported.project.sequence(imported.sequences[0]).unwrap().video_tracks[0].items[0];
        let rate = filmcraft_time::FrameRate::FPS_24;
        assert_eq!(clip.start, Tick::ZERO);
        assert_eq!(clip.duration, rate.tick_of(48));
        assert_eq!(clip.source_in, rate.tick_of(12));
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
    fn fcp7_import_preserves_plain_clip_timing() {
        let doc = r#"<xmeml version="4"><sequence id="s"><name>S</name><rate><timebase>24</timebase></rate><media><video><track><clipitem id="c"><name>A</name><start>0</start><end>48</end><in>12</in><out>60</out><file id="f"><name>a.mov</name><pathurl>file:///tmp/a.mov</pathurl><media><video/></media></file></clipitem></track></video></media></sequence></xmeml>"#;
        let imported = import_fcp7(doc, &crate::ImportOptions::default(), &mut crate::Report::default()).unwrap();
        let clip = &imported.project.sequence(imported.sequences[0]).unwrap().video_tracks[0].items[0];
        let rate = filmcraft_time::FrameRate::FPS_24;
        assert_eq!(clip.start, Tick::ZERO);
        assert_eq!(clip.duration, rate.tick_of(48));
        assert_eq!(clip.source_in, rate.tick_of(12));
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
