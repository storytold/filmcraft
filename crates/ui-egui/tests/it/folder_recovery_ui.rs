use crate::support::{Drive, Launch, builder, driver};
use filmcraft_engine::Session;
use filmcraft_format::project_folder::{self as storage, ROOT};
use filmcraft_ui_egui::FilmcraftApp;
use serde_json::json;
driver! { Driver; const CLICK_SETTLE: usize = 3; }

#[test]
fn folder_recovery_ui_restores_a_copy_and_limits_do_not_delete_backups() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("Feature.fcproj");
    let folder = tmp.path().join("Feature");
    let mut project = filmcraft_project::Project::new("Feature");
    let bin = project.add_bin("Cuts", None);
    let id = project.new_sequence("Main", Default::default(), 1, 1, Some(bin));
    std::fs::write(&path, filmcraft_format::encode(&project, false)).unwrap();
    storage::pack(&path, &folder, filmcraft_format::atomic_write_new).unwrap();
    let mut session = Session::local_folder_editor();
    session.execute("file.open", json!({"path":folder.join(ROOT)})).unwrap();
    for n in 1..=3 {
        session
            .edit("Change timecode", |p, _| {
                p.sequence_mut(id).unwrap().start_timecode = n;
                Ok(())
            })
            .unwrap();
        session.execute("file.save", json!({})).unwrap();
    }
    let mut d = Driver::open(session, builder());
    let menu = |d: &mut Driver| {
        d.exec("project.view.set", json!({"view":"list"}));
        d.ok("ui.panel.show", json!({"panel":"Project"}));
        d.frames(3);
        d.ok("ui.click", json!({"id":format!("project.bin.{}",bin.0),"button":"right"}));
        d.frames(3);
    };
    menu(&mut d);
    d.click("project.backups.recovery");
    d.click("sequenceRecovery.ok");
    d.frames(4);
    d.click("restoreCopy.ok");
    assert!(d.app().session.project.items.values().any(|i| i.name == "Main (Recovered)"));
    let copy = d.app().session.project.items.values().find(|i| i.name == "Main (Recovered)").unwrap();
    assert_eq!(copy.as_sequence().unwrap().start_timecode, 2);
    assert_eq!(d.app().session.project.sequence(id).unwrap().start_timecode, 3);
    let manifest = std::fs::read(folder.join(ROOT)).unwrap();
    d.menu("project.recoveryRetention");
    d.click("binLimits.enabled");
    d.click("binLimits.cancel");
    assert!(storage::retention_policy(&folder).unwrap().enabled);
    d.menu("project.recoveryRetention");
    d.click("binLimits.enabled");
    d.click("binLimits.ok");
    assert!(!storage::retention_policy(&folder).unwrap().enabled);
    storage::set_retention_policy(&folder, storage::RetentionPolicy { enabled: true, max_bin_backups: 1, versions_per_bin: 1 }).unwrap();
    d.menu("project.previewCleanup");
    d.wait_for("backupCleanup.confirm");
    d.click("backupCleanup.cancel");
    assert!(d.app().session.jobs.is_empty());
    assert_eq!(std::fs::read(folder.join(ROOT)).unwrap(), manifest);
    d.menu("project.previewCleanup");
    d.wait_for("backupCleanup.confirm");
    d.click("backupCleanup.confirm");
    d.click("backupCleanup.ok");
    d.wait_until("confirmed cleanup finishes", |d| d.app().session.jobs.iter().any(|j| j.progress.finished.load(std::sync::atomic::Ordering::Acquire)));
    assert!(d.app().session.jobs.last().unwrap().result.lock().unwrap().as_ref().unwrap().is_ok());
    assert_eq!(std::fs::read(folder.join(ROOT)).unwrap(), manifest);
    d.exec("file.open", json!({"path":path}));
    d.frames(3);
    d.click("openProject.dontSave");
    menu(&mut d);
    assert!(d.has("project.binMenu.newTab"));
    assert!(!d.has("project.backups.recovery") && !d.has("project.backups.limits") && !d.has("project.backups.cleanup"));
}
