//! What an export says once the hardware encoder has stopped answering. A test binary of its own: what it tells the
//! process stays told. No platform encoder is registered here, as after a start that opened no session.

use filmcraft_engine::Session;
use serde_json::json;

#[test]
fn an_h265_export_says_that_the_encoder_stopped_answering() {
    filmcraft_export::note_hardware_silent();
    let dir = filmcraft_testkit::workspace_root().join("target").join("export-tests").join(format!("engine-hw-silent-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let path = dir.join("film.mp4").to_string_lossy().to_string();
    let error = s.execute("file.exportMedia", json!({"path": path, "format": "hevc", "wait": true})).expect_err("nothing can encode it").to_string();
    assert!(error.contains(filmcraft_export::HARDWARE_SILENT), "{error}");
    assert!(!dir.join("film.mp4").exists());
    let _ = std::fs::remove_dir_all(&dir);
}
