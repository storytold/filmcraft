//! Local, opt-in video encoders. Only the command line supplies executables.
//! Neither project files nor commands sent to the engine can launch programs.
use crate::{Args, Session};
use filmcraft_engine::export_tools::{range_param, sequence_param, settings_from_params};
use filmcraft_export::{Format, Progress, Resolved, export_range, frame_span, sound_span, stream_i420};
use serde_json::{Value, json};
use std::error::Error;
use std::path::Path;
use std::process::{Command, Stdio};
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
                cmd.args(["--codec=vp9", "--ivf", "--i420", "--passes=1", "--good", "--cpu-used=4", "--end-usage=vbr", "--quiet"])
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

fn staged(dir: &Path, ext: &str) -> Result<TempPath> {
    Ok(tempfile::Builder::new().suffix(&format!(".{ext}")).tempfile_in(dir)?.into_temp_path())
}

// Keep stdout for the CLI's JSON, and close stdin and reap the child even on a failed write.
fn encode(mut cmd: Command, write: impl FnOnce(std::process::ChildStdin) -> Result<()>) -> Result<()> {
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::null()).spawn()?;
    let sent = child.stdin.take().ok_or_else(|| Box::<dyn Error>::from("encoder input unavailable")).and_then(write);
    if sent.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    sent?;
    if !status.success() {
        return Err(format!("video encoder failed ({status})").into());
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
    if path.try_exists()? || (!mkv && settings.include_audio && Path::new(&wav).try_exists()?) {
        return Err("output already exists, choose a new path".into());
    }
    let sources = s.media.full_res_provider(project.clone(), s.services.clone()).own_sources().recording();
    let video = staged(dir, codec.extension())?;
    encode(codec.command(encoder, &r, frames, &video), |input| {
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
    } else {
        video.persist_noclobber(path)?;
        if let Some(file) = audio {
            file.persist_noclobber(&wav).map_err(|e| format!("video saved to {out} but could not save {wav}: {e}"))?;
            result["audioPath"] = json!(wav);
        }
    }
    Ok(result)
}

fn mux(program: &Path, r: &Resolved, video: &Path, audio: Option<&Path>, movie: &Path) -> Result<()> {
    let mut cmd = Command::new(program);
    cmd.args(["--quiet", "-o"]).arg(movie).args(["--default-duration", &format!("0:{}/{}fps", r.rate.num, r.rate.den)]).arg(video).args(audio);
    let status = cmd.stdin(Stdio::null()).stdout(Stdio::null()).status()?;
    if !status.success() || movie.metadata()?.len() == 0 {
        return Err(format!("Matroska mux failed ({status})").into());
    }
    Ok(())
}
