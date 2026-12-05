//! Wingman sees the active sequence. Edits pass through the same command history as the timeline.
mod catalog;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod parity;

use crate::FilmcraftApp;
use craft_wingman::{Host, Tool, Wingman};
use serde_json::{Value, json};

#[derive(Default)]
pub(crate) struct Pane {
    chat: Wingman,
    pub(crate) open: bool,
    launcher: Option<egui::Id>,
    document: Option<(u64, bool)>,
}

impl Pane {
    pub(crate) fn new(prefs_path: Option<&std::path::Path>) -> Self {
        if let Some(dir) = prefs_path.and_then(std::path::Path::parent) {
            craft_wingman::set_config_dir(dir.to_owned());
        }
        Self::default()
    }

    pub(crate) fn composer_focused(&self, ctx: &egui::Context) -> bool {
        self.open && self.chat.composer_focused(ctx)
    }

    pub(crate) fn toggle(&mut self) {
        self.open = !self.open;
        if !self.open {
            self.chat.close();
        }
    }
}

pub(crate) fn header(app: &mut FilmcraftApp, ui: &mut egui::Ui, band: egui::Rect) -> egui::Rect {
    if !app.session.prefs.general.show_wingman_pane || band.width() < 128.0 {
        return band;
    }
    let mut tile = ui.new_child(
        egui::UiBuilder::new().id_salt("wingman-ribbon").max_rect(band.shrink2(egui::vec2(2., 1.))).layout(egui::Layout::right_to_left(egui::Align::Center)),
    );
    let response = craft_wingman::commands::ribbon_tile(&mut tile, &mut app.wingman.open, tl!("Wingman"), true);
    app.wingman.launcher = Some(response.id);
    app.auto.add("header.wingman", response.rect, "Wingman");
    if response.clicked() && !app.wingman.open {
        app.wingman.chat.close();
    }
    egui::Rect::from_min_max(band.min, egui::pos2(response.rect.left() - 6., band.bottom()))
}

/// Cleanup cannot depend on painting a pane: fullscreen and hidden windows also receive document changes.
pub(crate) fn follow_document(app: &mut FilmcraftApp) {
    let current = (app.session.document_epoch, app.session.state.active_sequence.is_some());
    let replaced = app.wingman.document.replace(current).is_some_and(|(epoch, had_sequence)| epoch != current.0 || (had_sequence && !current.1));
    if replaced {
        app.wingman.chat.close();
        app.wingman.chat = Wingman::default();
        app.wingman.open = false;
    } else if app.wingman.open && (!app.session.prefs.general.show_wingman_pane || app.ui.fullscreen_program) {
        app.wingman.toggle();
    }
}

pub(crate) fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, body: egui::Rect) -> egui::Rect {
    follow_document(app);
    if !app.wingman.open {
        return body;
    }
    let mut frame = ui.new_child(egui::UiBuilder::new().id_salt("wingman-dock").max_rect(body));
    let mut chat = std::mem::take(&mut app.wingman.chat);
    let max = (body.width() * 0.65).max(1.);
    let panel = egui::Panel::right("wingman")
        .resizable(true)
        .default_size(330.0_f32.min(max))
        .size_range(195.0_f32.min(max)..=max)
        .frame(egui::Frame::NONE.fill(ui.visuals().panel_fill).inner_margin(8))
        .show(&mut frame, |ui| chat.show(ui, app));
    app.wingman.chat = chat;
    if panel.inner {
        app.wingman.open = false;
        if let Some(id) = app.wingman.launcher {
            ui.memory_mut(|m| m.request_focus(id));
        }
    }
    frame.available_rect_before_wrap()
}

const PAGE: usize = 40;

fn ensure_can_edit(app: &FilmcraftApp) -> Result<(), String> {
    if app.playback.playing
        || app.source_playback.clock.playing
        || app.session.trim_play.active()
        || app.dialog.is_some()
        || app.ui.clip_dialog.is_some()
        // These project editors own modal input but keep drafts outside app.dialog.
        || app.ui.marker_properties.is_some()
        || app.ui.custom_label_color.is_some()
        || app.ui.palette_manager.is_some()
        || app.native_dialog_open()
        || app.overwrite_prompt.is_some()
    {
        Err("Pause playback and finish the open dialog before editing".into())
    } else {
        Ok(())
    }
}

fn schema(fields: &[(&str, Value)], required: &[&str]) -> Value {
    let props: serde_json::Map<String, Value> = fields.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
    json!({"type":"object","properties":props,"required":required,"additionalProperties":false})
}

fn integer() -> Value {
    json!({"type":"integer","minimum":0})
}
fn title() -> Value {
    json!({"type":"string","minLength":1,"maxLength":255})
}
fn id(v: &Value, key: &str) -> Result<u64, String> {
    v[key].as_u64().ok_or_else(|| format!("Expected a nonnegative integer for {key}"))
}
fn name_arg(v: &Value) -> Result<&str, String> {
    v["name"].as_str().filter(|s| !s.trim().is_empty() && s.chars().count() <= 255).ok_or_else(|| "Expected a name of 1–255 characters".into())
}
fn offset(v: &Value) -> Result<usize, String> {
    if v.get("offset").is_none() {
        return Ok(0);
    }
    usize::try_from(id(v, "offset")?).map_err(|_| "Offset out of range".into())
}
fn short(s: &str) -> String {
    s.chars().take(255).collect()
}

impl FilmcraftApp {
    fn wingman_program_paused(&self) -> bool {
        !self.playback.playing && !self.session.trim_play.active()
    }

    fn wingman_frame(&self) -> Option<std::sync::Arc<crate::frames::Rgba>> {
        if !self.wingman_program_paused() {
            return None;
        }
        let active = crate::frames::Target::Sequence(self.session.state.active_sequence?);
        let frame = self.session.sequence_rate().frame_at(self.session.playhead());
        ["monitor-program", "monitor-program-grid"]
            .iter()
            .filter_map(|name| self.texture_key(name))
            .filter(|key| key.target == active && key.revision == self.session.revision && key.frame == frame)
            .find_map(|key| self.frames.get(&key))
    }
}

impl Host for FilmcraftApp {
    fn supports_visual(&self) -> bool {
        self.wingman_frame().is_some()
    }
    fn visual_png(&self) -> Result<Vec<u8>, String> {
        use image::ImageEncoder as _;
        let f = self.wingman_frame().ok_or("No current CPU-rendered Program Monitor picture is available")?;
        let pixels = f.w.checked_mul(f.h).and_then(|n| n.checked_mul(4)).filter(|_| f.w > 0 && f.h > 0).ok_or("Invalid monitor dimensions")?;
        if pixels != f.px.len() {
            return Err("Invalid monitor pixel buffer".into());
        }
        let scale = (f.w.max(f.h) as f64 / 960.0).max(1.0);
        let w = (f.w as f64 / scale).round().max(1.0) as u32;
        let h = (f.h as f64 / scale).round().max(1.0) as u32;
        // The native preview stores its RGB over black. Sample straight into the bounded
        // output; a 4K source does not require a second full-resolution allocation.
        let image = image::RgbImage::from_fn(w, h, |x, y| {
            let p = ((y as usize * f.h / h as usize) * f.w + x as usize * f.w / w as usize) * 4;
            image::Rgb([f.px[p], f.px[p + 1], f.px[p + 2]])
        });
        let mut png = Vec::new();
        image::codecs::png::PngEncoder::new(&mut png).write_image(image.as_raw(), w, h, image::ExtendedColorType::Rgb8).map_err(|e| e.to_string())?;
        Ok(png)
    }
    fn app_name(&self) -> &'static str {
        "FilmCraft"
    }
    fn target(&self) -> String {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut hash = DefaultHasher::new();
        self.session.state.selection.hash(&mut hash);
        // These switches change which other clips and markers move without editing the document.
        let st = &self.session.state;
        st.project_selection.hash(&mut hash);
        st.graphic_layers.hash(&mut hash);
        st.caption_selection.hash(&mut hash);
        st.transition_selection.hash(&mut hash);
        (st.source_item, st.source_playhead, st.sequences_as_clips, st.snapping, st.multicam_audio_follows_video).hash(&mut hash);
        let targets = self.session.targeting();
        (targets.targeted, targets.video_dest, targets.audio_dest).hash(&mut hash);
        st.selected_mask.as_ref().map(|s| (s.clip, s.effect, s.mask)).hash(&mut hash);
        st.selected_effect.as_ref().map(|s| (s.clip, &s.effect, s.instance)).hash(&mut hash);
        format!("{:?}:{:?}", st.edit_points, st.gap_selection).hash(&mut hash);
        self.session.state.linked_selection.hash(&mut hash);
        self.session.state.ripple_sequence_markers.hash(&mut hash);
        let still_frame = self.wingman_program_paused().then(|| self.session.sequence_rate().frame_at(self.session.playhead()));
        format!("{}:{}:{:?}:{}:{still_frame:?}", self.session.document_epoch, self.session.revision, self.session.state.active_sequence, hash.finish())
    }
    fn references(&self) -> &'static [&'static str] {
        &["sequence", "selection"]
    }
    fn reference(&self, name: &str) -> Option<Value> {
        let session = &self.session;
        match name {
            "sequence" => {
                let q = session.active_sequence()?;
                Some(json!({"project":short(&session.project.name),"sequence":session.state.active_sequence,
                    "width":q.settings.width,"height":q.settings.height,"frame_rate":q.settings.frame_rate,
                    "ticks_per_second":filmcraft_time::TICKS_PER_SECOND,"playhead_ticks":session.playhead(),
                    "mark_in":q.mark_in,"mark_out":q.mark_out,"video_tracks":q.video_tracks.len(),"audio_tracks":q.audio_tracks.len(),
                    "markers":q.markers.len(),"caption_tracks":q.caption_tracks.len()}))
            }
            "selection" => Some(json!({"clips":session.state.selection.iter().take(PAGE).collect::<Vec<_>>(),"total":session.state.selection.len()})),
            _ => None,
        }
    }
    fn tools(&self) -> Vec<Tool> {
        vec![
            Tool::new("sequence_info", "Read the active film sequence, playhead and timebase.", schema(&[], &[]), false).section("Timeline"),
            Tool::new(
                "list_tracks",
                "List video and audio tracks in pages of 40, including IDs and clip counts.",
                schema(&[("offset", integer())], &[]),
                false,
            )
            .section("Timeline"),
            Tool::new(
                "list_clips",
                "List clips on one track in timeline ticks, in pages of 40.",
                schema(&[("track", integer()), ("offset", integer())], &["track"]),
                false,
            )
            .section("Timeline"),
            Tool::new("list_markers", "Read sequence markers in pages of 40.", schema(&[("offset", integer())], &[]), false).section("Markers"),
            Tool::new(
                "add_marker",
                "Add a named marker at an exact frame of the active sequence.",
                schema(&[("frame", json!({"type":"integer","minimum":0,"maximum":10000000})), ("name", title())], &["frame", "name"]),
                true,
            )
            .section("Markers"),
            Tool::new(
                "move_clip",
                "Move a timeline clip to a track and frame with normal linked-selection behavior; native overwrite mode.",
                schema(
                    &[("clip", integer()), ("track", integer()), ("frame", json!({"type":"integer","minimum":0,"maximum":10000000}))],
                    &["clip", "track", "frame"],
                ),
                true,
            )
            .section("Timeline"),
            Tool::new(
                "trim_clip",
                "Trim a clip edge by a signed frame count with the native regular or ripple trim command; linked selection is respected.",
                schema(
                    &[
                        ("clip", integer()),
                        ("edge", json!({"enum":["in","out"]})),
                        ("mode", json!({"enum":["regular","ripple"]})),
                        ("delta_frames", json!({"type":"integer","minimum":-1000000,"maximum":1000000})),
                    ],
                    &["clip", "edge", "mode", "delta_frames"],
                ),
                true,
            )
            .section("Timeline"),
            Tool::new(
                "rename_clip",
                "Rename one timeline clip by ID, leaving the project media name unchanged.",
                schema(&[("clip", integer()), ("name", title())], &["clip", "name"]),
                true,
            )
            .section("Timeline"),
            Tool::new(
                "list_transitions",
                "Inspect transitions on a timeline track, including adjacent clip IDs, effect and exact timeline ticks.",
                schema(&[("track", integer()), ("offset", integer())], &["track"]),
                false,
            )
            .section("Transitions"),
            Tool::new(
                "apply_transition",
                "Apply Cross Dissolve on a video clip or Constant Power on an audio clip. The edge and duration in sequence frames are explicit.",
                schema(
                    &[
                        ("clip", integer()),
                        ("effect", json!({"type":"string","enum":["cross_dissolve","constant_power"]})),
                        ("edge", json!({"type":"string","enum":["in","out"]})),
                        ("frames", json!({"type":"integer","minimum":1,"maximum":10000})),
                    ],
                    &["clip", "effect", "edge", "frames"],
                ),
                true,
            )
            .section("Transitions"),
            Tool::new(
                "split_all_tracks",
                "Cut all editable timeline tracks at the supplied frame, as Add Edit to All Tracks.",
                schema(&[("frame", json!({"type":"integer","minimum":0,"maximum":10000000}))], &["frame"]),
                true,
            )
            .section("Timeline"),
        ]
        .into_iter()
        .chain(catalog::tools())
        .collect()
    }
    fn call(&mut self, name: &str, p: &Value) -> Result<Value, String> {
        if matches!(name, "find_film_command" | "list_media" | "find_effect" | "inspect_clip_effect" | "read_film_command" | "edit_film_command") {
            return catalog::call(self, name, p);
        }
        let q = self.session.active_sequence().ok_or("No active sequence")?;
        let skip = offset(p)?;
        let frame = || id(p, "frame").and_then(|n| if n <= 10_000_000 { Ok(n) } else { Err("Frame out of range".into()) });
        let (cmd, args) = match name {
            "sequence_info" => return self.reference("sequence").ok_or("No active sequence".into()),
            "list_tracks" => {
                return Ok(
                    json!({"total":q.video_tracks.len()+q.audio_tracks.len(),"tracks":q.all_tracks().skip(skip).take(PAGE).map(|t| json!({"id":t.id,"name":short(&t.name),"kind":t.kind,"locked":t.locked,"clips":t.items.len()})).collect::<Vec<_>>()}),
                );
            }
            "list_clips" => {
                let track = id(p, "track")?;
                let t = q.all_tracks().find(|t| t.id.0 == track).ok_or("Unknown timeline track")?;
                return Ok(
                    json!({"total":t.items.len(),"clips":t.items.iter().skip(skip).take(PAGE).map(|c|json!({"id":c.id,"name":short(&c.name),"start":c.start,"duration":c.duration,"source_in":c.source_in,"speed":c.speed,"enabled":c.enabled})).collect::<Vec<_>>()}),
                );
            }
            "list_markers" => {
                return Ok(
                    json!({"total":q.markers.len(),"markers":q.markers.iter().skip(skip).take(PAGE).map(|m|json!({"id":m.id,"name":short(&m.name),"start":m.start,"duration":m.duration})).collect::<Vec<_>>()}),
                );
            }
            "add_marker" => ("markers.add", json!({"target":"program","frame":frame()?,"name":name_arg(p)?})),
            "rename_clip" => {
                let clip = id(p, "clip")?;
                let (t, _) = q.find_item(filmcraft_project::ClipId(clip)).ok_or("Unknown timeline clip")?;
                if q.track(t).is_none_or(|track| track.locked) {
                    return Err("Track is locked".into());
                }
                ("clip.rename", json!({"clip":clip,"name":name_arg(p)?}))
            }
            "move_clip" => ("timeline.move", json!({"moves":[{"clip":id(p,"clip")?,"track":id(p,"track")?,"time":{"frame":frame()?}}],"insert":false})),
            "trim_clip" => {
                let edge = p["edge"].as_str().filter(|s| matches!(*s, "in" | "out")).ok_or("Expected in or out edge")?;
                let mode = p["mode"].as_str().filter(|s| matches!(*s, "regular" | "ripple")).ok_or("Expected regular or ripple trim mode")?;
                let delta = p["delta_frames"].as_i64().filter(|d| (-1_000_000..=1_000_000).contains(d)).ok_or("Invalid trim length")?;
                ("timeline.trim", json!({"clip":id(p,"clip")?,"edge":edge,"mode":mode,"deltaFrames":delta}))
            }
            "list_transitions" => {
                let track = id(p, "track")?;
                let t = q.all_tracks().find(|t| t.id.0 == track).ok_or("Unknown timeline track")?;
                return Ok(
                    json!({"total":t.transitions.len(),"transitions":t.transitions.iter().skip(skip).take(PAGE).map(|x|json!({"id":x.id,"effect":short(&x.effect.effect),"from":x.from,"to":x.to,"start":x.start,"duration":x.duration,"alignment":x.align})).collect::<Vec<_>>()}),
                );
            }
            "apply_transition" => {
                let clip = id(p, "clip")?;
                let (track, _) = q.find_item(filmcraft_project::ClipId(clip)).ok_or("Unknown timeline clip")?;
                let t = q.track(track).filter(|t| !t.locked).ok_or("Track is locked")?;
                let edge = p["edge"].as_str().filter(|e| matches!(*e, "in" | "out")).ok_or("Specify in or out")?;
                let frames = id(p, "frames")?;
                if !(1..=10000).contains(&frames) {
                    return Err("Duration must be 1–10000 frames".into());
                }
                let (cmd, effect) = match (t.kind, p["effect"].as_str()) {
                    (filmcraft_project::TrackKind::Video, Some("cross_dissolve")) => ("sequence.applyVideoTransition", "cross_dissolve"),
                    (filmcraft_project::TrackKind::Audio, Some("constant_power")) => ("sequence.applyAudioTransition", "constant_power"),
                    _ => return Err("Effect does not match the clip's audio/video track".into()),
                };
                (cmd, json!({"clip":clip,"edge":edge,"effect":effect,"frames":frames}))
            }
            "split_all_tracks" => ("sequence.addEditAllTracks", json!({"frame":frame()?})),
            _ => return Err("Unknown FilmCraft tool".into()),
        };
        ensure_can_edit(self)?;
        self.session.execute(cmd, args).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ripple_and_link_switches_invalidate_pending_edits() {
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default());
        let before = app.target();
        app.session.state.linked_selection = !app.session.state.linked_selection;
        let after = app.target();
        assert_ne!(before, after);
        app.session.state.ripple_sequence_markers = !app.session.state.ripple_sequence_markers;
        assert_ne!(after, app.target());
    }

    #[test]
    fn sequence_creation_and_inspection_do_not_require_an_editable_timeline() {
        let mut session = filmcraft_engine::Session::default();
        session.state.active_sequence = None;
        let mut app = FilmcraftApp::new(session);
        assert!(app.call("find_effect", &json!({})).unwrap()["total"].as_u64().unwrap() > 0);
        app.call("edit_film_command", &json!({"id":"file.newSequence","parameters":{"name":"Rough cut"}})).unwrap();
        app.playback.playing = true;
        assert!(app.call("add_marker", &json!({"frame":0,"name":"Cut"})).is_err());
        assert!(app.call("list_markers", &json!({})).unwrap()["markers"].as_array().unwrap().is_empty());
    }

    #[test]
    fn marker_uses_sequence_frames_and_native_history() {
        let mut session = filmcraft_engine::Session::default();
        let seq = std::sync::Arc::make_mut(&mut session.project).new_sequence("Cut", Default::default(), 1, 1, None);
        session.state.active_sequence = Some(seq);
        let mut app = FilmcraftApp::new(session);
        let previous = app.target();
        app.call("add_marker", &json!({"frame":25,"name":"Cutaway"})).unwrap();
        let q = app.session.active_sequence().unwrap();
        assert_eq!(q.markers[0].start, q.settings.frame_rate.tick_of(25));
        assert_ne!(previous, app.target());
        assert!(app.session.undo().is_some());
        assert!(app.session.active_sequence().unwrap().markers.is_empty());
        assert!(app.call("project.open", &json!({})).is_err());
    }

    #[test]
    fn project_color_modal_blocks_pending_writes_but_keeps_reads_available() {
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default());
        let edit = json!({"id":"file.newSequence","parameters":{"name":"Cut"}});
        crate::panels::palette_manager::open(&mut app);
        let count = app.session.project.items.len();
        assert!(app.call("edit_film_command", &edit).is_err());
        assert_eq!(app.call("list_media", &json!({})).unwrap()["total"], count);
        app.ui.palette_manager = None;
        assert!(app.call("edit_film_command", &edit).is_ok());
        assert!(app.session.project.items.len() > count);
    }
}
