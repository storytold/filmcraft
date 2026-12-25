//! Native desktop bridge for composition footage and the optional session foreground.
mod footage;
mod lane;
mod provider;
mod trust;
use eframe::wgpu;
use filmcraft::link::OpenError;
use sha2::{Digest, Sha256};

pub(super) fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    // The legacy parameter protocol is selected only by an explicit worker invocation.
    if let [flag, path] = args.as_slice() {
        if flag == "--linked-preview-worker" {
            return template_worker(path.as_ref(), false);
        }
        if flag == "--linked-export-worker" {
            return template_worker(path.as_ref(), true);
        }
    }
    // Retain the renderer cache only while this desktop owns the event loop.
    let _owner = install()?;
    let result = filmcraft::run_with_link(connect);
    effectcraft_linked_render::stop_desktop_helpers();
    result?;
    Ok(())
}

fn install() -> Result<std::sync::Arc<provider::Provider>, String> {
    let owner = provider::install()?;
    filmcraft_engine::compositions::register(footage::catalog, footage::open, footage::validate)?;
    Ok(owner)
}

fn connect(request: filmcraft::link::Request<'_>) -> Result<Vec<filmcraft::link::Client>, OpenError> {
    use craft_gpu_link::budget::Buffers;
    use craft_gpu_link::{Client, Host, Source};
    use filmcraft::link::{Operation, Source as Input};

    let source = match (request.source, request.expected) {
        (Input::Composition { adapter, project }, None) => Source::Resident { adapter: adapter.clone(), project: project.into(), open: provider::open },
        (Input::Composition { adapter, project }, Some(expected)) => {
            Source::Snapshot { adapter: adapter.clone(), project: project.into(), open: provider::open_snapshot, expected }
        }
        (Input::Parameters(command), None) => command.into(),
        (Input::Parameters(command), Some(expected)) => Source::VerifiedParameters(command, Sha256::digest(&expected).into()),
    };
    let timing =
        if matches!(request.operation, Operation::Preview | Operation::ResumePreview) { "FILMCRAFT_LINK_TIMING" } else { "FILMCRAFT_LINK_EXPORT_TIMING" };
    let host = Host::new(request.device.clone(), request.queue.clone()).with_timing(std::env::var_os(timing).map(Into::into));
    let budget = request.budget;
    let cancelled = request.cancelled;
    let resident = matches!(source, Source::Resident { .. } | Source::Snapshot { .. });
    // Parameter workers have no resident scene to account for.
    let startup = resident.then(|| provider::RENDERERS.startup());
    let host = if let Some(account) = &startup { host.with_startup(account) } else { host };
    // The scene is already open. Recheck only admission, before the client
    // allocates any shared images. Startup must never wait for a handoff.
    let background = !matches!(request.operation, Operation::Preview);
    let busy = std::cell::Cell::new(false);
    let allocated = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let reserve = |frame, buffers: Buffers, export: bool, double: bool| {
        admit_link(
            background,
            cancelled,
            |blocked| {
                let mut claim = |buffers, double| reserve_buffers(&budget, buffers, export, double, blocked, &allocated);
                let Some(startup) = &startup else { return claim(buffers, double) };
                if matches!(buffers, Buffers::ParallelForeground { .. }) {
                    startup
                        .reserve(frame, (request.available_ram)(), |parallel| claim(if parallel { buffers } else { Buffers::Foreground { frame } }, parallel))
                } else {
                    startup.reserve(frame, None, |_| claim(buffers, double))
                }
            },
            |again| {
                if again {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                request.device.poll(wgpu::PollType::Poll).map(|_| ()).map_err(|e| e.to_string())
            },
        )
        .map_err(|error| {
            busy.set(matches!(error, OpenError::Busy(_)));
            error.message()
        })
    };
    let pair = |(frame, allocation), export: bool, double: bool| {
        let double = double && (export || std::env::var("FILMCRAFT_LINK_PREVIEW_SLOTS").as_deref() != Ok("1"));
        let buffers = if !export && double { Buffers::BufferedPreview { frame, allocation } } else { Buffers::Pair { frame, allocation } };
        reserve(frame, buffers, export, double)
    };
    let lanes = match request.operation {
        Operation::Preview | Operation::ResumePreview => Client::connect_preview_cancellable(host, source, cancelled, pair),
        Operation::Export { double } => Client::connect_export_cancellable(host, source, double, cancelled, pair),
        Operation::Foreground { double } => Client::connect_foreground_export_cancellable(host, source, double, cancelled, |frame, double| {
            reserve(frame, Buffers::Foreground { frame }, true, double)
        }),
        Operation::ParallelForeground => Client::connect_parallel_foreground_export_cancellable(host, source, cancelled, |frame| {
            reserve(frame, Buffers::ParallelForeground { frame }, true, true)
        }),
    }
    .map_err(|error| if busy.get() { OpenError::Busy(error.to_string()) } else { OpenError::Failed(error.to_string()) })?;
    // Admission precedes allocation. Only a successful connection can
    // contribute to usage observed by the next adapter sample.
    allocated.store(true, std::sync::atomic::Ordering::Release);
    Ok(lanes.into_iter().map(lane::wrap).collect())
}

// The old external template worker handles point settings only.
// It is independent of the finished-image renderer.
fn template_worker(path: &std::path::Path, export: bool) -> craft_gpu_link::Result<()> {
    use craft_gpu_link::BufferEffect as Setting;
    use effectcraft_linked_render::{
        Tick,
        template::{BufferEffect, Scene},
    };
    let (mut scene, bytes) = Scene::open_with_bytes(path)?;
    let digest: [u8; 32] = Sha256::digest(&bytes).into();
    drop(bytes);
    let mut revision = 1;
    let extent = scene.extent();
    let evaluate = |tick, requested| -> craft_gpu_link::Result<Vec<Setting>> {
        if requested != revision {
            if export {
                return Err("a verified export cannot change project revision".into());
            }
            scene = Scene::open(path)?;
            if scene.extent() != extent {
                return Err("reconnect after resizing the linked composition".into());
            }
            revision = requested;
        }
        Ok(scene
            .at(Tick(tick))?
            .into_iter()
            .map(|setting| match setting {
                BufferEffect::InvertRgb { mix } => Setting::InvertRgb { mix },
                BufferEffect::BrightnessContrast { brightness, contrast, legacy } => Setting::BrightnessContrast { brightness, contrast, legacy },
            })
            .collect())
    };
    if export { craft_gpu_link::serve_verified(extent, digest, evaluate) } else { craft_gpu_link::serve(extent, evaluate) }
}

// Old links can remain charged until both their queue callbacks and renderer
// destructors finish. Poll outside both budget locks and keep cancellation live.
fn admit_link<T>(
    background: bool,
    cancelled: &dyn Fn() -> bool,
    mut attempt: impl FnMut(&mut bool) -> Result<T, String>,
    mut progress: impl FnMut(bool) -> Result<(), String>,
) -> Result<T, OpenError> {
    let started = std::time::Instant::now();
    let mut retries = 0;
    let mut waiting = None;
    let outcome = loop {
        if cancelled() {
            break Err(OpenError::Failed("linked setup cancelled".into()));
        }
        let mut blocked = false;
        let result = attempt(&mut blocked);
        if result.is_ok() || !blocked || !background {
            break result.map_err(OpenError::Failed);
        }
        if retries >= 100 || started.elapsed() >= std::time::Duration::from_secs(1) {
            break result.map_err(OpenError::Busy);
        }
        waiting.get_or_insert_with(std::time::Instant::now);
        if let Err(error) = progress(retries > 0) {
            break Err(OpenError::Failed(error));
        }
        retries += 1;
    };
    if let Some(since) = waiting {
        filmcraft::link::record_link_wait(since.elapsed(), outcome.is_ok());
    }
    outcome
}

fn reserve_buffers(
    budget: &filmcraft::link::LinkAdapter,
    buffers: craft_gpu_link::budget::Buffers,
    export: bool,
    double: bool,
    blocked: &mut bool,
    allocated: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<(usize, std::sync::Arc<dyn Send + Sync>), String> {
    budget
        .reserve_for_handoff(double, blocked, allocated, |room, storage, active| craft_gpu_link::budget::choose(room, storage, active, buffers, export, double))
}

#[test]
fn export_can_reclaim_unmeasured_preview_memory_only_after_the_last_reader() {
    use craft_gpu_link::budget::{Buffers, RendererMemory};
    let adapter = filmcraft::link::LinkAdapter::unmeasured();
    let frame = 1920 * 1080 * 16;
    let ram = RendererMemory::default();
    let (slots, preview) = ram
        .reserve(frame, None, |_| {
            reserve_buffers(&adapter, Buffers::BufferedPreview { frame, allocation: frame }, false, true, &mut false, &Default::default())
        })
        .unwrap();
    assert_eq!(slots, 1);
    let viewer = preview.clone();
    drop(preview);
    assert!(reserve_buffers(&adapter, Buffers::ParallelForeground { frame }, true, true, &mut false, &Default::default()).is_err());
    let oversized = |blocked: &mut bool| reserve_buffers(&adapter, Buffers::Foreground { frame: frame * 4 }, true, false, blocked, &Default::default());
    assert!(admit_link(true, &|| false, oversized, |_| panic!("permanent refusal retried")).is_err());
    let released = std::cell::Cell::new(false);
    let export = |blocked: &mut bool| {
        ram.reserve(frame, Some(5 << 30), |pair| {
            assert_eq!(pair, released.get());
            let buffers = if pair { Buffers::ParallelForeground { frame } } else { Buffers::Foreground { frame } };
            reserve_buffers(&adapter, buffers, true, pair, blocked, &Default::default())
        })
    };
    assert!(admit_link(false, &|| false, export, |_| panic!("startup must not wait")).is_err());
    let mut last_reader = Some(viewer);
    let (lanes, output) = admit_link(true, &|| false, export, |_| {
        assert!(!released.replace(true));
        drop(last_reader.take());
        Ok(())
    })
    .unwrap();
    assert!(released.get());
    assert_eq!(lanes, 1);
    drop(output);
    assert!(oversized(&mut false).is_err());
}

#[test]
fn only_temporary_budget_pressure_can_schedule_a_preview_retry() {
    let refusal = |blocked: &mut bool| -> Result<(), String> {
        *blocked = true;
        Err("insufficient memory".into())
    };
    assert!(matches!(admit_link(true, &|| false, refusal, |_| Ok(())), Err(OpenError::Busy(_))));
    assert!(matches!(admit_link(false, &|| false, refusal, |_| Ok(())), Err(OpenError::Failed(_))));
    assert!(matches!(admit_link(true, &|| false, refusal, |_| Err("device lost".into())), Err(OpenError::Failed(_))));
}

#[test]
fn cancelled_handoff_stops_before_another_reservation() {
    let cancelled = std::cell::Cell::new(false);
    let result = admit_link(
        true,
        &|| cancelled.get(),
        |blocked| {
            assert!(!cancelled.get(), "tried to reserve after cancellation");
            *blocked = true;
            Err::<(), _>("busy".into())
        },
        |_| {
            cancelled.set(true);
            Ok(())
        },
    );
    assert!(cancelled.get() && result.is_err());
}

#[test]
fn desktop_imports_a_saved_composition_without_a_foreground() -> Result<(), Box<dyn std::error::Error>> {
    use filmcraft_frame::PixelData;
    use filmcraft_media::FrameRequest;
    use filmcraft_project::ItemId;
    use filmcraft_time::Tick;
    use serde_json::json;

    let _owner = install()?;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("title.ecproj");
    // A transparent title with no dependencies on external footage, fonts or devices.
    let project = json!({
        "schema": 2, "next_id": 8,
        "settings": {
            "bit_depth": "Bpc32", "linearize": true, "working_space": "Srgb", "blend_linear": false,
            "time_display": "Timecode", "frame_start": 0, "audio_sample_rate": 48000, "gpu_acceleration": true,
            "color_engine": "Adobe", "hdr": "Clip", "output_space": null, "working_gamma": 2.2
        },
        "items": {"7": {
            "id": 7, "name": "Title", "label": "Sandstone", "comment": "", "parent": null,
            "kind": {
                "type": "Comp", "width": 64, "height": 32, "pixel_aspect": 1.0,
                "frame_rate": {"num": 30, "den": 1}, "duration": 254016000000_i64,
                "display_start": 0, "background": [0.0, 0.0, 0.0], "work_area": [0, 254016000000_i64],
                "layers": [], "markers": [], "shutter_angle": 180.0, "shutter_phase": -90.0,
                "motion_blur_samples": 16, "motion_blur_adaptive_limit": 128, "renderer": "Classic3D",
                "hide_shy": false, "enable_motion_blur": true, "enable_frame_blending": true,
                "draft_3d": false, "preserve_frame_rate": false, "preserve_resolution": false, "poster_time": 0
            }
        }}
    });
    std::fs::write(&path, project.to_string())?;
    let mut session = filmcraft_engine::Session::default();
    let listed = session.execute("media.listCompositions", json!({"path": path}))?;
    let title = &listed["compositions"][0];
    assert_eq!(title["name"], "Title");
    let imported = session.execute("media.importCompositions", json!({"path": path, "compositions": [title["id"]]}))?;
    let item = ItemId(imported["items"][0].as_u64().ok_or("missing imported item")?);
    let source = session.media.full_res_source(&session.project, item, &*session.services).ok_or("composition offline")?;
    let request = FrameRequest::full(Tick::ZERO);
    let (frame, _) = source.video_frame_unturned(request)?;
    assert!(matches!(frame.data, PixelData::Composition(_)));
    // A consumer explicitly requesting host pixels can use the same source without a GPU.
    let cpu = source.video_frame(request)?;
    assert_eq!((cpu.width, cpu.height), (64, 32));
    assert!(!matches!(cpu.data, PixelData::Composition(_)));
    Ok(())
}
