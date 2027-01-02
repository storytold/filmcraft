//! `file.exportContactSheet`: the cells of a sheet against the frames `file.exportFrame` writes.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use filmcraft_media::DemoScene;
use filmcraft_project::gtemplate::base64_decode;
use filmcraft_project::{ItemId, Sequence, TrackItem};
use filmcraft_render::Image;
use filmcraft_time::{FrameRate, Tick};
use image::RgbaImage;
use serde_json::{Value, json};

use crate::Session;
use crate::contact_sheet::resized;
use crate::media_test_util::{make_movie, make_movie_at, session_with, tmp_dir};

const SHEET: &str = "file.exportContactSheet";
const W: u32 = 128;
const H: u32 = 72;

/// Two movies of 24 frames each, one after the other on V1 and A1 of a 24 fps sequence.
struct Cut {
    s: Session,
    items: Vec<ItemId>,
    movies: Vec<PathBuf>,
    dir: PathBuf,
}

impl Drop for Cut {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn cut() -> Cut {
    let dir = tmp_dir("contact-sheet");
    let movies = vec![dir.join("a.mov"), dir.join("b.mov")];
    make_movie(&movies[0], DemoScene::ALL[0], W, H, 24);
    make_movie(&movies[1], DemoScene::ALL[1], W, H, 24);
    let (s, items, _) = session_with(&[&movies[0], &movies[1]]);
    Cut { s, items, movies, dir }
}

impl Cut {
    fn ticks(&self, frame: i64) -> i64 {
        self.s.sequence_rate().tick_of(frame).0
    }

    fn edit_sequence(&mut self, change: impl FnOnce(&mut Sequence)) {
        let seq = self.s.state.active_sequence.unwrap();
        change(Arc::make_mut(&mut self.s.project).sequence_mut(seq).unwrap());
    }

    fn file(&self, name: &str) -> String {
        self.dir.join(name).to_string_lossy().into_owned()
    }

    fn error(&mut self, params: Value) -> String {
        self.s.execute(SHEET, params).unwrap_err().to_string()
    }
}

fn read(path: impl AsRef<Path>) -> RgbaImage {
    image::open(path).unwrap().into_rgba8()
}

/// The part of the sheet that holds `frame`, an entry of the result's `frames`.
fn picture(sheet: &RgbaImage, out: &Value, frame: &Value) -> RgbaImage {
    let n = |v: &Value| v.as_u64().unwrap() as u32;
    image::imageops::crop_imm(sheet, n(&frame["x"]), n(&frame["y"]), n(&out["cell"][0]), n(&out["cell"][1])).to_image()
}

/// (timecode, side) of every frame of a result.
fn sides(out: &Value) -> Vec<(String, String)> {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    out["frames"].as_array().unwrap().iter().map(|f| (text(&f["timecode"]), text(&f["side"]))).collect()
}

fn expected(sides: &[(&str, &str)]) -> Vec<(String, String)> {
    sides.iter().map(|(t, s)| (t.to_string(), s.to_string())).collect()
}

/// Every cell of `params`' sheet at the frame's own size equals the file Export Frame writes.
fn assert_cells_match_export_frame(c: &mut Cut, params: Value) {
    let mut sheet = params.clone();
    sheet["width"] = json!(W);
    sheet["path"] = json!(c.file("sheet.png"));
    let out = c.s.execute(SHEET, sheet).unwrap();
    let image = read(out["path"].as_str().unwrap());
    assert_eq!((json!(image.width()), json!(image.height())), (out["width"].clone(), out["height"].clone()));
    for (k, frame) in out["frames"].as_array().unwrap().iter().enumerate() {
        let mut one = params.clone();
        one["time"] = params["times"][k].clone();
        one["path"] = json!(c.file("frame.png"));
        c.s.execute("file.exportFrame", one).unwrap();
        assert_eq!(picture(&image, &out, frame).as_raw(), read(c.file("frame.png")).as_raw(), "cell {k}");
    }
}

#[test]
fn each_cell_holds_the_frame_export_frame_writes() {
    let mut c = cut();
    let times: Vec<i64> = [30, 3, 23, 24, 3].iter().map(|f| c.ticks(*f)).collect();
    assert_cells_match_export_frame(&mut c, json!({"times": times, "columns": 2}));
    let first = c.items[0].0;
    assert_cells_match_export_frame(&mut c, json!({"times": times[1..3], "target": "source", "item": first}));
}

#[test]
fn times_can_be_seconds_frames_or_timecodes() {
    let mut c = cut();
    let times = json!([c.ticks(36), {"seconds": 1.5}, {"frame": 36}, {"timecode": "00:00:01:12"}]);
    let out = c.s.execute(SHEET, json!({"times": times})).unwrap();
    assert!(out["frames"].as_array().unwrap().iter().all(|f| f["time"] == c.ticks(36)), "{out:?}");
    let out = c.s.execute(SHEET, json!({"edits": {"start": {"seconds": 0.5}, "end": {"frame": 24}}})).unwrap();
    assert_eq!(sides(&out), expected(&[("00:00:00:23", "before"), ("00:00:01:00", "after")]));
}

#[test]
fn a_smaller_cell_keeps_the_proportions_and_the_colours() {
    let mut c = cut();
    let out = c.s.execute(SHEET, json!({"times": [c.ticks(3)], "width": 64, "path": c.file("s.png")})).unwrap();
    assert_eq!(out["cell"], json!([64, 36]));
    c.s.execute("file.exportFrame", json!({"time": c.ticks(3), "path": c.file("f.png")})).unwrap();
    let mean = |i: &RgbaImage| [0, 1, 2].map(|k| i.pixels().map(|p| f64::from(p[k])).sum::<f64>() / f64::from(i.width() * i.height()));
    let (cell, frame) = (mean(&picture(&read(c.file("s.png")), &out, &out["frames"][0])), mean(&read(c.file("f.png"))));
    assert!(cell.iter().zip(frame).all(|(a, b)| (a - b).abs() < 4.0), "{cell:?} {frame:?}");
}

#[test]
fn both_sides_of_every_edit_in_the_range() {
    let mut c = cut();
    let cut_at = c.ticks(24);
    let out = c.s.execute(SHEET, json!({"edits": {"start": c.ticks(1), "end": c.ticks(47)}, "width": W})).unwrap();
    assert_eq!(
        out["frames"],
        json!([
            {"time": c.ticks(23), "timecode": "00:00:00:23", "x": 4, "y": 4, "edit": cut_at, "side": "before"},
            {"time": cut_at, "timecode": "00:00:01:00", "x": 136, "y": 4, "edit": cut_at, "side": "after"},
        ])
    );
    // the whole sequence, two frames a side: nothing comes before its first frame
    let out = c.s.execute(SHEET, json!({"edits": {"framesPerSide": 2}, "width": W, "columns": 3})).unwrap();
    let want = [
        ("00:00:00:00", "after"),
        ("00:00:00:01", "after"),
        ("00:00:00:22", "before"),
        ("00:00:00:23", "before"),
        ("00:00:01:00", "after"),
        ("00:00:01:01", "after"),
        ("00:00:01:22", "before"),
        ("00:00:01:23", "before"),
        ("00:00:02:00", "after"),
        ("00:00:02:01", "after"),
    ];
    assert_eq!(sides(&out), expected(&want));
    assert_eq!(out["columns"], 3);
}

#[test]
fn an_edit_between_two_frames_has_the_frame_it_cuts_before_it() {
    let mut c = cut();
    let between = c.ticks(30) + c.ticks(1) / 3;
    c.edit_sequence(|q| q.audio_tracks[0].items[1].duration = Tick(between) - q.audio_tracks[0].items[1].start);
    let out = c.s.execute(SHEET, json!({"edits": {"start": c.ticks(25), "end": c.ticks(40)}})).unwrap();
    assert_eq!(sides(&out), expected(&[("00:00:01:06", "before"), ("00:00:01:07", "after")]));
    assert_eq!(out["frames"][0]["edit"], between);
}

/// At 11 fps a frame is not a whole number of ticks.
#[test]
fn both_sides_of_a_cut_at_an_uneven_frame_rate() {
    let mut c = cut();
    let rate = FrameRate::new(11, 1);
    c.edit_sequence(|q| {
        q.settings.frame_rate = rate;
        for track in q.video_tracks.iter_mut().chain(&mut q.audio_tracks) {
            track.items[0].duration = rate.tick_of(5);
            track.items[1].start = rate.tick_of(5);
        }
    });
    let out = c.s.execute(SHEET, json!({"edits": {"start": 1, "end": rate.tick_of(6).0}})).unwrap();
    assert_eq!(sides(&out), expected(&[("00:00:00:04", "before"), ("00:00:00:05", "after")]));
    assert_eq!(out["frames"][1]["time"], rate.tick_of(5).0, "the first frame of the second clip");
    assert_cells_match_export_frame(&mut c, json!({"times": [rate.tick_of(4).0, rate.tick_of(5).0]}));
    // the first frame of the second movie, not one more of the first
    let first = c.items[1].0;
    c.s.execute("file.exportFrame", json!({"time": 0, "target": "source", "item": first, "path": c.file("source.png")})).unwrap();
    assert_eq!(read(c.file("frame.png")).as_raw(), read(c.file("source.png")).as_raw());
}

#[test]
fn only_the_edits_of_the_given_tracks() {
    let mut c = cut();
    c.edit_sequence(|q| q.audio_tracks[0].items.truncate(1));
    let video = c.s.active_sequence().unwrap().video_tracks[0].id.0;
    let count = |c: &mut Cut, tracks: Value| {
        let out = c.s.execute(SHEET, json!({"edits": {"tracks": tracks}})).unwrap();
        out["frames"].as_array().unwrap().len()
    };
    assert_eq!(count(&mut c, json!([video])), 5);
    assert_eq!(count(&mut c, json!(["A1"])), 3);
    assert_eq!(count(&mut c, json!(["A1", "V1"])), 5);
    assert!(c.error(json!({"edits": {"tracks": [video, 9999]}})).contains("no track 9999"));
}

#[test]
fn timecodes_count_from_the_start_timecode() {
    let mut c = cut();
    c.edit_sequence(|q| q.start_timecode = 24 * 3600);
    let times = [c.ticks(0), c.ticks(25)];
    let out = c.s.execute(SHEET, json!({"times": times})).unwrap();
    assert_eq!(sides(&out), expected(&[("01:00:00:00", ""), ("01:00:01:01", "")]));

    // a clip in the Source monitor shows the timecode of its file
    let dir = tmp_dir("contact-sheet-timecode");
    let movie = dir.join("tc.mxf");
    make_movie_at(&movie, DemoScene::ALL[0], W, H, c.s.sequence_rate(), 12, 24 * 60);
    let (mut s, items, _) = session_with(&[&movie]);
    let out = s.execute(SHEET, json!({"times": [times[0]], "target": "source", "item": items[0].0})).unwrap();
    assert_eq!(sides(&out), expected(&[("00:01:00:00", "")]));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_label_has_a_strip_of_its_own() {
    let mut c = cut();
    let mut sheet = |label: &str| {
        let out = c.s.execute(SHEET, json!({"times": [0], "width": W, "label": label, "path": c.file("l.png")})).unwrap();
        (out["height"].as_u64().unwrap(), read(c.file("l.png")))
    };
    let (bare, _) = sheet("none");
    assert_eq!(bare, u64::from(H) + 8);
    let (labelled, image) = sheet("timecode");
    assert!(labelled > bare);
    let strip = image::imageops::crop_imm(&image, 4, 4 + H, W, labelled as u32 - H - 8).to_image();
    assert!(strip.pixels().any(|p| p[0] > 200), "the timecode is written under the frame");
    let edges = [0, W - 1].map(|x| (0..strip.height()).all(|y| strip.get_pixel(x, y)[0] < 60));
    assert_eq!(edges, [true, true], "and fits between the edges of the cell");
}

#[test]
fn without_a_path_the_picture_comes_back() {
    let mut c = cut();
    let out = c.s.execute(SHEET, json!({"times": [0, c.ticks(1)]})).unwrap();
    let png = base64_decode(out["pngBase64"].as_str().unwrap()).unwrap();
    let image = image::load_from_memory(&png).unwrap();
    assert_eq!((json!(image.width()), json!(image.height())), (out["width"].clone(), out["height"].clone()));
    assert!(out.get("path").is_none());
}

#[test]
fn offline_media_are_listed() {
    let mut c = cut();
    assert_eq!(c.s.execute(SHEET, json!({"times": [0]})).unwrap()["offlineMedia"], json!([]));
    std::fs::remove_file(&c.movies[1]).unwrap();
    c.s.media = Arc::default();
    let times = [c.ticks(3), c.ticks(30), c.ticks(31)];
    let out = c.s.execute(SHEET, json!({"times": times})).unwrap();
    let offline = out["offlineMedia"].as_array().unwrap();
    assert_eq!(offline.len(), 1, "{offline:?}");
    assert_eq!((&offline[0]["item"], &offline[0]["status"]), (&json!(c.items[1].0), &json!("missing")));
}

#[test]
fn the_session_is_left_as_it_was() {
    let mut c = cut();
    c.s.set_playhead(Tick(c.ticks(5)));
    let clip = c.s.active_sequence().unwrap().video_tracks[0].items[0].id;
    c.s.state.selection = vec![clip];
    let project = c.s.project.clone();
    let before = (c.s.is_dirty(), c.s.history.can_undo(), c.s.playhead(), c.s.journal.len());
    c.s.execute(SHEET, json!({"edits": {}, "path": c.file("s.png")})).unwrap();
    assert!(Arc::ptr_eq(&project, &c.s.project));
    assert_eq!((c.s.is_dirty(), c.s.history.can_undo(), c.s.playhead(), c.s.journal.len()), before);
    assert_eq!(c.s.state.selection, [clip]);
}

#[test]
fn the_frames_of_too_many_edits_are_refused() {
    let mut c = cut();
    let frame = c.ticks(1);
    c.edit_sequence(|q| {
        let clip = q.video_tracks[0].items[0].clone();
        q.video_tracks[0].items = (0..100).map(|k| TrackItem { start: Tick(2 * k * frame), duration: Tick(2 * frame), ..clip.clone() }).collect();
        q.audio_tracks[0].items.clear();
    });
    // 101 edits: the first has no frame before it
    assert!(c.error(json!({"edits": {}})).contains("at most 200 frames"));
    let all_but_one = c.s.execute(SHEET, json!({"edits": {"start": 1}, "width": 64})).unwrap();
    assert_eq!(all_but_one["frames"].as_array().unwrap().len(), 200);
}

#[test]
fn a_picture_without_memory_for_it_is_no_picture() {
    let mut frame = Image::new(1, 1);
    frame.px.fill(1.0);
    assert!(resized(&frame, (64, 36)).is_some());
    let past_the_limit = (1 << 16, 1 << 16);
    assert!(resized(&frame, past_the_limit).is_none());
    assert!(resized(&Image::new(0, 0), (64, 36)).is_none());
}

#[test]
fn what_does_not_fit_is_refused_and_nothing_is_written() {
    let mut c = cut();
    let path = c.file("refused.png");
    for (params, reason) in [
        (json!({}), "either `times` or `edits`"),
        (json!({"times": [0], "edits": {}}), "either `times` or `edits`"),
        (json!({"times": []}), "at least one time"),
        (json!({"times": ["0"]}), "neither ticks nor a time object"),
        (json!({"edits": {"start": "0"}}), "`start` must be ticks or a time object"),
        (json!({"times": [-1]}), "non-negative"),
        (json!({"times": vec![0; 201]}), "at most 200 frames"),
        (json!({"times": vec!["0"; 201]}), "at most 200 frames"),
        (json!({"times": [0], "width": 63}), "width must be 64 to 1920"),
        (json!({"times": [0], "width": 1921}), "width must be 64 to 1920"),
        (json!({"times": [0], "columns": 0}), "columns must be 1 to 32"),
        (json!({"times": [0], "columns": 33}), "columns must be 1 to 32"),
        (json!({"times": vec![0; 200], "width": 1920}), "too large"),
        (json!({"times": [0], "label": "name"}), "label must be"),
        (json!({"times": [0], "sequence": 9999}), "unavailable"),
        (json!({"edits": null}), "edits must be an object"),
        (json!({"edits": ["V1"]}), "edits must be an object"),
        (json!({"edits": {"from": 0, "to": 10}}), "edits has no `from`: it takes start, end, tracks, framesPerSide"),
        (json!({"edits": {"framesPerSide": 0}}), "framesPerSide must be 1 to 24"),
        (json!({"edits": {"start": 2, "end": 1}}), "end must not be before start"),
        (json!({"edits": {"start": 1, "end": 2}}), "no edit point"),
        (json!({"edits": {}, "target": "source", "item": c.items[0].0}), "edits are those of a sequence"),
    ] {
        let mut params = params;
        params["path"] = json!(path);
        let error = c.error(params.clone());
        assert!(error.contains(reason) && error.contains(SHEET), "{params}: {error}");
    }
    assert!(c.error(json!({"times": [0], "path": " "})).contains("path must be"));
    assert!(!Path::new(&path).exists());
}

#[test]
fn an_empty_frame_is_black_and_opaque() {
    let mut cut = cut();
    let (frame, sheet) = (cut.file("frame.png"), cut.file("sheet.png"));
    let gap = cut.ticks(100);
    cut.s.execute("file.exportFrame", json!({"time": gap, "path": frame})).unwrap();
    assert_eq!(read(&frame).get_pixel(0, 0).0, [0, 0, 0, 0], "the frame itself is transparent");
    let out = cut.s.execute(SHEET, json!({"times": [gap], "width": W, "path": sheet})).unwrap();
    let cell = picture(&read(&sheet), &out, &out["frames"][0]);
    assert!(cell.pixels().all(|p| p.0 == [0, 0, 0, 255]));
}
