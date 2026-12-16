#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
#![forbid(unsafe_code)]
mod provider;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if let [flag, path] = args.as_slice()
        && flag == "--linked-preview-worker"
    {
        return template_worker(path.as_ref());
    }
    filmcraft::run_with_frame_source(provider::provider()?)?;
    Ok(())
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
