//! Tests of [`crate::safe_zones`]: safe zone layouts are read as untrusted data files, a bad file is
//! refused with its reason and never stops the others, and the preferences section that remembers
//! the choice cannot hurt the other preferences.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::Session;
use crate::autosave::{Preferences, SafeZonePrefs};
use crate::media_test_util::tmp_dir;
use crate::safe_zones::{Area, BUILT_IN_ID, FOLDER, GUIDE, GUIDE_FILE, Layout, SafeZones};

/// A layout file that loads: one shape of every type.
fn base() -> Value {
    json!({
        "schema": 1, "id": "test.layout", "name": "Test Layout", "aspect": [9, 16], "note": "A note.\nOn two lines.",
        "free": {"x": 0.1, "y": 0.2, "w": 0.6, "h": 0.4, "source": "ours"},
        "shapes": [
            {"type": "rect", "x": 0, "y": 0, "w": 1, "h": 0.2, "label": "Top", "source": "ours"},
            {"type": "roundRect", "x": 0.8, "y": 0.3, "w": 0.2, "h": 0.5, "radius": 0.02, "label": "Side", "fill": true},
            {"type": "circle", "cx": 0.9, "cy": 0.5, "r": 0.05, "fill": false},
            {"type": "line", "x1": 0, "y1": 0.99, "x2": 1, "y2": 0.99, "label": "Bar"}
        ]
    })
}

fn text(v: &Value) -> Vec<u8> {
    serde_json::to_vec_pretty(v).unwrap()
}

/// A good layout file with its own id and name, its free area in the left half.
fn good(id: &str, name: &str) -> Vec<u8> {
    let mut v = base();
    v["id"] = json!(id);
    v["name"] = json!(name);
    text(&v)
}

/// A data folder whose `Safe Zones` folder holds `files` (file name, bytes).
fn data_dir(files: &[(&str, Vec<u8>)]) -> PathBuf {
    let dir = tmp_dir("safe-zones");
    std::fs::create_dir_all(dir.join(FOLDER)).unwrap();
    for (name, bytes) in files {
        std::fs::write(dir.join(FOLDER).join(name), bytes).unwrap();
    }
    dir
}

fn session(dir: &Path) -> Session {
    let mut s = Session::default();
    s.safe_zones.set_dir(dir);
    s
}

fn layouts(s: &mut Session) -> Vec<Value> {
    s.execute("safeZones.list", json!({})).unwrap()["layouts"].as_array().unwrap().clone()
}

/// The entry of the file `name`.
fn of_file<'a>(list: &'a [Value], name: &str) -> &'a Value {
    list.iter().find(|l| l["file"] == name).unwrap_or_else(|| panic!("no entry for the file {name}: {list:?}"))
}

/// Whether two boxes share more than an edge.
fn overlap(a: &Area, b: &Area) -> bool {
    const EDGE: f64 = 1e-9;
    a.x + a.w > b.x + EDGE && b.x + b.w > a.x + EDGE && a.y + a.h > b.y + EDGE && b.y + b.h > a.y + EDGE
}

#[test]
fn the_built_in_layout_loads_and_its_free_area_is_clear_of_every_filled_shape() {
    let zones = SafeZones::default();
    let layout = zones.find(BUILT_IN_ID).expect("the built-in layout loads");
    let free = layout.free;
    let filled: Vec<Area> = layout.shapes.iter().filter(|s| s.fill).map(|s| s.bounds(layout.aspect)).collect();
    const EDGE: f64 = 1e-9;
    // the free area is framed on all four sides, so an empty shape list cannot pass
    assert!(filled.iter().any(|b| b.y + b.h <= free.y + EDGE), "no filled shape above the free area: {filled:?}");
    assert!(filled.iter().any(|b| b.y >= free.y + free.h - EDGE), "no filled shape below the free area: {filled:?}");
    assert!(filled.iter().any(|b| b.x + b.w <= free.x + EDGE), "no filled shape left of the free area: {filled:?}");
    assert!(filled.iter().any(|b| b.x >= free.x + free.w - EDGE), "no filled shape right of the free area: {filled:?}");
    for (n, b) in filled.iter().enumerate() {
        assert!(!overlap(b, &free), "filled shape {b:?} lies over the free area {free:?}");
        for other in filled.iter().skip(n + 1) {
            assert!(!overlap(b, other), "two filled shapes overlap: {b:?} and {other:?}");
        }
    }
    for b in layout.shapes.iter().map(|s| s.bounds(layout.aspect)).chain([free]) {
        assert!(b.x >= -EDGE && b.y >= -EDGE && b.x + b.w <= 1.0 + EDGE && b.y + b.h <= 1.0 + EDGE, "{b:?} reaches outside the frame");
        assert!(b.w >= 0.0 && b.h >= 0.0, "{b:?} is inside out");
    }
    assert!(layout.shapes.iter().any(|s| !s.label.is_empty()), "no shape has a label");
}

#[test]
fn a_layout_file_with_a_fault_is_refused_with_its_reason() {
    // the base loads as written, so each refusal below is caused by its one change
    let layout = Layout::parse(&text(&base())).unwrap_or_else(|why| panic!("the base file does not load: {why}"));
    assert_eq!((layout.id.as_str(), layout.shapes.len()), ("test.layout", 4));
    // what the format allows: an aspect that is not in lowest terms, an empty label
    let mut tall = base();
    tall["aspect"] = json!([1080, 1920]);
    tall["shapes"][0]["label"] = json!("");
    let tall = Layout::parse(&text(&tall)).unwrap_or_else(|why| panic!("1080:1920 with an empty label does not load: {why}"));
    assert!(tall.shapes[0].label.is_empty());

    type Change = fn(&mut Value);
    let cases: &[(&str, Change, &str)] = &[
        ("unknown field", |v| v["colour"] = json!("red"), "colour"),
        ("unknown field in a shape", |v| v["shapes"][0]["glow"] = json!(1), "glow"),
        ("unknown field in the free area", |v| v["free"]["shade"] = json!(1), "shade"),
        ("x over 1", |v| v["shapes"][0]["x"] = json!(1.2), "`x`"),
        ("negative y", |v| v["shapes"][0]["y"] = json!(-0.1), "`y`"),
        ("no width", |v| v["shapes"][0]["w"] = json!(0), "`w`"),
        ("a missing number", |v| drop(v["shapes"][0].as_object_mut().unwrap().remove("h")), "`h`"),
        ("a number written as text", |v| v["shapes"][1]["x"] = json!("0.8"), "`x`"),
        ("a box past the right edge", |v| v["shapes"][1]["w"] = json!(0.3), "outside"),
        ("a free area past the bottom", |v| v["free"]["h"] = json!(0.9), "outside"),
        // the circle is round on screen: in a 9:16 frame its half height is r × 9 ÷ 16
        ("a circle past the bottom", |v| v["shapes"][2]["cy"] = json!(0.99), "outside"),
        ("a corner radius of 0", |v| v["shapes"][1]["radius"] = json!(0), "`radius`"),
        ("a radius on a plain box", |v| v["shapes"][0]["radius"] = json!(0.1), "`radius`"),
        ("a line with equal ends", |v| v["shapes"][3]["x2"] = json!(0), "line"),
        ("an unknown shape", |v| v["shapes"][0]["type"] = json!("star"), "star"),
        ("too many shapes", |v| v["shapes"] = Value::Array(vec![v["shapes"][0].clone(); 201]), "200"),
        ("a long label", |v| v["shapes"][0]["label"] = json!("x".repeat(41)), "label"),
        ("a hidden character in a label", |v| v["shapes"][0]["label"] = json!("Top\u{202E}"), "label"),
        ("a control character in the name", |v| v["name"] = json!("Te\u{7}st"), "name"),
        ("an empty name", |v| v["name"] = json!("  "), "name"),
        ("a long source", |v| v["free"]["source"] = json!("s".repeat(501)), "source"),
        ("a long note", |v| v["note"] = json!("n".repeat(2001)), "note"),
        ("a reserved id", |v| v["id"] = json!("filmcraft.x"), "filmcraft."),
        ("a path as id", |v| v["id"] = json!("../x"), "id"),
        ("a newer schema", |v| v["schema"] = json!(2), "schema"),
        ("no schema", |v| drop(v.as_object_mut().unwrap().remove("schema")), "schema"),
        ("an aspect of 0", |v| v["aspect"] = json!([0, 16]), "aspect"),
        ("an aspect that is not whole", |v| v["aspect"] = json!([9.5, 16]), "aspect"),
        ("an aspect of three numbers", |v| v["aspect"] = json!([9, 16, 1]), "aspect"),
    ];
    let mut reasons = std::collections::BTreeSet::new();
    for (what, change, word) in cases {
        let mut v = base();
        change(&mut v);
        let why = Layout::parse(&text(&v)).err().unwrap_or_else(|| panic!("{what}: the file was accepted"));
        assert!(why.contains(word), "{what}: the reason does not hold `{word}`: {why}");
        reasons.insert(why);
    }
    // a parser that always says the same thing cannot pass
    assert!(reasons.len() > cases.len() / 2, "the reasons are too alike: {reasons:?}");

    let good_text = String::from_utf8(text(&base())).unwrap();
    let mut padded = good_text.clone().into_bytes();
    padded.resize(65 * 1024, b' ');
    let raw: &[(&str, Vec<u8>, &str)] = &[
        ("65 KB of padding", padded, "64"),
        ("a number too large to read", good_text.replace("0.02", "1e999").into_bytes(), "JSON"),
        ("not JSON", b"layout = top".to_vec(), "JSON"),
        ("an empty file", Vec::new(), "JSON"),
        ("200 nested brackets", [vec![b'['; 200], vec![b']'; 200]].concat(), "JSON"),
        ("a list instead of an object", b"[1, 2]".to_vec(), "object"),
    ];
    assert!(good_text.contains("0.02"), "the base text has the number the test replaces");
    for (what, bytes, word) in raw {
        let why = Layout::parse(bytes).err().unwrap_or_else(|| panic!("{what}: the file was accepted"));
        assert!(why.contains(word), "{what}: the reason does not hold `{word}`: {why}");
    }
}

#[test]
fn safe_zones_list_names_the_built_in_layout() {
    let mut s = Session::default();
    let r = s.execute("safeZones.list", json!({})).unwrap();
    assert!(r["folder"].is_null(), "no data folder, no Safe Zones folder: {r}");
    let list = r["layouts"].as_array().unwrap();
    let built_in: Vec<&Value> = list.iter().filter(|l| l["builtIn"] == json!(true)).collect();
    assert_eq!(built_in.len(), 1, "exactly one built-in layout: {list:?}");
    assert!(built_in[0]["error"].is_null(), "the built-in layout loads: {list:?}");
    assert_eq!(built_in[0]["id"], json!(BUILT_IN_ID));
    assert!(built_in[0]["shapes"].as_u64().unwrap() > 0 && !built_in[0]["name"].as_str().unwrap().is_empty());
    assert!(built_in[0]["file"].is_null());
}

#[test]
fn files_in_the_folder_are_listed_and_a_bad_one_does_not_stop_the_others() {
    let dir = data_dir(&[
        ("a-good.json", good("test.good", "Good")),
        ("b-broken.json", b"{".to_vec()),
        ("d-duplicate.json", good("test.good", "Good Again")),
        ("notes.txt", b"not a layout".to_vec()),
    ]);
    let root = dir.join(FOLDER);
    // a folder with a good file in it, and a folder that looks like a layout file
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join("sub").join("inner.json"), good("test.inner", "Inner")).unwrap();
    std::fs::create_dir_all(root.join("e-folder.json")).unwrap();
    // a link to a good file outside the folder
    let outside = tmp_dir("safe-zones-outside");
    std::fs::write(outside.join("outside.json"), good("test.outside", "Outside")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(outside.join("outside.json"), root.join("c-link.json")).unwrap();

    let mut s = session(&dir);
    let r = s.execute("safeZones.list", json!({})).unwrap();
    assert_eq!(r["folder"].as_str().map(PathBuf::from), Some(root.clone()));
    assert!(r["folderNote"].is_null(), "{r}");
    let list = layouts(&mut s);
    assert!(list.iter().any(|l| l["builtIn"] == json!(true) && l["error"].is_null()), "the built-in layout stays: {list:?}");
    let good_one = of_file(&list, "a-good.json");
    assert!(good_one["error"].is_null(), "{good_one}");
    assert_eq!((&good_one["id"], &good_one["name"], &good_one["builtIn"]), (&json!("test.good"), &json!("Good"), &json!(false)));
    assert!(s.safe_zones.find("test.good").is_some_and(|l| l.name == "Good"), "the first file with an id keeps it");

    let mut bad = vec!["b-broken.json", "d-duplicate.json", "e-folder.json"];
    if cfg!(unix) {
        bad.push("c-link.json");
    }
    let mut reasons = std::collections::BTreeSet::new();
    for name in &bad {
        let entry = of_file(&list, name);
        let why = entry["error"].as_str().unwrap_or_else(|| panic!("{name} was loaded: {entry}"));
        assert!(entry["id"].is_null() && !why.is_empty(), "{entry}");
        reasons.insert(why.to_string());
    }
    assert_eq!(reasons.len(), bad.len(), "each bad file has its own reason: {reasons:?}");
    assert!(of_file(&list, "d-duplicate.json")["error"].as_str().unwrap().contains("a-good.json"), "the reason names the file that has the id");
    // one entry per layout file and the built-in: nothing from the sub-folder, the text file or the link's target
    assert_eq!(list.len(), bad.len() + 2, "{list:?}");
    assert!(s.safe_zones.find("test.inner").is_none() && s.safe_zones.find("test.outside").is_none());
    // no path is given away
    assert!(list.iter().all(|l| l["file"].as_str().is_none_or(|f| !f.contains('/'))), "{list:?}");

    // the Safe Zones folder itself is a link: nothing in it is read, and the list says so
    #[cfg(unix)]
    {
        let real = data_dir(&[("a-good.json", good("test.good", "Good"))]);
        let linked = tmp_dir("safe-zones-linked");
        std::os::unix::fs::symlink(real.join(FOLDER), linked.join(FOLDER)).unwrap();
        let mut s = session(&linked);
        let r = s.execute("safeZones.list", json!({})).unwrap();
        let list = r["layouts"].as_array().unwrap();
        assert!(list.len() == 1 && list[0]["builtIn"] == json!(true), "only the built-in layout: {list:?}");
        assert!(r["folderNote"].as_str().is_some_and(|n| !n.is_empty()), "the list says why: {r}");
        // and the same real folder, used directly, is read
        assert!(session(&real).safe_zones.find("test.good").is_some());
    }
}

#[test]
fn a_file_dropped_in_shows_after_a_reload() {
    let dir = data_dir(&[]);
    let mut s = session(&dir);
    let before = layouts(&mut s).len();
    std::fs::write(dir.join(FOLDER).join("new.json"), good("test.new", "New")).unwrap();
    assert_eq!(layouts(&mut s).len(), before, "the folder is not watched");
    let r = s.execute("safeZones.reload", json!({})).unwrap();
    assert_eq!(r["layouts"].as_array().unwrap().len(), before + 1);
    assert!(s.safe_zones.find("test.new").is_some());
    // deleted, it is gone after the next reload
    std::fs::remove_file(dir.join(FOLDER).join("new.json")).unwrap();
    s.execute("safeZones.reload", json!({})).unwrap();
    assert!(s.safe_zones.find("test.new").is_none());
    assert_eq!(layouts(&mut s).len(), before);
}

#[test]
fn more_files_than_the_limit_are_left_out_and_the_list_says_so() {
    let few = data_dir(&[("a.json", good("test.a", "A")), ("b.json", good("test.b", "B"))]);
    let r = session(&few).execute("safeZones.list", json!({})).unwrap();
    assert_eq!(r["truncated"], json!(false));
    let limit = r["limit"].as_u64().unwrap() as usize;
    let from_files = |r: &Value| r["layouts"].as_array().unwrap().iter().filter(|l| l["builtIn"] != json!(true)).count();
    assert!(from_files(&r) == 2 && limit > 2);

    let many: Vec<(String, Vec<u8>)> = (0..limit + 3).map(|n| (format!("layout-{n:04}.json"), good(&format!("test.n{n}"), &format!("Layout {n}")))).collect();
    let many: Vec<(&str, Vec<u8>)> = many.iter().map(|(name, bytes)| (name.as_str(), bytes.clone())).collect();
    let mut s = session(&data_dir(&many));
    let r = s.execute("safeZones.list", json!({})).unwrap();
    assert_eq!(r["truncated"], json!(true), "the list says that files were left out");
    assert_eq!(from_files(&r), limit);
    // name order decides which are read
    assert!(s.safe_zones.find("test.n0").is_some() && s.safe_zones.find(&format!("test.n{}", limit + 2)).is_none());
}

#[test]
fn the_guide_teaches_a_file_that_loads() {
    // the first example of the guide is a whole layout file: it must load as written
    let example = GUIDE.split("```json").nth(1).and_then(|rest| rest.split("```").next()).expect("the guide has a JSON example");
    let layout = Layout::parse(example.as_bytes()).unwrap_or_else(|why| panic!("the guide's example does not load: {why}"));
    assert!(!layout.shapes.is_empty());
    // a new data folder gets the Safe Zones folder with the guide in it, and nothing else
    let dir = tmp_dir("safe-zones-guide");
    SafeZones::seed(&dir);
    assert_eq!(std::fs::read_to_string(dir.join(FOLDER).join(GUIDE_FILE)).unwrap(), GUIDE);
    let mut s = session(&dir);
    assert!(layouts(&mut s).iter().all(|l| l["builtIn"] == json!(true)), "the guide is not a layout");
    // deleted, the guide stays deleted
    std::fs::remove_file(dir.join(FOLDER).join(GUIDE_FILE)).unwrap();
    SafeZones::seed(&dir);
    assert!(!dir.join(FOLDER).join(GUIDE_FILE).exists());
}

#[test]
fn a_broken_safe_zone_section_does_not_reset_the_other_preferences() {
    let dir = tmp_dir("safe-zone-prefs");
    let path = dir.join("preferences.json");
    let defaults = SafeZonePrefs::default();
    assert!(Preferences::default().auto_save.max_versions != 7, "7 is not the default, so it shows that the file was read");

    let broken = json!({"autoSave": {"maxVersions": 7}, "guides": {"safeZone": {"strength": "loud", "program": 3}}});
    std::fs::write(&path, serde_json::to_vec(&broken).unwrap()).unwrap();
    let p = Preferences::load(&path);
    assert_eq!(p.auto_save.max_versions, 7, "the other preferences are kept");
    assert_eq!(p.guides.safe_zone, defaults, "the broken section is back at its defaults");

    let wild = json!({"autoSave": {"maxVersions": 7}, "guides": {"safeZone": {"program": true, "strength": 300, "layout": "../x"}}});
    std::fs::write(&path, serde_json::to_vec(&wild).unwrap()).unwrap();
    let p = Preferences::load(&path);
    assert_eq!(p.auto_save.max_versions, 7);
    assert!(p.guides.safe_zone.program, "a good value in the section is kept");
    assert!((10..=100).contains(&p.guides.safe_zone.strength), "strength {}", p.guides.safe_zone.strength);
    assert_eq!(p.guides.safe_zone.layout, defaults.layout);

    // a good section is read as written, and written back the same
    let good = json!({"guides": {"safeZone": {"program": true, "source": true, "layout": "user.mine", "strength": 80}}});
    std::fs::write(&path, serde_json::to_vec(&good).unwrap()).unwrap();
    let p = Preferences::load(&path);
    assert_eq!(p.guides.safe_zone, SafeZonePrefs { program: true, source: true, layout: "user.mine".into(), strength: 80 });
    assert_eq!(p.to_value()["guides"]["safeZone"], good["guides"]["safeZone"]);
}

#[test]
fn prefs_set_refuses_bad_safe_zone_values() {
    let mut s = Session::default();
    let get = |s: &mut Session, key: &str| s.execute("prefs.get", json!({"key": key})).unwrap();
    let before = get(&mut s, "guides.safeZone");
    assert_eq!(before["layout"], json!(BUILT_IN_ID));
    assert_eq!((&before["program"], &before["source"]), (&json!(false), &json!(false)), "off at first start");
    let bad: &[(&str, Value)] = &[
        ("guides.safeZone.strength", json!(5)),
        ("guides.safeZone.strength", json!(101)),
        ("guides.safeZone.strength", json!(50.5)),
        ("guides.safeZone.strength", json!("x")),
        ("guides.safeZone.layout", json!("../x")),
        ("guides.safeZone.layout", json!(7)),
        ("guides.safeZone.program", json!("yes")),
        ("guides.safeZone.source", json!(1)),
    ];
    for (key, value) in bad {
        let e = s.execute("prefs.set", json!({"key": key, "value": value})).expect_err(&format!("{key} = {value} was accepted"));
        assert!(e.to_string().contains(key), "the error does not name {key}: {e}");
        assert_eq!(get(&mut s, "guides.safeZone"), before, "{key} = {value} changed the preferences");
    }
    s.execute("prefs.set", json!({"key": "guides.safeZone.strength", "value": 80})).unwrap();
    assert_eq!(get(&mut s, "guides.safeZone.strength"), json!(80));
    s.execute("prefs.set", json!({"key": "guides.safeZone.program", "value": true})).unwrap();
    assert_eq!(get(&mut s, "guides.safeZone.program"), json!(true));
    s.execute("prefs.set", json!({"key": "guides.safeZone.layout", "value": "user.mine"})).unwrap();
    assert_eq!(get(&mut s, "guides.safeZone.layout"), json!("user.mine"));
}
