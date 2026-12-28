//! The standalone bake helper: the engine spawns this exe for a 360 bake instead of
//! stitching in-process, when it sits beside the executable that asked.
//!
//! The SDK turns process-fatal when its GPU contexts share an address space with the
//! editor's own (wgpu, Media Foundation), and its teardown faults on a clean exit —
//! crash dumps of the fork build, 2026-12-25: `StartStitch` aborting inside
//! `MediaSDK.dll` from a job thread while the identical parameters stitch fine in a
//! clean process, and `~VideoStitcher` faulting through a null vtable call in
//! `execute_onexit_table` once the stitch had finished and the verdict was written.
//! Run here — an abort costs the job, never the editor — and cancel is the engine
//! killing this process.
//!
//! Usage:
//!   mediasdk_bake.exe <inputs...> --out <file.mp4>
//!       [--stitch template|optflow|dynamicstitch|aistitch] [--size WxH]
//!       [--bitrate-kbps N] [--flowstate|--no-flowstate] [--directionlock] [--denoise]
//!       [--cuda|--no-cuda] [--h265] [--ten-bit] [--fusion]
//!       [--exposure N]...[--definition N] [--color-plus [strength]] [--deflicker]
//!       [--defringe] [--accessory K]
//!
//! Protocol on stdout, one line at a time:
//!   `PROGRESS <0..100>` — repeating SDK progress
//!   `INFO <w> <h> <fps> <duration_ms>` — the baked file's properties, once
//!   `OK` — success (exit 0), or `ERROR <text>` — failure (non-zero exit)
//! The SDK's own log goes to stderr; the engine captures it for error reports.

use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use filmcraft_mediasdk::{CameraAccessoryType, ColorSuite, StitchJob, StitchRequest, StitchType};

fn say(line: &str) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

/// The Color suite's slider a flag names (`--exposure` .. `--definition`), or `None`
/// for an unknown name — the Color suite's one parse shared by the eleven flags.
fn color_slot<'a>(color: &'a mut ColorSuite, name: &str) -> Option<&'a mut Option<i32>> {
    match name {
        "exposure" => Some(&mut color.exposure),
        "highlights" => Some(&mut color.highlights),
        "shadows" => Some(&mut color.shadows),
        "contrast" => Some(&mut color.contrast),
        "brightness" => Some(&mut color.brightness),
        "blackpoint" => Some(&mut color.blackpoint),
        "saturation" => Some(&mut color.saturation),
        "vibrance" => Some(&mut color.vibrance),
        "warmth" => Some(&mut color.warmth),
        "tint" => Some(&mut color.tint),
        "definition" => Some(&mut color.definition),
        _ => None,
    }
}

/// End the process without running the CRT's atexit handlers or any DLL detach.
///
/// The SDK registers a teardown there that faults on exit even though the stitch
/// completed and the verdict was already written. `ExitProcess` skips atexit but
/// still runs `DLL_PROCESS_DETACH`, which the SDK's own cleanup lives behind; only
/// `TerminateProcess` bypasses both. Every completed bake would otherwise drop a
/// crash dump. By the time we terminate, the output file is closed by the SDK and
/// stdout is flushed line by line in [`say`].
#[cfg(windows)]
fn terminate(code: i32) -> ! {
    let _ = std::io::stdout().flush();
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut std::ffi::c_void;
        fn TerminateProcess(handle: *mut std::ffi::c_void, exit_code: u32) -> i32;
    }
    unsafe {
        // Never returns: the process is gone before the call completes.
        TerminateProcess(GetCurrentProcess(), code as u32);
    }
    std::process::exit(code)
}

#[cfg(not(windows))]
fn terminate(code: i32) -> ! {
    std::process::exit(code)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut inputs: Vec<PathBuf> = Vec::new();
    let mut output: Option<PathBuf> = None;
    let mut stitch_type = StitchType::OptFlow;
    let mut size: Option<(u32, u32)> = None;
    let mut bitrate_kbps: Option<u64> = None;
    let mut color = ColorSuite::default();
    let mut color_plus: Option<(bool, f32)> = None;
    let mut accessory = CameraAccessoryType::default();
    let (mut flowstate, mut directionlock, mut denoise, mut cuda, mut h265, mut ten_bit, mut fusion) = (true, false, false, true, false, false, false);
    let mut deflicker = false;
    let mut defringe = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--out" => {
                i += 1;
                if let Some(a) = args.get(i) {
                    output = Some(PathBuf::from(a));
                }
            }
            "--stitch" => {
                i += 1;
                if let Some(a) = args.get(i) {
                    stitch_type = match a.to_ascii_lowercase().as_str() {
                        "template" => StitchType::Template,
                        "dynamicstitch" => StitchType::DynamicStitch,
                        "aistitch" => StitchType::AiStitch,
                        _ => StitchType::OptFlow,
                    };
                }
            }
            "--size" => {
                i += 1;
                if let Some(a) = args.get(i)
                    && let Some((w, h)) = a.split_once('x').or_else(|| a.split_once('*'))
                    && let (Ok(w), Ok(h)) = (w.trim().parse(), h.trim().parse())
                {
                    size = Some((w, h));
                }
            }
            "--bitrate-kbps" => {
                i += 1;
                if let Some(a) = args.get(i)
                    && let Ok(v) = a.trim().parse()
                {
                    bitrate_kbps = Some(v);
                }
            }
            "--flowstate" => flowstate = true,
            "--no-flowstate" => flowstate = false,
            "--directionlock" => directionlock = true,
            "--denoise" => denoise = true,
            "--cuda" => cuda = true,
            "--no-cuda" => cuda = false,
            "--h265" => h265 = true,
            "--ten-bit" => ten_bit = true,
            "--fusion" => fusion = true,
            "--deflicker" => deflicker = true,
            "--defringe" => defringe = true,
            "--accessory" => {
                i += 1;
                if let Some(a) = args.get(i).and_then(|s| s.trim().parse::<i32>().ok()) {
                    accessory = CameraAccessoryType::from_raw(a);
                }
            }
            // `--color-plus [strength]`: the strength is the next argument when it
            // reads as a number, and 1.0 (the SDK default) when it does not.
            "--color-plus" => {
                let next = args.get(i + 1);
                let strength = next.and_then(|s| s.trim().parse::<f32>().ok()).filter(|s| s.is_finite()).unwrap_or(1.0);
                if next.is_some_and(|s| s.trim().parse::<f32>().is_ok()) {
                    i += 1;
                }
                color_plus = Some((true, strength));
            }
            // `--exposure N` .. `--definition N`: the Color suite's sliders; anything
            // else is an input path.
            other => {
                if let Some(slot) = other.strip_prefix("--").and_then(|n| color_slot(&mut color, n))
                    && let Some(a) = args.get(i + 1).and_then(|s| s.trim().parse::<i32>().ok())
                {
                    *slot = Some(a);
                    i += 1;
                } else {
                    inputs.push(PathBuf::from(other));
                }
            }
        }
        i += 1;
    }
    let Some(output) = output else {
        println!("ERROR usage: mediasdk_bake.exe <inputs...> --out <file.mp4> [options]");
        terminate(2);
    };
    if inputs.is_empty() {
        println!("ERROR no input files");
        terminate(2);
    }
    if !filmcraft_mediasdk::available() {
        println!("ERROR this build has no Insta360 MediaSDK (set INSTA360_MEDIASDK_DIR and rebuild)");
        terminate(3);
    }
    if let Err(e) = filmcraft_mediasdk::init(None) {
        println!("ERROR MediaSDK init failed: {e}");
        terminate(4);
    }
    let request = StitchRequest {
        inputs,
        output: output.clone(),
        stitch_type,
        output_size: size,
        bitrate: bitrate_kbps.map(|kb| kb.saturating_mul(1000)),
        flowstate,
        directionlock,
        denoise,
        cuda,
        h265,
        ten_bit,
        stitch_fusion: fusion,
        color,
        color_plus,
        deflicker,
        defringe,
        accessory,
    };
    let job = match StitchJob::start(&request) {
        Ok(j) => j,
        Err(e) => {
            println!("ERROR the SDK refused the stitch: {e}");
            terminate(5);
        }
    };
    let mut last = -1;
    loop {
        if job.done() {
            break;
        }
        let p = job.progress().clamp(0, 100);
        if p != last {
            say(&format!("PROGRESS {p}"));
            last = p;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    match job.wait() {
        Ok(()) => {
            let out: &std::path::Path = output.as_path();
            if let Ok(info) = filmcraft_mediasdk::media_file_info(&[out]) {
                say(&format!("INFO {} {} {:.3} {}", info.width, info.height, info.fps, info.duration_ms));
            }
            say("OK");
            terminate(0);
        }
        Err(e) => {
            println!("ERROR {e}");
            terminate(6);
        }
    }
}
