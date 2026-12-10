use filmcraft_engine::{Services, Session};
use filmcraft_ui_egui::FilmcraftApp;
use std::cell::RefCell;
use std::sync::Arc;
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;

thread_local! {
    static RUNNER: RefCell<Option<eframe::WebRunner>> = const { RefCell::new(None) };
}

#[wasm_bindgen]
pub fn probe_exclusive_writes() -> Result<bool, JsValue> {
    let services = filmcraft_web::fs::WebServices;
    let writes = std::rc::Rc::new(std::cell::Cell::new(0));
    let observed = writes.clone();
    filmcraft_web::fs::set_on_write(move |_, _| observed.set(observed.get() + 1));
    filmcraft_web::fs::reserve_blob_name("reserved-probe.wav");
    match services.write_file_new("/files/reserved-probe.wav", b"replacement") {
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        _ => return Err("exclusive writes must reject reserved recovery media".into()),
    }
    if filmcraft_web::fs::mem_bytes("/files/reserved-probe.wav").is_some() {
        return Err("reserved recovery media must remain absent from the file table".into());
    }
    match services.write_file("/files/reserved-probe.wav", b"replacement") {
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {}
        _ => return Err("normal writes must reject reserved recovery media".into()),
    }
    if filmcraft_web::fs::mem_bytes("/files/reserved-probe.wav").is_some() || writes.get() != 0 {
        return Err("reserved write rejection must preserve the file table and skip write callbacks".into());
    }
    let exclusive_opfs = "/opfs/projects/exclusive-probe.bin";
    match services.write_file_new(exclusive_opfs, b"probe") {
        Err(error) if error.kind() == std::io::ErrorKind::Unsupported => {}
        _ => return Err("exclusive writes must reject OPFS before it changes storage".into()),
    }
    if filmcraft_web::fs::mem_bytes(exclusive_opfs).is_some() || writes.get() != 0 {
        return Err("the OPFS rejection must preserve the file table and skip write callbacks".into());
    }
    services.write_file("/exports/normal-probe.bin", b"first").map_err(|error| JsValue::from_str(&error.to_string()))?;
    services.write_file("/exports/normal-probe.bin", b"second").map_err(|error| JsValue::from_str(&error.to_string()))?;
    if filmcraft_web::fs::mem_bytes("/exports/normal-probe.bin").as_deref() != Some(b"second".as_slice()) || writes.get() != 2 {
        return Err("ordinary non-reserved overwrites must still work".into());
    }
    services.write_file_new("/exports/exclusive-probe.bin", b"original").map_err(|error| JsValue::from_str(&error.to_string()))?;
    match services.write_file_new("/exports/exclusive-probe.bin", b"replacement") {
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        _ => return Err("exclusive writes must reject occupied paths".into()),
    }
    if filmcraft_web::fs::mem_bytes("/exports/exclusive-probe.bin").as_deref() != Some(b"original".as_slice()) {
        return Err("an exclusive-write rejection must preserve existing bytes".into());
    }
    Ok(true)
}

#[wasm_bindgen]
pub async fn start_custom() -> Result<(), JsValue> {
    let canvas = web_sys::window().ok_or("no window")?.document().ok_or("no document")?.get_element_by_id("filmcraft_canvas").ok_or("no canvas")?.dyn_into()?;
    filmcraft_web::api::install()?;
    let mut options = eframe::WebOptions::default();
    if let eframe::egui_wgpu::WgpuSetup::CreateNew(config) = &mut options.wgpu_options.wgpu_setup {
        config.instance_descriptor.backends = eframe::wgpu::Backends::GL;
    }
    if let Some(previous) = RUNNER.with(|runner| runner.take()) {
        previous.destroy();
    }
    let runner = eframe::WebRunner::new();
    runner
        .start(
            canvas,
            options,
            Box::new(|cc| {
                let wake = cc.egui_ctx.clone();
                filmcraft_ui_egui::framework::install_web(
                    &cc.egui_ctx,
                    filmcraft_ui_egui::framework::HostServices {
                        files: Arc::new(craft::platform::browser_files::BrowserFiles::new(move || wake.request_repaint())),
                        ..filmcraft_ui_egui::framework::HostServices::headless()
                    },
                );
                filmcraft_web::set_context(cc.egui_ctx.clone());
                let context = cc.egui_ctx.clone();
                filmcraft_web::fs::set_on_data(move || context.request_repaint());
                let session = Session::new(Arc::new(filmcraft_web::fs::WebServices));
                let (sender, receiver) = std::sync::mpsc::channel();
                filmcraft_web::api::set_sender(sender);
                Ok(Box::new(filmcraft_web::WebApp::new(FilmcraftApp::new(session, &cc.egui_ctx).with_control(receiver))))
            }),
        )
        .await?;
    // The runner's callbacks hold weak references. Keep the app alive after startup resolves.
    RUNNER.with(|active| active.replace(Some(runner)));
    Ok(())
}
