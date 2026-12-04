//! `audio.denoise`: remove background noise from the audio of the selected clips with the RNNoise
//! neural network, run by FFmpeg's `arnndn` filter on this computer. The cleaned audio is added as a
//! new audio clip on a new track at the clip's place, and the original audio clip is switched off
//! (not deleted), so it can be switched back on.
//!
//! Needs FFmpeg on the PATH and the model file `sh.rnnn` in `<data dir>/models/rnnoise/` (it is not
//! bundled: see `docs/audio-denoise.md`). Without either the command says so and changes nothing.
//! It works on clips at normal speed whose media is a file on disk.
//!
//! With `background` and no cleaned file yet it starts a job (progress in the Progress panel) and
//! returns `{"job": id}`; run it again when the job is done to add the track. Without `background`
//! it waits for FFmpeg.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

use filmcraft_project::{ClipId, ItemId, MediaRef};
use filmcraft_time::Tick;

use crate::commands::{CommandSpec, bad, clips_p, has_selection};
use crate::{EngineError, Result, Session};

const CMD: &str = "audio.denoise";
const MODEL_FILE: &str = "sh.rnnn";

/// What to clean: one audio clip's source range.
#[derive(Clone, Debug, PartialEq)]
struct Piece {
    /// The audio clip that gets switched off.
    clip: ClipId,
    item: ItemId,
    source: String,
    source_in: Tick,
    duration: Tick,
    start: Tick,
}

pub fn model_path() -> Option<PathBuf> {
    crate::transcript::models_dir().map(|d| d.join("rnnoise").join(MODEL_FILE))
}

/// Whether the noise model is installed (FFmpeg is looked for when the command runs).
pub fn model_installed() -> bool {
    model_path().is_some_and(|m| m.is_file())
}

fn cache_dir() -> Option<PathBuf> {
    crate::autosave::default_data_dir().map(|d| d.join("cache").join("denoise"))
}

/// Where the cleaned audio of `p` goes. The name follows what was cleaned, so asking again for the
/// same range finds the file.
fn output_for(dir: &Path, p: &Piece, model_size: u64) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (&p.source, p.source_in.0, p.duration.0, model_size).hash(&mut h);
    dir.join(format!("{:016x}.wav", h.finish()))
}

/// The FFmpeg arguments that clean `p.source` into `out`; run in the model's folder so the model
/// is a bare file name (a Windows path in a filter option needs escaping).
fn ffmpeg_args(p: &Piece, out: &Path) -> Vec<String> {
    vec![
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-y".into(),
        "-ss".into(),
        format!("{:.6}", p.source_in.seconds()),
        "-t".into(),
        format!("{:.6}", p.duration.seconds()),
        // a project file could name `http:` or `concat:` as the media path
        "-protocol_whitelist".into(),
        "file".into(),
        "-i".into(),
        p.source.clone(),
        "-vn".into(),
        "-af".into(),
        format!("arnndn=m={MODEL_FILE}"),
        "-c:a".into(),
        "pcm_s16le".into(),
        out.to_string_lossy().into_owned(),
    ]
}

/// Run FFmpeg for `p`. The file appears only when complete.
fn clean(p: &Piece, model: &Path, out: &Path) -> std::result::Result<(), String> {
    let part = out.with_extension("part.wav");
    let mut args = ffmpeg_args(p, &part);
    // the last argument is the output
    if let Some(last) = args.last_mut() {
        *last = part.to_string_lossy().into_owned();
    }
    let run = Command::new("ffmpeg")
        .args(&args)
        .current_dir(model.parent().unwrap_or(Path::new(".")))
        .output()
        .map_err(|e| format!("cannot run ffmpeg ({e}); install FFmpeg and make sure `ffmpeg` is on the PATH"))?;
    if !run.status.success() {
        let _ = std::fs::remove_file(&part);
        return Err(format!("ffmpeg failed: {}", String::from_utf8_lossy(&run.stderr).lines().last().unwrap_or("unknown error")));
    }
    std::fs::rename(&part, out).map_err(|e| e.to_string())
}

/// The audio clips to clean for the selected (or named) clips: an audio clip itself, or the audio
/// clips that belong to a selected video clip (the same media at the same place).
fn pieces(s: &Session, p: &Value) -> Result<Vec<Piece>> {
    let q = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let mut out: Vec<Piece> = Vec::new();
    for c in clips_p(s, p) {
        let Some((_, it)) = q.find_item(c) else { continue };
        let audio: Vec<_> = if q.audio_tracks.iter().any(|t| t.item(c).is_some()) {
            vec![it]
        } else {
            q.audio_tracks.iter().flat_map(|t| t.items.iter()).filter(|a| a.item == it.item && a.start == it.start && a.duration == it.duration).collect()
        };
        for a in audio {
            if (a.speed - 1.0).abs() > 1e-9 {
                return Err(bad(CMD, "clips with a speed change are not supported"));
            }
            let media = s.project.item(a.item).and_then(|i| i.as_media()).ok_or_else(|| bad(CMD, "only clips of media files can be cleaned"))?;
            let MediaRef::File { path } = &media.media else { return Err(bad(CMD, "only clips of media files can be cleaned")) };
            let piece = Piece { clip: a.id, item: a.item, source: path.clone(), source_in: a.source_in, duration: a.duration, start: a.start };
            if !out.iter().any(|x| x.clip == piece.clip) {
                out.push(piece);
            }
        }
    }
    if out.is_empty() {
        return Err(bad(CMD, "select a clip that has audio"));
    }
    Ok(out)
}

/// Why this build or computer cannot clean audio, if so.
fn availability() -> std::result::Result<(PathBuf, PathBuf), String> {
    let model = model_path().filter(|m| m.is_file()).ok_or_else(|| {
        format!("the noise model {MODEL_FILE} is not installed; put it in the `rnnoise` folder inside the models folder (docs/audio-denoise.md)")
    })?;
    let dir = cache_dir().ok_or("no data folder for the cleaned audio")?;
    Ok((model, dir))
}

fn denoise(s: &mut Session, p: &Value) -> Result<Value> {
    let (model, dir) = availability().map_err(EngineError::Other)?;
    let model_size = std::fs::metadata(&model).map(|m| m.len()).unwrap_or(0);
    let pieces = pieces(s, p)?;
    let work: Vec<(Piece, PathBuf)> = pieces
        .into_iter()
        .map(|pc| {
            let out = output_for(&dir, &pc, model_size);
            (pc, out)
        })
        .collect();
    let missing: Vec<(Piece, PathBuf)> = work.iter().filter(|(_, o)| !o.is_file()).cloned().collect();
    if !missing.is_empty() {
        std::fs::create_dir_all(&dir).map_err(|e| EngineError::Other(format!("{}: {e}", dir.display())))?;
        let run = move || -> std::result::Result<String, String> {
            for (pc, out) in &missing {
                clean(pc, &model, out)?;
            }
            Ok(format!("Cleaned the audio of {} clip{}", missing.len(), if missing.len() == 1 { "" } else { "s" }))
        };
        if p.get("background").and_then(Value::as_bool).unwrap_or(false) {
            let job = crate::narration::new_job(s, "Removing noise from audio".into());
            let (prog, res) = (job.progress.clone(), job.result.clone());
            let wait = p.get("wait").and_then(Value::as_bool).unwrap_or(false);
            let id = crate::narration::spawn(s, job, wait, "filmcraft-denoise", move || {
                let t0 = web_time::Instant::now();
                *prog.status.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = "Removing noise…".into();
                crate::narration::finish(&prog, &res, run(), t0);
            })?;
            return Ok(json!({"job": id}));
        }
        run().map_err(EngineError::Other)?;
    }
    // every cleaned file exists: add each as a new clip, then switch the original off
    let mut added = Vec::new();
    for (pc, out) in &work {
        let r = s.execute("file.import", json!({"path": out.to_string_lossy()}))?;
        let item = r["items"][0].as_u64().ok_or_else(|| EngineError::Other("the cleaned audio could not be imported".into()))?;
        let placed = s.execute("timeline.place", json!({"item": item, "audioTrack": "new", "time": pc.start.0}))?;
        added.push(placed["clips"][0].clone());
        s.edit_sequence("Switch Off Original Audio", |q, _, _| {
            if let Some((_, it)) = q.find_item_mut(pc.clip) {
                it.enabled = false;
            }
            Ok(())
        })?;
    }
    Ok(json!({"cleaned": work.len(), "clips": added}))
}

pub fn commands() -> Vec<CommandSpec> {
    vec![CommandSpec {
        id: CMD,
        label: "Remove Noise from Audio",
        menu: &[],
        shortcut: None,
        params: r#"{"clips":[id]?,"background":bool?,"wait":bool?}"#,
        enabled: has_selection,
        run: denoise,
        journal: true,
        named: crate::commands::NamedKeys::NONE,
    }]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn piece() -> Piece {
        Piece {
            clip: ClipId(1),
            item: ItemId(2),
            source: "in.mp4".into(),
            source_in: Tick::from_seconds_f64(1.5),
            duration: Tick::from_seconds_f64(4.0),
            start: Tick(0),
        }
    }

    #[test]
    fn ffmpeg_cuts_the_clips_range_and_uses_the_model_by_bare_name() {
        let a = ffmpeg_args(&piece(), Path::new("out.wav"));
        let at = |flag: &str| a.iter().position(|x| x == flag).and_then(|i| a.get(i + 1)).cloned();
        assert_eq!(at("-ss").as_deref(), Some("1.500000"));
        assert_eq!(at("-t").as_deref(), Some("4.000000"));
        assert_eq!(at("-af").as_deref(), Some("arnndn=m=sh.rnnn"));
        assert!(a.contains(&"-vn".to_string()), "no video");
        let (w, i) = (a.iter().position(|x| x == "-protocol_whitelist").unwrap(), a.iter().position(|x| x == "-i").unwrap());
        assert!(w < i && a[w + 1] == "file", "only local files, set before the input");
        assert_eq!(a.last().map(String::as_str), Some("out.wav"));
    }

    #[test]
    fn the_output_name_follows_what_was_cleaned() {
        let dir = Path::new("c");
        let (a, mut b) = (piece(), piece());
        assert_eq!(output_for(dir, &a, 10), output_for(dir, &a, 10), "the same range finds the same file");
        b.duration = Tick::from_seconds_f64(5.0);
        assert_ne!(output_for(dir, &a, 10), output_for(dir, &b, 10));
        assert_ne!(output_for(dir, &a, 10), output_for(dir, &a, 11), "another model is another file");
    }

    #[test]
    fn a_video_clip_gives_its_linked_audio_and_the_demo_has_no_file_media() {
        let mut s = Session::default();
        s.execute("file.openDemoProject", json!({})).unwrap();
        let clip = s.active_sequence().unwrap().video_tracks[0].items[0].id;
        s.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
        // the demo's media are generators, not files: refused with a reason, nothing changed
        let before = s.history.undo.len();
        let e = s.execute(CMD, json!({})).unwrap_err().to_string();
        assert!(e.contains("media files") || e.contains("not installed"), "{e}");
        assert_eq!(s.history.undo.len(), before);
    }

    /// The whole path with the real model and FFmpeg: a noisy WAV is cleaned, added on a new audio
    /// track at the same place, and the original clip is switched off. Skipped where FFmpeg or the
    /// model is missing.
    #[test]
    fn cleans_a_real_file_into_a_new_track_and_switches_the_original_off() {
        if availability().is_err() || Command::new("ffmpeg").arg("-version").output().is_err() {
            filmcraft_testkit::skip("audio.denoise", "FFmpeg or the RNNoise model is not installed");
            return;
        }
        let dir = std::env::temp_dir().join(format!("fc-denoise-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wav = dir.join("noisy.wav");
        let made = Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi", "-i", "sine=f=300:d=3", "-f", "lavfi", "-i", "anoisesrc=d=3:c=pink:a=0.3"])
            .args(["-filter_complex", "[0][1]amix=inputs=2:duration=first,volume=2"])
            .arg(&wav)
            .status()
            .unwrap();
        assert!(made.success());

        let mut s = Session::default();
        s.execute("file.openDemoProject", json!({})).unwrap();
        let item = s.execute("file.import", json!({"path": wav.to_string_lossy()})).unwrap()["items"][0].as_u64().unwrap();
        let clip = s.execute("timeline.place", json!({"item": item, "track": "A2", "time": 0})).unwrap()["clips"][0].as_u64().unwrap();
        s.execute("timeline.select", json!({"clips": [clip]})).unwrap();
        let tracks = s.active_sequence().unwrap().audio_tracks.len();

        let r = s.execute(CMD, json!({})).unwrap();
        assert_eq!(r["cleaned"], 1, "{r}");
        let q = s.active_sequence().unwrap();
        assert_eq!(q.audio_tracks.len(), tracks + 1, "a new audio track holds the cleaned clip");
        let original = q.find_item(ClipId(clip)).unwrap().1;
        assert!(!original.enabled, "the original is switched off, not deleted");
        let cleaned = q.find_item(ClipId(r["clips"][0].as_u64().unwrap())).unwrap().1;
        assert!(cleaned.enabled && cleaned.start == original.start);
        assert!((cleaned.duration.seconds() - original.duration.seconds()).abs() < 0.1, "the cleaned clip is as long as the original");
        // asking again finds the cleaned file instead of running FFmpeg again
        let cached =
            output_for(&cache_dir().unwrap(), &pieces(&s, &json!({"clips": [clip]})).unwrap()[0], std::fs::metadata(model_path().unwrap()).unwrap().len());
        assert!(cached.is_file());
        let _ = std::fs::remove_file(cached);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
