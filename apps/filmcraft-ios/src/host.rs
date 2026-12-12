//! The engine as the iPad app drives it: one [`Session`], the frame server, the player, the
//! waveform peaks and the device profile, behind methods that take and return JSON.
//!
//! Everything that changes the project is an engine command ([`Host::execute`]). The rest of the
//! methods are views (the bins, the timeline, Effect Controls), playback control and frames. The
//! session sits behind one mutex; rendering, mixing and peak jobs work on project snapshots
//! (`Arc<Project>`) and never hold it.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use filmcraft_engine::Session;
use filmcraft_engine::autosave::AutosaveConfig;
use filmcraft_project::{ClipId, ItemId};
use filmcraft_time::{FrameRate, TICKS_PER_SECOND, Tick};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::frames::{Frame, FrameKey, FrameServer, Request, SHARED_VIEW, Target, prio};
use crate::peaks::Peaks;
use crate::player::{MixFn, PlayTarget, Player, Position, Start};
use crate::profile::{DeviceInfo, Profile};

/// The monitors' views (see [`crate::frames`]).
pub const VIEW_PROGRAM: u32 = 1;
pub const VIEW_SOURCE: u32 = 2;
pub const VIEW_MULTICAM: u32 = 3;

/// How the app starts the engine.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Config {
    /// Preferences, presets, auto-save and the crash-recovery journal (Application Support).
    pub data_dir: String,
    /// Render files and the media cache (Caches: iPadOS may empty it when storage runs low).
    pub cache_dir: String,
    /// The Documents folder the Files app shows: projects, media, proxies and exports.
    pub documents_dir: String,
    pub device: DeviceInfo,
}

/// The folders the app keeps its files in.
#[derive(Clone, Debug)]
pub struct Dirs {
    pub data: PathBuf,
    pub cache: PathBuf,
    pub projects: PathBuf,
    pub media: PathBuf,
    pub proxies: PathBuf,
    pub exports: PathBuf,
}

impl Dirs {
    fn new(cfg: &Config) -> Result<Dirs, String> {
        let need = |s: &str, what: &str| -> Result<PathBuf, String> {
            let p = PathBuf::from(s);
            if !p.is_absolute() {
                return Err(format!("the {what} folder must be an absolute path"));
            }
            Ok(p)
        };
        let docs = need(&cfg.documents_dir, "documents")?;
        let d = Dirs {
            data: need(&cfg.data_dir, "data")?,
            cache: need(&cfg.cache_dir, "cache")?,
            projects: docs.join("Projects"),
            media: docs.join("Media"),
            proxies: docs.join("Proxies"),
            exports: docs.join("Exports"),
        };
        for p in [&d.data, &d.cache, &d.projects, &d.media, &d.proxies, &d.exports] {
            std::fs::create_dir_all(p).map_err(|e| format!("{}: {e}", p.display()))?;
        }
        Ok(d)
    }

    fn json(&self) -> Value {
        let s = |p: &PathBuf| p.to_string_lossy().into_owned();
        json!({"data": s(&self.data), "cache": s(&self.cache), "projects": s(&self.projects), "media": s(&self.media), "proxies": s(&self.proxies), "exports": s(&self.exports)})
    }
}

/// The memory the process may still use, as Swift last reported it (`os_proc_available_memory`).
static AVAILABLE_MEMORY: AtomicU64 = AtomicU64::new(0);

fn available_memory() -> Option<u64> {
    let v = AVAILABLE_MEMORY.load(Ordering::Relaxed);
    (v > 0).then_some(v)
}

/// The GPU compositor for exports (and Render Previews), as on the desktop.
struct GpuExport(filmcraft_gpu::ExportRenderer);

impl filmcraft_export::FrameRenderer for GpuExport {
    fn render(
        &mut self,
        project: &filmcraft_project::Project,
        seq: ItemId,
        t: Tick,
        opts: filmcraft_render::RenderOptions,
        sources: &dyn filmcraft_render::SourceProvider,
    ) -> Option<filmcraft_render::Image> {
        self.0.render(project, seq, t, opts, sources)
    }

    fn caps(&self) -> filmcraft_render::plan::DeviceCaps {
        self.0.caps()
    }

    fn render_rgba8(
        &mut self,
        project: &filmcraft_project::Project,
        seq: ItemId,
        t: Tick,
        opts: filmcraft_render::RenderOptions,
        sources: &dyn filmcraft_render::SourceProvider,
    ) -> Option<(usize, usize, Vec<u8>)> {
        self.0.render_rgba8(project, seq, t, opts, sources)
    }
}

fn gpu_frame_renderer() -> Option<Box<dyn filmcraft_export::FrameRenderer>> {
    filmcraft_gpu::ExportRenderer::new().map(|r| Box::new(GpuExport(r)) as Box<dyn filmcraft_export::FrameRenderer>)
}

/// What a frame request asks for.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FrameAsk {
    /// `program`, `source`, `multicam`, `thumbnail` or `angle`.
    pub view: String,
    pub item: Option<u64>,
    /// Media time (thumbnails) or source time; default the playhead.
    pub time: Option<i64>,
    /// Thumbnail width, or a multi-camera cell's width (px).
    pub width: Option<f32>,
    pub angle: Option<u32>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub struct Host {
    session: Mutex<Session>,
    device: DeviceInfo,
    base: Profile,
    profile: Mutex<Profile>,
    frames: FrameServer,
    player: Arc<Player>,
    peaks: Peaks,
    /// The session's document epoch the frame server and the peaks follow.
    epoch: AtomicU64,
    /// Playback resolution chosen in the Program monitor (None = the device's automatic choice).
    playback_scale: Mutex<Option<f32>>,
    /// Paused resolution (Full unless chosen).
    paused_scale: Mutex<f32>,
    /// A loop was asked for on the current play.
    looping: AtomicBool,
    dirs: Dirs,
    hardware: String,
}

// The session moves between Swift's threads (the main actor and its engine queue).
const _: fn() = || {
    fn is_send<T: Send>() {}
    is_send::<Session>();
};

impl Host {
    /// Start the engine for the device and folders in `cfg`.
    pub fn new(cfg: Config) -> Result<Host, String> {
        let dirs = Dirs::new(&cfg)?;
        crate::logging::init(&dirs.data.join("Logs"));
        let base = Profile::for_device(&cfg.device);
        let profile = base.under_conditions(cfg.device.thermal_state, cfg.device.low_power_mode);
        log::info!(
            "FilmCraft {} on {} ({}), {:.1} GiB, {}; {} performance + {} efficiency cores",
            env!("CARGO_PKG_VERSION"),
            cfg.device.model,
            if profile.chip.is_empty() { "unknown chip" } else { profile.chip.as_str() },
            cfg.device.physical_memory as f64 / f64::from(1u32 << 30),
            profile.tier_label,
            cfg.device.performance_cores,
            cfg.device.efficiency_cores
        );
        // a second Host in one process (tests) keeps the first data root
        let _ = filmcraft_engine::autosave::set_data_dir_override(dirs.data.clone());
        AVAILABLE_MEMORY.store(cfg.device.available_memory, Ordering::Relaxed);
        let hardware = match filmcraft_platform::register() {
            filmcraft_platform::Availability::Available(name) => name.to_string(),
            filmcraft_platform::Availability::Unavailable(why) => {
                log::info!("no hardware decoding: {why}");
                String::new()
            }
        };
        // after `register`, which sets the RAM-scaled default
        filmcraft_codecs::set_frame_budget((profile.decoder_cache_mb as usize) << 20);
        if profile.gpu_compositing {
            filmcraft_export::register_frame_renderer(gpu_frame_renderer);
        }
        filmcraft_engine::proxies::set_hardware_encoding(profile.hardware_proxy_encoding);

        let mut session = Session::default();
        if let Err(e) = session.start_autosave(AutosaveConfig::new(dirs.data.clone())) {
            log::warn!("auto-save and crash recovery unavailable: {e}");
        }
        session.history.limit = profile.undo_levels;
        session.memory_probe = Some(available_memory);
        let mut prefs = session.prefs.clone();
        prefs.playback.hardware_decoding = if profile.hardware_decoding { "auto" } else { "off" }.into();
        prefs.memory.frame_cache_mb = profile.frame_cache_mb;
        if let Err(e) = session.set_prefs(prefs) {
            log::warn!("preferences not saved: {e}");
        }
        let frames = FrameServer::new(
            session.media.clone(),
            session.services.clone(),
            session.previews.clone(),
            profile.frame_workers,
            profile.frame_cache_mb,
            profile.gpu_compositing,
        );
        let player = Arc::new(Player::new(profile.audio_lead_ms));
        let epoch = AtomicU64::new(session.document_epoch);
        Ok(Host {
            session: Mutex::new(session),
            device: cfg.device,
            base,
            profile: Mutex::new(profile),
            frames,
            player,
            peaks: Peaks::new(),
            epoch,
            playback_scale: Mutex::new(None),
            paused_scale: Mutex::new(1.0),
            looping: AtomicBool::new(false),
            dirs,
            hardware,
        })
    }

    fn session(&self) -> MutexGuard<'_, Session> {
        lock(&self.session)
    }

    /// The session for what the main thread draws and polls, which must not wait: `None` while a
    /// long command (opening a project, importing, syncing by sound) holds it.
    fn try_session(&self) -> Option<MutexGuard<'_, Session>> {
        match self.session.try_lock() {
            Ok(s) => Some(s),
            Err(std::sync::TryLockError::Poisoned(e)) => Some(e.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => None,
        }
    }

    pub fn player(&self) -> &Arc<Player> {
        &self.player
    }

    pub fn frames(&self) -> &FrameServer {
        &self.frames
    }

    pub fn profile(&self) -> Profile {
        lock(&self.profile).clone()
    }

    /// Run an engine command. While playing, the command sees the playhead where playback is.
    pub fn execute(&self, id: &str, params: Value) -> Result<Value, String> {
        let mut s = self.session();
        self.sync_playhead(&mut s);
        let r = s.execute(id, params).map_err(|e| e.to_string());
        self.after_change(&mut s);
        r
    }

    /// Bring the session's playhead to where playback is.
    fn sync_playhead(&self, s: &mut Session) {
        let Some(t) = self.player.now() else { return };
        match self.player.target() {
            Some(PlayTarget::Sequence(seq)) if s.state.active_sequence == Some(seq) => s.set_playhead(t),
            Some(PlayTarget::Item(item)) if s.state.source_item == Some(item) => s.state.source_playhead = t.max(Tick::ZERO),
            _ => {}
        }
    }

    /// Follow a replaced document, and let a running play hear the edit.
    fn after_change(&self, s: &mut Session) {
        if s.document_epoch != self.epoch.load(Ordering::Relaxed) {
            self.epoch.store(s.document_epoch, Ordering::Relaxed);
            self.player.stop();
            self.frames.rebind(s.media.clone(), s.previews.clone());
            self.peaks.clear();
        }
        if self.player.is_playing() {
            s.previews.live.publish_project(s.project.clone());
        }
    }

    /// The device, the profile in force, the folders and what the GPU and the decoders are.
    pub fn info(&self) -> Value {
        json!({
            "version": env!("CARGO_PKG_VERSION"),
            "device": self.device,
            "profile": self.profile(),
            "baseProfile": self.base,
            "dirs": self.dirs.json(),
            "hardwareDecoding": self.hardware,
            "gpu": self.frames.gpu_enabled(),
        })
    }

    /// The device got hot, cooled down, or Low Power Mode changed.
    pub fn set_conditions(&self, thermal_state: u8, low_power: bool) -> Value {
        let p = self.base.under_conditions(thermal_state, low_power);
        self.player.set_lead_ms(p.audio_lead_ms);
        *lock(&self.profile) = p.clone();
        json!(p)
    }

    /// iPadOS warned about memory: drop cached frames and peaks, and (critical) decoded pictures too
    /// until the warning passes.
    pub fn memory_warning(&self, level: u8, available: u64) {
        if available > 0 {
            AVAILABLE_MEMORY.store(available, Ordering::Relaxed);
        }
        log::warn!("memory warning (level {level}, {} MB available)", available >> 20);
        self.frames.trim();
        self.peaks.clear();
        let p = self.profile();
        let mb = if level >= 2 { p.decoder_cache_mb / 4 } else { p.decoder_cache_mb / 2 };
        filmcraft_codecs::set_frame_budget((mb.max(64) as usize) << 20);
    }

    /// The memory warning passed: back to the profile's budgets.
    pub fn memory_normal(&self) {
        filmcraft_codecs::set_frame_budget((self.profile().decoder_cache_mb as usize) << 20);
    }

    pub fn set_resolution(&self, p: &Value) -> Value {
        if let Some(v) = p.get("playback") {
            *lock(&self.playback_scale) = v.as_f64().map(|x| (x as f32).clamp(0.125, 1.0));
        }
        if let Some(v) = p.get("paused").and_then(Value::as_f64) {
            *lock(&self.paused_scale) = (v as f32).clamp(0.125, 1.0);
        }
        if let Some(v) = p.get("gpu").and_then(Value::as_bool) {
            self.frames.set_gpu(v);
        }
        json!({"playback": *lock(&self.playback_scale), "paused": *lock(&self.paused_scale), "gpu": self.frames.gpu_enabled()})
    }

    /// The playback scale of a sequence frame of `w`×`h`.
    fn playback_scale_for(&self, w: u32, h: u32) -> f32 {
        lock(&self.playback_scale).unwrap_or_else(|| self.profile().playback_scale(w, h))
    }

    /// Housekeeping, called a few times a second: applies finished proxy, ingest and analysis jobs,
    /// drains the engine's events and reports the state the toolbars and the job list show
    /// (`{"busy": true}` while a long command runs).
    pub fn poll(&self) -> Value {
        let Some(mut s) = self.try_session() else { return json!({"busy": true}) };
        s.poll_persistence();
        let events: Vec<Value> = s.events.drain(..).map(|e| serde_json::to_value(&e).unwrap_or(Value::Null)).collect();
        let jobs = s.execute("jobs.list", json!({})).unwrap_or(Value::Null);
        self.after_change(&mut s);
        let playing = self.player.target().map(|t| match t {
            PlayTarget::Sequence(i) => json!({"sequence": i.0}),
            PlayTarget::Item(i) => json!({"item": i.0}),
        });
        json!({
            "revision": s.revision,
            "epoch": s.document_epoch,
            "dirty": s.is_dirty(),
            "path": s.path,
            "name": s.project.name,
            "activeSequence": s.state.active_sequence.map(|i| i.0),
            "sourceItem": s.state.source_item.map(|i| i.0),
            "playhead": s.playhead().0,
            "sourcePlayhead": s.state.source_playhead.0,
            "selection": s.state.selection.iter().map(|c| c.0).collect::<Vec<_>>(),
            "projectSelection": s.state.project_selection.iter().map(|i| i.0).collect::<Vec<_>>(),
            "canUndo": s.history.can_undo(),
            "canRedo": s.history.can_redo(),
            "useProxies": s.media.use_proxies(),
            "events": events,
            "jobs": jobs,
            "playing": playing,
            "recovery": s.recovery_candidates().len(),
        })
    }

    /// The bins and their items.
    pub fn project(&self) -> Value {
        let mut s = self.session();
        crate::inspect::project(&mut s)
    }

    /// The timeline of the active sequence (or `item`).
    pub fn timeline(&self, item: Option<u64>) -> Value {
        let s = self.session();
        crate::inspect::timeline(&s, item.map(ItemId)).unwrap_or(Value::Null)
    }

    /// Effect Controls for a clip.
    pub fn clip_effects(&self, clip: u64, time: Option<i64>) -> Value {
        let mut s = self.session();
        self.sync_playhead(&mut s);
        crate::inspect::clip_effects(&s, ClipId(clip), time.map(Tick)).unwrap_or(Value::Null)
    }

    /// Import files, then make proxies for the video that needs them (`proxies`: `auto` = what
    /// this device's profile says, `always`, `never`).
    pub fn import(&self, p: &Value) -> Result<Value, String> {
        let paths = p.get("paths").cloned().unwrap_or(json!([]));
        let mode = p.get("proxies").and_then(Value::as_str).unwrap_or("auto");
        let mut s = self.session();
        let before: HashSet<ItemId> = s.project.items.keys().copied().collect();
        let mut args = json!({"paths": paths});
        if let Some(bin) = p.get("bin").filter(|b| !b.is_null()) {
            args["bin"] = bin.clone();
        }
        let imported = s.execute("file.import", args).map_err(|e| e.to_string());
        let added: Vec<ItemId> = s.project.items.keys().filter(|k| !before.contains(k)).copied().collect();
        let profile = self.profile();
        let wanted: Vec<u64> = added
            .iter()
            .filter(|i| {
                let Some(m) = s.project.item(**i).and_then(|x| x.as_media()) else { return false };
                let Some(v) = m.info.video.as_ref() else { return false };
                if m.info.kind != filmcraft_media::MediaKind::Movie {
                    return false;
                }
                match mode {
                    "always" => true,
                    "never" => false,
                    _ => profile.wants_proxy(v.width, v.height),
                }
            })
            .map(|i| i.0)
            .collect();
        let proxies = if wanted.is_empty() {
            Value::Null
        } else {
            let preset = p.get("preset").and_then(Value::as_str).unwrap_or(profile.proxy_preset);
            let dest = self.dirs.proxies.to_string_lossy().into_owned();
            match s.execute("media.createProxies", json!({"items": wanted, "preset": preset, "destination": dest})) {
                Ok(v) => v,
                Err(e) => json!({"error": e.to_string()}),
            }
        };
        self.after_change(&mut s);
        let imported = imported?;
        Ok(json!({"import": imported, "items": added.iter().map(|i| i.0).collect::<Vec<_>>(), "proxies": proxies}))
    }

    // ------------------------------------------------------------------ music video helpers

    /// Multi-camera for music videos: sync the camera clips (and the song, when `song` is given) by
    /// their sound (`method`, default `audio`), make the multi-camera source sequence, and open a
    /// new sequence holding it as a multi-camera clip. With a song, the song is the soundtrack: it
    /// is the sync reference and the cameras' own sound is muted inside the source.
    pub fn create_multicam(&self, p: &Value) -> Result<Value, String> {
        let mut items: Vec<u64> = p.get("items").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_u64).collect()).unwrap_or_default();
        let song = p.get("song").and_then(Value::as_u64);
        if let Some(song) = song
            && !items.contains(&song)
        {
            items.push(song);
        }
        if items.len() < 2 {
            return Err("select two or more clips to sync".into());
        }
        let method = p.get("method").and_then(Value::as_str).unwrap_or("audio");
        let audio = p.get("audio").and_then(Value::as_str).unwrap_or("camera1");
        let mut s = self.session();
        let mut args = json!({"items": items, "method": method, "audio": if song.is_some() { "all" } else { audio }});
        if let Some(song) = song {
            args["reference"] = json!(song);
        }
        if let Some(name) = p.get("name").filter(|n| n.is_string()) {
            args["name"] = name.clone();
        }
        let made = s.execute("clip.createMulticam", args).map_err(|e| e.to_string())?;
        let src = made.get("sequence").and_then(Value::as_u64).ok_or("no multi-camera sequence was made")?;
        if let Some(song) = song {
            let muted: Vec<u64> = s
                .project
                .sequence(ItemId(src))
                .map(|q| q.audio_tracks.iter().filter(|t| !t.items.iter().any(|i| i.item.0 == song)).map(|t| t.id.0).collect())
                .unwrap_or_default();
            if !muted.is_empty() {
                s.execute("sequence.open", json!({"item": src})).map_err(|e| e.to_string())?;
                for t in muted {
                    s.execute("timeline.setTrack", json!({"track": t, "muted": true})).map_err(|e| e.to_string())?;
                }
                let _ = s.execute("sequence.close", json!({"item": src}));
            }
        }
        s.execute("file.newSequenceFromClip", json!({"items": [src]})).map_err(|e| e.to_string())?;
        let clips: Vec<u64> = s
            .active_sequence()
            .map(|q| q.video_tracks.iter().chain(&q.audio_tracks).flat_map(|t| t.items.iter()).filter(|i| i.item.0 == src).map(|i| i.id.0).collect())
            .unwrap_or_default();
        if !clips.is_empty() {
            s.execute("clip.multicamEnable", json!({"clips": clips, "enabled": true})).map_err(|e| e.to_string())?;
        }
        self.after_change(&mut s);
        Ok(json!({
            "source": src,
            "sequence": s.state.active_sequence.map(|i| i.0),
            "cameras": made.get("cameras").cloned().unwrap_or(Value::Null),
            "sync": made.get("clips").cloned().unwrap_or(Value::Null),
        }))
    }

    /// An adjustment layer over the selected clips (or `seconds`, default 5, from the playhead) on a
    /// new video track above the others, so every effect put on it applies to what is below.
    pub fn add_adjustment_layer(&self, p: &Value) -> Result<Value, String> {
        let mut s = self.session();
        self.sync_playhead(&mut s);
        let q = s.active_sequence().ok_or("no sequence is open")?;
        let rate = q.settings.frame_rate;
        let selected: Vec<(Tick, Tick)> = s.state.selection.iter().filter_map(|c| q.find_item(*c)).map(|(_, i)| (i.start, i.end())).collect();
        let (start, end) = match (selected.iter().map(|x| x.0).min(), selected.iter().map(|x| x.1).max()) {
            (Some(a), Some(b)) if b > a => (a, b),
            _ => {
                let secs = p.get("seconds").and_then(Value::as_f64).unwrap_or(5.0).clamp(0.1, 3600.0);
                let start = s.playhead();
                (start, Tick(start.0 + (secs * TICKS_PER_SECOND as f64) as i64))
            }
        };
        let seconds = (end.0 - start.0) as f64 / TICKS_PER_SECOND as f64;
        let before: HashSet<ItemId> = s.project.items.keys().copied().collect();
        s.execute("file.newAdjustmentLayer", json!({"seconds": seconds})).map_err(|e| e.to_string())?;
        let item = s.project.items.keys().find(|k| !before.contains(k)).copied().ok_or("no adjustment layer was made")?;
        let placed =
            s.execute("timeline.place", json!({"item": item.0, "track": "new", "time": rate.snap(start).0, "insert": false})).map_err(|e| e.to_string())?;
        self.after_change(&mut s);
        Ok(json!({"item": item.0, "placed": placed}))
    }

    /// Stabilize clips: add the stabilizer where it is missing and start its analysis (a job; the
    /// clip shows the result when it finishes).
    pub fn stabilize(&self, p: &Value) -> Result<Value, String> {
        let mut s = self.session();
        let clips: Vec<u64> = match p.get("clips").and_then(Value::as_array) {
            Some(a) => a.iter().filter_map(Value::as_u64).collect(),
            None => s.state.selection.iter().map(|c| c.0).collect(),
        };
        if clips.is_empty() {
            return Err("select the clips to stabilize".into());
        }
        let missing: Vec<u64> = {
            let q = s.active_sequence().ok_or("no sequence is open")?;
            clips.iter().copied().filter(|c| q.find_item(ClipId(*c)).is_some_and(|(_, i)| !i.effects.iter().any(|e| e.effect == "warp_stabilizer"))).collect()
        };
        if !missing.is_empty() {
            s.execute("effects.apply", json!({"clips": missing, "effect": "warp_stabilizer"})).map_err(|e| e.to_string())?;
        }
        let mut started = Vec::new();
        for c in clips {
            match s.execute("effects.stabilize", json!({"clip": c})) {
                Ok(v) => started.push(v),
                Err(e) => started.push(json!({"clip": c, "error": e.to_string()})),
            }
        }
        self.after_change(&mut s);
        Ok(json!({"started": started}))
    }

    // ------------------------------------------------------------------ playback

    /// Start playing the Program (`target: program`, the default) or the Source monitor.
    /// `speed` 1 plays with sound; other speeds (J/L shuttle, reverse) play the picture only.
    /// `loop` repeats; `inOut` plays between the In and Out marks.
    pub fn play(&self, p: &Value) -> Result<Value, String> {
        let speed = p.get("speed").and_then(Value::as_f64).unwrap_or(1.0).clamp(-16.0, 16.0);
        if speed == 0.0 {
            return Ok(self.stop());
        }
        let looping = p.get("loop").and_then(Value::as_bool).unwrap_or(false);
        let in_out = p.get("inOut").and_then(Value::as_bool).unwrap_or(false);
        let source = p.get("target").and_then(Value::as_str) == Some("source");
        let mut s = self.session();
        self.sync_playhead(&mut s);
        self.player.stop();
        let sr = self.player.clock().sample_rate.load(Ordering::Relaxed);
        let start = if source { source_start(&s, sr, speed, in_out)? } else { program_start(&s, sr, speed, in_out)? };
        s.previews.live.publish_project(s.project.clone());
        drop(s);
        self.looping.store(looping, Ordering::Relaxed);
        let reply = json!({"origin": start.origin.0, "start": start.start.0, "end": start.end.0, "speed": speed});
        self.player.start(Start { looping, ..start });
        Ok(reply)
    }

    /// Stop playing and leave the playhead where playback was (on a frame).
    pub fn stop(&self) -> Value {
        let Some((target, t)) = self.player.stop() else { return json!({"stopped": false}) };
        self.park(target, t);
        json!({"stopped": true, "time": t.0})
    }

    /// Put the playhead of `target` at `t`, on a frame.
    fn park(&self, target: PlayTarget, t: Tick) {
        let mut s = self.session();
        match target {
            PlayTarget::Sequence(seq) if s.state.active_sequence == Some(seq) => s.set_playhead(t),
            PlayTarget::Item(item) if s.state.source_item == Some(item) => {
                let rate = item_rate(&s, item);
                s.state.source_playhead = rate.snap(t.max(Tick::ZERO));
            }
            _ => {}
        }
    }

    /// Where playback is, for the playhead and timecode the UI draws (None while stopped).
    pub fn player_state(&self) -> Value {
        let mut out = self.player.stats();
        if let Some(t) = self.player.now() {
            out["time"] = json!(t.0);
        }
        out
    }

    /// Output levels: the mix's peak and loudness, and each strip's peak since the last read.
    pub fn meters(&self) -> Value {
        let mut out = self.player.meters().read();
        let Some(s) = self.try_session() else { return out };
        let strips = s.previews.live.take_meters();
        let names: std::collections::HashMap<u64, String> =
            s.active_sequence().map(|q| q.audio_tracks.iter().enumerate().map(|(i, t)| (t.id.0, format!("A{}", i + 1))).collect()).unwrap_or_default();
        let db = |x: f32| if x > 1e-6 { 20.0 * f64::from(x).log10() } else { -90.0 };
        out["strips"] = Value::Object(
            strips
                .into_iter()
                .map(|(id, peaks)| {
                    let name =
                        if id == filmcraft_render::mixer::MASTER { "Mix".to_string() } else { names.get(&id.0).cloned().unwrap_or_else(|| id.0.to_string()) };
                    (name, json!(peaks.iter().map(|p| db(*p)).collect::<Vec<_>>()))
                })
                .collect(),
        );
        out
    }

    // ------------------------------------------------------------------ frames

    /// The frame a view shows now: the exact one when it is rendered, else the nearest the view
    /// has (and the exact one is on its way).
    pub fn frame(&self, ask: &FrameAsk) -> Option<Arc<Frame>> {
        match ask.view.as_str() {
            "program" => self.monitor_frame(false),
            "source" => self.monitor_frame(true),
            "multicam" => self.multicam_frame(ask.width.unwrap_or(320.0)),
            "thumbnail" => self.thumbnail(ask),
            "angle" => self.angle_thumbnail(ask),
            _ => None,
        }
    }

    fn monitor_frame(&self, source: bool) -> Option<Arc<Frame>> {
        let view = if source { VIEW_SOURCE } else { VIEW_PROGRAM };
        match self.player.advance() {
            Position::Playing { target, time, rate, speed } if matches!(target, PlayTarget::Item(_)) == source => {
                return self.playback_frame(view, target, time, rate, speed);
            }
            Position::Ended { target, at, restart, looping } => {
                self.park(target, at);
                if looping && self.looping.load(Ordering::Relaxed) {
                    let mut s = self.session();
                    match target {
                        PlayTarget::Sequence(_) => s.set_playhead(restart),
                        PlayTarget::Item(_) => s.state.source_playhead = restart,
                    }
                    drop(s);
                    let _ = self.play(&json!({"target": if source { "source" } else { "program" }, "loop": true}));
                }
            }
            _ => {}
        }
        let Some(s) = self.try_session() else { return self.frames.latest(view) };
        let project = s.project.clone();
        let revision = s.revision;
        let (target, rate, t, w) = if source {
            let item = s.state.source_item?;
            let rate = item_rate(&s, item);
            (Target::Item(item), rate, s.state.source_playhead, item_width(&s, item))
        } else {
            let seq = s.state.active_sequence?;
            let q = s.project.sequence(seq)?;
            (Target::Sequence(seq), q.settings.frame_rate, s.playhead(), q.settings.width)
        };
        drop(s);
        let scale = *lock(&self.paused_scale);
        let scale = if source { scale.min(4096.0 / w.max(1) as f32) } else { scale };
        let f = rate.frame_at(t);
        let key = FrameKey { target, frame: f, size: (scale * 1000.0) as u32, revision, draft: false };
        self.frames
            .request(Request { key, time: rate.tick_of(f), scale, project: &project, prio: prio::ON_SCREEN, view, catch_up: None })
            .or_else(|| self.frames.latest(view))
    }

    /// The frame for the playing time, with the frames after it queued so they are ready in time.
    fn playback_frame(&self, view: u32, target: PlayTarget, time: Tick, rate: FrameRate, speed: f64) -> Option<Arc<Frame>> {
        let Some(s) = self.try_session() else { return self.frames.latest(view) };
        let project = s.project.clone();
        let revision = s.revision;
        let (tgt, scale) = match target {
            PlayTarget::Sequence(id) => {
                let q = s.project.sequence(id)?;
                (Target::Sequence(id), self.playback_scale_for(q.settings.width, q.settings.height))
            }
            PlayTarget::Item(id) => {
                let w = item_width(&s, id);
                let h = s.project.item(id).and_then(|i| i.as_media()).and_then(|m| m.info.video.as_ref()).map_or(1080, |v| v.height);
                (Target::Item(id), self.playback_scale_for(w, h))
            }
        };
        drop(s);
        let profile = self.profile();
        let draft = profile.draft_playback && scale <= 0.5;
        let size = (scale * 1000.0) as u32;
        let key = |frame: i64| FrameKey { target: tgt, frame, size, revision, draft };
        let f = rate.frame_at(time);
        let dir: i64 = if speed < 0.0 { -1 } else { 1 };
        // frames skipped at fast shuttle speeds are not rendered at all
        let step = (speed.abs().round() as i64).max(1) * dir;
        let depth = i64::from(profile.prefetch_frames);
        let ahead_end = f + step * depth;
        let keep = if dir > 0 { f..=ahead_end } else { ahead_end..=f };
        self.frames.retire(tgt, keep);
        let catch_up = Some(rate.tick_of(f));
        let exact = self.frames.request(Request { key: key(f), time: rate.tick_of(f), scale, project: &project, prio: prio::ON_SCREEN, view, catch_up });
        for i in 1..=depth {
            let fi = f + step * i;
            if fi < 0 {
                break;
            }
            let k = key(fi);
            if self.frames.get(&k).is_none() && !self.frames.pending(&k) {
                let prio = if i == 1 { prio::PLAYBACK_NEXT } else { prio::PLAYBACK_AHEAD + i as u32 };
                let _ = self.frames.request(Request { key: k, time: rate.tick_of(fi), scale, project: &project, prio, view: SHARED_VIEW, catch_up });
            }
        }
        let shown = exact.or_else(|| {
            // the newest frame before this one that is ready
            (1..=8).find_map(|back| self.frames.get(&key(f - back * dir)))
        });
        match shown {
            Some(frame) => {
                self.player.shown(frame.key.frame);
                self.frames.show(view, frame.clone());
                Some(frame)
            }
            None => self.frames.latest(view),
        }
    }

    fn multicam_frame(&self, cell_px: f32) -> Option<Arc<Frame>> {
        let playing = self.player.now();
        let Some(s) = self.try_session() else { return self.frames.latest(VIEW_MULTICAM) };
        let t = playing.unwrap_or_else(|| s.playhead());
        let (_, clip) = filmcraft_engine::multicam::multicam_clip_at(&s, t)?;
        let q = s.project.sequence(clip.item)?;
        let v = s.state.multicam_view.clone();
        let shown = q.cameras().shown_angles().len();
        let layout = v.page_layout(shown);
        let program_w = s.active_sequence().map_or(1920, |q| q.settings.width);
        let program_h = s.active_sequence().map_or(1080, |q| q.settings.height);
        let pb = self.playback_scale_for(program_w, program_h);
        let scale = filmcraft_render::multicam::grid_cell_scale(q.settings.width, cell_px, pb, playing.is_some(), v.auto_quality, layout.per_page);
        let source_time = clip.source_time_at(t);
        let rate = q.settings.frame_rate;
        let f = rate.frame_at(source_time);
        let key = FrameKey {
            target: Target::MulticamGrid(clip.item, v.layout.unwrap_or(0) as u8, layout.page as u16),
            frame: f,
            size: (scale * 1000.0) as u32,
            revision: s.revision,
            draft: playing.is_some(),
        };
        let project = s.project.clone();
        drop(s);
        self.frames
            .request(Request { key, time: rate.tick_of(f), scale, project: &project, prio: prio::MULTICAM, view: VIEW_MULTICAM, catch_up: None })
            .or_else(|| self.frames.latest(VIEW_MULTICAM))
    }

    fn thumbnail(&self, ask: &FrameAsk) -> Option<Arc<Frame>> {
        let item = ItemId(ask.item?);
        let s = self.try_session()?;
        let width = ask.width.unwrap_or(self.profile().thumbnail_width as f32).max(16.0);
        let w = item_width(&s, item).max(1) as f32;
        let it = s.project.item(item)?;
        let dur = it.duration();
        // a tenth of the way in: the first frame of a shot is often black
        let t = Tick(ask.time.unwrap_or(dur.0 / 10).clamp(0, dur.0.max(0)));
        let scale = (width / w).min(1.0);
        let key = FrameKey { target: Target::Item(item), frame: t.0 / (TICKS_PER_SECOND / 100), size: width as u32, revision: s.revision, draft: false };
        let project = s.project.clone();
        drop(s);
        self.frames.request(Request { key, time: t, scale, project: &project, prio: prio::THUMBNAIL, view: SHARED_VIEW, catch_up: None })
    }

    fn angle_thumbnail(&self, ask: &FrameAsk) -> Option<Arc<Frame>> {
        let item = ItemId(ask.item?);
        let angle = ask.angle?;
        let s = self.try_session()?;
        let q = s.project.sequence(item)?;
        let width = ask.width.unwrap_or(240.0).max(16.0);
        let scale = (width / q.settings.width.max(1) as f32).min(1.0);
        let t = Tick(ask.time.unwrap_or(0).max(0));
        let key = FrameKey {
            target: Target::MulticamAngle(item, angle),
            frame: t.0 / (TICKS_PER_SECOND / 100),
            size: width as u32,
            revision: s.revision,
            draft: false,
        };
        let project = s.project.clone();
        drop(s);
        self.frames.request(Request { key, time: t, scale, project: &project, prio: prio::THUMBNAIL, view: SHARED_VIEW, catch_up: None })
    }

    /// A scope of the frame the Program monitor shows.
    pub fn scope(&self, req: &crate::scopes::ScopeRequest) -> Option<(usize, usize, Vec<u8>)> {
        let f = self.frames.latest(VIEW_PROGRAM)?;
        crate::scopes::render(f.w as usize, f.h as usize, &f.px, req)
    }

    /// Waveform peaks of an item's audio stream: `None` while they are being made.
    pub fn peaks(&self, item: u64, stream: usize) -> Option<Arc<Vec<(f32, f32)>>> {
        let item = ItemId(item);
        if let Some(p) = self.peaks.get(item, stream) {
            return Some(p);
        }
        if !self.peaks.is_pending(item, stream) {
            let src = self.try_session()?.source(item)?;
            self.peaks.submit(item, stream, src);
        }
        None
    }

    /// Performance counters for the Settings ▸ Performance page.
    pub fn perf(&self) -> Value {
        let st = self.frames.stats();
        let (used, budget) = self.frames.cache_usage();
        let rendered = st.rendered.load(Ordering::Relaxed);
        let engine = self.execute("perf.stats", json!({})).unwrap_or(Value::Null);
        json!({
            "frames": {
                "rendered": rendered,
                "gpu": st.gpu.load(Ordering::Relaxed),
                "cpu": st.cpu.load(Ordering::Relaxed),
                "previews": st.previews.load(Ordering::Relaxed),
                "cancelled": st.cancelled.load(Ordering::Relaxed),
                "replaced": st.replaced.load(Ordering::Relaxed),
                "panics": st.panics.load(Ordering::Relaxed),
                "meanRenderMs": if rendered == 0 { 0.0 } else { st.render_us.load(Ordering::Relaxed) as f64 / rendered as f64 / 1000.0 },
                "cacheMB": used >> 20,
                "cacheBudgetMB": budget >> 20,
                "queued": self.frames.queue_len(),
                "gpuEnabled": self.frames.gpu_enabled(),
            },
            "playback": self.player.stats(),
            "engine": engine,
            "availableMemoryMB": AVAILABLE_MEMORY.load(Ordering::Relaxed) >> 20,
        })
    }

    /// Save the project and stop the auto-save worker (the app is going away).
    pub fn shutdown(&self) {
        self.player.stop();
        self.frames.cancel_all();
        self.session().shutdown();
    }
}

/// The frame rate an item's picture plays at (30 for audio and stills).
fn item_rate(s: &Session, item: ItemId) -> FrameRate {
    s.project
        .item(item)
        .and_then(|i| match &i.kind {
            filmcraft_project::ItemKind::Sequence(q) => Some(q.settings.frame_rate),
            _ => i.as_media().and_then(|m| m.info.video.as_ref()).map(|v| v.frame_rate),
        })
        .filter(|r| r.num > 0 && r.den > 0)
        .unwrap_or(FrameRate::FPS_30)
}

fn item_width(s: &Session, item: ItemId) -> u32 {
    s.project
        .item(item)
        .and_then(|i| match &i.kind {
            filmcraft_project::ItemKind::Sequence(q) => Some(q.settings.width),
            filmcraft_project::ItemKind::Subclip { parent, .. } => {
                s.project.item(*parent).and_then(|p| p.as_media()).and_then(|m| m.info.video.as_ref()).map(|v| v.width)
            }
            _ => i.as_media().and_then(|m| m.info.video.as_ref()).map(|v| v.width),
        })
        .unwrap_or(1920)
}

/// The Program monitor's play: from the playhead to the end of the sequence (or between the
/// marks), with the sequence's mix when it plays forward at normal speed.
fn program_start(s: &Session, sr: u32, speed: f64, in_out: bool) -> Result<Start, String> {
    let seq = s.state.active_sequence.ok_or("no sequence is open")?;
    let q = s.project.sequence(seq).ok_or("no sequence is open")?;
    let rate = q.settings.frame_rate;
    let end_of_seq = q.duration();
    let (mut start, mut end) = (Tick::ZERO, end_of_seq);
    if in_out {
        start = q.mark_in.unwrap_or(Tick::ZERO);
        end = q.mark_out.unwrap_or(end_of_seq);
    }
    if end <= start {
        return Err("the sequence is empty".into());
    }
    let mut origin = s.playhead();
    if in_out || origin < start || origin >= end {
        // at (or past) the end a play starts over from the beginning, as a monitor does
        if speed >= 0.0 && (in_out || origin >= end || origin < start) {
            origin = start;
        }
        if speed < 0.0 && (origin > end || origin <= start) {
            origin = end;
        }
    }
    let mix = ((speed - 1.0).abs() < 1e-9).then(|| sequence_mix(s, seq, sr));
    Ok(Start { target: PlayTarget::Sequence(seq), origin, speed, rate, start, end, looping: false, mix })
}

/// The Source monitor's play: the clip from its playhead (or between its marks).
fn source_start(s: &Session, sr: u32, speed: f64, in_out: bool) -> Result<Start, String> {
    let item = s.state.source_item.ok_or("no clip in the Source monitor")?;
    let it = s.project.item(item).ok_or("no clip in the Source monitor")?;
    let rate = item_rate(s, item);
    let dur = it.duration();
    let (mut start, mut end) = (Tick::ZERO, dur);
    if in_out && let Some(m) = it.as_media() {
        start = m.mark_in.unwrap_or(Tick::ZERO);
        end = m.mark_out.unwrap_or(dur);
    }
    if end <= start {
        return Err("the clip has no duration".into());
    }
    let mut origin = s.state.source_playhead;
    if speed >= 0.0 && (in_out || origin >= end || origin < start) {
        origin = start;
    }
    if speed < 0.0 && (origin > end || origin <= start) {
        origin = end;
    }
    let mix = if (speed - 1.0).abs() < 1e-9 {
        match &it.kind {
            filmcraft_project::ItemKind::Sequence(_) => Some(sequence_mix(s, item, sr)),
            _ => s.source(item).map(|src| item_mix(src, sr)),
        }
    } else {
        None
    };
    Ok(Start { target: PlayTarget::Item(item), origin, speed, rate, start, end, looping: false, mix })
}

/// The program mix of sequence `seq_id` at device rate `sr`, as the desktop plays it: the newest
/// project snapshot (edits made while playing are heard), Output Mapping and the 5.1 mixdown.
fn sequence_mix(session: &Session, seq_id: ItemId, sr: u32) -> MixFn {
    use filmcraft_audio_dsp::channels::{Layout, Mixdown};
    let project = session.project.clone();
    let provider = session.media.provider(project.clone(), session.services.clone());
    let previews = session.previews.clone();
    let map = [session.prefs.audio_hardware.map_left, session.prefs.audio_hardware.map_right];
    let mixdown = Mixdown::from_id(&session.prefs.audio.mixdown_type).unwrap_or_default();
    previews.live.publish_project(project.clone());
    let mut resampler: Option<((u32, Layout), filmcraft_audio_dsp::resample::StreamResampler)> = None;
    Box::new(move |cursor: i64, buf: &mut [f32], ch: usize| {
        let project = previews.live.project().filter(|p| p.sequence(seq_id).is_some()).unwrap_or_else(|| project.clone());
        let Some(seq) = project.sequence(seq_id) else {
            buf.fill(0.0);
            return;
        };
        let n = buf.len() / ch.max(1);
        let seq_sr = seq.settings.sample_rate;
        let layout = if ch >= 6 && seq.settings.audio_master == filmcraft_project::AudioChannels::Surround51 { Layout::Surround51 } else { Layout::Stereo };
        let out = filmcraft_engine::previews::MixOutput { layout, mixdown };
        let mix = if seq_sr == sr {
            previews.mix_layout(&project, seq_id, cursor, n, &provider, out)
        } else {
            let key = (seq_sr, layout);
            if resampler.as_ref().is_none_or(|(k, _)| *k != key) {
                resampler = Some((key, filmcraft_audio_dsp::resample::StreamResampler::new(seq_sr, sr)));
            }
            let Some((_, r)) = resampler.as_mut() else {
                buf.fill(0.0);
                return;
            };
            let channels = r.process(cursor, n, |s0, m| {
                previews.mix_layout(&project, seq_id, s0, m, &provider, filmcraft_engine::previews::MixOutput { layout, mixdown }).channels
            });
            filmcraft_frame::AudioBuffer { sample_rate: sr, channels }
        };
        if mix.channels.is_empty() {
            buf.fill(0.0);
            return;
        }
        if layout == Layout::Surround51 {
            buf.fill(0.0);
            for (i, frame) in buf.chunks_mut(ch).enumerate() {
                for (c, x) in frame.iter_mut().take(6).enumerate() {
                    *x = mix.channels.get(c).and_then(|v| v.get(i)).copied().unwrap_or(0.0);
                }
            }
        } else {
            filmcraft_engine::settings::map_output(&mix.channels[0], &mix.channels[1.min(mix.channels.len() - 1)], buf, ch, map);
        }
    })
}

/// A clip's own sound (Source monitor): its first audio stream, mono to both sides.
fn item_mix(src: filmcraft_media::SharedSource, sr: u32) -> MixFn {
    Box::new(move |cursor: i64, buf: &mut [f32], ch: usize| {
        let n = buf.len() / ch.max(1);
        buf.fill(0.0);
        let Ok(audio) = src.audio(cursor.max(0), n, sr) else { return };
        let Some(left) = audio.channels.first() else { return };
        let right = audio.channels.get(1).unwrap_or(left);
        for (i, frame) in buf.chunks_mut(ch.max(1)).enumerate() {
            if let Some(l) = frame.first_mut() {
                *l = left.get(i).copied().unwrap_or(0.0);
            }
            if let Some(r) = frame.get_mut(1) {
                *r = right.get(i).copied().unwrap_or(0.0);
            }
        }
    })
}
