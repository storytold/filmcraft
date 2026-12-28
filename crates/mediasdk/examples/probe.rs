//! Probe the MediaSDK from the command line:
//!
//! ```text
//! cargo run -p filmcraft-mediasdk --example probe                       # status + version
//! cargo run -p filmcraft-mediasdk --example probe -- VID_....insv       # + media info
//! cargo run -p filmcraft-mediasdk --example probe -- in.insv out.mp4    # + a bake (optflow)
//!
//! A trailing `.mp4` argument is the bake output; everything before it is the
//! input (one insv, or a `_00_`/`_10_` pair: `probe -- front.insv back.insv out.mp4`).
//! ```

use std::{
    path::PathBuf,
    process::ExitCode,
    thread,
    time::{Duration, Instant},
};

use filmcraft_mediasdk::{self as mediasdk, MediaFileInfo, StitchJob, StitchRequest, StitchType};

fn main() -> ExitCode {
    let args: Vec<PathBuf> = std::env::args().skip(1).map(PathBuf::from).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("probe: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[PathBuf]) -> Result<(), mediasdk::MediaSdkError> {
    println!("mediasdk linked: {}", mediasdk::available());
    if !mediasdk::available() {
        println!("set INSTA360_MEDIASDK_DIR to an extracted package and rebuild");
        return Ok(());
    }
    mediasdk::init(None)?;
    println!("version: {}", mediasdk::version().unwrap_or_default());

    // The last argument is the mp4 to bake when it names one; everything
    // before it is the input (one insv, or a _00_/_10_ pair).
    let output = args.last().filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("mp4")));
    match output {
        None => {
            if !args.is_empty() {
                print_info(args)?;
            }
        }
        Some(out) => {
            let inputs = &args[..args.len() - 1];
            print_info(inputs)?;
            bake(inputs, out)?;
        }
    }
    Ok(())
}

fn print_info(inputs: &[PathBuf]) -> Result<(), mediasdk::MediaSdkError> {
    let paths: Vec<&std::path::Path> = inputs.iter().map(|p| p.as_path()).collect();
    let MediaFileInfo { media_type, width, height, fps, bitrate, duration_ms } = mediasdk::media_file_info(&paths)?;
    println!("media type: {media_type}");
    println!("{width}x{height} @ {fps:.3} fps");
    println!("bitrate: {bitrate} bps, duration: {} ms", duration_ms);
    Ok(())
}

fn bake(inputs: &[PathBuf], output: &std::path::Path) -> Result<(), mediasdk::MediaSdkError> {
    let request = StitchRequest {
        inputs: inputs.to_vec(),
        output: output.to_path_buf(),
        stitch_type: StitchType::OptFlow,
        output_size: None,
        bitrate: None,
        flowstate: true,
        directionlock: false,
        denoise: false,
        cuda: true,
        h265: false,
        ten_bit: false,
        stitch_fusion: false,
        color: mediasdk::ColorSuite::default(),
        color_plus: None,
        deflicker: false,
        defringe: false,
        accessory: mediasdk::CameraAccessoryType::default(),
    };
    println!("baking {} -> {} ...", inputs.len(), output.display());
    let job = StitchJob::start(&request)?;
    let started = Instant::now();
    let mut last = -1;
    while !job.done() {
        let p = job.progress();
        if p != last {
            last = p;
            println!("progress: {p}%");
        }
        thread::sleep(Duration::from_millis(250));
    }
    job.wait()?;
    println!("baked in {:.1}s", started.elapsed().as_secs_f32());
    Ok(())
}
