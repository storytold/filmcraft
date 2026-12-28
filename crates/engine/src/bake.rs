//! Baking a 360 recording: the MediaSDK's stitch job turns the clip's `.insv` into an
//! equirectangular `.mp4` master in the background — the SDK's own progress, cancel through
//! `jobs.cancel` — and the finished file is imported into the project as an equirect 360
//! master the moment it lands.
//!
//! The job is the stabilizer's shape: a [`Job`](crate::Job) on the session's job list with the
//! SDK's 0..=100 percent as its progress, a [`PendingBake`] carrying what the poll still has
//! to apply, and [`poll`] — run before every headless command and on every UI frame — that
//! imports the file, gives it its interpretation and publishes the job's result. The output
//! file is reserved before the job starts (the proxies' convention: chosen folder, else the
//! Captured and Generated scratch's `Bakes`, else next to the recording) and only kept once
//! the bake is imported; a cancelled or failed bake removes the file it reserved.
//!
//! The stitch itself runs in `mediasdk_bake.exe` beside the executable that asked — the SDK's
//! GPU contexts and its teardown are process-fatal when they share an address space with the
//! editor's wgpu and Media Foundation contexts, so an abort must cost the job, never the app —
//! and falls back to stitching in-process when no helper is there (the tests, a bare CLI).

use std::io::{BufRead, Read};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use filmcraft_export::Progress;
use filmcraft_media::insta360::{Insta360View, ViewMode, ViewPose};
use filmcraft_mediasdk::StitchRequest;
use filmcraft_project::{ItemId, MediaRef, StitchType};
use serde_json::{Value, json};

use crate::commands::{CommandSpec, bad, bool_p, str_p};
use crate::insta360::{bake_request, clip_target, has_360, sdk_stitch_type, spec};
use crate::proxies::{ReservedOutput, reserve_unique_path};
use crate::{EngineError, Job, JobKind, Result, Session};

type JobResult = std::result::Result<filmcraft_export::Report, String>;

/// A bake whose file has not been imported yet: the job it belongs to, the document epoch that
/// started it (a replaced document discards the result), the reserved output — kept only once
/// the import succeeds — and the worker's outcome and settled flag, as the stabilizer's are.
pub struct PendingBake {
    pub job: u64,
    pub epoch: u64,
    pub path: String,
    pub(crate) reserved: ReservedOutput,
    pub outcome: Arc<Mutex<Option<JobResult>>>,
    pub settled: Arc<AtomicBool>,
}

/// `clip.360Bake {clip?, stitchType?, destination?, wait?}` — start the bake of the selected
/// 360 clip's recording. The stitch type defaults to the clip's own bake setting (optical flow
/// until one is written); `wait` runs the job to its end on this call instead of a thread, for
/// the CLI and the tests.
fn clip_360_bake(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "clip.360Bake";
    let Some(clip) = clip_target(s, p) else {
        return Err(bad(cmd, "select a 360 clip in the timeline"));
    };
    // Every check that can refuse the press is above the side effects: the recording, and the
    // view whose stabilization flags and bake settings the request carries.
    let (input, view, default_size) = {
        let Some((_, it)) = s.active_sequence().and_then(|q| q.find_item(clip)) else {
            return Err(bad(cmd, format!("clip {} is not on the open sequence", clip.0)));
        };
        let Some((_, media, _)) = s.project.resolve_media(it.item) else {
            return Err(bad(cmd, "the clip's media is not a file"));
        };
        let MediaRef::File { path } = &media.media else {
            return Err(bad(cmd, "the clip's media is not a file"));
        };
        (path.clone(), it.insta360.clone().unwrap_or_default(), default_output_size(media.info.video.as_ref()))
    };
    // The stitch type: the parameter when given, else the clip's own bake setting — the same
    // four names either way, and `clip.360BakeSettings` is what writes the clip's.
    let stitch_type = match str_p(p, "stitchType") {
        Some(other) => sdk_stitch_type(
            StitchType::parse(other).ok_or_else(|| bad(cmd, format!("unknown stitch type `{other}` (template, optFlow, dynamicStitch, aiStitch)")))?,
        ),
        None => sdk_stitch_type(view.bake.stitch_type),
    };
    let dir = bake_dir(
        &input,
        str_p(p, "destination"),
        crate::project_tools::trusted_scratch(s.project.settings.scratch.captured.as_deref(), s.path.as_deref(), &s.prefs.auto_save.scratch_folders).as_deref(),
    );
    let stem = Path::new(&input).file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "bake".to_string());
    // reserve the name before the job starts, as the proxies do: a competing bake numbers past it
    let output = reserve_unique_path(&dir, &stem, "_360", "mp4", &[])?;
    let out_path = output.path().to_string_lossy().into_owned();

    let id = s.next_job_id();
    let job = Job::new(id, format!("Baking {stem}"), JobKind::Other);
    job.progress.total.store(100, Ordering::Relaxed);
    let prog = job.progress.clone();
    let guard_prog = prog.clone();
    let outcome: Arc<Mutex<Option<JobResult>>> = Arc::new(Mutex::new(None));
    let outcome_for_run = outcome.clone();
    let settled = Arc::new(AtomicBool::new(false));
    let settled_for_run = settled.clone();
    let mut req = bake_request(vec![PathBuf::from(&input)], output.path().to_path_buf(), stitch_type, &view);
    // The SDK refuses an unset output size with «invalid output size: 0x0»: give it the size the
    // recording's own picture implies.
    if req.output_size.is_none() {
        req.output_size = default_size;
    }
    let out_for_run = out_path.clone();
    let started = web_time::Instant::now();
    let run = move || {
        let r = match helper_exe() {
            Some(helper) => bake_via_helper(&helper, &req, &prog, &settled_for_run),
            None => stitch_in_process(&req, &out_for_run, &prog, &settled_for_run, started),
        };
        // The final job result is published by `poll` once the file has been imported or dropped,
        // so `jobs.list` never reports success for a master that was thrown away.
        *outcome_for_run.lock().unwrap_or_else(|e| e.into_inner()) = Some(r);
        prog.finished.store(true, Ordering::Relaxed);
    };
    let run = crate::export_tools::guard_job(guard_prog, job.result.clone(), run);
    s.jobs.push(job);
    s.bake_jobs.push(PendingBake { job: id, epoch: s.document_epoch, path: out_path.clone(), reserved: output, outcome, settled });
    let wait = bool_p(p, "wait").unwrap_or(false);
    if wait {
        run();
        poll(s);
        let failed = s.jobs.iter().find(|j| j.id == id).and_then(|j| j.result.lock().unwrap_or_else(|e| e.into_inner()).clone());
        if let Some(Err(e)) = failed {
            return Err(EngineError::Other(e));
        }
    } else if let Err(e) = crate::export_tools::spawn_job(s, id, "filmcraft-bake", run) {
        // the job never started: forget it, and the reserved file drops with its pending entry
        s.jobs.retain(|j| j.id != id);
        s.bake_jobs.retain(|pj| pj.job != id);
        return Err(e);
    }
    let mut out = json!({"job": id, "clip": clip.0, "output": out_path});
    if !wait {
        out["poll"] = json!("jobs.list");
        out["cancel"] = json!("jobs.cancel");
    }
    Ok(out)
}

/// The bake helper beside this executable, when there is one: the editor ships it next to
/// itself so the SDK stitches in its own process — its GPU contexts and its teardown are
/// process-fatal when they share an address space with the editor's (wgpu, Media
/// Foundation). Without it — the tests, a bare CLI — the engine stitches in-process.
fn helper_exe() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let helper = exe.with_file_name(format!("mediasdk_bake.{}", std::env::consts::EXE_SUFFIX));
    helper.is_file().then_some(helper)
}

/// Stitch in this process, driving the SDK's own job: for the tests and headless runs, where
/// no editor's GPU contexts share the address space. Returns the bake's verdict; a stopped
/// bake reads as `stopped`.
fn stitch_in_process(req: &StitchRequest, out: &str, prog: &Progress, settled: &AtomicBool, started: web_time::Instant) -> JobResult {
    crate::stabilizer::write_status(&prog.status, settled, || "Bake 360: starting the stitch".to_string());
    let stitch = match filmcraft_mediasdk::init(None).and_then(|()| filmcraft_mediasdk::StitchJob::start(req)) {
        Ok(j) => j,
        Err(e) => {
            let msg = format!("Bake 360: {e}");
            crate::stabilizer::write_status(&prog.status, settled, || msg.clone());
            return Err(msg);
        }
    };
    loop {
        if stitch.done() {
            break;
        }
        let pct = stitch.progress().clamp(0, 100) as u64;
        prog.done.store(pct, Ordering::Relaxed);
        crate::stabilizer::write_status(&prog.status, settled, || format!("Stitching {pct}%"));
        // `jobs.cancel` sets the progress' cancel flag; the SDK's own cancel takes it from here
        if prog.cancel.load(Ordering::Relaxed) {
            stitch.cancel();
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let stopped = prog.cancel.load(Ordering::Relaxed);
    let seconds = started.elapsed().as_secs_f64();
    match stitch.wait() {
        Ok(()) if !stopped => {
            // the loop leaves on `done`, which the SDK can report one tick before its last
            // progress read: the finished bake is at 100 either way
            prog.done.store(100, Ordering::Relaxed);
            let bytes = std::fs::metadata(out).map(|m| m.len()).unwrap_or(0);
            Ok(filmcraft_export::Report { path: out.to_string(), frames: 0, seconds, bytes, render_fps: 0.0, extra_files: Vec::new(), ..Default::default() })
        }
        _ if stopped => Err("stopped".to_string()),
        Err(e) => Err(format!("Bake 360: {e}")),
        // cancelled after the stitch reported done: the file is the partial one, dropped below
        Ok(()) => Err("stopped".to_string()),
    }
}

/// Drive one bake in the helper process: spawn `mediasdk_bake.exe`, forward its `PROGRESS`
/// lines to the job, and turn its verdict into the report. Cancel is killing the helper;
/// the SDK's stderr log rides along in error reports.
fn bake_via_helper(helper: &Path, req: &StitchRequest, prog: &Progress, settled: &AtomicBool) -> JobResult {
    crate::stabilizer::write_status(&prog.status, settled, || "Bake 360: starting the bake helper".to_string());
    let mut cmd = std::process::Command::new(helper);
    for input in &req.inputs {
        cmd.arg(input);
    }
    cmd.arg("--out").arg(&req.output);
    cmd.arg("--stitch").arg(match req.stitch_type {
        filmcraft_mediasdk::StitchType::Template => "template",
        filmcraft_mediasdk::StitchType::OptFlow => "optflow",
        filmcraft_mediasdk::StitchType::DynamicStitch => "dynamicstitch",
        filmcraft_mediasdk::StitchType::AiStitch => "aistitch",
    });
    if let Some((w, h)) = req.output_size {
        cmd.arg("--size").arg(format!("{w}x{h}"));
    }
    if let Some(bps) = req.bitrate {
        cmd.arg("--bitrate-kbps").arg((bps / 1000).to_string());
    }
    cmd.arg(if req.flowstate { "--flowstate" } else { "--no-flowstate" });
    if req.directionlock {
        cmd.arg("--directionlock");
    }
    if req.denoise {
        cmd.arg("--denoise");
    }
    cmd.arg(if req.cuda { "--cuda" } else { "--no-cuda" });
    if req.h265 {
        cmd.arg("--h265");
    }
    if req.ten_bit {
        cmd.arg("--ten-bit");
    }
    if req.stitch_fusion {
        cmd.arg("--fusion");
    }
    // The Color suite's sliders by name; the unset ones ride no flag.
    let color = req.color;
    for (flag, v) in [
        ("--exposure", color.exposure),
        ("--highlights", color.highlights),
        ("--shadows", color.shadows),
        ("--contrast", color.contrast),
        ("--brightness", color.brightness),
        ("--blackpoint", color.blackpoint),
        ("--saturation", color.saturation),
        ("--vibrance", color.vibrance),
        ("--warmth", color.warmth),
        ("--tint", color.tint),
        ("--definition", color.definition),
    ] {
        if let Some(v) = v {
            cmd.arg(flag).arg(v.to_string());
        }
    }
    if let Some((true, strength)) = req.color_plus {
        cmd.arg("--color-plus").arg(strength.to_string());
    }
    if req.deflicker {
        cmd.arg("--deflicker");
    }
    if req.defringe {
        cmd.arg("--defringe");
    }
    cmd.arg("--accessory").arg(req.accessory.to_raw().to_string());
    let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| format!("could not start the bake helper: {e}"))?;
    // The SDK logs heavily on stderr: drain it on a side thread so its pipe never fills.
    let err_pipe = child.stderr.take();
    let err_thread = std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(mut e) = err_pipe {
            let _ = e.read_to_string(&mut text);
        }
        text
    });
    let mut info: Option<(f64, i64)> = None;
    let mut verdict: Option<std::result::Result<String, String>> = None;
    if let Some(stdout) = child.stdout.take() {
        for line in std::io::BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            let line = line.trim().to_string();
            if let Some(rest) = line.strip_prefix("PROGRESS ") {
                if let Ok(v) = rest.trim().parse::<i64>() {
                    let v = v.clamp(0, 100) as u64;
                    prog.done.store(v, Ordering::Relaxed);
                    crate::stabilizer::write_status(&prog.status, settled, || format!("Stitching {v}%"));
                }
            } else if let Some(rest) = line.strip_prefix("INFO ") {
                let cols: Vec<&str> = rest.split_whitespace().collect();
                if cols.len() == 4
                    && let (Ok(fps), Ok(ms)) = (cols[2].parse::<f64>(), cols[3].parse::<i64>())
                {
                    info = Some((fps, ms));
                }
            } else if let Some(rest) = line.strip_prefix("ERROR ") {
                verdict = Some(Err(rest.to_string()));
            } else if line == "OK" {
                verdict = Some(Ok(String::new()));
            }
            if prog.cancel.load(Ordering::Relaxed) {
                let _ = child.kill();
                let _ = child.wait();
                let _ = err_thread.join();
                return Err("stopped".to_string());
            }
        }
    }
    let status = child.wait().map_err(|e| format!("the bake helper failed: {e}"))?;
    let stderr_text = err_thread.join().unwrap_or_default();
    let tail: String = stderr_text.lines().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join(" | ");
    match verdict {
        Some(Ok(_)) => {}
        Some(Err(text)) => return Err(if tail.is_empty() { text } else { format!("{text} ({tail})") }),
        None => {
            let code = status.code().unwrap_or(-1);
            return Err(format!("the bake helper exited with {code} without a verdict. {tail}"));
        }
    }
    // the helper's last `PROGRESS` line can stop short of 100: the finished bake is at 100
    prog.done.store(100, Ordering::Relaxed);
    let bytes = std::fs::metadata(&req.output).map(|m| m.len()).unwrap_or(0);
    let mut report = filmcraft_export::Report {
        path: req.output.to_string_lossy().into_owned(),
        frames: 0,
        seconds: 0.0,
        bytes,
        render_fps: 0.0,
        extra_files: Vec::new(),
        ..Default::default()
    };
    if let Some((fps, ms)) = info {
        report.seconds = ms as f64 / 1000.0;
        report.render_fps = fps;
        report.frames = (fps * report.seconds).round() as u64;
    }
    Ok(report)
}

/// Where a bake's file goes: the `destination` when given, else the project's Captured and
/// Generated scratch folder's `Bakes`, else a `Bakes` folder next to the recording.
fn bake_dir(input: &str, dest: Option<&str>, scratch: Option<&Path>) -> PathBuf {
    if let Some(d) = dest.filter(|d| !d.is_empty()) {
        return PathBuf::from(d);
    }
    if let Some(d) = scratch {
        return d.join("Bakes");
    }
    Path::new(input).parent().unwrap_or(Path::new(".")).join("Bakes")
}

/// The output size a bake stitches to when nothing was chosen: the SDK refuses an unset size
/// (0×0), so the size follows the recording's own picture — a wide one (a packed dual-fisheye
/// 2:1 layout) keeps its size, a square one (a single lens) doubles into the equirectangular
/// 2:1, and anything else leaves the SDK to decide.
fn default_output_size(video: Option<&filmcraft_media::VideoStreamInfo>) -> Option<(u32, u32)> {
    let v = video?;
    let (w, h) = (v.width as f32, v.height as f32);
    if h == 0.0 {
        return None;
    }
    if w >= h * 1.8 {
        Some((v.width, v.height))
    } else if (w - h).abs() <= 0.1 * h {
        Some((v.width * 2, v.height))
    } else {
        None
    }
}

/// Import the baked master and give it the interpretation that makes the renderer read it:
/// an equirect 360 view over the whole sphere, over a picture the warp knows is an equirect
/// panorama — so a Flat view on a clip of it re-frames the baked picture (sampling it by
/// longitude and latitude), not a fused dual-fisheye working image.
fn import_baked(s: &mut Session, path: &str) -> Result<()> {
    let r = s.execute("file.import", json!({ "paths": [path] }))?;
    let Some(item) = r["items"][0].as_u64() else {
        return Err(EngineError::Other("the baked file did not import".into()));
    };
    let item = ItemId(item);
    s.edit("360 Bake", |p, _| {
        if let Some(m) = p.item_mut(item).and_then(|i| i.as_media_mut()) {
            m.interpret.insta360 = Some(Insta360View { pose: ViewPose { mode: ViewMode::Equirect, src_equirect: true, ..Default::default() } });
        }
        Ok(())
    })
}

/// Apply finished bakes: import each baked master into the project and publish the job's
/// result, drop the file of one that was stopped or failed, and discard a bake whose document
/// was replaced while it ran. Called before every headless command and on every UI frame.
pub fn poll(s: &mut Session) {
    let mut i = 0;
    while i < s.bake_jobs.len() {
        let (job_id, epoch) = {
            let pj = &s.bake_jobs[i];
            (pj.job, pj.epoch)
        };
        // The job belongs to the project that started it: a replaced document discards the bake.
        if epoch != s.document_epoch {
            let pj = &s.bake_jobs[i];
            pj.settled.store(true, Ordering::Relaxed);
            if let Some(job) = s.jobs.iter().find(|j| j.id == job_id) {
                let msg = "the document changed while its bake ran".to_string();
                job.progress.cancel.store(true, Ordering::Relaxed);
                *job.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(Err(msg.clone()));
                job.progress.finished.store(true, Ordering::Relaxed);
                *job.progress.status.lock().unwrap_or_else(|e| e.into_inner()) = msg;
            }
            s.bake_jobs.remove(i);
            continue;
        }
        let finished = match s.jobs.iter().find(|j| j.id == job_id) {
            Some(job) => job.progress.finished.load(Ordering::Relaxed),
            None => {
                s.bake_jobs.remove(i);
                continue;
            }
        };
        if !finished {
            i += 1;
            continue;
        }
        // Take the entry apart before touching the session: its file is kept only if the import
        // below succeeds, and a dropped `ReservedOutput` removes exactly the file it reserved.
        let PendingBake { reserved, path, outcome, settled, .. } = s.bake_jobs.remove(i);
        let worker = outcome.lock().unwrap_or_else(|e| e.into_inner()).take();
        settled.store(true, Ordering::Relaxed);
        let mut reserved = reserved;
        let published = match worker {
            Some(Ok(report)) => match import_baked(s, &path) {
                Ok(()) => Some(Ok(report)),
                Err(e) => Some(Err(e.to_string())),
            },
            Some(Err(e)) => Some(Err(e)),
            None => Some(Err("the bake's thread ended without a result".to_string())),
        };
        let stopped = matches!(&published, Some(Err(e)) if e == "stopped");
        if matches!(&published, Some(Ok(_))) {
            reserved.preserve();
        }
        let err_msg = match &published {
            Some(Err(e)) if !stopped => Some(e.clone()),
            _ => None,
        };
        // Publish the final result only now: a master that was dropped must not read as a
        // successful job.
        if let Some(job) = s.jobs.iter().find(|j| j.id == job_id) {
            let status = match &published {
                Some(Ok(_)) => Path::new(&path).file_name().map(|n| format!("Baked {}", n.to_string_lossy())).unwrap_or_else(|| "Baked".to_string()),
                Some(Err(_)) if stopped => "Stopped".to_string(),
                Some(Err(e)) => format!("Bake 360: {e}"),
                None => "Stopped".to_string(),
            };
            *job.progress.status.lock().unwrap_or_else(|e| e.into_inner()) = status;
            *job.result.lock().unwrap_or_else(|e| e.into_inner()) = published;
        }
        if let Some(msg) = err_msg {
            s.error_toast("clip.360Bake", format!("Bake 360: {msg}"));
        }
    }
}

pub(crate) fn commands() -> Vec<CommandSpec> {
    vec![spec(
        "clip.360Bake",
        "Bake 360…",
        &["Clip", "360 Video"],
        r#"{"clip":id?,"stitchType":"template"|"optFlow"|"dynamicStitch"|"aiStitch"? (default the clip's own bake setting),"destination":str?,"wait":bool?}"#,
        has_360,
        clip_360_bake,
    )]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EngineError;
    use crate::media_test_util::{make_movie, session_with, tmp_dir};
    use filmcraft_media::DemoScene;
    use filmcraft_project::ClipId;
    use filmcraft_time::Tick;

    fn clip_of(s: &Session, seq: ItemId) -> ClipId {
        s.project.sequence(seq).unwrap().video_tracks[0].items[0].id
    }

    /// The output folder's conventions: the chosen folder wins, else the scratch's `Bakes`,
    /// else the recording's own folder.
    #[test]
    fn the_bake_output_folder_follows_the_conventions() {
        let input = "C:/media/VID_00_001.insv";
        assert_eq!(bake_dir(input, Some("D:/out"), None), PathBuf::from("D:/out"), "the chosen folder wins");
        assert_eq!(bake_dir(input, Some(""), None), Path::new("C:/media").join("Bakes"), "an empty folder is no folder");
        assert_eq!(bake_dir(input, None, Some(Path::new("S:/scratch"))), Path::new("S:/scratch").join("Bakes"), "the scratch's Bakes");
        assert_eq!(bake_dir(input, None, None), Path::new("C:/media").join("Bakes"), "next to the recording");
    }

    /// The default output size: a wide (packed 2:1) picture keeps its size, a square one doubles
    /// into 2:1, and anything else is left to the SDK.
    #[test]
    fn the_default_output_size_follows_the_recording() {
        use filmcraft_media::MediaSource;
        let info = |w: u32, h: u32| {
            let src = filmcraft_media::generators::GeneratorSource::new(
                filmcraft_media::Generator::BarsAndTone,
                w,
                h,
                filmcraft_time::FrameRate::FPS_24,
                filmcraft_time::FrameRate::FPS_24.tick_of(24),
            );
            src.info().video.clone().expect("video")
        };
        assert_eq!(default_output_size(Some(&info(640, 320))), Some((640, 320)), "a packed 2:1 keeps its size");
        assert_eq!(default_output_size(Some(&info(32, 32))), Some((64, 32)), "a square lens doubles to 2:1");
        assert_eq!(default_output_size(Some(&info(640, 480))), None, "a 4:3 picture leaves it to the SDK");
        assert_eq!(default_output_size(None), None, "no video, no size");
    }

    /// A session without a 360 clip refuses the command, and one with a 360 clip refuses an
    /// unknown stitch type before it reserves anything.
    #[test]
    fn the_bake_gates_on_a_360_clip_and_its_stitch_type() {
        let dir = tmp_dir("insta360-bake-gate");
        let mp4 = dir.join("plain.mp4");
        make_movie(&mp4, DemoScene::Aurora, 32, 32, 4);
        let (mut s, _, seq) = session_with(&[&mp4]);
        let c = clip_of(&s, seq);
        match s.execute("clip.360Bake", json!({ "clip": c.0 })) {
            Err(EngineError::Disabled(_, why)) => assert!(why.contains("360"), "{why}"),
            other => panic!("a plain clip does not bake: {other:?}"),
        }
        let insv = dir.join("VID_20260730_084643_00_001.insv");
        make_movie(&insv, DemoScene::Aurora, 32, 32, 4);
        let (mut s2, _, seq2) = session_with(&[&insv]);
        let c2 = clip_of(&s2, seq2);
        match s2.execute("clip.360Bake", json!({ "clip": c2.0, "stitchType": "nope", "destination": dir.to_string_lossy() })) {
            Err(EngineError::BadParams { msg, .. }) => assert!(msg.contains("unknown stitch type"), "{msg}"),
            other => panic!("an unknown stitch type is refused: {other:?}"),
        }
        assert!(s2.jobs.is_empty(), "a refused press leaves no job");
        assert!(!dir.join("VID_20260730_084643_00_001_360.mp4").exists(), "a refused press reserves no file");
    }

    /// The whole bake on the test recording: the job's progress reaches 100, the file lands in
    /// the chosen folder, and the imported item reads as an equirect 360 master with a picture.
    /// The clip's bake settings ride the request: they are written first, and a master that
    /// bakes under them proves the settings reached the stitcher.
    #[test]
    fn a_real_recording_bakes_to_an_equirect_master() {
        let Ok(insv) = std::env::var("FILMCRAFT_360_TEST_INSV") else { return };
        let dir = tmp_dir("insta360-bake-real");
        let (mut s, _, seq) = session_with(&[Path::new(&insv)]);
        let c = clip_of(&s, seq);
        s.execute("clip.360BakeSettings", json!({ "clip": c.0, "exposure": 10, "saturation": -5, "definition": 30, "deflicker": true, "accessory": 3 }))
            .unwrap();
        let r = s
            .execute("clip.360Bake", json!({ "clip": c.0, "stitchType": "template", "destination": dir.to_string_lossy(), "wait": true }))
            .unwrap_or_else(|e| panic!("the bake failed: {e}"));
        let out = r["output"].as_str().expect("the output path");
        assert!(Path::new(out).is_file(), "{out} was not written");
        assert!(Path::new(out).parent() == Some(dir.as_path()), "{out} is not in the chosen folder");
        // the job reports its end
        let job_id = r["job"].as_u64().unwrap();
        let job = s.jobs.iter().find(|j| j.id == job_id).expect("the job");
        assert!(job.progress.finished.load(Ordering::Relaxed), "the job is not finished");
        assert_eq!(job.progress.done.load(Ordering::Relaxed), 100, "the progress did not reach 100");
        assert!(matches!(job.result.lock().unwrap_or_else(|e| e.into_inner()).as_ref(), Some(Ok(_))), "the job did not succeed");
        // the baked master is in the project, reads as equirect, and plays
        let (item_id, item) = s
            .project
            .items
            .iter()
            .find(|(_, i)| i.as_media().is_some_and(|m| matches!(&m.media, MediaRef::File { path } if path == out)))
            .expect("the baked file is in the project");
        let m = item.as_media().unwrap();
        let v = m.interpret.insta360.as_ref().expect("the master carries a view");
        assert_eq!(v.pose.mode, ViewMode::Equirect, "the master reads as equirect");
        assert!(v.pose.src_equirect, "the master's picture is an equirect panorama, not a fused working image");
        let src = s.media.source_for(&s.project, *item_id, &*s.services).expect("the master opens");
        let frame = src.video_frame(filmcraft_media::FrameRequest::full(Tick::ZERO)).expect("a frame decodes");
        assert!(frame.width > 0 && frame.height > 0, "the master has a picture");
    }
}
