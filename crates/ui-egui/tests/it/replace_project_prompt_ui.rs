use crate::support::{Drive, Launch};
use serde_json::json;

use super::Driver;

#[test]
fn new_demo_and_template_projects_ask_before_replacing_unsaved_changes() {
    let temp = tempfile::tempdir().unwrap();
    let template = temp.path().join("template.fcproj");
    let template = template.to_string_lossy().into_owned();
    let mut d = Driver::demo();
    d.exec("file.saveCopy", json!({"path": template}));

    d.edit();
    assert_eq!(d.menu("file.newProject"), json!({"dialog": "replaceProject"}));
    assert!(d.has("replaceProject.cancel"));
    d.click("replaceProject.cancel");
    assert!(d.app().session.is_dirty(), "Cancel keeps the edited project");
    assert_eq!(d.menu("file.newProject"), json!({"dialog": "replaceProject"}));
    d.click("replaceProject.dontSave");
    assert_eq!(d.app().session.project.name, "Untitled");
    assert!(d.app().session.project.items.is_empty(), "Don't Save starts the requested empty project");
    assert!(!d.app().session.is_dirty());

    d.exec("file.openDemoProject", json!({}));
    d.edit();
    assert_eq!(d.menu("file.openDemoProject"), json!({"dialog": "replaceProject"}));
    d.click("replaceProject.dontSave");
    assert!(d.app().session.state.active_sequence.is_some(), "Don't Save opens the requested demo project");
    assert!(!d.app().session.is_dirty());

    d.edit();
    let response = d.ok("ui.menu.invoke", json!({"id": "file.newProjectFromTemplate", "params": {"template": template, "name": "From Template"}}));
    assert_eq!(response, json!({"dialog": "replaceProject"}));
    assert!(d.app().session.is_dirty(), "the current project remains until the user chooses");
    d.click("replaceProject.dontSave");
    assert_eq!(d.app().session.project.name, "From Template");
    assert!(!d.app().session.is_dirty());
}

#[test]
fn a_named_empty_unsaved_placeholder_does_not_prompt_before_replacement() {
    let mut session = filmcraft_engine::Session::default();
    std::sync::Arc::make_mut(&mut session.project).name = "Custom empty project".into();
    session.project_view_changed();
    let mut d = Driver::open(session, crate::support::builder());

    assert!(d.app().session.path.is_none());
    assert!(d.app().session.project.items.is_empty());
    assert!(d.app().session.project.sequences().next().is_none());
    assert!(d.app().session.has_unsaved_changes(), "the placeholder has an unsaved view change");

    d.menu("file.openDemoProject");

    assert!(d.app().ui.clip_dialog.is_none(), "the project name must not make an empty placeholder ask to save");
    assert!(d.app().session.active_sequence().is_some(), "the requested demo project opens");
}
