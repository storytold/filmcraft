#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
#![forbid(unsafe_code)]
mod lane;
mod provider;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if let [flag, path] = args.as_slice()
        && flag == "--linked-preview-worker"
    {
        return template_worker(path.as_ref());
    }
    // Retain the renderer cache only while this desktop owns the event loop.
    let _owner = provider::install()?;
    filmcraft::run_with_link(connect)?;
    Ok(())
}

fn connect(request: filmcraft::link::Request<'_>) -> Result<Vec<filmcraft::link::Client>, String> {
    use craft_gpu_link::budget::{Buffers, RendererMemory};
    use craft_gpu_link::{Client, Host, Source};
    use filmcraft::link::{Operation, Source as Input};

    let source = match request.source {
        Input::Composition { adapter, project } => Source::Resident { adapter: adapter.clone(), project: project.into(), open: provider::open },
        Input::Parameters(command) => command.into(),
    };
    let timing = if matches!(request.operation, Operation::Preview) { "FILMCRAFT_LINK_TIMING" } else { "FILMCRAFT_LINK_EXPORT_TIMING" };
    let host = Host::new(request.device.clone(), request.queue.clone()).with_timing(std::env::var_os(timing).map(Into::into));
    let budget = request.budget;
    let cancelled = request.cancelled;
    static RENDERERS: std::sync::LazyLock<RendererMemory> = std::sync::LazyLock::new(RendererMemory::default);
    let resident = matches!(source, Source::Resident { .. });
    // Sample and commit under one adapter lock. The shared policy sees
    // only byte counts. OS handles stay on the host side of the callback.
    let reserve = |buffers: Buffers, export: bool, double: bool| reserve_buffers(budget, buffers, export, double);
    let pair = |(frame, allocation), export: bool, double: bool| {
        let double = double && (export || std::env::var("FILMCRAFT_LINK_PREVIEW_SLOTS").as_deref() != Ok("1"));
        let buffers = if !export && double { Buffers::BufferedPreview { frame, allocation } } else { Buffers::Pair { frame, allocation } };
        if resident { RENDERERS.reserve(frame, None, |_| reserve(buffers, export, double)) } else { reserve(buffers, export, double) }
    };
    let lanes = match request.operation {
        Operation::Preview => Client::connect_preview_cancellable(host, source, cancelled, pair),
        Operation::Export { double } => Client::connect_export_cancellable(host, source, double, cancelled, pair),
        Operation::Foreground { double } => Client::connect_foreground_export_cancellable(host, source, double, cancelled, |frame, double| {
            RENDERERS.reserve(frame, None, |_| reserve(Buffers::Foreground { frame }, true, double))
        }),
        Operation::ParallelForeground => Client::connect_parallel_foreground_export_cancellable(host, source, cancelled, |frame| {
            RENDERERS.reserve(frame, (request.available_ram)(), |parallel| {
                let buffers = if parallel { Buffers::ParallelForeground { frame } } else { Buffers::Foreground { frame } };
                reserve(buffers, true, parallel)
            })
        }),
    }
    .map_err(|error| error.to_string())?;
    Ok(lanes.into_iter().map(lane::wrap).collect())
}

// The old external template worker handles point settings only.
// It is independent of the finished-image renderer.
fn template_worker(path: &std::path::Path) -> craft_gpu_link::Result<()> {
    use craft_gpu_link::BufferEffect as Setting;
    use effectcraft_linked_render::{
        Tick,
        template::{BufferEffect, Scene},
    };
    let mut scene = Scene::open(path)?;
    let mut revision = 1;
    let extent = scene.extent();
    craft_gpu_link::serve(extent, |tick, requested| {
        if requested != revision {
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
    })
}

fn reserve_buffers(
    budget: filmcraft::link::LinkAdapter,
    buffers: craft_gpu_link::budget::Buffers,
    export: bool,
    double: bool,
) -> Result<(usize, std::sync::Arc<dyn Send + Sync>), String> {
    budget.reserve(double, |room, storage, active| craft_gpu_link::budget::choose(room, storage, active, buffers, export, double))
}

#[test]
fn export_can_reclaim_unmeasured_preview_memory_only_after_the_last_reader() {
    use craft_gpu_link::budget::{Buffers, RendererMemory};
    let adapter = filmcraft::link::LinkAdapter::unmeasured();
    let frame = 1920 * 1080 * 16;
    let ram = RendererMemory::default();
    let (slots, preview) = ram.reserve(frame, None, |_| reserve_buffers(adapter, Buffers::BufferedPreview { frame, allocation: frame }, false, true)).unwrap();
    assert_eq!(slots, 1);
    let viewer = preview.clone();
    drop(preview);
    assert!(reserve_buffers(adapter, Buffers::ParallelForeground { frame }, true, true).is_err());
    let export = |expected_pair| {
        ram.reserve(frame, Some(5 << 30), |pair| {
            assert_eq!(pair, expected_pair);
            let buffers = if pair { Buffers::ParallelForeground { frame } } else { Buffers::Foreground { frame } };
            reserve_buffers(adapter, buffers, true, pair)
        })
    };
    assert!(export(false).is_err());
    drop(viewer);
    let (lanes, output) = export(true).unwrap();
    assert_eq!(lanes, 1);
    drop(output);
    assert!(reserve_buffers(adapter, Buffers::Foreground { frame: frame * 4 }, true, false).is_err());
}
