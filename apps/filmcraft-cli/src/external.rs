//! Local, opt-in video encoders. Only the command line supplies executables.
//! Neither project files nor commands sent to the engine can launch programs.
use crate::{Args, Session};
use command_group::{CommandGroup, GroupChild};
use filmcraft_engine::export_tools::{range_param, sequence_param, settings_from_params};
use filmcraft_export::{Format, Progress, Resolved, export_range, frame_span, sound_span, stream_i420};
use serde_json::{Value, json};
use std::error::Error;
use std::io::{self, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};
use tempfile::TempPath;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Codec {
    Av1,
    Av2,
    Vp9,
    Vvc,
}

impl Codec {
    fn parse(name: &str) -> Result<Self> {
        match name.to_ascii_lowercase().as_str() {
            "av1" => Ok(Self::Av1),
            "av2" => Ok(Self::Av2),
            "vp9" => Ok(Self::Vp9),
            "vvc" | "h266" | "h.266" => Ok(Self::Vvc),
            _ => Err("use --format av1, av2, vp9 or vvc with --external-encoder".into()),
        }
    }

    fn program(self) -> &'static str {
        match self {
            Self::Av1 => "SvtAv1EncApp",
            Self::Av2 => "svtav2",
            Self::Vp9 => "vpxenc",
            Self::Vvc => "vvencapp",
        }
    }

    fn extension(self) -> &'static str {
        if self == Self::Vvc { "266" } else { "ivf" }
    }

    fn command(self, program: &Path, r: &Resolved, frames: i64, video: &Path) -> Command {
        let mut cmd = Command::new(program);
        let (w, h) = (r.width, r.height);
        let (num, den) = (r.rate.num, r.rate.den);
        let kbps = r.target_kbps;
        match self {
            Self::Av1 | Self::Av2 => {
                cmd.args(["-i", "stdin", "-w", &w.to_string(), "-h", &h.to_string()])
                    .args(["--fps-num", &num.to_string(), "--fps-denom", &den.to_string(), "-n", &frames.to_string()])
                    .args(["--progress", "0", "--rc", "1", "--tbr", &kbps.to_string()])
                    .args(["--color-primaries", "1", "--transfer-characteristics", "13", "--matrix-coefficients", "1"])
                    .arg("-b")
                    .arg(video);
            }
            Self::Vp9 => {
                cmd.args(["--codec=vp9", "--ivf", "--i420", "--color-space=bt709", "--passes=1", "--good", "--cpu-used=4", "--end-usage=vbr", "--quiet"])
                    .args([format!("--width={w}"), format!("--height={h}"), format!("--fps={num}/{den}"), format!("--target-bitrate={kbps}")])
                    .arg("-o")
                    .arg(video)
                    .arg("-");
            }
            Self::Vvc => {
                cmd.args(["-i", "-", "-s", &format!("{w}x{h}"), "--fps", &format!("{num}/{den}"), "--sdr", "sdr_709"])
                    .args(["--refreshtype", "idr_no_radl", "--additional", "POC0IDR=1"])
                    .args(["--preset", "fast", "-p", "1", "-b", &format!("{kbps}000"), "-o"])
                    .arg(video);
            }
        }
        cmd
    }
}

fn program<'a>(a: &'a Args, option: &str, name: &str) -> Result<&'a Path> {
    let path = Path::new(a.opt(option).unwrap_or_default());
    let executable = path.file_name().and_then(|v| v.to_str()).unwrap_or_default();
    let matches = executable.eq_ignore_ascii_case(name) || executable.eq_ignore_ascii_case(&format!("{name}.exe"));
    if !path.is_absolute() || !matches || !path.is_file() {
        return Err(format!("{option} requires the absolute path of your installed {name}").into());
    }
    Ok(path)
}

// The encoder and muxer reopen their outputs by name. Keep those names private until
// publication, on the destination filesystem so no-clobber moves stay on one volume.
fn staging(parent: &Path, raw: Option<&Path>) -> io::Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    // Atomic directory creation reserves the same pair for audio and silent jobs.
    // Use the actual basename so filesystem aliases (including case) agree.
    let lock = raw.and_then(filmcraft_export::raw_lock_path);
    let name = lock.as_deref().and_then(Path::file_name);
    if let Some(name) = name {
        builder.prefix(name).rand_bytes(0);
    } else {
        builder.prefix(".filmcraft-");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = parent.metadata()?.permissions().mode();
        if mode & 0o022 != 0 && mode & 0o1000 == 0 {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "use a private output directory or a sticky shared directory"));
        }
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let workspace = builder.tempdir_in(parent).map_err(|e| {
        if name.is_some() && e.kind() == io::ErrorKind::AlreadyExists {
            io::Error::new(e.kind(), "output reserved by another or interrupted export, choose a new path")
        } else {
            e
        }
    })?;
    Ok(workspace)
}

fn check_outputs(video: &Path, wav: Option<&Path>) -> Result<()> {
    // symlink_metadata also catches a dangling sidecar link.
    for path in std::iter::once(video).chain(wav) {
        match path.symlink_metadata() {
            Ok(_) => return Err("output already exists, choose a new path".into()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

fn publish_pair(video: TempPath, path: &Path, audio: TempPath, wav: &Path) -> Result<()> {
    // The video marks completion. Never unlink a published name on error: another
    // process may already have replaced it. A lone WAV can safely be moved aside.
    audio.persist_noclobber(wav)?;
    video
        .persist_noclobber(path)
        .map_err(|e| format!("video not published: {e}. WAV saved to {}. Move it aside or retry with a new output name", wav.display()))?;
    Ok(())
}

fn staged(dir: &Path, ext: &str) -> Result<TempPath> {
    Ok(tempfile::Builder::new().suffix(&format!(".{ext}")).tempfile_in(dir)?.into_temp_path())
}

// Time only a blocked pipe write. Rendering a complex frame can take arbitrarily long.
struct Input {
    pipe: std::process::ChildStdin,
    edge: mpsc::SyncSender<()>,
}

impl Write for Input {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let _ = self.edge.send(());
        let result = self.pipe.write(bytes);
        let _ = self.edge.send(());
        result
    }

    fn flush(&mut self) -> io::Result<()> {
        self.pipe.flush()
    }
}

// Keep stdout for the CLI's JSON, and close stdin and reap the child even on a failed write.
fn encode(mut cmd: Command, timeout: Duration, finalize: Duration, write: impl FnOnce(&mut dyn Write) -> Result<()>) -> Result<()> {
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::null()).group_spawn()?;
    let sent = std::thread::scope(|scope| -> Result<()> {
        let pipe = child.inner().stdin.take().ok_or("encoder input unavailable")?;
        let (edge, events) = mpsc::sync_channel(2);
        let process = &mut child;
        let guard = std::thread::Builder::new().spawn_scoped(scope, move || {
            while events.recv().is_ok() {
                if matches!(events.recv_timeout(timeout), Err(RecvTimeoutError::Timeout)) {
                    let _ = process.kill();
                    return true;
                }
            }
            false
        })?;
        let result = write(&mut Input { pipe, edge });
        if guard.join().map_err(|_| "encoder monitor failed")? {
            return Err("video encoder stopped reading frames".into());
        }
        result
    });
    finish(child, sent, finalize, "video encoder timed out after end of input")
}

// EOF can leave buffered frames. Give draining and muxing independent budgets.
fn finish(mut child: GroupChild, sent: Result<()>, finalize: Duration, message: &str) -> Result<()> {
    let result = sent.and_then(|()| {
        let start = Instant::now();
        loop {
            if let Some(status) = child.try_wait()? {
                return Ok(status);
            }
            let left = finalize.saturating_sub(start.elapsed());
            if left.is_zero() {
                return Err(message.into());
            }
            std::thread::sleep(left.min(Duration::from_millis(50)));
        }
    });
    if result.is_err() {
        let _ = child.kill();
        child.wait()?;
    }
    let status = result?;
    if !status.success() {
        return Err(format!("external process failed ({status})").into());
    }
    Ok(())
}

pub(super) fn export(s: &Session, a: &Args, mut p: Value, out: &str) -> Result<Value> {
    if a.flag("--queue") || a.flag("--preset") || a.flag("--quality") {
        return Err("--external-encoder cannot use --queue, --preset or --quality".into());
    }
    let name = a.opt("--format").unwrap_or_default();
    let codec = Codec::parse(name)?;
    let encoder = program(a, "--external-encoder", codec.program())?;
    let path = Path::new(out);
    let dir = path.parent().filter(|v| !v.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let ext = path.extension().and_then(|x| x.to_str()).unwrap_or_default();
    let mkv = ext.eq_ignore_ascii_case("mkv");
    if !mkv && !ext.eq_ignore_ascii_case(codec.extension()) {
        return Err(format!("use a .{} output for {name}", codec.extension()).into());
    }
    if mkv && codec == Codec::Av2 {
        return Err("AV2 has no supported Matroska mapping here. Use .ivf".into());
    }
    let muxer = if mkv {
        let path = Path::new(a.opt("--external-muxer").unwrap_or_default());
        if !path.is_absolute() || !path.is_file() {
            return Err("Matroska needs --external-muxer with the absolute path of a trusted, compatible muxer".into());
        }
        Some(path)
    } else if a.flag("--external-muxer") {
        return Err("--external-muxer needs an .mkv output".into());
    } else {
        None
    };
    if let Some(patch) = p.get("settings") {
        for key in patch.as_object().ok_or("--settings requires an object")?.keys() {
            if !matches!(key.as_str(), "scale" | "frameSize" | "frameRate" | "scaling" | "bitrateKbps" | "burnCaptions" | "effects" | "includeAudio") {
                return Err(format!("unsupported external encoder setting: {key}").into());
            }
        }
    }
    // Use normal SDR export geometry, range, effects, media and offline reporting.
    p.as_object_mut().ok_or("expected export parameters")?.remove("format");
    let seq = sequence_param(s, &p, "export")?;
    let project = &s.project;
    let q = &project.sequence(seq).ok_or("no sequence")?.settings;
    q.validate()?;
    let (_, mut settings) = settings_from_params(s, &p, "export")?;
    let (selected, warnings) = range_param(s, project, seq, p.get("range"), &p, "export")?;
    settings.range = selected;
    let range = export_range(project, seq, &settings)?;
    let r = settings.resolve(q.width, q.height, q.frame_rate, q.sample_rate);
    if !(100..=100_000).contains(&settings.bitrate_kbps) {
        return Err("external bitrateKbps must be between 100 and 100000".into());
    }
    if codec == Codec::Av2 && (r.width < 64 || r.height < 64) {
        return Err("AV2 VBR needs at least 64 pixels in both dimensions".into());
    }
    let (first, end) = frame_span(r.rate, range);
    let frames = end - first;
    let wav = format!("{out}.wav");
    let workspace = staging(dir, (!mkv).then_some(path))?;
    let sidecar = (!mkv).then_some(Path::new(&wav));
    check_outputs(path, sidecar)?;
    let sources = s.media.full_res_provider(project.clone(), s.services.clone()).own_sources().recording();
    let dir = workspace.path();
    let video = staged(dir, codec.extension())?;
    encode(codec.command(encoder, &r, frames, &video), Duration::from_secs(300), Duration::from_secs(1800), |input| {
        stream_i420(project, seq, &settings, &sources, input)?;
        Ok(())
    })?;
    if video.metadata()?.len() <= 32 {
        return Err("encoder produced no video".into());
    }
    let audio = if settings.include_audio {
        let file = staged(dir, if mkv { "m4a" } else { "wav" })?;
        settings.path = file.to_str().ok_or("invalid audio path")?.to_owned();
        settings.format = if mkv { Format::Aac } else { Format::Wav };
        settings.range = Some(sound_span(r.rate, range));
        filmcraft_export::export(project, seq, &settings, &sources, &Progress::default())?;
        Some(file)
    } else {
        None
    };
    let mut result = json!({"path": out, "warnings": warnings, "offlineMedia": sources.offline_used(),
        "result": {"encoder": codec.program(), "format": name, "frames": frames, "width": r.width, "height": r.height}});
    if let Some(muxer) = muxer {
        let movie = staged(dir, "mkv")?;
        mux(muxer, &r, &video, audio.as_deref(), &movie)?;
        movie.persist_noclobber(path)?;
    } else if let Some(file) = audio {
        publish_pair(video, path, file, Path::new(&wav))?;
        result["audioPath"] = json!(wav);
    } else {
        check_outputs(path, sidecar)?;
        video.persist_noclobber(path)?;
    }
    Ok(result)
}

fn mux(program: &Path, r: &Resolved, video: &Path, audio: Option<&Path>, movie: &Path) -> Result<()> {
    let mut cmd = Command::new(program);
    cmd.args(["--quiet", "-o"]).arg(movie).args(["--default-duration", &format!("0:{}/{}fps", r.rate.num, r.rate.den)]).arg(video).args(audio);
    let child = cmd.stdin(Stdio::null()).stdout(Stdio::null()).group_spawn()?;
    finish(child, Ok(()), Duration::from_secs(1800), "Matroska muxer timed out")?;
    if movie.metadata()?.len() == 0 {
        return Err("Matroska muxer produced no movie".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_jobs_reserve_both_names_until_publication() {
        let root = tempfile::tempdir().unwrap();
        let video = root.path().join("cut.ivf");
        let other = root.path().join("other.ivf");
        let first = staging(root.path(), Some(&video)).unwrap();
        assert!(staging(root.path(), Some(&video)).is_err());
        assert!(staging(root.path(), Some(&other)).is_ok());
        drop(first);
        assert!(staging(root.path(), Some(&video)).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn a_long_raw_name_still_reserves_the_pair() {
        let root = tempfile::tempdir().unwrap();
        let video = root.path().join(format!("{}.ivf", "x".repeat(237)));
        let _lock = staging(root.path(), Some(&video)).unwrap();
        assert!(staging(root.path(), Some(&video)).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_wrapper_cannot_leave_a_descendant_holding_the_input_open() {
        let mut wrapper = Command::new("sh");
        wrapper.args(["-c", "sleep 15; exit 0"]);
        let start = Instant::now();
        let err = encode(wrapper, Duration::from_millis(300), Duration::from_secs(1), |input| {
            input.write_all(&vec![0; 4 * 1024 * 1024])?;
            Ok(())
        })
        .unwrap_err();
        assert!(err.to_string().contains("stopped reading"));
        assert!(start.elapsed() < Duration::from_secs(8));
    }

    #[cfg(unix)]
    #[test]
    fn a_stalled_muxer_has_a_separate_deadline() {
        let child = Command::new("sleep").arg("15").group_spawn().unwrap();
        let err = finish(child, Ok(()), Duration::from_millis(200), "mux timeout").unwrap_err();
        assert_eq!(err.to_string(), "mux timeout");
    }

    #[cfg(unix)]
    #[test]
    fn an_encoder_that_stalls_after_eof_is_reaped() {
        let mut idle = Command::new("sh");
        idle.args(["-c", "cat >/dev/null && exec sleep 15"]);
        let err = encode(idle, Duration::from_secs(1), Duration::from_millis(200), |input| {
            input.write_all(b"last frame")?;
            Ok(())
        })
        .unwrap_err();
        assert!(err.to_string().contains("after end of input"));
    }

    #[test]
    fn a_late_wav_collision_does_not_publish_a_silent_video() {
        let root = tempfile::tempdir().unwrap();
        let dir = staging(root.path(), None).unwrap();
        let video = root.path().join("out.ivf");
        let wav = root.path().join("out.ivf.wav");
        let picture = staged(dir.path(), "ivf").unwrap();
        let sound = staged(dir.path(), "wav").unwrap();
        std::fs::write(&wav, b"earlier mix").unwrap();
        assert!(publish_pair(picture, &video, sound, &wav).is_err());
        assert!(!video.exists());
        assert_eq!(std::fs::read(wav).unwrap(), b"earlier mix");
    }

    #[cfg(unix)]
    #[test]
    fn an_encoder_that_never_reads_the_pipe_is_stopped() {
        let mut idle = Command::new("sleep");
        idle.arg("15");
        let err = encode(idle, Duration::from_millis(150), Duration::from_secs(1), |input| {
            input.write_all(&vec![0; 4 * 1024 * 1024])?;
            Ok(())
        })
        .unwrap_err();
        assert!(err.to_string().contains("stopped reading"));
    }
}
