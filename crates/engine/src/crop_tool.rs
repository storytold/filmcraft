//! `clip.crop`: start cropping the selected video clip. It adds the Crop effect if the clip has
//! none and selects it, so its handles show on the Program monitor and can be dragged
//! (`ui-egui` `crop_handles`). The cut itself is the Crop effect's Left, Top, Right and Bottom,
//! set with `effects.setParam` as for any effect.

use serde_json::{Value, json};

use crate::commands::{CommandSpec, bad, clips_p, has_selection};
use crate::{Result, Session};

fn crop(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "clip.crop";
    let clip = {
        let q = s.active_sequence().ok_or(crate::EngineError::NoSequence)?;
        clips_p(s, p).into_iter().find(|c| q.video_tracks.iter().any(|t| t.item(*c).is_some())).ok_or_else(|| bad(CMD, "select a video clip"))?
    };
    let has_crop = s.active_sequence().and_then(|q| q.find_item(clip)).is_some_and(|(_, it)| it.effects.iter().any(|e| e.effect == "crop"));
    if !has_crop {
        s.execute("effects.apply", json!({"clips": [clip.0], "effect": "crop"}))?;
    }
    s.execute("effects.select", json!({"clip": clip.0, "effect": "crop"}))?;
    Ok(json!({"clip": clip.0, "added": !has_crop}))
}

pub fn commands() -> Vec<CommandSpec> {
    vec![CommandSpec {
        id: "clip.crop",
        label: "Crop",
        // not in a menu: the Clip menus mirror the reference editor and are measured against it; the
        // Frame Size panel has the button
        menu: &[],
        shortcut: None,
        params: r#"{"clips":[id]?}"#,
        enabled: has_selection,
        run: crop,
        journal: true,
        named: crate::commands::NamedKeys::NONE,
    }]
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::Session;

    #[test]
    fn crop_adds_the_effect_once_and_selects_it() {
        let mut s = Session::default();
        s.execute("file.openDemoProject", json!({})).unwrap();
        let clip = s.active_sequence().unwrap().video_tracks[0].items[0].id;
        assert!(s.execute("clip.crop", json!({})).is_err(), "nothing selected");
        s.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
        let r = s.execute("clip.crop", json!({})).unwrap();
        assert_eq!(r["added"], true);
        let sel = s.state.selected_effect.clone().expect("the Crop effect is selected");
        let it = s.active_sequence().unwrap().find_item(clip).unwrap().1.clone();
        assert_eq!(it.effects[sel.index(&it.effects).unwrap()].effect, "crop");
        let r = s.execute("clip.crop", json!({})).unwrap();
        assert_eq!(r["added"], false, "a second call reuses the effect");
        let it = s.active_sequence().unwrap().find_item(clip).unwrap().1;
        assert_eq!(it.effects.iter().filter(|e| e.effect == "crop").count(), 1);
    }
}
