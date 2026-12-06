use crate::support::{Drive, Launch, driver};
use serde_json::json;

driver! {
    Driver;
    const CLICK_SETTLE: usize = 3;
}
impl Driver {
    fn edit(&mut self) {
        let clip = self.app().session.active_sequence().unwrap().video_tracks[0].items[0].id;
        self.exec("timeline.select", json!({"clips": [clip.0]}));
        self.menu("edit.label.yellow");
        assert!(self.app().session.is_dirty());
    }
}

#[test]
fn close_project_prompt_remains_above_the_timeline_settings_menu() {
    let mut d = Driver::demo();
    d.edit();
    d.app().tl.track_slider_settings_pos = Some(egui::pos2(670.0, 280.0));
    d.frames(3);
    assert!(d.has("timeline.trackSlider.settings.controls"));

    assert_eq!(d.menu("file.closeProject")["dialog"], "closeProject");
    d.frames(2);
    assert!(d.has("closeProject.cancel"));

    let cancel = d.expect_rect("closeProject.cancel");
    let settings = d.expect_rect("timeline.trackSlider.settings.controls");
    let cancel_center = egui::pos2((cancel[0] + cancel[2] / 2.0) as f32, (cancel[1] + cancel[3] / 2.0) as f32);
    let settings_center = egui::pos2((settings[0] + settings[2] / 2.0) as f32, (settings[1] + settings[3] / 2.0) as f32);
    let old_pos = d.app().tl.track_slider_settings_pos.expect("settings popup is open");
    d.app().tl.track_slider_settings_pos = Some(old_pos + (cancel_center - settings_center));
    d.frames(2);

    let cancel = d.expect_rect("closeProject.cancel");
    let settings = d.expect_rect("timeline.trackSlider.settings.controls");
    assert!(
        cancel[0] < settings[0] + settings[2]
            && settings[0] < cancel[0] + cancel[2]
            && cancel[1] < settings[1] + settings[3]
            && settings[1] < cancel[1] + cancel[3],
        "the Cancel target overlaps the slider settings control: Cancel={cancel:?}, settings={settings:?}"
    );
    d.click("closeProject.cancel");
    assert!(d.app().ui.clip_dialog.is_none(), "the dialog above the settings menu receives the click");
    assert!(!d.app().session.project.items.is_empty(), "the project remains open after cancel");
}

#[test]
fn close_project_prompt_remains_above_the_slider_hide_dialog() {
    let mut d = Driver::demo();
    d.edit();
    d.app().tl.track_hide_dialog_open = true;
    d.frames(2);

    assert_eq!(d.menu("file.closeProject")["dialog"], "closeProject");
    d.frames(2);
    assert!(d.has("closeProject.cancel"));
    d.click("closeProject.cancel");
    assert!(d.app().ui.clip_dialog.is_none(), "the save decision prompt receives the click above the slider hide dialog");
}
