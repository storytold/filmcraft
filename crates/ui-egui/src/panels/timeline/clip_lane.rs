//! The parameter a clip's line shows (#2213): an audio clip shows its Volume and a video clip nothing until the clip
//! menu's Clip Keyframes picks another parameter of one of the clip's effects.
//!
//! A choice is kept by clip id in `TimelineView::clip_lanes` as `<effect id>#<n>/<parameter id>`, the `n`-th effect of
//! that kind on the clip from 0. It is a view setting: not saved with the project and no undo step.

use filmcraft_project::{ClipId, EffectDef, Param, ParamDef, ParamKind, TrackItem};
use filmcraft_time::Tick;
use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::panels::effect_controls::rows::param_label;
use crate::panels::mixer::{FADER_RANGE, FADER_SCALE};
use crate::state::TimelineView;

/// How far (in line heights) a drag may be from where a value is drawn and still leave the value as it is.
const REST: f32 = 1e-4;

/// Where a value stands on the line: a level in dB on the scale of the faders, any other parameter evenly over the
/// range of its slider.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Scale {
    fader: bool,
    /// The values at the bottom and the top of the line.
    shown: (f64, f64),
    /// The values the parameter can take.
    limits: (f64, f64),
}

/// The scale of a parameter that a line can show: a number or an angle that can have keyframes.
fn scale_of(effect: &EffectDef, param: &ParamDef) -> Option<Scale> {
    let scale = match param.kind {
        _ if !param.animatable => return None,
        ParamKind::Float { min, max, .. } if matches!(effect.id, "volume" | "channel_volume") => {
            let (floor, top) = (*FADER_RANGE.start(), *FADER_RANGE.end());
            Scale { fader: true, shown: (floor, top), limits: (min.max(floor), max.min(top)) }
        }
        ParamKind::Float { min, max, soft_min, soft_max, .. } => Scale { fader: false, shown: (soft_min, soft_max), limits: (min, max) },
        // a turn each way; Effect Controls takes up to 100 of them
        ParamKind::Angle => Scale { fader: false, shown: (-360.0, 360.0), limits: (-36_000.0, 36_000.0) },
        _ => return None,
    };
    (scale.shown.0 < scale.shown.1).then_some(scale)
}

/// One parameter of a clip that its line can show.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Lane {
    /// The effect's index on the clip, as the engine's commands take it.
    pub index: usize,
    /// Which effect of its kind on the clip it is, from 0.
    pub nth: usize,
    pub effect: &'static EffectDef,
    pub param: &'static ParamDef,
    scale: Scale,
}

impl Lane {
    /// The key of the effect: `<effect id>#<n>`.
    pub(crate) fn effect_key(&self) -> String {
        format!("{}#{}", self.effect.id, self.nth)
    }

    /// The key a choice of this parameter is kept by.
    pub(crate) fn key(&self) -> String {
        format!("{}/{}", self.effect_key(), self.param.id)
    }

    /// Whether this is the clip's Volume, the line of an audio clip nothing was picked for.
    pub(crate) fn is_volume(&self) -> bool {
        self.effect.id == "volume" && self.nth == 0 && self.param.id == "level"
    }

    /// The accessible name of the line.
    pub(crate) fn name(&self) -> String {
        if self.is_volume() { tl!("Volume").to_owned() } else { param_label(self.param) }
    }

    /// The parameter on `it`.
    pub(crate) fn of<'a>(&self, it: &'a TrackItem) -> Option<&'a Param> {
        it.effects.get(self.index)?.param(self.param.id)
    }

    /// The value the clip plays at timeline time `t`.
    pub(crate) fn value_at(&self, it: &TrackItem, t: Tick) -> f64 {
        self.of(it).map_or(0.0, |p| p.f64_at(it.effect_time_at(t)))
    }

    /// The position (0 bottom to 1 top) of `value`; one that is not a number sits at the bottom.
    pub(crate) fn position(&self, value: f64) -> f32 {
        let (lo, hi) = self.scale.shown;
        let p = if self.scale.fader { FADER_SCALE.position(&FADER_RANGE, value) } else { (value - lo) / (hi - lo) } as f32;
        if p.is_finite() { p.clamp(0.0, 1.0) } else { 0.0 }
    }

    /// The value at `position`.
    pub(crate) fn value(&self, position: f32) -> f64 {
        let (p, (lo, hi)) = (f64::from(position), self.scale.shown);
        self.clamp(if self.scale.fader { FADER_SCALE.value_at(&FADER_RANGE, p) } else { lo + p * (hi - lo) })
    }

    /// The value a drag of `was` to `position` sets: `was` itself while the drag has not left the height it is drawn
    /// at. A value past the end of the line is drawn on that end, and moving its keyframe in time must not cut it off.
    pub(crate) fn dragged(&self, was: f64, position: f32) -> f64 {
        if (self.position(was) - position).abs() < REST { was } else { self.value(position) }
    }

    /// The value of a keyframe added at `position` where the clip plays `now`: a value past the end of the line has no
    /// height of its own, so its keyframe takes it as it is.
    pub(crate) fn added(&self, now: f64, position: f32) -> f64 {
        let (lo, hi) = self.scale.shown;
        if !self.scale.fader && now.is_finite() && !(lo..=hi).contains(&now) { self.clamp(now) } else { self.value(position) }
    }

    /// `value` within what the parameter can take.
    pub(crate) fn clamp(&self, value: f64) -> f64 {
        value.clamp(self.scale.limits.0, self.scale.limits.1)
    }

    /// `value` as the drag tip reads it: `None` for a level, which reads as the faders do.
    pub(crate) fn text(&self, value: f64) -> Option<String> {
        match self.param.kind {
            _ if self.scale.fader => None,
            ParamKind::Float { unit, decimals, .. } => Some(format!("{value:.*}{unit}", usize::from(decimals))),
            _ => Some(format!("{value:.1}°")),
        }
    }
}

/// Every parameter of `it` that its line can show, in the order of its effects.
pub(super) fn lanes(it: &TrackItem) -> Vec<Lane> {
    let mut out = Vec::new();
    for (index, e) in it.effects.iter().enumerate() {
        let Some(effect) = e.def() else { continue };
        let nth = it.effects[..index].iter().filter(|o| o.effect == e.effect).count();
        let shown = effect.params.iter().filter(|p| e.param(p.id).is_some());
        out.extend(shown.filter_map(|param| Some(Lane { index, nth, effect, param, scale: scale_of(effect, param)? })));
    }
    out
}

/// The parameter `key` names on `it`; `None` when the clip has no such effect or parameter, or no line can show it.
fn named(it: &TrackItem, key: &str) -> Option<Lane> {
    let (effect, param) = key.split_once('/')?;
    let (id, nth) = effect.split_once('#')?;
    let nth: usize = nth.parse().ok()?;
    let (index, e) = it.effects.iter().enumerate().filter(|(_, e)| e.effect == id).nth(nth)?;
    e.param(param)?;
    let effect = e.def()?;
    let param = effect.params.iter().find(|p| p.id == param)?;
    Some(Lane { index, nth, effect, param, scale: scale_of(effect, param)? })
}

/// What the line of `it` shows while nothing is picked: the Volume of a clip that has one.
pub(crate) fn usual(it: &TrackItem) -> Option<Lane> {
    named(it, "volume#0/level")
}

/// What the line of `it` shows: the picked parameter while the clip has it, else [`usual`].
pub(crate) fn lane_of(view: &TimelineView, it: &TrackItem) -> Option<Lane> {
    view.clip_lanes.get(&it.id.0).and_then(|key| named(it, key)).or_else(|| usual(it))
}

/// The clip `clip` of the active sequence and what its line shows.
pub(super) fn item_lane(app: &FilmcraftApp, clip: ClipId) -> Option<(&TrackItem, Lane)> {
    let (_, it) = app.session.active_sequence()?.find_item(clip)?;
    Some((it, lane_of(&app.ui.timeline, it)?))
}

/// Forgets the choices made in another project, whose clips can have the ids of this one's.
pub(super) fn keep_for_document(app: &mut FilmcraftApp) {
    let epoch = app.session.document_epoch;
    if std::mem::replace(&mut app.tl.lanes_epoch, epoch) != epoch {
        app.ui.timeline.clip_lanes.clear();
    }
}

/// `timeline.clipKeyframes`: the lines of `clips` (else the selected ones) show the parameter `param` names, on the
/// clips that have it, or with `null` what they usually show. Answers the clips it changed or found that way.
pub(crate) fn choose(app: &mut FilmcraftApp, params: &Value) -> Result<Value, String> {
    let key = match params.get("param") {
        Some(Value::Null) => None,
        Some(Value::String(key)) => Some(key.as_str()),
        _ => return Err("timeline.clipKeyframes needs a `param`: `<effect id>#<n>/<parameter id>`, or null".into()),
    };
    let clips: Vec<ClipId> = match params.get("clips") {
        None | Some(Value::Null) => app.session.state.selection.clone(),
        Some(Value::Array(ids)) => {
            ids.iter().map(|id| id.as_u64().map(ClipId)).collect::<Option<_>>().ok_or("timeline.clipKeyframes: `clips` must be clip ids")?
        }
        Some(_) => return Err("timeline.clipKeyframes: `clips` must be a list of clip ids".into()),
    };
    keep_for_document(app);
    let seq = app.session.active_sequence().ok_or("there is no active sequence")?;
    let shown: Vec<(u64, Option<String>)> = clips
        .iter()
        .filter_map(|clip| seq.find_item(*clip).map(|(_, it)| it))
        .filter_map(|it| match key {
            None => Some((it.id.0, None)),
            Some(key) => named(it, key).map(|lane| (it.id.0, (!lane.is_volume()).then(|| lane.key()))),
        })
        .collect();
    if shown.is_empty() {
        return Err(match key {
            Some(key) => format!("no clip has a parameter `{key}` that a line can show"),
            None => "no such clip in the active sequence".into(),
        });
    }
    let ids: Vec<u64> = shown.iter().map(|(clip, _)| *clip).collect();
    let picked = &mut app.ui.timeline.clip_lanes;
    for (clip, lane) in shown {
        match lane {
            Some(lane) => picked.insert(clip, lane),
            None => picked.remove(&clip),
        };
    }
    Ok(json!({"clips": ids}))
}

#[cfg(test)]
mod tests {
    use filmcraft_project::ParamValue;
    use filmcraft_project::effect::{find_effect, intrinsic_audio, intrinsic_video};

    use super::*;

    fn app() -> FilmcraftApp {
        let mut s = filmcraft_engine::Session::default();
        s.execute("file.openDemoProject", json!({})).unwrap();
        FilmcraftApp::new(s, &egui::Context::default())
    }

    fn item(effects: Vec<filmcraft_project::EffectInstance>) -> TrackItem {
        let mut it = app().session.active_sequence().unwrap().video_tracks[0].items[0].clone();
        it.effects = effects;
        it
    }

    fn keys(it: &TrackItem) -> Vec<String> {
        lanes(it).iter().map(Lane::key).collect()
    }

    #[test]
    fn a_clip_offers_the_numbers_of_its_effects_that_take_keyframes() {
        let motion = ["scale", "scale_width", "rotation", "anti_flicker"].map(|p| format!("motion#0/{p}"));
        let mut video = item(intrinsic_video());
        assert_eq!(keys(&video), [&motion[..], &["opacity#0/opacity".to_owned(), "time_remap#0/speed".to_owned()]].concat());
        assert_eq!(keys(&item(intrinsic_audio())), ["volume#0/level", "channel_volume#0/left", "channel_volume#0/right", "panner#0/balance"]);
        // two effects of a kind are told apart
        let tint = find_effect("tint").unwrap();
        video.effects = vec![tint.instance(), tint.instance()];
        assert_eq!(keys(&video), ["tint#0/amount", "tint#1/amount"]);
        for lane in lanes(&video) {
            let found = named(&video, &lane.key()).unwrap();
            assert_eq!((found.index, found.key()), (lane.index, lane.key()));
        }
    }

    /// A choice whose effect or parameter is gone falls back to what the clip usually shows, whatever else the clip has.
    #[test]
    fn a_choice_the_clip_no_longer_has_falls_back_to_the_usual_line() {
        let (mut audio, video) = (item(intrinsic_audio()), item(intrinsic_video()));
        let mut view = TimelineView::default();
        let shown = |view: &TimelineView, it: &TrackItem| lane_of(view, it).map(|l| l.key());
        assert_eq!((shown(&view, &audio).as_deref(), shown(&view, &video)), (Some("volume#0/level"), None));
        for stale in ["panner#1/balance", "panner#0/gone", "volume#0/bypass", "opacity#0/opacity", "panner", ""] {
            view.clip_lanes.insert(audio.id.0, stale.to_owned());
            assert_eq!(shown(&view, &audio).as_deref(), Some("volume#0/level"), "{stale:?}");
        }
        view.clip_lanes.insert(audio.id.0, "panner#0/balance".to_owned());
        assert_eq!(shown(&view, &audio).as_deref(), Some("panner#0/balance"));
        // a sparse project can lack the parameter of an effect it has
        audio.effect_mut("panner").unwrap().params.clear();
        assert_eq!(shown(&view, &audio).as_deref(), Some("volume#0/level"));
    }

    #[test]
    fn a_value_past_the_end_of_the_line_is_kept_until_it_is_dragged_away() {
        let it = item(intrinsic_video());
        let scale = named(&it, "motion#0/scale").unwrap();
        assert_eq!((scale.position(0.0), scale.position(50.0), scale.position(150.0)), (0.0, 0.5, 1.0));
        assert_eq!(scale.dragged(150.0, 1.0), 150.0);
        assert_eq!(scale.dragged(150.0, 0.5), 50.0);
        assert_eq!((scale.added(150.0, 0.99), scale.added(100.0, 0.5)), (150.0, 50.0));
        assert_eq!(scale.position(f64::NAN), 0.0);
        let turn = named(&it, "motion#0/rotation").unwrap();
        assert_eq!((turn.position(0.0), turn.value(0.75), turn.text(90.0).as_deref()), (0.5, 180.0, Some("90.0°")));
        assert_eq!(named(&it, "opacity#0/opacity").unwrap().text(50.0).as_deref(), Some("50.0%"));
    }

    #[test]
    fn levels_use_the_scale_of_the_faders_within_their_own_range() {
        let it = item(intrinsic_audio());
        let (volume, left) = (usual(&it).unwrap(), named(&it, "channel_volume#0/left").unwrap());
        assert_eq!(volume.position(0.0), left.position(0.0));
        assert_eq!((volume.value(1.0), left.value(1.0)), (15.0, 6.0));
        assert_eq!((volume.value(0.0), left.value(0.0)), (*FADER_RANGE.start(), *FADER_RANGE.start()));
    }

    /// A pick reaches the clips that have the parameter and leaves the others' lines alone.
    #[test]
    fn a_pick_reaches_only_the_clips_that_have_the_parameter() {
        let mut app = app();
        let seq = app.session.active_sequence().unwrap();
        let (video, audio) = (seq.video_tracks[0].items[0].id.0, seq.audio_tracks[0].items[0].id.0);
        let both = |param: Value| json!({"clips": [video, audio], "param": param});
        assert_eq!(choose(&mut app, &both(json!("opacity#0/opacity"))), Ok(json!({"clips": [video]})));
        assert_eq!(choose(&mut app, &both(json!("panner#0/balance"))), Ok(json!({"clips": [audio]})));
        let lanes = |app: &FilmcraftApp| app.ui.timeline.clip_lanes.iter().map(|(c, l)| (*c, l.clone())).collect::<std::collections::HashMap<_, _>>();
        let picked = [(video, "opacity#0/opacity".to_owned()), (audio, "panner#0/balance".to_owned())];
        assert_eq!(lanes(&app), picked.clone().into());
        assert!(choose(&mut app, &both(json!("motion#0/position"))).is_err(), "a point is no line");
        assert!(choose(&mut app, &json!({"clips": [video]})).is_err(), "`param` is needed");
        assert_eq!(lanes(&app), picked.into());
        // Volume is what an audio clip usually shows
        assert!(choose(&mut app, &both(json!("volume#0/level"))).is_ok());
        assert!(choose(&mut app, &both(Value::Null)).is_ok());
        assert!(lanes(&app).is_empty());
    }

    /// Another project's clips can have the same ids.
    #[test]
    fn another_project_starts_without_choices() {
        let mut app = app();
        let clip = app.session.active_sequence().unwrap().video_tracks[0].items[0].id.0;
        let opacity = json!({"clips": [clip], "param": "opacity#0/opacity"});
        choose(&mut app, &opacity).unwrap();
        keep_for_document(&mut app);
        assert!(!app.ui.timeline.clip_lanes.is_empty(), "the same project");
        app.session.execute("file.openDemoProject", json!({})).unwrap();
        keep_for_document(&mut app);
        assert!(app.ui.timeline.clip_lanes.is_empty());
    }

    /// An animated Opacity gives the line its keys at the values' heights.
    #[test]
    fn a_picked_parameter_gives_the_line_its_keyframes() {
        let mut it = item(intrinsic_video());
        let (from, to) = (it.source_in, it.source_time_at(it.start + Tick(it.duration.0 / 2)));
        let p = it.effect_mut("opacity").unwrap().param_mut("opacity").unwrap();
        p.put_keyframe(from, ParamValue::Float(100.0));
        p.put_keyframe(to, ParamValue::Float(25.0));
        let lane = named(&it, "opacity#0/opacity").unwrap();
        let line = crate::panels::timeline_volume::clip_line(&it, &lane).unwrap();
        assert_eq!(line.keys.iter().map(|k| k.position).collect::<Vec<_>>(), [1.0, 0.25]);
        assert_eq!(line.key, format!("timeline.clip.{}.keyframes", it.id.0));
        assert_eq!(line.points.last().map(|p| p.1), Some(0.25));
    }
}
