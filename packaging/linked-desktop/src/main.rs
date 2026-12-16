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
    let lanes = match request.operation {
        Operation::Preview => Client::connect_preview_cancellable(host, source, cancelled, budget.admission()),
        Operation::Export { double } => Client::connect_export_cancellable(host, source, double, cancelled, budget.admission()),
        Operation::Foreground { double } => Client::connect_foreground_export_cancellable(host, source, double, cancelled, budget.foreground_admission()),
        Operation::ParallelForeground => {
            Client::connect_parallel_foreground_export_cancellable(host, source, cancelled, budget.parallel_foreground_admission())
        }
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
