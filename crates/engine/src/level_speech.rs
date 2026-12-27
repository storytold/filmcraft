//! Level Speech (`clip.levelSpeech`): moves each selected speech clip to one loudness.
//!
//! The command measures what each clip plays into its track (clip gain, clip effects, Volume,
//! Channel Volume and Panner: the mixer's own clip path, [`filmcraft_render::audio::track_input`])
//! and writes ordinary clip gain as one undo step. With a strength above 0 it also evens out the
//! phrases inside each clip with ordinary Volume keyframes. Nothing else is stored, so the result
//! can be seen (the waveform height, the Volume line, and the rows of a dry run) and changed
//! afterwards with Audio Gain and the keyframes.
//!
//! The reading goes by the Mix of the sequence ([`Reading`]). In a stereo sequence a clip is read as the two
//! sides it sends to the Mix, so its row reads what the Mix meter reads for the clip alone: a one-channel clip on
//! a Standard track plays on both sides and reads about 3 LU above its file, and on a Mono track the centre of
//! the pan law takes those 3 dB off again. In a mono sequence a clip counts as one channel, the way Loudness
//! Auto-Match counts ([`crate::essential_sound::clip_loudness`]). The track's input map is counted, as the mixer
//! applies it first; the track's fader, its pan away from the centre, its effects, mute and solo, audio transitions
//! and the Mix's own fader are not counted.
//!
//! The values of a run can come from a preset by name (`preset`): a built-in target, or one the user saved with
//! `clip.levelSpeech.savePreset`. Saved presets live in the preferences ([`crate::autosave::LevelSpeechPrefs`]).

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use serde_json::{Value, json};

use filmcraft_audio_dsp::{LoudnessMeter, speech_level};
use filmcraft_project::{AudioChannels, AudioType, ClipId, InputMap, ParamKind, ParamValue, Project, Track, TrackItem};
use filmcraft_render::SourceProvider;
use filmcraft_time::Tick;

use crate::autosave::LevelSpeechPreset;
use crate::commands::{CommandSpec, NamedKeys, always, bad, bool_p, has_seq};
use crate::transcript::KeepEarlierDeferral;
use crate::{EngineError, Result, Session};

const CMD: &str = "clip.levelSpeech";
const PRESETS_CMD: &str = "clip.levelSpeech.presets";
const SAVE_PRESET_CMD: &str = "clip.levelSpeech.savePreset";
const DELETE_PRESET_CMD: &str = "clip.levelSpeech.deletePreset";
const UNDO_LABEL: &str = "Level Speech";

/// The built-in presets: a name that says what the target is for, and the target (LUFS).
const BUILT_IN_PRESETS: &[(&str, f64)] = &[("Online Video (-14 LUFS)", -14.0), ("Podcast (-16 LUFS)", -16.0), ("Broadcast (-23 LUFS)", -23.0)];
/// The most presets of the user that are listed and kept: a preferences file is not trusted to hold a sane list.
pub(crate) const MAX_USER_PRESETS: usize = 50;
/// The longest preset name, in characters.
pub(crate) const MAX_PRESET_NAME: usize = 64;

/// The targets the command takes (LUFS): wide enough for broadcast and for online video, and
/// narrow enough that a slip of the hand is refused.
const TARGET_MIN_LUFS: f64 = -40.0;
const TARGET_MAX_LUFS: f64 = -5.0;
/// A boost never lifts the clip's true peak over this (dBTP): one decibel of room for the limiter
/// and the encoder that come after.
pub(crate) const PEAK_CEILING_DB: f64 = -1.0;
/// The most a clip is turned up: more than this lifts room noise into hearing.
pub(crate) const MAX_BOOST_DB: f64 = 20.0;
/// Under this level (LUFS) a clip holds no speech worth levelling.
pub(crate) const SPEECH_FLOOR_LUFS: f64 = -50.0;
/// A clip this far (LU) under the middle clip of the run holds a breath or room noise, not a sentence.
pub(crate) const QUIET_CLIP_LU: f64 = 20.0;
/// The most Volume keyframes one clip gets: more is a recording far longer than a sentence.
pub(crate) const MAX_KEYFRAMES: usize = 2000;
/// The most audio one run measures, in seconds: the command runs while the window waits.
pub(crate) const MAX_RUN_S: f64 = 3600.0;
/// A change under this (dB) cannot be heard: the clip is at the target already.
pub(crate) const NO_CHANGE_DB: f64 = 0.05;
/// Clip gain is kept inside what Audio Gain takes.
const GAIN_LIMIT_DB: f64 = 96.0;
/// Level envelope hop and window, as Generate Ducking builds its envelope: 10 ms hops, mean power
/// over 5 hops.
const HOP_S: f64 = 0.01;
const WINDOW_HOPS: usize = 5;

/// What the run was asked for.
struct Ask {
    target: f64,
    /// 0 to 100: how far each phrase moves towards the clip's own speech level.
    strength: f64,
    /// Replace Volume keyframes that are already there.
    replace: bool,
}

/// One preset: a built-in one sets the target only, one of the user all three values of the dialog.
struct Preset {
    name: String,
    target: f64,
    /// Strength and replace keyframes; `None` for a built-in preset, which leaves them as they are.
    rest: Option<(f64, bool)>,
}

/// The presets: the built-in ones, then the user's ([`usable_presets`]).
fn presets(s: &Session) -> Vec<Preset> {
    let mut all: Vec<Preset> = BUILT_IN_PRESETS.iter().map(|(name, target)| Preset { name: (*name).to_string(), target: *target, rest: None }).collect();
    all.extend(usable_presets(&s.prefs.level_speech.user_presets).into_iter().map(|x| Preset {
        name: x.name,
        target: x.target,
        rest: Some((x.strength, x.replace_keyframes)),
    }));
    all
}

/// Of the user's saved presets, the ones that are used. A preferences file may be edited by hand or damaged, so only
/// entries with a usable name (not empty, not too long, no built-in name, not there already) and a target that is a
/// number are kept, at most [`MAX_USER_PRESETS`], with their values inside what the command takes. The preferences
/// keep no others, whichever way they are written ([`crate::autosave::Preferences`] clamps with it).
pub(crate) fn usable_presets(saved: &[LevelSpeechPreset]) -> Vec<LevelSpeechPreset> {
    let mut out: Vec<LevelSpeechPreset> = Vec::new();
    for x in saved {
        if out.len() >= MAX_USER_PRESETS {
            break;
        }
        let name = x.name.trim();
        let usable = !name.is_empty() && name.chars().count() <= MAX_PRESET_NAME && x.target.is_finite();
        if !usable || BUILT_IN_PRESETS.iter().any(|(built_in, _)| same_name(built_in, name)) || out.iter().any(|p| same_name(&p.name, name)) {
            continue;
        }
        out.push(LevelSpeechPreset {
            name: name.to_string(),
            target: x.target.clamp(TARGET_MIN_LUFS, TARGET_MAX_LUFS),
            strength: if x.strength.is_finite() { x.strength.clamp(0.0, 100.0) } else { 0.0 },
            replace_keyframes: x.replace_keyframes,
        });
    }
    out
}

/// Preset names are one name whatever their case.
fn same_name(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// The preset named by `preset`, when one is named.
fn preset_p(s: &Session, p: &Value) -> Result<Option<Preset>> {
    match p.get("preset") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let name = v.as_str().map(str::trim).ok_or_else(|| bad(CMD, "`preset` must be the name of a preset"))?;
            presets(s)
                .into_iter()
                .find(|x| same_name(&x.name, name))
                .map(Some)
                .ok_or_else(|| bad(CMD, format!("no preset `{name}` (`{PRESETS_CMD}` lists them)")))
        }
    }
}

/// The target loudness: `target`, else the preset's, else the Dialogue target of the preferences.
fn target_p(cmd: &'static str, p: &Value) -> Result<Option<f64>> {
    match p.get("target") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_f64()
            .filter(|t| (TARGET_MIN_LUFS..=TARGET_MAX_LUFS).contains(t))
            .map(Some)
            .ok_or_else(|| bad(cmd, format!("`target` must be a number from {TARGET_MIN_LUFS} to {TARGET_MAX_LUFS} (LUFS)"))),
    }
}

/// How strongly to even out the phrases inside each clip: `strength`, 0 to 100.
fn strength_p(cmd: &'static str, p: &Value) -> Result<Option<f64>> {
    match p.get("strength") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_f64().filter(|x| (0.0..=100.0).contains(x)).map(Some).ok_or_else(|| bad(cmd, "`strength` must be a number from 0 to 100 (%)")),
    }
}

/// `replaceKeyframes`, when it is there: a boolean and nothing else.
fn replace_p(cmd: &'static str, p: &Value) -> Result<Option<bool>> {
    match p.get("replaceKeyframes") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_bool().map(Some).ok_or_else(|| bad(cmd, "`replaceKeyframes` must be true or false")),
    }
}

/// What the run is asked for: each value as the call names it, else as the named preset has it, else the default
/// (the Dialogue target of the preferences, strength 0, keyframes kept).
fn ask_p(s: &Session, p: &Value) -> Result<Ask> {
    let preset = preset_p(s, p)?;
    let rest = preset.as_ref().and_then(|x| x.rest);
    let target = match target_p(CMD, p)?.or(preset.as_ref().map(|x| x.target)) {
        Some(target) => target,
        None => {
            let pref = s.prefs.audio.loudness_target(AudioType::Dialogue);
            if pref.is_finite() { pref.clamp(TARGET_MIN_LUFS, TARGET_MAX_LUFS) } else { -23.0 }
        }
    };
    Ok(Ask { target, strength: strength_p(CMD, p)?.or(rest.map(|r| r.0)).unwrap_or(0.0), replace: replace_p(CMD, p)?.or(rest.map(|r| r.1)).unwrap_or(false) })
}

/// `clip.levelSpeech.presets`: every preset, the built-in ones first.
fn list_presets(s: &mut Session, _: &Value) -> Result<Value> {
    let rows: Vec<Value> = presets(s)
        .into_iter()
        .map(|x| match x.rest {
            Some((strength, replace)) => json!({"name": x.name, "target": x.target, "strength": strength, "replaceKeyframes": replace, "builtIn": false}),
            None => json!({"name": x.name, "target": x.target, "builtIn": true}),
        })
        .collect();
    Ok(json!({"presets": rows}))
}

/// `clip.levelSpeech.savePreset`: keeps the three values under `name` in the preferences; a preset of the user with
/// that name is replaced. With `replaces` it renames that preset of the user in the same write, so a full list can be
/// renamed. The project is not touched.
fn save_preset(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = SAVE_PRESET_CMD;
    let name = p.get("name").and_then(Value::as_str).map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| bad(cmd, "need `name`"))?.to_string();
    if name.chars().count() > MAX_PRESET_NAME {
        return Err(bad(cmd, format!("a preset name has at most {MAX_PRESET_NAME} characters")));
    }
    if name.chars().any(char::is_control) {
        return Err(bad(cmd, "a preset name is one line of text"));
    }
    if BUILT_IN_PRESETS.iter().any(|(built_in, _)| same_name(built_in, &name)) {
        return Err(bad(cmd, format!("`{name}` is a built-in preset name")));
    }
    let replaces = match p.get("replaces") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_str().map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| bad(cmd, "`replaces` must be the name of a preset"))?.to_string()),
    };
    let target = target_p(cmd, p)?.ok_or_else(|| bad(cmd, "need `target` (LUFS)"))?;
    let strength = strength_p(cmd, p)?.unwrap_or(0.0);
    let replace_keyframes = replace_p(cmd, p)?.unwrap_or(false);
    // what stays of the list is what is listed: entries a damaged file held beside them are dropped with this save
    let listed = usable_presets(&s.prefs.level_speech.user_presets);
    if let Some(old) = &replaces
        && !listed.iter().any(|x| same_name(&x.name, old))
    {
        return Err(bad(cmd, format!("no preset `{old}` of the user")));
    }
    let mut kept: Vec<LevelSpeechPreset> =
        listed.into_iter().filter(|x| !same_name(&x.name, &name) && !replaces.as_deref().is_some_and(|old| same_name(&x.name, old))).collect();
    if kept.len() >= MAX_USER_PRESETS {
        return Err(bad(cmd, format!("at most {MAX_USER_PRESETS} presets can be saved; delete one first")));
    }
    kept.push(LevelSpeechPreset { name: name.clone(), target, strength, replace_keyframes });
    store_presets(s, kept)?;
    Ok(json!({"saved": name, "replaced": replaces, "target": target, "strength": strength, "replaceKeyframes": replace_keyframes}))
}

/// `clip.levelSpeech.deletePreset`: removes a preset of the user.
fn delete_preset(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = DELETE_PRESET_CMD;
    let name = p.get("name").and_then(Value::as_str).map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| bad(cmd, "need `name`"))?.to_string();
    if BUILT_IN_PRESETS.iter().any(|(built_in, _)| same_name(built_in, &name)) {
        return Err(bad(cmd, format!("`{name}` is a built-in preset and cannot be deleted")));
    }
    let mut list = s.prefs.level_speech.user_presets.clone();
    let before = list.len();
    list.retain(|x| !same_name(x.name.trim(), &name));
    if list.len() == before {
        return Err(bad(cmd, format!("no preset `{name}`")));
    }
    store_presets(s, list)?;
    Ok(json!({"deleted": name}))
}

/// Writes the user's presets to the preferences. When the preferences file cannot be written the list stays as it
/// was, so what the commands and the dialog list is what the file holds.
fn store_presets(s: &mut Session, list: Vec<LevelSpeechPreset>) -> Result<()> {
    let before = s.prefs.level_speech.clone();
    let mut prefs = s.prefs.clone();
    prefs.level_speech.user_presets = list;
    s.set_prefs(prefs).map_err(|e| {
        s.prefs.level_speech = before;
        EngineError::Other(format!("saving preferences: {e}"))
    })
}

/// Whether the clip plays one source channel on both sides; `None` when it has no sound to
/// measure (no source, media that is offline, no such audio stream).
fn one_channel(item: &TrackItem, sources: &dyn SourceProvider) -> Option<bool> {
    let src = sources.source(item.item)?;
    if src.is_offline_slate() || !src.info().has_audio() {
        return None;
    }
    filmcraft_render::audio::clip_is_mono(item, sources)
}

/// What was heard of the clips of one project. The dialog asks for the plan again at every change
/// of a field, and a clip sounds the same until the project changes: it is listened to once. The
/// run that writes goes by it too, so OK writes the plan the dialog showed without listening again;
/// its edit makes a new project, and what was heard of the old one is dropped at the next run.
#[derive(Default)]
pub struct Heard {
    /// The project the levels were heard in: named, not kept.
    project: std::sync::Weak<Project>,
    /// By everything the render reads of a clip (see [`Ear::listen`]).
    levels: HashMap<String, Listened>,
}

/// What was heard of one clip.
enum Listened {
    /// Its level and envelope; `None` when there is nothing to measure.
    Whole(Option<(Level, Vec<f32>)>),
    /// Its first part: the rest was still loading.
    Part(Box<Part>),
}

/// A clip measured up to a point. The next run goes on from there: the browser keeps only so much of its files, and a
/// clip with more sound than that is never there as a whole.
struct Part {
    meter: LoudnessMeter,
    /// The mean power per [`HOP_S`], where an envelope is asked for.
    power: Vec<f64>,
    /// The first sample of the sequence that is not measured yet.
    pos: i64,
    /// Where an earlier run had to stop.
    stopped: Option<i64>,
    /// How many seconds after a missing one are asked for with it.
    ahead: i64,
}

/// The seconds [`Part::ahead`] starts with, and the most it grows to.
const AHEAD_S: i64 = 8;
const MAX_AHEAD_S: i64 = 64;

impl Part {
    /// The sound at `pos` is missing: how far to ask for more. Further each time the measuring got on, and less when it
    /// did not: then what was asked for can have pushed out of the reader what is needed first.
    fn stop(&mut self) -> i64 {
        self.ahead = match self.stopped {
            None => AHEAD_S,
            Some(before) if self.pos > before => (self.ahead * 2).clamp(1, MAX_AHEAD_S),
            Some(_) => self.ahead / 2,
        };
        self.stopped = Some(self.pos);
        self.ahead
    }
}

impl Heard {
    /// How many renders are remembered.
    pub fn len(&self) -> usize {
        self.levels.len()
    }

    pub fn is_empty(&self) -> bool {
        self.levels.is_empty()
    }

    /// What was heard in `project`: nothing when it is another project than the one remembered,
    /// and nothing more than [`MAX_HEARD`] renders.
    fn of(self, project: &Arc<Project>) -> HashMap<String, Listened> {
        let same = self.project.strong_count() > 0 && std::ptr::eq(self.project.as_ptr(), Arc::as_ptr(project));
        if same && self.levels.len() <= MAX_HEARD { self.levels } else { HashMap::new() }
    }
}

/// The shortest clip that has a loudness value: one gating block of BS.1770 (400 ms).
const MIN_CLIP_S: f64 = 0.4;

/// The most renders [`Heard`] keeps before it starts over.
const MAX_HEARD: usize = 4096;

#[cfg(test)]
thread_local! {
    /// How often a clip was rendered on this thread, for the tests of what is listened to again.
    pub(crate) static RENDERS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// What a clip plays into its track.
#[derive(Clone)]
struct Level {
    /// BS.1770 integrated loudness.
    lufs: f64,
    /// True peak, dBTP.
    peak_db: f64,
}

/// How the clips of a sequence are read: it goes by the sequence's Mix.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reading {
    /// A stereo Mix (and an adaptive one, which plays as stereo): the two sides a clip sends to the Mix, so a row
    /// reads what the Mix meter reads for the clip alone.
    Stereo,
    /// A mono Mix: a clip counts as one channel.
    Mono,
}

impl Reading {
    fn of(master: AudioChannels) -> Self {
        if master == AudioChannels::Mono { Reading::Mono } else { Reading::Stereo }
    }

    /// The name the rows of a run give it (`measuredAs`).
    fn id(self) -> &'static str {
        match self {
            Reading::Stereo => "stereo",
            Reading::Mono => "mono",
        }
    }
}

/// How one clip is listened to: alone on a copy of its track, through the mixer's clip path.
struct Ear<'a> {
    project: &'a Project,
    track: &'a Track,
    sr: u32,
    sources: &'a dyn SourceProvider,
    /// The clip plays one source channel.
    mono: bool,
    /// How the sequence reads its clips.
    reading: Reading,
    /// What was heard before of this same project.
    heard: Option<&'a RefCell<HashMap<String, Listened>>>,
    /// The pool the sources come from: what was heard of a clip is the sound of its file as the pool read it then.
    pool: &'a crate::media_pool::MediaPool,
    /// What the pool opens files with, to ask it which file supplies a clip's audio.
    services: &'a dyn crate::Services,
}

impl Ear<'_> {
    /// [`Ear::render`], or what an earlier run heard of the same clip. A clip as it is in the project is always asked
    /// for with its envelope (a strength set later makes its curve from it), a clip with a planned curve never: so
    /// one clip is never remembered without an envelope it is later asked for.
    fn listen(&self, item: &TrackItem, envelope: bool) -> Option<(Level, Vec<f32>)> {
        let Some(heard) = self.heard else { return self.render(item, envelope, self.start(item)).ok().flatten() };
        // everything the render reads of the clip and of its track, and which reading of which file it plays: a file
        // read again after it changed on disk or a relink (the pool's generation), and the file the pool takes the
        // audio from now (a proxy while proxies are on and it opens, else the original: a proxy that could not be
        // opened and opens later is tried again by the pool) are another sound under the same project
        let Ok(clip) = serde_json::to_string(item) else { return self.render(item, envelope, self.start(item)).ok().flatten() };
        // whether this clip's own reads are deferred (the lookup of its file, then its sound); what an earlier clip of
        // the run flagged is put back for the run to see
        let _earlier = KeepEarlierDeferral(filmcraft_media::pending::take());
        let media = self.project.resolve_media(item.item).map_or(item.item, |(owner, _, _)| owner);
        let read = self.pool.source_generation(media);
        let audio = self.pool.source_and_audio_path(self.project, item.item, self.services).map(|(_, path)| path).unwrap_or_default();
        let key = format!(
            "{clip}|{read}|{audio}|{:?}|{:?}|{:?}|{}|{}|{:?}",
            self.track.kind, self.track.channels, self.track.mixer.input_map, self.sr, self.mono, self.reading
        );
        // the file itself is still loading (the web build): what plays for now is not its sound
        if filmcraft_media::pending::is_set() {
            return None;
        }
        let mut heard = heard.borrow_mut();
        if let Some(Listened::Whole(known)) = heard.get(&key) {
            return known.clone();
        }
        let part = match heard.remove(&key) {
            Some(Listened::Part(part)) => part,
            _ => self.start(item),
        };
        match self.render(item, envelope, part) {
            Ok(level) => {
                heard.insert(key, Listened::Whole(level.clone()));
                level
            }
            Err(part) => {
                heard.insert(key, Listened::Part(part));
                None
            }
        }
    }

    /// `item` with nothing measured yet.
    fn start(&self, item: &TrackItem) -> Box<Part> {
        Box::new(Part {
            meter: LoudnessMeter::new(self.sr as f64, if self.reading == Reading::Mono { 1 } else { 2 }),
            power: Vec::new(),
            pos: item.start.to_units_floor(self.sr as i64),
            stopped: None,
            ahead: AHEAD_S,
        })
    }

    /// The level of `item`, rendered a second at a time (a long clip is never held in memory), and
    /// with `envelope` also its level envelope (dB per [`HOP_S`] from the clip's first sample).
    /// `None` when there is nothing to measure: silence, a clip too short for a loudness value, or
    /// samples that are not numbers. It goes on from `part`, and answers how far it got (`Err`, with the deferral
    /// flagged) when sound is still loading (the web build), which would read as silence.
    fn render(&self, item: &TrackItem, envelope: bool, mut part: Box<Part>) -> std::result::Result<Option<(Level, Vec<f32>)>, Box<Part>> {
        #[cfg(test)]
        RENDERS.with(|n| n.set(n.get() + 1));
        let sr = self.sr;
        // the clip alone on a track of the same kind: no neighbours, no transitions
        let mut alone = Track::new(self.track.id, self.track.kind, self.track.name.clone());
        alone.channels = self.track.channels;
        alone.items = vec![item.clone()];
        let end = item.end().to_units_floor(sr as i64);
        let hop = ((sr as f64 * HOP_S).round() as usize).max(1);
        let chunk = hop * 100;
        let _earlier = KeepEarlierDeferral(filmcraft_media::pending::take());
        while part.pos < end {
            let n = ((end - part.pos) as usize).min(chunk);
            let mut buf = filmcraft_render::audio::track_input(self.project, &alone, part.pos, n, sr, self.sources);
            if filmcraft_media::pending::is_set() {
                // the read asked for what is missing; what comes after it is asked for as well, by reading the
                // file alone: the clip's effects and the stretching to its speed are not to hear these parts out of order
                for item in &mut alone.items {
                    item.effects.clear();
                    item.maintain_pitch = false;
                }
                let until = end.min(part.pos + part.stop() * sr as i64);
                let mut pos = part.pos + n as i64;
                while pos < until {
                    let n = ((until - pos) as usize).min(chunk);
                    filmcraft_render::audio::track_input(self.project, &alone, pos, n, sr, self.sources);
                    pos += n as i64;
                }
                return Err(part);
            }
            let [left, right] = buf.channels.as_mut_slice() else { return Ok(None) };
            // the track's input map, as the mixer applies it before anything else of the track
            match self.track.mixer.input_map {
                InputMap::Stereo => {}
                InputMap::Left => right.iter_mut().zip(left.iter()).for_each(|(r, l)| *r = *l),
                InputMap::Right => left.iter_mut().zip(right.iter()).for_each(|(l, r)| *l = *r),
                InputMap::Swap => std::mem::swap(left, right),
                InputMap::Mono => left.iter_mut().zip(right.iter_mut()).for_each(|(l, r)| {
                    let m = (*l + *r) * 0.5;
                    *l = m;
                    *r = m;
                }),
            }
            // and a Mono track plays the middle of its two sides with every input map, as `run_strip` folds it
            if self.track.channels == AudioChannels::Mono && self.track.mixer.input_map != InputMap::Mono {
                left.iter_mut().zip(right.iter_mut()).for_each(|(l, r)| {
                    let m = (*l + *r) * 0.5;
                    *l = m;
                    *r = m;
                });
            }
            let (left, right) = (&*left, &*right);
            if left.iter().chain(right).any(|v| !v.is_finite()) {
                return Ok(None);
            }
            // what is measured goes by the Mix of the sequence
            let fold: Vec<f32> = match self.reading {
                // one channel. Of a clip that plays one source channel it is the louder side: the Panner and
                // Channel Volume turn one side down, and the clip plays (and peaks) at the level of the other.
                // Of a two-channel clip it is the middle of its sides
                Reading::Mono if self.mono => left.iter().zip(right).map(|(a, b)| if a.abs() >= b.abs() { *a } else { *b }).collect(),
                Reading::Mono => left.iter().zip(right).map(|(a, b)| 0.5 * (a + b)).collect(),
                // a Mono track sends the middle of its input to both sides of the Mix, each 3 dB down (the
                // centre of its pan law)
                Reading::Stereo if self.track.channels == AudioChannels::Mono => {
                    left.iter().zip(right).map(|(a, b)| 0.5 * (a + b) * std::f32::consts::FRAC_1_SQRT_2).collect()
                }
                // the two sides as the track takes them
                Reading::Stereo => Vec::new(),
            };
            let sides: Vec<&[f32]> = match self.reading {
                Reading::Mono => vec![fold.as_slice()],
                Reading::Stereo if self.track.channels == AudioChannels::Mono => vec![fold.as_slice(), fold.as_slice()],
                Reading::Stereo => vec![left.as_slice(), right.as_slice()],
            };
            part.meter.process(&sides);
            if envelope {
                for i in (0..n).step_by(hop) {
                    let e = (i + hop).min(n);
                    let sum: f64 = sides.iter().map(|c| c.get(i..e).unwrap_or_default().iter().map(|v| (*v as f64).powi(2)).sum::<f64>()).sum();
                    part.power.push(sum / (sides.len() * (e - i)).max(1) as f64);
                }
            }
            part.pos += n as i64;
        }
        let Part { meter, power, .. } = *part;
        let level = Level { lufs: meter.integrated(), peak_db: meter.true_peak_dbtp() };
        if !(level.lufs.is_finite() && level.peak_db.is_finite()) {
            return Ok(None);
        }
        let h = WINDOW_HOPS / 2;
        let env = (0..power.len())
            .map(|k| {
                let part = power.get(k.saturating_sub(h)..(k + h + 1).min(power.len())).unwrap_or_default();
                let m = part.iter().sum::<f64>() / part.len().max(1) as f64;
                (10.0 * m.max(1e-12).log10()).max(-120.0) as f32
            })
            .collect();
        Ok(Some((level, env)))
    }
}

/// The media time at timeline time `t`, inside the clip.
fn mt_of(it: &TrackItem, t: Tick) -> Tick {
    it.source_time_at(t.clamp(it.start, (it.end() - Tick(1)).max(it.start)))
}

/// The range the Volume level takes (dB).
fn volume_range() -> (f64, f64) {
    match filmcraft_project::find_effect("volume").and_then(|d| d.param("level")).map(|p| &p.kind) {
        Some(ParamKind::Float { min, max, .. }) => (*min, *max),
        _ => (-287.5, 15.0),
    }
}

/// Whether the clip's Volume effect plays: there, switched on and not bypassed.
fn volume_plays(item: &TrackItem) -> bool {
    item.effect("volume").is_some_and(|e| e.enabled && e.param("level").is_some() && !e.param("bypass").and_then(|p| p.value.as_bool()).unwrap_or(false))
}

/// What Level Speech does to a clip's Volume line.
enum Curve {
    /// Strength 0, or fewer than two phrases.
    None,
    /// The clip has Volume keyframes and they are not to be replaced.
    Kept,
    /// No Volume effect, or it is switched off or bypassed: a curve would not play.
    VolumeOff,
    /// More keyframes than [`MAX_KEYFRAMES`].
    TooLong,
    /// New keyframes: `base` is the static level under them, `keys` are at media time; `rows`
    /// and `replaced` are what the result lists.
    Written { base: f64, keys: Vec<(Tick, f64)>, rows: Vec<Value>, replaced: Vec<Value> },
}

impl Curve {
    fn name(&self) -> &'static str {
        match self {
            Curve::None => "none",
            Curve::Kept => "kept",
            Curve::VolumeOff => "volume is off",
            Curve::TooLong => "too long",
            Curve::Written { .. } => "written",
        }
    }
}

/// The curve that evens out the phrases of `item`, and the level the clip plays at with it.
/// `env` is the envelope of the clip as it is, when it was asked for (a clip with no keyframes:
/// that render is already the one under the curve).
fn plan_curve(ear: &Ear, item: &TrackItem, ask: &Ask, env: Vec<f32>) -> (Curve, Option<Level>) {
    if ask.strength <= 0.0 {
        return (Curve::None, None);
    }
    if !volume_plays(item) {
        return (Curve::VolumeOff, None);
    }
    let Some(level) = item.effect("volume").and_then(|e| e.param("level")) else { return (Curve::VolumeOff, None) };
    let had = level.is_animated();
    if had && !ask.replace {
        return (Curve::Kept, None);
    }
    // the line under the curve: the static level, or, where the user's keyframes are replaced, what Clip Volume adds
    // to the level (0 dB without it): switching Clip Volume off takes that away from every keyframe
    let base = if had {
        let (lo, hi) = volume_range();
        item.essential.as_ref().map_or(0.0, |e| e.volume_offset_db()).clamp(lo, hi)
    } else {
        level.value.as_f64().unwrap_or(0.0)
    };
    let replaced: Vec<Value> = level.keyframes.iter().map(|k| json!({"mediaTime": k.time.0, "levelDb": k.value.as_f64()})).collect();
    let flat = |it: &mut TrackItem| {
        if let Some(p) = it.effect_mut("volume").and_then(|e| e.param_mut("level")) {
            p.keyframes.clear();
            p.value = ParamValue::Float(base);
        }
    };
    let env = if had {
        let mut copy = item.clone();
        flat(&mut copy);
        match ear.listen(&copy, true) {
            Some((_, env)) => env,
            None => return (Curve::None, None),
        }
    } else {
        env
    };
    let found = speech_level::phrases(&env, HOP_S as f32);
    let points = speech_level::level_keyframes(&found, ask.strength, base);
    if points.is_empty() {
        return (Curve::None, None);
    }
    if points.len() > MAX_KEYFRAMES {
        return (Curve::TooLong, None);
    }
    let (lo, hi) = volume_range();
    let origin = Tick::from_units(item.start.to_units_floor(ear.sr as i64), ear.sr as i64);
    let timeline: Vec<(Tick, f64)> =
        points.iter().map(|(t, v)| ((origin + Tick::from_seconds_f64(*t)).clamp(item.start, item.end()), v.clamp(lo, hi))).collect();
    let keys: Vec<(Tick, f64)> = timeline.iter().map(|(t, v)| (mt_of(item, *t), *v)).collect();
    let mut curved = item.clone();
    flat(&mut curved);
    if let Some(p) = curved.effect_mut("volume").and_then(|e| e.param_mut("level")) {
        for (mt, v) in &keys {
            p.put_keyframe(*mt, ParamValue::Float(*v));
        }
    }
    let Some((after, _)) = ear.listen(&curved, false) else { return (Curve::None, None) };
    let rows = timeline.iter().map(|(t, v)| json!({"time": t.0, "seconds": t.seconds(), "levelDb": v})).collect();
    (Curve::Written { base, keys, rows, replaced: if had { replaced } else { Vec::new() } }, Some(after))
}

/// A gain in dB as it is stored and shown: hundredths.
fn round_db(db: f64) -> f64 {
    (db * 100.0).round() / 100.0
}

/// Why a clip is left alone, as far as can be told without listening to it; else whether it plays
/// one source channel.
fn before_listening(project: &Project, track: &Track, item: &TrackItem, sources: &dyn SourceProvider) -> std::result::Result<bool, &'static str> {
    // a nest (or a multi-camera clip) has no media source of its own: named first, so its row
    // does not read "no audio"
    if project.sequence(item.item).is_some() {
        return Err("nested sequence");
    }
    let Some(mono) = one_channel(item, sources) else { return Err("no audio") };
    if !item.enabled || item.essential.as_ref().is_some_and(|e| e.mute) {
        return Err("does not play");
    }
    if track.locked {
        return Err("track is locked");
    }
    if track.channels == AudioChannels::Surround51 {
        return Err("5.1 track");
    }
    if item.essential.as_ref().is_some_and(|e| e.kind != AudioType::Dialogue) {
        return Err("audio type is not dialogue");
    }
    // a loudness value needs one whole measuring block: said as it is, not as "no speech found"
    if item.duration.seconds() < MIN_CLIP_S {
        return Err("too short to measure");
    }
    Ok(mono)
}

/// The gain change (dB, in hundredths) that moves `level` to `target`, and what held it back. A
/// boost stops where the true peak would pass [`PEAK_CEILING_DB`] and at [`MAX_BOOST_DB`], and it
/// never turns into a cut; turning down is not limited. (A phrase curve that lifts the peak by
/// itself is answered by the caller with a cut.)
fn gain_change(level: &Level, target: f64) -> (f64, Option<&'static str>) {
    let want = target - level.lufs;
    if want <= 0.0 {
        return (round_db(want), None);
    }
    let headroom = PEAK_CEILING_DB - level.peak_db;
    let allowed = want.min(headroom).clamp(0.0, MAX_BOOST_DB);
    if allowed < want {
        // rounded down, so the peak stays under the ceiling
        ((allowed * 100.0).floor() / 100.0, Some(if headroom <= MAX_BOOST_DB { "peak" } else { "boost" }))
    } else if round_db(want) > headroom {
        // the boost fits, but rounded to hundredths it would not: rounded down instead
        ((want * 100.0).floor() / 100.0, None)
    } else {
        (round_db(want), None)
    }
}

/// The level that decides which clips are "much quieter than the other clips": the median of the
/// measured levels, with an even count the louder of the two middle ones. `None` with fewer than
/// two clips: one clip alone has nothing to be compared with.
fn middle_level(levels: &[f64]) -> Option<f64> {
    if levels.len() < 2 {
        return None;
    }
    let mut sorted = levels.to_vec();
    sorted.sort_by(f64::total_cmp);
    sorted.get(sorted.len() / 2).copied()
}

/// The clips the command acts on: exactly the clips named (`clips`, or one `clip`), else every clip of `track`, else
/// the selection with its linked partners.
fn clips_p(s: &Session, p: &Value) -> Result<Vec<ClipId>> {
    let track = crate::commands::track_p(s, p, "track", CMD)?;
    let clips = p.get("clips").filter(|v| !v.is_null());
    let clip = p.get("clip").filter(|v| !v.is_null());
    let named = clips.is_some() || clip.is_some();
    match track {
        Some(_) if named => Err(bad(CMD, "give either `clips` or `track`, not both")),
        Some(id) => Ok(s.active_sequence().and_then(|q| q.track(id)).map(|t| t.items.iter().map(|i| i.id).collect()).unwrap_or_default()),
        // a list that is not one is refused, never read as the selection, and no linked partner is added to it
        None if named => match clips {
            Some(v) => v.as_array().and_then(|a| a.iter().map(|x| x.as_u64().map(ClipId)).collect::<Option<Vec<_>>>()),
            None => clip.and_then(Value::as_u64).map(|c| vec![ClipId(c)]),
        }
        .ok_or_else(|| bad(CMD, "`clips` must be a list of clip ids, `clip` one clip id")),
        None => Ok(crate::essential_sound::targets(s, &json!({}))),
    }
}

/// The clips and the target (LUFS) a run takes that names neither: the selection with its linked clips, and the Dialogue
/// target of the preferences.
pub fn defaults(s: &Session) -> Result<(Vec<ClipId>, f64)> {
    let p = json!({});
    Ok((clips_p(s, &p)?, ask_p(s, &p)?.target))
}

/// A clip of the run before it is decided what happens to it.
struct Probe<'a> {
    track: &'a Track,
    item: &'a TrackItem,
    row: Value,
    /// Whether it plays one source channel, or why it is left alone.
    heard: std::result::Result<bool, &'static str>,
    /// Its level as it is, and its envelope when a curve may be made.
    level: Option<(Level, Vec<f32>)>,
}

/// What the edit writes for one clip: its new gain, and a curve (base level, keys at media time).
type Write = (ClipId, f64, Option<(f64, Vec<(Tick, f64)>)>);

/// `a` and `b` are the same row: whole numbers equal, other numbers equal up to what writing a row out as JSON and
/// reading it back can change.
fn same_row(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) if x.is_f64() || y.is_f64() => match (x.as_f64(), y.as_f64()) {
            (Some(x), Some(y)) => (x - y).abs() <= 1e-9 * x.abs().max(y.abs()).max(1.0),
            _ => false,
        },
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(x, y)| same_row(x, y)),
        (Value::Object(x), Value::Object(y)) => x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| same_row(v, w))),
        _ => a == b,
    }
}

fn level_speech(s: &mut Session, p: &Value) -> Result<Value> {
    let dry = bool_p(p, "dryRun").unwrap_or(false);
    let ask = ask_p(s, p)?;
    let ids = clips_p(s, p)?;
    let seq_id = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    // on the web a clip's file can still be loading: its reads are flagged, and what is missing reads as silence
    let _earlier = KeepEarlierDeferral(filmcraft_media::pending::take());
    let heard = RefCell::new(std::mem::take(&mut s.level_speech_heard).of(&s.project));
    let heard_before = Some(&heard);
    let reading;
    // measure first (read-only), then write every gain and curve in one undo step
    let (rows, writes) = {
        let seq = s.active_sequence().ok_or(EngineError::NoSequence)?;
        let sr = seq.settings.sample_rate.max(1);
        reading = Reading::of(seq.settings.audio_master);
        let provider = s.media.provider(s.project.clone(), s.services.clone());
        let mut found: Vec<(usize, &Track, &TrackItem)> =
            seq.audio_tracks.iter().enumerate().flat_map(|(k, t)| t.items.iter().filter(|i| ids.contains(&i.id)).map(move |i| (k, t, i))).collect();
        if found.is_empty() {
            return Err(bad(CMD, "select one or more audio clips"));
        }
        // timeline order: his clips often share one name, so a row is known by its place
        found.sort_by_key(|(k, _, it)| (it.start, *k));
        let mut probes: Vec<Probe> = found
            .into_iter()
            .map(|(k, track, item)| Probe {
                track,
                item,
                row: json!({
                    "clip": item.id.0,
                    "name": item.name,
                    "track": format!("A{}", k + 1),
                    "start": item.start.0,
                    "startSeconds": item.start.seconds(),
                    "gainDb": item.gain_db,
                }),
                heard: before_listening(&s.project, track, item, &provider),
                level: None,
            })
            .collect();
        let seconds: f64 = probes.iter().filter(|x| x.heard.is_ok()).map(|x| x.item.duration.seconds().max(0.0)).sum();
        if seconds > MAX_RUN_S {
            return Err(bad(CMD, "level at most 60 minutes of audio at a time"));
        }
        for x in &mut probes {
            if let Ok(mono) = x.heard {
                // with its envelope, whatever the strength: the dialog opens without one, and a strength set
                // there makes its curve from this render instead of listening to the clip again
                x.level = Ear {
                    project: &s.project,
                    track: x.track,
                    sr,
                    sources: &provider,
                    mono,
                    reading,
                    heard: heard_before,
                    pool: &s.media,
                    services: &*s.services,
                }
                .listen(x.item, true);
            }
        }
        let speech: Vec<f64> = probes.iter().filter_map(|x| x.level.as_ref()).map(|(l, _)| l.lufs).filter(|l| *l >= SPEECH_FLOOR_LUFS).collect();
        let middle = middle_level(&speech);
        let mut rows = Vec::new();
        let mut writes: Vec<Write> = Vec::new();
        for Probe { track, item, mut row, heard, level } in probes {
            let mono = match heard {
                Ok(mono) => mono,
                Err(reason) => {
                    row["skipped"] = json!(reason);
                    rows.push(row);
                    continue;
                }
            };
            let Some((level, env)) = level else {
                row["skipped"] = json!("no speech found");
                rows.push(row);
                continue;
            };
            row["measuredLufs"] = json!(level.lufs);
            row["peakDb"] = json!(level.peak_db);
            if level.lufs < SPEECH_FLOOR_LUFS {
                row["skipped"] = json!("no speech found");
                rows.push(row);
                continue;
            }
            if middle.is_some_and(|m| level.lufs < m - QUIET_CLIP_LU) {
                row["skipped"] = json!("much quieter than the other clips");
                rows.push(row);
                continue;
            }
            let ear = Ear { project: &s.project, track, sr, sources: &provider, mono, reading, heard: heard_before, pool: &s.media, services: &*s.services };
            let (curve, curved) = plan_curve(&ear, item, &ask, env);
            // with a curve the gain is worked out from the level the clip plays at with it
            let heard_at = curved.as_ref().unwrap_or(&level);
            let (change, limited) = gain_change(heard_at, ask.target);
            // the curve lifts a soft phrase, and a click in it (a plosive, a lip smack) goes up with
            // it: then the clip is turned down until its true peak is no higher than the ceiling, or
            // than it was before the run when it was over the ceiling already
            let (change, limited, peak_cut) = match &curved {
                Some(after) if change > PEAK_CEILING_DB.max(level.peak_db) - after.peak_db => {
                    (((PEAK_CEILING_DB.max(level.peak_db) - after.peak_db) * 100.0).floor() / 100.0, Some("peak"), true)
                }
                _ => (change, limited, false),
            };
            // clip gain is applied last and is linear, so the level moves by exactly the change
            let wanted = item.gain_db + change;
            let gain = wanted.clamp(-GAIN_LIMIT_DB, GAIN_LIMIT_DB);
            let change = if gain == wanted { change } else { gain - item.gain_db };
            let written = matches!(curve, Curve::Written { .. });
            if change.abs() < NO_CHANGE_DB && !written {
                row["skipped"] = json!("no change needed");
                if let Some(by) = limited {
                    // under the target, and its peak leaves no room: said, not passed off as "at the target"
                    row["limitedBy"] = json!(by);
                }
                rows.push(row);
                continue;
            }
            // a change too small to hear is left out, but not the cut that keeps the curve's peak under the ceiling
            let gain = if change.abs() < NO_CHANGE_DB && !peak_cut { item.gain_db } else { gain };
            let change = gain - item.gain_db;
            row["gainDb"] = json!(gain);
            row["resultLufs"] = json!(heard_at.lufs + change);
            row["gainChangeDb"] = json!(round_db(change));
            row["limitedBy"] = json!(limited);
            row["curve"] = json!(curve.name());
            let plan = match curve {
                Curve::Written { base, keys, rows: listed, replaced } => {
                    row["keyframes"] = json!(listed);
                    row["replacedKeyframes"] = json!(replaced);
                    Some((base, keys))
                }
                _ => {
                    row["keyframes"] = json!([]);
                    row["replacedKeyframes"] = json!([]);
                    None
                }
            };
            rows.push(row);
            writes.push((item.id, gain, plan));
        }
        (rows, writes)
    };
    // kept for the next run on this project, also when this one is refused below
    s.level_speech_heard = Heard { project: Arc::downgrade(&s.project), levels: heard.into_inner() };
    // What is missing next of each clip is on its way now, and the next run goes on from there. One clip without its sound
    // can also change what is written for the others (which of them are too quiet to be speech), so none is written.
    if filmcraft_media::pending::take() {
        return Err(EngineError::StillLoading("the audio is still loading; level it again in a moment".into()));
    }
    if !dry {
        // the rows the caller was shown: a clip can sound different with nothing in the project changed (a proxy that
        // could not be opened opens now, a file changed on disk), and then this run writes nothing
        if let Some(shown) = p.get("expect").filter(|v| !v.is_null())
            && !shown.as_array().is_some_and(|shown| shown.len() == rows.len() && rows.iter().zip(shown).all(|(a, b)| same_row(a, b)))
        {
            return Err(bad(CMD, "the clips sound different from the rows in `expect`: list them again with a dry run"));
        }
        if writes.is_empty() {
            return Err(bad(CMD, "nothing to change: every clip is at the target already or was left alone"));
        }
        s.edit(UNDO_LABEL, |project, _| {
            let seq = project.sequence_mut(seq_id).ok_or(EngineError::NoSequence)?;
            for (clip, gain, plan) in &writes {
                let Some((_, it)) = seq.find_item_mut(*clip) else { continue };
                it.gain_db = *gain;
                if let Some((base, keys)) = plan
                    && let Some(par) = it.effect_mut("volume").and_then(|e| e.param_mut("level"))
                {
                    par.keyframes.clear();
                    par.value = ParamValue::Float(*base);
                    for (mt, v) in keys {
                        par.put_keyframe(*mt, ParamValue::Float(*v));
                    }
                }
            }
            Ok(())
        })?;
    }
    Ok(json!({"dryRun": dry, "targetLufs": ask.target, "strength": ask.strength, "measuredAs": reading.id(), "changed": writes.len(), "clips": rows}))
}

pub fn commands() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            id: CMD,
            label: "Level Speech…",
            menu: &["Clip", "Audio Options"],
            shortcut: None,
            params: r#"{"clips":[id]?,"track":"A1"?,"preset":str?,"target":lufs?,"strength":0..100?,"replaceKeyframes":bool?,"dryRun":bool?,"expect":[row]?} (moves each speech clip to the target loudness with clip gain, one undo step; exactly the clips named, or every clip of `track`, or the selection with its linked clips; `target` defaults to the Dialogue loudness target; `strength` above 0 also evens out the phrases inside each clip with Volume keyframes, keeping keyframes that are already there unless `replaceKeyframes`; `dryRun` changes nothing and answers the same rows; `expect`, the `clips` rows of a dry run, writes only when the run's rows are those and is refused otherwise; a row with `skipped` was left alone and says why)"#,
            enabled: has_seq,
            run: level_speech,
            journal: true,
            named: NamedKeys::NONE,
        },
        CommandSpec {
            id: PRESETS_CMD,
            label: "Level Speech Presets",
            menu: &[],
            shortcut: None,
            params: r#"{} (lists the Level Speech presets: `name`, `target` in LUFS, `builtIn`, and for a preset of the user `strength` and `replaceKeyframes`; a built-in preset sets the target only)"#,
            enabled: always,
            run: list_presets,
            journal: false,
            named: NamedKeys::NONE,
        },
        CommandSpec {
            id: SAVE_PRESET_CMD,
            label: "Save Level Speech Preset",
            menu: &[],
            shortcut: None,
            params: r#"{"name":str,"target":lufs,"strength":0..100?,"replaceKeyframes":bool?,"replaces":str?} (keeps the values under `name` in the preferences, replacing a preset of the user with that name; `replaces` renames that preset of the user to `name` in the same write; the project is not changed)"#,
            enabled: always,
            run: save_preset,
            journal: true,
            named: NamedKeys::NONE,
        },
        CommandSpec {
            id: DELETE_PRESET_CMD,
            label: "Delete Level Speech Preset",
            menu: &[],
            shortcut: None,
            params: r#"{"name":str} (removes a preset of the user; built-in presets cannot be deleted)"#,
            enabled: always,
            run: delete_preset,
            journal: true,
            named: NamedKeys::NONE,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A boost that fits under the ceiling as asked, but not once it is rounded to hundredths, is rounded down.
    #[test]
    fn a_rounded_boost_stays_under_the_peak_ceiling() {
        for (lufs, peak_db) in [(-20.056, -1.058), (-20.054, -1.055), (-23.003, -1.004), (-20.5, -3.0)] {
            let (change, _) = gain_change(&Level { lufs, peak_db }, -20.0);
            assert!(peak_db + change <= PEAK_CEILING_DB + 1e-12, "{lufs} LUFS peaking at {peak_db} dBTP gets {change} dB and peaks over the ceiling");
            assert!(change >= 0.0 && change <= -20.0 - lufs + 1e-12, "{lufs} LUFS gets {change} dB, a boost no larger than asked for");
        }
    }
}
