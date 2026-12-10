//! Proxies end to end: create (background job) + attach + toggle gives the same composite modulo
//! resolution (scale-aware effects and Motion), attach checks, export ignores proxies, toggling
//! doesn't dirty the project, ingest copies on import, a proxy of a file the item no longer reads
//! is stale (not read, reported, rebuilt by Create Proxies), also when the replacing file won't
//! open as media, after an undo, and in a project opened again.

use std::path::{Path, PathBuf};

use filmcraft_media::{DemoScene, FrameRequest};
use filmcraft_project::{ItemId, MediaRef, ParamValue, find_effect};
use filmcraft_time::Tick;
use serde_json::json;

use crate::Session;
use crate::media_test_util::{frame_rgba, make_movie, psnr, session_with, tmp_dir};

const W: u32 = 320;
const H: u32 = 180;

/// Give V1's clip a Motion move and a blur, so proxies must render effects scale-aware.
fn add_effects(s: &mut Session) {
    let seq = s.state.active_sequence.unwrap();
    let mut p = (*s.project).clone();
    let q = p.sequence_mut(seq).unwrap();
    let it = &mut q.video_tracks[0].items[0];
    let m = it.effect_mut("motion").unwrap();
    m.params.get_mut("scale").unwrap().value = ParamValue::Float(70.0);
    m.params.get_mut("rotation").unwrap().value = ParamValue::Float(8.0);
    let mut blur = find_effect("gaussian_blur").unwrap().instance();
    if let Some(b) = blur.params.get_mut("blurriness") {
        b.value = ParamValue::Float(6.0);
    }
    it.effects.push(blur);
    s.project = std::sync::Arc::new(p);
}

#[test]
fn create_attach_toggle_renders_the_same_picture() {
    let root = tmp_dir("proxy-create");
    let a = root.join("a.mov");
    make_movie(&a, DemoScene::OceanSunset, W, H, 12);
    let (mut s, items, _) = session_with(&[&a]);
    add_effects(&mut s);
    let full = frame_rgba(&mut s, 5, 1.0);
    let full_half = frame_rgba(&mut s, 5, 0.5);
    let r = s.execute("media.createProxies", json!({"items": [items[0].0], "preset": "prores_proxy_half", "wait": true})).unwrap();
    let out = r["outputs"][0]["path"].as_str().unwrap().to_string();
    assert!(std::path::Path::new(&out).ends_with(std::path::Path::new("Proxies").join("a_Proxy.mov")), "{out}");
    let job = s.execute("jobs.list", json!({})).unwrap();
    assert_eq!(job[0]["finished"], json!(true), "{job}");
    let m = s.project.item(items[0]).unwrap().as_media().unwrap().clone();
    assert_eq!(m.proxy, Some(filmcraft_project::MediaRef::File { path: out.clone() }), "attached when the job finished");
    // proxies off: unchanged
    assert_eq!(frame_rgba(&mut s, 5, 1.0), full);
    let rev = s.revision;
    let dirty = s.is_dirty();
    s.execute("media.toggleProxies", json!({"enabled": true})).unwrap();
    assert!(s.revision > rev, "frame caches refresh");
    assert_eq!(s.is_dirty(), dirty, "toggling proxies is not an edit");
    let px = frame_rgba(&mut s, 5, 1.0);
    assert_eq!((px.0, px.1), (full.0, full.1));
    assert_ne!(px.2, full.2, "the proxy is really used");
    let q = psnr(&px.2, &full.2);
    let q_half = psnr(&frame_rgba(&mut s, 5, 0.5).2, &full_half.2);
    eprintln!("proxy vs full: {q:.1} dB at full scale, {q_half:.1} dB at ½");
    assert!(q > 30.0, "proxy composite matches full res modulo resolution: {q:.1} dB");
    assert!(q_half > 33.0, "at ½ playback resolution the proxy is near-identical: {q_half:.1} dB");
    let _ = std::fs::remove_dir_all(&root);
}

/// #1831: proxies asked for while another job runs wait their turn, one at a time in the order they
/// were asked for, instead of all encoding at once.
#[test]
fn proxy_jobs_wait_in_line_and_run_in_order() {
    let root = tmp_dir("proxy-queue");
    let (a, b) = (root.join("a.mov"), root.join("b.mov"));
    make_movie(&a, DemoScene::OceanSunset, W, H, 12);
    make_movie(&b, DemoScene::Aurora, W, H, 12);
    let (mut s, items, _) = session_with(&[&a, &b]);
    // something else is running: it holds the front of the line until it is dropped
    let busy = crate::media_queue::MEDIA_JOBS.ticket();
    let mut jobs = Vec::new();
    for it in &items {
        let r = s.execute("media.createProxies", json!({"items": [it.0], "preset": "prores_proxy_half"})).unwrap();
        jobs.push(r["job"]["job"].as_u64().or_else(|| r["job"].as_u64()).unwrap_or_else(|| panic!("{r}")));
    }
    std::thread::sleep(std::time::Duration::from_millis(400));
    let listed = s.execute("jobs.list", json!({})).unwrap();
    for id in &jobs {
        let j = listed.as_array().unwrap().iter().find(|j| j["id"] == json!(id)).unwrap();
        assert_eq!(j["finished"], json!(false), "{j}");
        assert_eq!(j["done"], json!(0), "nothing is encoded while another job holds the line: {j}");
        assert!(j["status"].as_str().unwrap().starts_with("Waiting for"), "{j}");
    }
    drop(busy);
    let all_done = |s: &Session| jobs.iter().all(|id| s.jobs.iter().any(|j| j.id == *id && j.progress.finished.load(std::sync::atomic::Ordering::Relaxed)));
    for _ in 0..1200 {
        if all_done(&s) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(all_done(&s), "both proxies finish once the line moves");
    s.poll_persistence();
    for it in &items {
        let proxy = &s.project.item(*it).unwrap().as_media().unwrap().proxy;
        assert!(matches!(proxy, Some(filmcraft_project::MediaRef::File { .. })), "proxy not attached: {proxy:?}");
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn attach_checks_duration_and_export_ignores_proxies() {
    let root = tmp_dir("proxy-attach");
    let a = root.join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let short = root.join("short.mov");
    make_movie(&short, DemoScene::Aurora, W / 2, H / 2, 6);
    // a "proxy" with other pictures but the right duration and rate
    let other = root.join("other.mp4");
    make_movie(&other, DemoScene::Plasma, W / 4, H / 4, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let e = s.execute("media.attachProxies", json!({"item": items[0].0, "path": short.to_string_lossy()})).unwrap_err().to_string();
    assert!(e.contains("long"), "{e}");
    s.execute("media.attachProxies", json!({"item": items[0].0, "path": other.to_string_lossy()})).unwrap();
    let full = frame_rgba(&mut s, 4, 1.0);
    s.execute("media.toggleProxies", json!({"enabled": true})).unwrap();
    assert!(psnr(&frame_rgba(&mut s, 4, 1.0).2, &full.2) < 20.0, "monitors show the (different) proxy");
    let png = root.join("out.png").to_string_lossy().into_owned();
    s.execute("file.exportMedia", json!({"path": png, "format": "png", "wait": true})).unwrap();
    let jobs = s.execute("jobs.list", json!({})).unwrap();
    assert!(jobs.as_array().unwrap().iter().all(|j| j["result"].get("error").is_none()), "{jobs}");
    let f = image::open(root.join("out004.png")).unwrap().to_rgba8();
    assert_eq!(psnr(f.as_raw(), &full.2), f64::INFINITY, "export renders full-resolution media");
    s.execute("media.detachProxies", json!({"items": [items[0].0]})).unwrap();
    assert_eq!(frame_rgba(&mut s, 4, 1.0), full);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn attach_proxy_batch_is_atomic_and_rejects_mismatched_item_path_lists() {
    let root = tmp_dir("proxy-attach-batch");
    let a = root.join("a.mov");
    let b = root.join("b.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    make_movie(&b, DemoScene::Plasma, W, H, 12);
    let (mut s, items, _) = session_with(&[&a, &b]);

    let result = s.execute("media.attachProxies", json!({"items": [items[0].0, items[1].0], "paths": [a.to_string_lossy(), b.to_string_lossy()]})).unwrap();
    assert_eq!(result["attached"].as_array().map(Vec::len), Some(2));
    for (item, path) in items.iter().zip([&a, &b]) {
        assert_eq!(
            s.project.item(*item).and_then(|i| i.as_media()).and_then(|m| m.proxy.as_ref()),
            Some(&filmcraft_project::MediaRef::File { path: path.to_string_lossy().into_owned() })
        );
    }

    s.execute("edit.undo", json!({})).unwrap();
    for item in &items {
        assert_eq!(s.project.item(*item).and_then(|i| i.as_media()).and_then(|m| m.proxy.as_ref()), None);
    }

    let revision = s.revision;
    assert!(s.execute("media.attachProxies", json!({"items": [items[0].0, items[1].0], "paths": [a.to_string_lossy()]})).is_err());
    assert_eq!(s.revision, revision, "a malformed batch must not partially attach proxies");
    assert!(s.execute("media.attachProxies", json!({"items": [items[0].0, "bad"], "paths": [a.to_string_lossy(), b.to_string_lossy()]})).is_err());
    assert_eq!(s.revision, revision, "invalid item ids must be rejected before editing");
    let _ = std::fs::remove_dir_all(&root);
}

/// Proxies picked together come in any order: each pairs with the clip it is named for, by its
/// name or the `_Proxy` names Create Proxies writes, ignoring case (beyond ASCII too). A file
/// named for two clips goes to the one that leaves the other a file.
#[test]
fn proxies_pair_with_clips_by_name() {
    use crate::proxies::match_by_name;
    use filmcraft_project::ItemId;
    let clips = |names: &[&str]| names.iter().enumerate().map(|(i, n)| (ItemId(i as u64 + 1), format!("/Footage/{n}"))).collect::<Vec<_>>();
    let files = |names: &[&str]| names.iter().map(|n| format!("/Proxies/{n}")).collect::<Vec<_>>();
    let pairs = match_by_name(&clips(&["Scene A.mov", "Scene B.mp4", "Café.mov"]), &files(&["CAFÉ_Proxy 2.mov", "scene b_proxy.MOV", "Scene A.mov"])).unwrap();
    let named: Vec<(u64, &str)> = pairs.iter().map(|(i, p)| (i.0, p.rsplit('/').next().unwrap())).collect();
    assert_eq!(named, [(1, "Scene A.mov"), (2, "scene b_proxy.MOV"), (3, "CAFÉ_Proxy 2.mov")]);
    // a capital sigma is both lowercase sigmas; Turkish's dotless i is not an i, nor ß an s
    let pairs = match_by_name(&clips(&["ΟΔΟΣ.mov", "Σ.mov"]), &files(&["ς_Proxy.mov", "οδος.mov"])).unwrap();
    assert!(pairs.iter().all(|(i, p)| p.ends_with(if i.0 == 1 { "/οδος.mov" } else { "/ς_Proxy.mov" })), "{pairs:?}");
    for (clip, file) in [("ı.mov", "i_Proxy.mov"), ("ß.mov", "s_Proxy.mov")] {
        assert!(match_by_name(&clips(&[clip]), &files(&[file])).is_err(), "{clip} and {file}");
    }
    let pairs = match_by_name(&clips(&["Scene.mov", "Scene_Proxy.mov"]), &files(&["Scene_Proxy.mov", "Scene.mov"])).unwrap();
    assert!(pairs.iter().all(|(i, p)| p.ends_with(if i.0 == 1 { "/Scene.mov" } else { "/Scene_Proxy.mov" })), "{pairs:?}");
    // Create Proxies for those two clips writes Scene_Proxy and Scene_Proxy_Proxy: picked in either
    // order, each clip takes the proxy made from it, though Scene_Proxy is also the second clip's name
    for picked in [["Scene_Proxy.mov", "Scene_Proxy_Proxy.mov"], ["Scene_Proxy_Proxy.mov", "Scene_Proxy.mov"]] {
        let pairs = match_by_name(&clips(&["Scene.mov", "Scene_Proxy.mov"]), &files(&picked)).unwrap();
        assert!(pairs.iter().all(|(i, p)| p.ends_with(if i.0 == 1 { "/Scene_Proxy.mov" } else { "/Scene_Proxy_Proxy.mov" })), "{pairs:?}");
    }
    for (c, f, why) in [
        // two files for one clip, which leaves the other clip none
        (clips(&["A.mov", "B.mov"]), files(&["A_Proxy.mov", "A_Proxy 2.mov"]), "no selected file matches b"),
        (clips(&["A.mov", "B.mov"]), files(&["A.mov", "C.mov"]), "no selected file matches b"),
        (clips(&["A.mov"]), files(&["A.mov", "A_Proxy.mov"]), "1 clips, 2 files"),
        (clips(&["A.mov", "a.mp4"]), files(&["A.mov", "a_Proxy.mov"]), "two clips are named a"),
        (clips(&["A.mov"]), files(&["A_Proxyish.mov"]), "no selected file matches a"),
        // two files of one name, each fit for either clip
        (clips(&["A.mov", "A_Proxy.mov"]), files(&["A_Proxy.mov", "a_proxy.mp4"]), "more than one selected file matches a"),
        // and the same beside a clip that has its file
        (clips(&["B.mov", "A.mov", "A_Proxy.mov"]), files(&["A_Proxy.mov", "a_proxy.mp4", "B.mov"]), "more than one selected file matches a"),
    ] {
        let refused = match_by_name(&c, &f).expect_err(why);
        assert!(refused.contains(why), "{c:?} {f:?}: {refused}");
    }
}

/// `media.attachProxies` with `byName` attaches each picked file to the clip it is named for,
/// whatever the order of `paths`, in one undo step.
#[test]
fn attach_by_name_pairs_each_proxy_with_its_clip() {
    let root = tmp_dir("proxy-attach-by-name");
    let a = root.join("Dawn.mov");
    let b = root.join("Dusk.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    make_movie(&b, DemoScene::Plasma, W, H, 12);
    let proxies = root.join("Proxies");
    std::fs::create_dir_all(&proxies).unwrap();
    let (pa, pb) = (proxies.join("Dawn_Proxy.mov"), proxies.join("dusk.mov"));
    make_movie(&pa, DemoScene::Aurora, W / 2, H / 2, 12);
    make_movie(&pb, DemoScene::Plasma, W / 2, H / 2, 12);
    let (mut s, items, _) = session_with(&[&a, &b]);
    let proxy_of = |s: &Session, i: usize| s.project.item(items[i]).and_then(|it| it.as_media()).and_then(|m| m.proxy.clone());
    s.execute("media.attachProxies", json!({"items": [items[0].0, items[1].0], "paths": [pb.to_string_lossy(), pa.to_string_lossy()], "byName": true}))
        .unwrap();
    assert_eq!(proxy_of(&s, 0), Some(filmcraft_project::MediaRef::File { path: pa.to_string_lossy().into_owned() }));
    assert_eq!(proxy_of(&s, 1), Some(filmcraft_project::MediaRef::File { path: pb.to_string_lossy().into_owned() }));
    s.execute("edit.undo", json!({})).unwrap();
    assert!(proxy_of(&s, 0).is_none() && proxy_of(&s, 1).is_none(), "one undo step takes both back");
    let revision = s.revision;
    let e = s.execute("media.attachProxies", json!({"items": [items[0].0, items[1].0], "paths": [pa.to_string_lossy(), pa.to_string_lossy()], "byName": true}));
    assert!(e.is_err() && s.revision == revision, "a pick that names one clip twice attaches nothing");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn ingest_copies_and_creates_proxies_on_import() {
    let root = tmp_dir("proxy-ingest");
    let cards = root.join("Card");
    std::fs::create_dir_all(&cards).unwrap();
    let a = cards.join("A001.mov");
    make_movie(&a, DemoScene::Forest, W, H, 8);
    let dest = root.join("Ingest");
    let mut s = Session::default();
    s.execute(
        "project.ingestSettings",
        json!({"enabled": true, "action": "copyAndCreateProxies", "destination": dest.to_string_lossy(), "preset": "h264_quarter"}),
    )
    .unwrap();
    let r = s.execute("file.import", json!({"paths": [a.to_string_lossy()]})).unwrap();
    let item = filmcraft_project::ItemId(r["items"][0].as_u64().unwrap());
    let job = r["ingest"]["job"]["job"].as_u64().unwrap_or_else(|| panic!("{r}"));
    // wait for the background proxy job, then let the session apply it
    for _ in 0..600 {
        if s.jobs.iter().any(|j| j.id == job && j.progress.finished.load(std::sync::atomic::Ordering::Relaxed)) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    s.poll_persistence();
    let m = s.project.item(item).unwrap().as_media().unwrap();
    let copy = dest.join("A001.mov").to_string_lossy().into_owned();
    assert_eq!(m.media, filmcraft_project::MediaRef::File { path: copy.clone() }, "the clip uses the verified copy");
    assert_eq!(m.identity, Some(crate::relink::identity_of(&crate::FsServices, &a.to_string_lossy()).unwrap()));
    assert_eq!(m.proxy, Some(filmcraft_project::MediaRef::File { path: dest.join("A001_Proxy.mp4").to_string_lossy().into_owned() }));
    let _ = std::fs::remove_dir_all(&root);
}

/// Import two different camera takes with the same basename into a folder that already has
/// that name. Check the saved project with a new media pool so cached decoders cannot hide a
/// replaced file.
fn check_ingest_collision(action: &str) {
    use filmcraft_media::FrameRequest;
    use filmcraft_project::{ItemId, MediaRef};
    use filmcraft_time::FrameRate;
    use std::collections::BTreeSet;
    use std::sync::atomic::Ordering;

    let root = tmp_dir(&format!("ingest-collision-{action}"));
    let paths = [root.join("Card A/A001.mov"), root.join("Card B/A001.mov")];
    for (path, scene) in paths.iter().zip([DemoScene::Aurora, DemoScene::Plasma]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        make_movie(path, scene, 160, 96, 4);
    }
    let original: Vec<Vec<u8>> = paths.iter().map(|p| std::fs::read(p).unwrap()).collect();
    assert_ne!(original[0], original[1], "different source takes");
    let dest = root.join("Ingest");
    std::fs::create_dir_all(&dest).unwrap();
    let existing = dest.join("A001.mov");
    let existing_bytes = b"existing destination must survive ingest";
    std::fs::write(&existing, existing_bytes).unwrap();
    let mut s = Session::default();
    s.execute("project.ingestSettings", json!({"enabled": true, "action": action, "destination": dest.to_string_lossy(), "preset": "prores_proxy_half"}))
        .unwrap();
    let result = s.execute("file.import", json!({"paths": paths.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>()})).unwrap();
    assert_eq!(result["errors"], json!([]), "{result}");
    let steps = s.history.undo.iter().filter(|h| h.2.as_deref() == Some("file.import")).count();
    assert_eq!(steps, 1, "the import and its copies are one undo step");
    let items: Vec<ItemId> = result["items"].as_array().unwrap().iter().map(|i| ItemId(i.as_u64().unwrap())).collect();
    assert_eq!(items.len(), 2, "both takes imported");
    if let Some(id) = result["ingest"]["job"]["job"].as_u64() {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            let job = s.jobs.iter().find(|j| j.id == id).unwrap();
            if job.progress.finished.load(Ordering::Relaxed) && job.result.lock().unwrap().is_some() {
                assert!(job.result.lock().unwrap().as_ref().unwrap().is_ok(), "ingest job failed");
                break;
            }
            assert!(std::time::Instant::now() < deadline, "ingest job did not finish");
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        s.poll_persistence();
    }
    assert_eq!(std::fs::read(&existing).unwrap(), existing_bytes, "ingest must preserve existing destination files");
    let project_path = root.join("ingested.fcproj");
    s.execute("file.save", json!({"path": project_path.to_string_lossy()})).unwrap();
    let mut reopened = Session::default();
    reopened.execute("file.open", json!({"path": project_path.to_string_lossy()})).unwrap();
    let request = FrameRequest { time: FrameRate::FPS_24.tick_of(2), scale: 1.0 };
    let mut linked = BTreeSet::new();
    let mut proxies = BTreeSet::new();
    for (index, item) in items.iter().enumerate() {
        let media = reopened.project.item(*item).unwrap().as_media().unwrap();
        let MediaRef::File { path } = &media.media else { panic!("ingest must retain file media") };
        assert!(linked.insert(path.clone()), "different takes must have different ingest paths");
        assert_eq!(std::path::Path::new(path).parent(), Some(dest.as_path()));
        assert_eq!(std::fs::read(&paths[index]).unwrap(), original[index], "source card is unchanged");
        if action != "transcode" {
            assert_eq!(std::fs::read(path).unwrap(), original[index], "each copy retains its own take");
            assert_eq!(media.identity, Some(crate::relink::identity_of_bytes(&original[index])));
        }
        let source = reopened.media.open_file(&paths[index].to_string_lossy(), &*reopened.services).unwrap();
        let expected = source.video_frame(request).unwrap();
        let ingested = reopened.source(*item).unwrap().video_frame(request).unwrap();
        let quality = |frame: &filmcraft_frame::VideoFrame| {
            let rgba = image::RgbaImage::from_raw(frame.width, frame.height, frame.to_rgba8()).unwrap();
            let expected = image::RgbaImage::from_raw(expected.width, expected.height, expected.to_rgba8()).unwrap();
            let expected = image::imageops::resize(&expected, frame.width, frame.height, image::imageops::FilterType::Triangle);
            psnr(rgba.as_raw(), expected.as_raw())
        };
        assert!(quality(&ingested) > 30.0, "saved project retains the correct picture for take {index}");
        if action == "copyAndCreateProxies" {
            let Some(MediaRef::File { path }) = &media.proxy else { panic!("copy should have its proxy attached") };
            assert!(proxies.insert(path.clone()), "different takes must have different proxy paths");
            let proxy = reopened.media.open_file(path, &*reopened.services).unwrap().video_frame(request).unwrap();
            assert!(quality(&proxy) > 30.0, "proxy retains the correct picture for take {index}");
        }
    }
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn ingest_copy_preserves_same_named_takes_and_existing_files() {
    check_ingest_collision("copy");
}

#[test]
fn ingest_copy_and_proxy_preserves_same_named_takes_and_existing_files() {
    check_ingest_collision("copyAndCreateProxies");
}

#[test]
fn ingest_transcode_preserves_same_named_takes_and_existing_files() {
    check_ingest_collision("transcode");
}

#[test]
fn ingest_copy_keeps_sources_already_at_destination_and_extensionless_names() {
    use filmcraft_project::{ItemId, MediaRef};

    for (name, numbered) in [("Take.wav", "Take 2.wav"), ("Take", "Take 2")] {
        let root = tmp_dir("ingest-copy-existing-source");
        let dest = root.join("Ingest");
        let card = root.join("Card");
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::create_dir_all(&card).unwrap();
        let paths = [dest.join(name), card.join(name)];
        let takes = [filmcraft_media::wav::write_wav16(&[0.25; 960], 1, 48_000), filmcraft_media::wav::write_wav16(&[-0.25; 960], 1, 48_000)];
        for (path, bytes) in paths.iter().zip(&takes) {
            std::fs::write(path, bytes).unwrap();
        }
        let mut s = Session::default();
        s.execute("project.ingestSettings", json!({"enabled": true, "action": "copy", "destination": dest.to_string_lossy()})).unwrap();
        let result = s.execute("file.import", json!({"paths": paths.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>()})).unwrap();
        assert_eq!(result["errors"], json!([]), "{result}");
        assert_eq!(result["items"].as_array().unwrap().len(), 2);
        assert_eq!(result["ingest"]["copied"].as_array().unwrap().len(), 1, "source already at destination is kept");
        for (index, path) in [dest.join(name), dest.join(numbered)].iter().enumerate() {
            let item = ItemId(result["items"][index].as_u64().unwrap());
            let media = s.project.item(item).unwrap().as_media().unwrap();
            assert_eq!(media.media, MediaRef::File { path: path.to_string_lossy().into_owned() });
            assert_eq!(std::fs::read(path).unwrap(), takes[index]);
            assert_eq!(std::fs::read(&paths[index]).unwrap(), takes[index]);
        }
        assert_eq!(std::fs::read_dir(&dest).unwrap().count(), 2, "no unnecessary copies or trailing-dot filenames");
        let _ = std::fs::remove_dir_all(root);
    }
}

#[test]
fn ingest_copy_does_not_create_a_destination_when_the_source_is_missing() {
    use filmcraft_project::ItemId;

    let root = tmp_dir("ingest-copy-missing-source");
    let source = root.join("Take.wav");
    std::fs::write(&source, filmcraft_media::wav::write_wav16(&[0.25; 960], 1, 48_000)).unwrap();
    let mut s = Session::default();
    let imported = s.execute("file.import", json!({"paths": [source.to_string_lossy()]})).unwrap();
    let item = ItemId(imported["items"][0].as_u64().unwrap());
    let dest = root.join("Ingest");
    s.execute("project.ingestSettings", json!({"enabled": true, "action": "copy", "destination": dest.to_string_lossy()})).unwrap();
    let before = s.project.clone();
    std::fs::rename(&source, root.join("Moved.wav")).unwrap();
    assert!(crate::proxies::ingest(&mut s, &[item]).is_err());
    assert_eq!(s.project, before, "failed copy does not relink the item");
    assert!(!dest.exists(), "no destination is created before the source can be opened");
    let _ = std::fs::remove_dir_all(root);
}

/// Measure: Program-monitor playback cost of 4K H.264 with and without proxies (sequential frames
/// at ½ resolution). Run with `RAYON_NUM_THREADS=1` so wall time ≈ CPU time:
/// `cargo test --release -p filmcraft-engine proxy_playback_perf_4k -- --ignored --nocapture`.
#[test]
#[ignore = "benchmark: 4K fixture via ffmpeg"]
fn proxy_playback_perf_4k() {
    let Some(ffmpeg) = filmcraft_testkit::oracle::ffmpeg_or_skip("proxy_playback_perf_4k") else { return };
    let out = filmcraft_testkit::fixtures_dir("proxies").join("uhd_h264.mp4");
    let src = filmcraft_testkit::fixtures::generate(&out, |tmp| {
        std::process::Command::new(&ffmpeg)
            .args([
                "-y",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=3840x2160:rate=24:duration=2",
                "-c:v",
                "libx264",
                "-preset",
                "fast",
                "-pix_fmt",
                "yuv420p",
                "-g",
                "48",
            ])
            .arg(tmp)
            .status()
            .is_ok_and(|s| s.success())
    })
    .expect("fixture");
    let dir = tmp_dir("proxy-perf");
    let media = dir.join("uhd.mp4");
    std::fs::copy(&src, &media).unwrap();
    let (mut s, items, _) = session_with(&[&media]);
    let n = 24;
    // (decode ms/frame as the GPU playback path pays it, CPU composite ms/frame at ½ and ¼)
    let measure = |s: &mut Session| {
        let rate = s.sequence_rate();
        let src = s.source(items[0]).unwrap();
        let _ = src.video_frame(filmcraft_media::FrameRequest { time: rate.tick_of(0), scale: 0.5 });
        let t0 = std::time::Instant::now();
        for f in 1..n {
            let _ = src.video_frame(filmcraft_media::FrameRequest { time: rate.tick_of(f), scale: 0.5 }).unwrap();
        }
        let decode = t0.elapsed().as_secs_f64() * 1000.0 / (n - 1) as f64;
        let mut comp = [0.0; 2];
        for (k, scale) in [0.5f32, 0.25].into_iter().enumerate() {
            s.media.clear();
            frame_rgba(s, 0, scale);
            let t0 = std::time::Instant::now();
            for f in 1..n {
                frame_rgba(s, f, scale);
            }
            comp[k] = t0.elapsed().as_secs_f64() * 1000.0 / (n - 1) as f64;
        }
        (decode, comp[0], comp[1])
    };
    let full = measure(&mut s);
    eprintln!("4K H.264, full res: decode {:.1} ms/frame; CPU composite {:.1} ms/frame at 1/2, {:.1} at 1/4", full.0, full.1, full.2);
    for preset in ["prores_proxy_quarter", "h264_quarter"] {
        let t0 = std::time::Instant::now();
        s.execute("media.createProxies", json!({"items": [items[0].0], "preset": preset, "wait": true})).unwrap();
        let make = t0.elapsed().as_secs_f64();
        s.execute("media.toggleProxies", json!({"enabled": true})).unwrap();
        let px = measure(&mut s);
        s.execute("media.toggleProxies", json!({"enabled": false})).unwrap();
        eprintln!(
            "{preset} proxy (made in {make:.1}s): decode {:.1} ms/frame ({:.1}x less); CPU composite {:.1} ms/frame at 1/2 ({:.1}x less), {:.1} at 1/4 ({:.1}x less)",
            px.0,
            full.0 / px.0,
            px.1,
            full.1 / px.1,
            px.2,
            full.2 / px.2
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Render previews are cached by content and reused whether proxies are on or off, so they are
/// always rendered from full-resolution media (like export).
#[test]
fn render_previews_ignore_proxies() {
    let root = tmp_dir("proxy-previews");
    let a = root.join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let other = root.join("other.mp4");
    make_movie(&other, DemoScene::Plasma, W / 4, H / 4, 12);
    let (mut s, items, _) = session_with(&[&a]);
    add_effects(&mut s);
    let full = frame_rgba(&mut s, 4, 1.0);
    s.execute("media.attachProxies", json!({"item": items[0].0, "path": other.to_string_lossy()})).unwrap();
    s.execute("media.toggleProxies", json!({"enabled": true})).unwrap();
    s.execute("sequence.renderInToOut", json!({"wait": true})).unwrap();
    let seq = s.state.active_sequence.unwrap();
    let f = s.previews.frame(&s.media, &s.project, seq, 4, 1.0).expect("frame 4 has a preview");
    let q = psnr(&f.to_rgba8(), &full.2);
    assert!(q > 30.0, "preview rendered from full-resolution media, not the (different) proxy: {q:.1} dB");
    let _ = std::fs::remove_dir_all(&root);
}

/// A project can overstate a clip's duration; the generated proxy is as long as the opened source and still attaches,
/// and the progress total counts the frames actually written.
#[test]
fn generated_proxy_attaches_when_the_stored_duration_is_too_long() {
    let root = tmp_dir("proxy-overstated");
    let a = root.join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let real = s.project.item(items[0]).unwrap().as_media().unwrap().info.duration;
    std::sync::Arc::make_mut(&mut s.project).item_mut(items[0]).unwrap().as_media_mut().unwrap().info.duration = real + real;
    let r = s.execute("media.createProxies", json!({"items": [items[0].0], "preset": "prores_proxy_half", "wait": true})).unwrap();
    let id = r["job"]["job"].as_u64().or_else(|| r["job"].as_u64()).unwrap_or_else(|| panic!("{r}"));
    let job = s.jobs.iter().find(|j| j.id == id).unwrap();
    let (total, done) = (job.progress.total.load(std::sync::atomic::Ordering::Relaxed), job.progress.done.load(std::sync::atomic::Ordering::Relaxed));
    assert!(total <= done + 1, "total {total} counts frames beyond the {done} written");
    let proxy = &s.project.item(items[0]).unwrap().as_media().unwrap().proxy;
    assert!(matches!(proxy, Some(filmcraft_project::MediaRef::File { .. })), "proxy not attached: {proxy:?}");
    let _ = std::fs::remove_dir_all(&root);
}

/// An output made from a file the item no longer is (relinked, refreshed or written over while the
/// job ran) is not applied.
#[test]
fn an_item_changed_since_the_job_started_is_not_the_same_source() {
    let root = tmp_dir("proxy-changed");
    let a = root.join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let clip = s.project.item(items[0]).unwrap().as_media().unwrap().clone();
    let started = vec![(items[0], a.to_string_lossy().into_owned(), clip.info.duration)];
    let (copy, origin) = s.media.open_copy(&s.project, items[0], &*s.services).unwrap();
    let encoded = vec![(items[0], crate::proxies::EncodedFrom { duration: copy.info().duration, origin })];
    assert!(crate::proxies::unchanged_since_start(&s, items[0], &started, &encoded));
    let before = s.project.clone();
    std::sync::Arc::make_mut(&mut s.project).item_mut(items[0]).unwrap().as_media_mut().unwrap().info.duration = clip.info.duration + clip.info.duration;
    assert!(!crate::proxies::unchanged_since_start(&s, items[0], &started, &encoded));
    s.project = before;
    // another file written over the first, which the watcher hasn't looked at: the stored length
    // is still the first's, and a proxy of the first is not one of it
    let other = root.join("other.mov");
    make_movie(&other, DemoScene::CityNight, W / 2, H / 2, 12);
    std::fs::copy(&other, &a).unwrap();
    assert_eq!(s.project.item(items[0]).unwrap().duration(), clip.info.duration, "the stored length is the first's");
    assert!(!crate::proxies::unchanged_since_start(&s, items[0], &started, &encoded));
    let _ = std::fs::remove_dir_all(&root);
}

/// A job that finishes after another project was installed must not apply its outputs: its item ids
/// may name unrelated items there.
#[test]
fn a_finished_job_of_a_replaced_project_applies_nothing() {
    let root = tmp_dir("proxy-epoch");
    let a = root.join("a.mov");
    make_movie(&a, DemoScene::OceanSunset, W, H, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let before = s.project.item(items[0]).unwrap().as_media().unwrap().media.clone();
    let out = root.join("copy.mov");
    make_movie(&out, DemoScene::Aurora, W, H, 12);
    let pending = |epoch| crate::proxies::PendingJob {
        job: u64::MAX,
        on_done: crate::proxies::OnDone::ReplaceMedia,
        outputs: std::sync::Arc::new(std::sync::Mutex::new(vec![(items[0], out.to_string_lossy().into_owned())])),
        encoded_from: Default::default(),
        started_from: Vec::new(),
        epoch,
    };
    s.media_jobs.push(pending(s.document_epoch.wrapping_sub(1)));
    crate::proxies::poll(&mut s);
    assert_eq!(s.project.item(items[0]).unwrap().as_media().unwrap().media, before, "a stale job changed the project");
    // the same job of the current project does apply
    s.media_jobs.push(pending(s.document_epoch));
    crate::proxies::poll(&mut s);
    assert_ne!(s.project.item(items[0]).unwrap().as_media().unwrap().media, before);
}

/// The width of the pictures the monitors get for `item`: a proxy's are its own size, the
/// original's theirs.
fn monitor_width(s: &Session, item: ItemId) -> u32 {
    s.source(item).unwrap().video_frame(FrameRequest { time: Tick::ZERO, scale: 1.0 }).unwrap().width
}

/// The width of the pictures in the file at `path`.
fn file_width(s: &Session, path: &str) -> u32 {
    s.media.open_file(path, &*s.services).unwrap().info().video.as_ref().unwrap().width
}

/// The file `item` reads.
fn media_file(s: &Session, item: ItemId) -> String {
    match &s.project.item(item).unwrap().as_media().unwrap().media {
        MediaRef::File { path } => path.clone(),
        MediaRef::Generator(_) => panic!("not file media"),
    }
}

/// `media.findMissing`'s status for `item`, if it lists it.
fn listed_status(s: &mut Session, item: ItemId) -> Option<String> {
    let r = s.execute("media.findMissing", json!({})).unwrap();
    r["missing"].as_array().unwrap().iter().find(|m| m["item"] == json!(item.0)).map(|m| m["status"].as_str().unwrap().to_string())
}

/// `media.status`'s `proxy.stale` for `item`.
fn reported_stale(s: &mut Session, item: ItemId) -> bool {
    s.execute("media.status", json!({"item": item.0})).unwrap()[0]["proxy"]["stale"].as_bool().unwrap()
}

/// A session reading `a.mov` through `proxy.mp4`, a proxy of other pictures at another size, with
/// the media files' stamps taken as the watcher's first look takes them; beside them `b.mov`, another
/// scene at a third size. All in `root`.
struct Proxied {
    s: Session,
    item: ItemId,
    root: PathBuf,
    a: PathBuf,
    b: PathBuf,
    proxy: String,
    /// What `media.toggleProxies` counted as proxied clips while the proxy was current.
    proxied_count: u64,
}

fn proxied(name: &str) -> Proxied {
    proxied_at(name, 1, 12, Path::to_path_buf)
}

/// [`proxied`] with `a.mov` `scale` times as wide and high, all three movies `frames` long, and
/// `a.mov` imported under the path `named` gives it.
fn proxied_at(name: &str, scale: u32, frames: i64, named: fn(&Path) -> PathBuf) -> Proxied {
    let root = tmp_dir(name);
    let (a, b, proxy) = (root.join("a.mov"), root.join("b.mov"), root.join("proxy.mp4"));
    make_movie(&a, DemoScene::Aurora, scale * W, scale * H, frames);
    make_movie(&b, DemoScene::CityNight, W / 2, H / 2, frames);
    make_movie(&proxy, DemoScene::Plasma, W / 4, H / 4, frames);
    let (mut s, items, _) = session_with(&[&named(&a)]);
    let item = items[0];
    let proxy = proxy.to_string_lossy().into_owned();
    s.execute("media.attachProxies", json!({"item": item.0, "path": proxy})).unwrap();
    let proxied_count = s.execute("media.toggleProxies", json!({"enabled": true})).unwrap()["clipsWithProxies"].as_u64().unwrap();
    s.execute("media.refreshChanged", json!({})).unwrap();
    assert_eq!(monitor_width(&s, item), file_width(&s, &proxy), "the proxy is read");
    assert_eq!((listed_status(&mut s, item), reported_stale(&mut s, item)), (None, false));
    assert!(proxied_count >= 1, "a current proxy counts as proxied");
    Proxied { s, item, root, a, b, proxy, proxied_count }
}

/// [`proxied`], then `change` makes the item read another file (`b.mov`'s pictures): the monitors
/// read that file, as export does, the proxy is reported stale, and toggling proxies no longer
/// counts it as proxied.
fn stale_after(name: &str, change: impl FnOnce(&mut Session, ItemId, &Path, &Path)) -> Proxied {
    let mut p = proxied(name);
    let while_current = p.proxied_count;
    change(&mut p.s, p.item, &p.a, &p.b);
    let s = &mut p.s;
    assert_stale(s, p.item, &p.proxy);
    let counted = s.execute("media.toggleProxies", json!({"enabled": true})).unwrap()["clipsWithProxies"].as_u64().unwrap();
    assert_eq!(counted, while_current - 1, "a stale proxy is not counted as a clip that plays its proxy");
    p
}

/// `item` reads its file, as export does, not `proxy`, which is reported stale; the original is not
/// missing.
fn assert_stale(s: &mut Session, item: ItemId, proxy: &str) {
    let now = file_width(s, &media_file(s, item));
    assert_ne!(now, file_width(s, proxy), "the file the item reads now is another size than its proxy");
    assert_eq!(monitor_width(s, item), now, "the monitors read the file export reads, not the proxy made from another");
    assert_eq!(listed_status(s, item).as_deref(), Some("proxyStale"));
    assert!(reported_stale(s, item));
    assert!(!s.offline.missing.contains(&item), "the original is not missing");
}

/// The watcher (`media.refreshChanged`) reads a file written over the original again.
fn replace_on_disk(s: &mut Session, item: ItemId, a: &Path, b: &Path) {
    std::fs::copy(b, a).unwrap();
    assert_eq!(s.execute("media.refreshChanged", json!({})).unwrap()["refreshed"], json!([item.0]));
}

#[test]
fn a_proxy_of_a_file_replaced_on_disk_is_stale_and_not_read() {
    let p = stale_after("proxy-stale-replaced", replace_on_disk);
    let _ = std::fs::remove_dir_all(&p.root);
}

#[test]
fn a_proxy_of_a_file_linked_to_another_is_stale_and_not_read() {
    let p = stale_after("proxy-stale-relinked", |s, item, _, b| {
        s.execute("media.relink", json!({"item": item.0, "path": b.to_string_lossy(), "force": true})).unwrap();
    });
    let _ = std::fs::remove_dir_all(&p.root);
}

#[test]
fn create_proxies_rebuilds_a_stale_proxy() {
    let Proxied { mut s, item, root, .. } = stale_after("proxy-stale-rebuilt", replace_on_disk);
    let r = s.execute("media.createProxies", json!({"items": [item.0], "preset": "prores_proxy_half", "wait": true})).unwrap();
    let out = r["outputs"][0]["path"].as_str().unwrap_or_else(|| panic!("{r}")).to_string();
    assert_eq!(s.project.item(item).unwrap().as_media().unwrap().proxy, Some(MediaRef::File { path: out.clone() }), "the new proxy is attached");
    assert_ne!(file_width(&s, &out), file_width(&s, &media_file(&s, item)), "the new proxy is smaller than the file");
    assert_eq!(monitor_width(&s, item), file_width(&s, &out), "the new proxy is read");
    assert_eq!((listed_status(&mut s, item), reported_stale(&mut s, item)), (None, false));
    let _ = std::fs::remove_dir_all(&root);
}

/// Reconnect Full Resolution Media names the item's new file as the one its proxy was made from:
/// a current proxy stays current, and a stale one stays stale.
#[test]
fn reconnecting_full_resolution_media_keeps_a_proxy_as_current_as_it_was() {
    // current: linked (past the checks) to another file, the proxy is still read
    let Proxied { mut s, item, root, b, proxy, .. } = proxied("proxy-reconnect");
    s.execute("media.reconnectFullRes", json!({"item": item.0, "path": b.to_string_lossy(), "force": true})).unwrap();
    assert_eq!(media_file(&s, item), b.to_string_lossy(), "linked");
    assert_eq!(monitor_width(&s, item), file_width(&s, &proxy), "the proxy is still read");
    assert_eq!((listed_status(&mut s, item), reported_stale(&mut s, item)), (None, false));
    let _ = std::fs::remove_dir_all(&root);
    // stale: linked to a copy of the file it reads now, which is still not what the proxy was made from
    let Proxied { mut s, item, root, .. } = stale_after("proxy-reconnect-stale", replace_on_disk);
    let copy = root.join("copy.mov");
    std::fs::copy(media_file(&s, item), &copy).unwrap();
    s.execute("media.reconnectFullRes", json!({"item": item.0, "path": copy.to_string_lossy()})).unwrap();
    assert_eq!(media_file(&s, item), copy.to_string_lossy(), "linked");
    assert_eq!(monitor_width(&s, item), file_width(&s, &copy.to_string_lossy()), "the stale proxy is still not read");
    assert_eq!(listed_status(&mut s, item).as_deref(), Some("proxyStale"));
    let _ = std::fs::remove_dir_all(&root);
}

/// A file written over the original that won't open as media (bad bytes, media FilmCraft can't
/// read): the pool still looks at the file again, so the proxy made from the old file is stale and
/// the monitors stand down from it, as export already does.
#[test]
fn a_proxy_of_a_file_replaced_by_one_that_wont_open_is_stale() {
    let mut p = proxied("proxy-stale-unreadable");
    let gone = file_width(&p.s, &media_file(&p.s, p.item));
    std::fs::write(&p.a, b"not a movie, and not the file the proxy was made from").unwrap();
    let revision = p.s.revision;
    let key = |s: &Session| s.media.picture_key(&s.project, p.item, &*s.services);
    let read_from_the_proxy = key(&p.s);
    let r = p.s.execute("media.refreshChanged", json!({})).unwrap();
    assert_eq!(r["refreshed"], json!([]), "nothing refreshes: the file won't open as media");
    assert_ne!(p.s.revision, revision, "the pictures cached from the proxy are made again");
    // the pool let go of the source it opened from the old file, and of the proxy it read instead
    assert_ne!(key(&p.s), read_from_the_proxy, "no picture cached from the proxy stands for the pictures read now");
    let s = &mut p.s;
    // The way the app reads monitors: once the file behind the source stops decoding, the slate
    // in the item's own size shows. A stale proxy's pictures are smaller than that; a read proxy's
    // decode fine and never fall back to it.
    let monitor = s.media.monitor_source(p.item, s.source(p.item).unwrap());
    for _ in 0..crate::media_pool::DAMAGED_AFTER {
        let _ = monitor.video_frame(FrameRequest { time: Tick::ZERO, scale: 1.0 });
    }
    assert_eq!(
        monitor.video_frame(FrameRequest { time: Tick::ZERO, scale: 1.0 }).unwrap().width,
        gone,
        "the monitors are off the proxy: the unreadable file shows the slate in the item's size"
    );
    assert_eq!(listed_status(s, p.item).as_deref(), Some("proxyStale"));
    assert!(reported_stale(s, p.item));
    let counted = s.execute("media.toggleProxies", json!({"enabled": true})).unwrap()["clipsWithProxies"].as_u64().unwrap();
    assert_eq!(counted, p.proxied_count - 1, "a stale proxy is not counted as a clip that plays its proxy");
    let _ = std::fs::remove_dir_all(&p.root);
}

/// Undoing an edit made before the file was written over brings the project back as it was, but
/// not the file: the proxy made from the old file stays stale.
#[test]
fn undoing_an_edit_made_before_the_file_was_replaced_keeps_its_proxy_stale() {
    let p = stale_after("proxy-stale-undo", |s, item, a, b| {
        let seq = s.state.active_sequence.unwrap();
        s.edit("Rename", |p, _| {
            p.item_mut(seq).unwrap().name = "renamed".into();
            Ok(())
        })
        .unwrap();
        replace_on_disk(s, item, a, b);
        s.undo().unwrap();
        assert_ne!(s.project.item(seq).unwrap().name, "renamed", "the edit is undone");
    });
    let _ = std::fs::remove_dir_all(&p.root);
}

/// The file replaced and read again after the project was saved, and the project, still as saved,
/// opened again: the proxy made from the file before is stale in the project opened again too.
#[test]
fn a_proxy_of_a_file_replaced_since_the_project_was_saved_is_stale_when_it_is_opened_again() {
    let p = stale_after("proxy-stale-reopened", |s, item, a, b| {
        let saved = a.with_file_name("p.fcproj").to_string_lossy().into_owned();
        s.execute("file.saveAs", json!({"path": saved})).unwrap();
        replace_on_disk(s, item, a, b);
        s.execute("file.open", json!({"path": saved})).unwrap();
        assert!(s.project.item(item).unwrap().as_media().unwrap().proxy.is_some(), "the project as saved, with its proxy");
    });
    let _ = std::fs::remove_dir_all(&p.root);
}

/// A proxy stands in for its original while the file is missing. Another file found at its path
/// once the project checks again (here, on an import) is not the file the proxy was made from.
#[test]
fn a_proxy_of_a_missing_file_that_comes_back_as_another_is_stale() {
    let p = stale_after("proxy-stale-came-back", |s, item, a, b| {
        let away = a.with_extension("away");
        std::fs::rename(a, &away).unwrap();
        s.execute("media.findMissing", json!({})).unwrap();
        assert!(s.offline.missing.contains(&item), "missing");
        let proxy = s.project.item(item).unwrap().as_media().unwrap().proxy.clone();
        let Some(MediaRef::File { path: proxy }) = proxy else { panic!("a proxy file is attached") };
        assert_eq!(monitor_width(s, item), file_width(s, &proxy), "the proxy stands in for the missing file");
        assert!(!reported_stale(s, item), "a missing original doesn't make its proxy stale");
        std::fs::copy(b, a).unwrap();
        let other = a.with_file_name("other.mov");
        make_movie(&other, DemoScene::Plasma, W, H, 12);
        s.execute("file.import", json!({"paths": [other.to_string_lossy()]})).unwrap();
    });
    let _ = std::fs::remove_dir_all(&p.root);
}

/// A file written over the original that won't open as media is not a file the project imported or
/// linked: Make Offline, asked to delete the items' files, leaves it on disk.
#[test]
fn make_offline_leaves_a_file_written_over_the_original_that_wont_open() {
    let Proxied { mut s, item, root, a, .. } = proxied("proxy-unreadable-kept");
    std::fs::write(&a, b"not a movie, and not the file the project imported").unwrap();
    s.execute("media.refreshChanged", json!({})).unwrap();
    assert!(reported_stale(&mut s, item), "the proxy is stale");
    let r = s.execute("media.makeOffline", json!({"items": [item.0], "deleteFiles": true})).unwrap();
    assert_eq!(r["deleted"], json!([]), "{r}");
    assert!(a.exists(), "the file the project never imported is still there");
    let _ = std::fs::remove_dir_all(&root);
}

/// A proxy attached to an item without a recorded identity (an interchange import, a file that
/// couldn't be read at import) records the file it was made from all the same, so a link to
/// another file makes it stale. One attached while its original can't be read at all records the
/// file alone, with the same result.
#[test]
fn a_proxy_attached_to_an_item_without_an_identity_is_stale_once_linked_to_another_file() {
    for original_away in [false, true] {
        let p = stale_after("proxy-no-identity", |s, item, a, b| {
            let proxy = s.project.item(item).unwrap().as_media().unwrap().proxy.clone();
            s.execute("media.detachProxies", json!({"items": [item.0]})).unwrap();
            std::sync::Arc::make_mut(&mut s.project).item_mut(item).unwrap().as_media_mut().unwrap().identity = None;
            let away = a.with_extension("away");
            if original_away {
                std::fs::rename(a, &away).unwrap();
            }
            let Some(MediaRef::File { path: proxy }) = proxy else { panic!("a proxy file is attached") };
            s.execute("media.attachProxies", json!({"item": item.0, "path": proxy})).unwrap();
            if original_away {
                std::fs::rename(&away, a).unwrap();
            }
            assert!(!reported_stale(s, item), "nothing tells the file it was made from apart from another yet");
            s.execute("media.relink", json!({"item": item.0, "path": b.to_string_lossy(), "force": true})).unwrap();
        });
        let _ = std::fs::remove_dir_all(&p.root);
    }
}

/// `a` named through a folder beside it and back (`sub/../a.mov`): the same file, spelled as a
/// project opened again never spells it.
fn through_a_folder(a: &Path) -> PathBuf {
    let sub = a.with_file_name("sub");
    std::fs::create_dir_all(&sub).unwrap();
    sub.join("..").join(a.file_name().unwrap())
}

/// The file a proxy was made from, edited in place at its size with its first and last MiB kept
/// (all an identity reads), dated now or before 1970, or imported under another spelling of its
/// path than the project opened again gives it: the proxy is stale once the watcher reads the file
/// again, and still stale in the project opened again from the file saved before the edit.
#[test]
fn a_proxy_of_a_file_edited_in_place_at_its_size_is_stale_also_in_the_project_opened_again() {
    let year = std::time::Duration::from_secs(365 * 86_400);
    let as_given: fn(&Path) -> PathBuf = Path::to_path_buf;
    for (dated, named) in [(None, as_given), (Some(std::time::UNIX_EPOCH - year), as_given), (None, through_a_folder)] {
        let Proxied { mut s, item, root, a, proxy, .. } = proxied_at("proxy-stale-in-place", 2, 48, named);
        let imported_as = media_file(&s, item);
        let date = |t| std::fs::File::options().write(true).open(&a).unwrap().set_modified(t).unwrap();
        if let Some(t) = dated {
            date(t);
            assert_eq!(s.execute("media.refreshChanged", json!({})).unwrap()["refreshed"], json!([item.0]), "another date is a change");
            s.execute("media.attachProxies", json!({"item": item.0, "path": proxy})).unwrap();
            assert!(!reported_stale(&mut s, item), "made from the file as dated now");
        }
        let saved = root.join("p.fcproj").to_string_lossy().into_owned();
        s.execute("file.saveAs", json!({"path": saved})).unwrap();
        let identity = |s: &Session| crate::relink::identity_of(&*s.services, &a.to_string_lossy()).unwrap();
        let before = identity(&s);
        let mut bytes = std::fs::read(&a).unwrap();
        let span = crate::relink::FINGERPRINT_SPAN;
        assert!(bytes.len() > 2 * span + 64, "a file larger than the two MiB an identity reads: {} bytes", bytes.len());
        let middle = bytes.len() / 2;
        for b in &mut bytes[middle..middle + 64] {
            *b = !*b;
        }
        std::fs::write(&a, &bytes).unwrap();
        // seen as changed whatever the file system's timestamp resolution
        date(dated.unwrap_or_else(std::time::SystemTime::now) + std::time::Duration::from_secs(2));
        assert_eq!(identity(&s), before, "the identity can't tell the edited file from the one before");
        assert_eq!(s.execute("media.refreshChanged", json!({})).unwrap()["refreshed"], json!([item.0]));
        assert_stale(&mut s, item, &proxy);
        s.execute("file.open", json!({"path": saved})).unwrap();
        assert!(s.project.item(item).unwrap().as_media().unwrap().proxy.is_some(), "the project as saved, with its proxy");
        if imported_as.contains("..") {
            assert_ne!(media_file(&s, item), imported_as, "opened again, the item names its file another way");
        }
        assert_stale(&mut s, item, &proxy);
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// A proxy attaches only to file media, `force` included: there is no file to record for a
/// generator, so the command refuses it rather than answering `attached` to an attach that
/// records nothing. A batch naming one attaches nothing at all, not some of it.
#[test]
fn a_proxy_never_attaches_to_an_item_that_is_not_file_media() {
    let root = tmp_dir("attach-not-file");
    let (a, proxy) = (root.join("a.mov"), root.join("proxy.mp4"));
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    make_movie(&proxy, DemoScene::Plasma, W / 4, H / 4, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let matte = ItemId(s.execute("file.newColorMatte", json!({})).unwrap()["item"].as_u64().unwrap());
    let r = s.execute("media.attachProxies", json!({"item": matte.0, "path": proxy.to_string_lossy(), "force": true}));
    assert!(r.is_err(), "force cannot make an attachment that records nothing: {r:?}");
    assert!(s.project.item(matte).unwrap().as_media().unwrap().proxy.is_none(), "nothing was attached");
    let r =
        s.execute("media.attachProxies", json!({"items": [items[0].0, matte.0], "paths": [proxy.to_string_lossy(), proxy.to_string_lossy()], "force": true}));
    assert!(r.is_err(), "nor in a batch: {r:?}");
    assert!(s.project.item(items[0]).unwrap().as_media().unwrap().proxy.is_none(), "the batch is all or nothing");
    let _ = std::fs::remove_dir_all(&root);
}

/// A proxy attached by an older build records nothing it was made from: it is read whatever becomes
/// of the file, as before.
#[test]
fn a_proxy_attached_by_an_older_build_is_never_stale() {
    let Proxied { mut s, item, root, a, b, proxy, .. } = proxied("proxy-older-build");
    std::sync::Arc::make_mut(&mut s.project).item_mut(item).unwrap().as_media_mut().unwrap().proxy_made_from = None;
    replace_on_disk(&mut s, item, &a, &b);
    assert_eq!(monitor_width(&s, item), file_width(&s, &proxy), "the proxy is still read");
    assert_eq!((listed_status(&mut s, item), reported_stale(&mut s, item)), (None, false));
    let _ = std::fs::remove_dir_all(&root);
}

/// A staleness decision reads the one look at the file it took. Here another request for the item,
/// for the project as it was before the item was linked to another file (a render of an older
/// snapshot), looks at the old file between this decision taking its look and reading it: the
/// proxy, made from the old file, is still stale for the new one.
#[test]
fn a_decision_reads_its_own_look_whatever_another_request_looks_at_meanwhile() {
    let Proxied { mut s, item, root, b, .. } = proxied("proxy-one-look");
    let old = s.project.item(item).unwrap().as_media().unwrap().clone();
    s.execute("media.relink", json!({"item": item.0, "path": b.to_string_lossy(), "force": true})).unwrap();
    let (pool, services) = (s.media.clone(), s.services.clone());
    crate::media_pool::set_seam(&crate::media_pool::BETWEEN_LOOK_AND_RULE, move || {
        assert!(!pool.proxy_is_stale(item, &old, &*services), "for the old file, the proxy is current");
    });
    assert!(reported_stale(&mut s, item), "for the new file, the proxy made from the old one is stale");
    assert!(crate::media_pool::BETWEEN_LOOK_AND_RULE.with(|hook| hook.borrow().is_none()), "the other request ran in between");
    let _ = std::fs::remove_dir_all(&root);
}

/// The native file system, whose range reads wait while `.0` is set, as the browser's do while a
/// file's bytes are still on their way.
struct Fetching(std::sync::atomic::AtomicBool);

impl crate::Services for Fetching {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        crate::FsServices.read_file(path)
    }
    fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        crate::FsServices.write_file(path, data)
    }
    fn file_size(&self, path: &str) -> std::io::Result<u64> {
        crate::FsServices.file_size(path)
    }
    fn reader(&self, path: &str) -> Option<std::io::Result<filmcraft_media::SharedReader>> {
        crate::FsServices.reader(path)
    }
    fn read_range(&self, path: &str, offset: u64, len: usize) -> std::io::Result<Vec<u8>> {
        if self.0.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(filmcraft_media::pending::would_block());
        }
        crate::FsServices.read_range(path, offset, len)
    }
}

/// While the bytes of the item's file are still on their way, whether its proxy is stale isn't
/// known yet: the proxy stands in for it. The next check, once they are there, tells.
#[test]
fn a_proxy_stands_in_while_its_original_is_fetched_and_is_checked_once_it_is_there() {
    let Proxied { mut s, item, root, b, .. } = proxied("proxy-fetching");
    s.execute("media.relink", json!({"item": item.0, "path": b.to_string_lossy(), "force": true})).unwrap();
    let host = std::sync::Arc::new(Fetching(true.into()));
    s.services = host.clone();
    s.media.remove(item);
    assert!(!reported_stale(&mut s, item), "not known yet: the proxy stands in");
    filmcraft_media::pending::take();
    host.0.store(false, std::sync::atomic::Ordering::Relaxed);
    assert!(reported_stale(&mut s, item), "once the bytes are there: made from another file");
    let _ = std::fs::remove_dir_all(&root);
}

/// A movie written over by bytes that won't open, which the watcher hasn't read (automatic refresh
/// off): Create Proxies makes no proxy from the decoder the monitors still hold of the file as it
/// was, and the job says why.
#[test]
fn create_proxies_makes_no_proxy_of_a_file_that_no_longer_opens() {
    let root = tmp_dir("proxy-of-unopenable");
    let a = root.join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let item = items[0];
    assert!(s.source(item).is_some_and(|src| !src.is_offline_slate()), "the monitors hold a decoder of the file");
    std::fs::write(&a, b"not a movie, and not the file the monitors read").unwrap();
    let r = s.execute("media.createProxies", json!({"items": [item.0], "wait": true})).unwrap();
    let proxy = &s.project.item(item).unwrap().as_media().unwrap().proxy;
    assert!(proxy.is_none(), "no proxy of the file as it was: {proxy:?}");
    let job = s.jobs.iter().find(|j| json!(j.id) == r["job"]).unwrap();
    assert!(job.progress.error.lock().unwrap().is_some(), "the job says the file can't be read");
    let _ = std::fs::remove_dir_all(&root);
}

/// A generated proxy records the copy its job encoded, not the file as it is when the job's output
/// is applied: an original gone by then still gets its proxy, which stands in for it, and another
/// file found at its path later is not what the proxy was made from.
#[test]
fn a_generated_proxy_records_what_its_job_encoded_even_when_the_original_is_gone_by_its_end() {
    let root = tmp_dir("proxy-encoded-origin");
    let (a, b, out) = (root.join("a.mov"), root.join("b.mov"), root.join("a_Proxy.mov"));
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    make_movie(&b, DemoScene::CityNight, W / 2, H / 2, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let item = items[0];
    s.execute("media.refreshChanged", json!({})).unwrap();
    // what the job read and wrote
    let copy = s.media.open_copy(&s.project, item, &*s.services).unwrap();
    make_movie(&out, DemoScene::Plasma, W / 4, H / 4, 12);
    std::fs::rename(&a, a.with_extension("away")).unwrap();
    queue_finished(&mut s, item, crate::proxies::OnDone::AttachProxies, &out, copy);
    crate::proxies::poll(&mut s);
    assert_eq!(s.project.item(item).unwrap().as_media().unwrap().proxy, Some(MediaRef::File { path: out.to_string_lossy().into_owned() }));
    assert!(!reported_stale(&mut s, item), "the proxy stands in for the missing original");
    std::fs::copy(&b, &a).unwrap();
    assert_eq!(s.execute("media.refreshChanged", json!({})).unwrap()["refreshed"], json!([item.0]));
    assert!(reported_stale(&mut s, item), "another file at the path is not what the proxy was made from");
    let _ = std::fs::remove_dir_all(&root);
}

/// Reconnect Full Resolution Media right after the item's file was written over, before the
/// watcher read it again: the proxy, made from the file before, is stale, and the reconnect keeps
/// it stale rather than naming the new file as what it was made from.
#[test]
fn reconnecting_right_after_the_file_was_written_over_keeps_its_proxy_stale() {
    let Proxied { mut s, item, root, a, b, proxy, .. } = proxied("proxy-reconnect-written-over");
    std::fs::copy(&b, &a).unwrap();
    let copy = root.join("copy.mov");
    std::fs::copy(&b, &copy).unwrap();
    s.execute("media.reconnectFullRes", json!({"item": item.0, "path": copy.to_string_lossy(), "force": true})).unwrap();
    assert_eq!(media_file(&s, item), copy.to_string_lossy(), "linked");
    assert_stale(&mut s, item, &proxy);
    let _ = std::fs::remove_dir_all(&root);
}

/// Queue `out`, the output of a finished proxy job on `item`, for the next poll to apply as
/// `on_done`: encoded from `copy`, which read the file `origin` describes, by a job started while
/// the item named the file and length it names now.
fn queue_finished(
    s: &mut Session,
    item: ItemId,
    on_done: crate::proxies::OnDone,
    out: &Path,
    (copy, origin): (filmcraft_media::SharedSource, filmcraft_project::ProxyOrigin),
) {
    let started = (item, media_file(s, item), s.project.item(item).unwrap().duration());
    s.media_jobs.push(crate::proxies::PendingJob {
        job: u64::MAX,
        on_done,
        outputs: std::sync::Arc::new(std::sync::Mutex::new(vec![(item, out.to_string_lossy().into_owned())])),
        encoded_from: std::sync::Arc::new(std::sync::Mutex::new(vec![(item, crate::proxies::EncodedFrom { duration: copy.info().duration, origin })])),
        started_from: vec![started],
        epoch: s.document_epoch,
    });
}

/// Put `bytes` at `at` the way an app saving by rename does: a source opened on the file before
/// still reads the file as it was.
fn rename_over(at: &Path, bytes: &[u8]) {
    let incoming = at.with_extension("incoming");
    std::fs::write(&incoming, bytes).unwrap();
    std::fs::rename(&incoming, at).unwrap();
}

/// A job's copy records the file it opened, not the one the path named around the open: another
/// movie put at the path between the job following it and opening it, and the first put back as
/// it was before the job ends, gets no proxy of the other movie attached as the first's.
#[test]
fn a_copy_records_the_file_it_opened_whatever_its_path_names_before_or_after() {
    let root = tmp_dir("proxy-copy-swapped");
    let (a, b, out) = (root.join("a.mov"), root.join("b.mov"), root.join("a_Proxy.mov"));
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    make_movie(&b, DemoScene::CityNight, W / 2, H / 2, 12);
    make_movie(&out, DemoScene::Plasma, W / 4, H / 4, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let item = items[0];
    let away = a.with_extension("away");
    let (at, other, first) = (a.clone(), std::fs::read(&b).unwrap(), away.clone());
    crate::media_pool::set_seam(&crate::media_pool::BEFORE_COPY_OPENS, move || {
        std::fs::rename(&at, &first).unwrap();
        rename_over(&at, &other);
    });
    let copy = s.media.open_copy(&s.project, item, &*s.services).unwrap();
    assert_eq!(copy.0.info().video.as_ref().unwrap().width, file_width(&s, &b.to_string_lossy()), "the copy reads the movie put at the path");
    std::fs::rename(&away, &a).unwrap();
    queue_finished(&mut s, item, crate::proxies::OnDone::AttachProxies, &out, copy);
    crate::proxies::poll(&mut s);
    let proxy = &s.project.item(item).unwrap().as_media().unwrap().proxy;
    assert!(proxy.is_none(), "a proxy of the other movie is not attached to the first: {proxy:?}");
    let _ = std::fs::remove_dir_all(&root);
}

/// A proxy job that applies nothing (its copy won't open, or its original changed by the time it
/// ends) leaves what the monitors read as it was: what the job saw of the file reaches the pool
/// only with a proxy it attaches, so no picture the monitors cached outlives what they read.
#[test]
fn a_job_that_applies_nothing_leaves_what_the_monitors_read() {
    let Proxied { mut s, item, root, a, b, proxy, .. } = proxied("proxy-job-applies-nothing");
    let reads_the_proxy = |s: &Session| monitor_width(s, item) == file_width(s, &proxy);
    // ends after another movie was put at the path, which the watcher hasn't read
    let copy = s.media.open_copy(&s.project, item, &*s.services).unwrap();
    rename_over(&a, &std::fs::read(&b).unwrap());
    let out = root.join("a_Proxy.mov");
    make_movie(&out, DemoScene::Plasma, W / 4, H / 4, 12);
    queue_finished(&mut s, item, crate::proxies::OnDone::AttachProxies, &out, copy);
    crate::proxies::poll(&mut s);
    assert_eq!(s.project.item(item).unwrap().as_media().unwrap().proxy, Some(MediaRef::File { path: proxy.clone() }), "nothing attached");
    assert!(reads_the_proxy(&s), "a refused copy changes nothing the monitors read");
    // a copy that won't open: bytes that aren't media, which the watcher hasn't read either
    rename_over(&a, b"not a movie");
    let r = s.execute("media.createProxies", json!({"items": [item.0], "wait": true})).unwrap();
    let job = s.jobs.iter().find(|j| json!(j.id) == r["job"]).unwrap();
    assert!(job.progress.error.lock().unwrap().is_some(), "the copy doesn't open");
    assert!(reads_the_proxy(&s), "a copy that doesn't open changes nothing the monitors read");
    let _ = std::fs::remove_dir_all(&root);
}

/// A refused batch attach changes nothing the monitors read, even after looking at an original
/// the watcher hasn't read since it changed.
#[test]
fn a_refused_attach_leaves_what_the_monitors_read() {
    let Proxied { mut s, item, root, a, b, proxy, .. } = proxied("proxy-refused-batch");
    rename_over(&a, &std::fs::read(&b).unwrap());
    let matte = ItemId(s.execute("file.newColorMatte", json!({})).unwrap()["item"].as_u64().unwrap());
    let r = s.execute("media.attachProxies", json!({"items": [item.0, matte.0], "paths": [proxy, proxy], "force": true}));
    assert!(r.is_err(), "a batch naming a generator is refused: {r:?}");
    assert_eq!(monitor_width(&s, item), file_width(&s, &proxy), "the proxy is still read");
    assert!(!reported_stale(&mut s, item), "and still reported current");
    let _ = std::fs::remove_dir_all(&root);
}

/// A file renamed over by bytes that won't open: the item stops reading the file it was through
/// the source still holding it open, and reads the file as it is (the slate) until a movie is
/// there again, which the watcher then reads.
#[test]
fn a_file_renamed_over_by_one_that_wont_open_is_not_read_through_its_old_source() {
    let Proxied { mut s, item, root, a, b, proxy, .. } = proxied("proxy-renamed-over-unreadable");
    rename_over(&a, b"not a movie, and not the file the item's source holds open");
    assert_eq!(s.execute("media.refreshChanged", json!({})).unwrap()["refreshed"], json!([]), "the file won't open");
    assert!(reported_stale(&mut s, item), "the proxy is stale");
    assert!(s.source(item).unwrap().is_offline_slate(), "the item reads the file as it is, not as its old source still holds it");
    rename_over(&a, &std::fs::read(&b).unwrap());
    assert_eq!(s.execute("media.refreshChanged", json!({})).unwrap()["refreshed"], json!([item.0]));
    assert_stale(&mut s, item, &proxy);
    let _ = std::fs::remove_dir_all(&root);
}

/// A copy written to disk alone (Create Proxies without attaching) is the job's whole product:
/// its original changing before the job's end is no reason to refuse it.
#[test]
fn a_copy_written_to_disk_alone_is_not_refused_when_its_original_changed() {
    let Proxied { mut s, item, root, a, b, .. } = proxied("proxy-disk-only");
    let copy = s.media.open_copy(&s.project, item, &*s.services).unwrap();
    rename_over(&a, &std::fs::read(&b).unwrap());
    let out = root.join("a_Proxy.mov");
    make_movie(&out, DemoScene::Plasma, W / 4, H / 4, 12);
    queue_finished(&mut s, item, crate::proxies::OnDone::Nothing, &out, copy);
    s.drain_events();
    crate::proxies::poll(&mut s);
    let errors: Vec<_> = s.drain_events().into_iter().filter(|e| matches!(e, crate::Event::Toast { error: true, .. })).collect();
    assert!(errors.is_empty(), "{errors:?}");
    let _ = std::fs::remove_dir_all(&root);
}

/// With automatic refresh off, an original replaced after its proxy was attached and before the
/// watcher first looked at it: the watcher's first look sees the file changed since the pool
/// looked at it, and reads it again as it reads any changed file.
#[test]
fn a_file_replaced_before_the_watchers_first_look_is_read_again_by_it() {
    let root = tmp_dir("proxy-first-look");
    let (a, b, proxy) = (root.join("a.mov"), root.join("b.mov"), root.join("proxy.mp4"));
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    make_movie(&b, DemoScene::CityNight, W / 2, H / 2, 12);
    make_movie(&proxy, DemoScene::Plasma, W / 4, H / 4, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let item = items[0];
    let proxy = proxy.to_string_lossy().into_owned();
    s.execute("media.attachProxies", json!({"item": item.0, "path": proxy})).unwrap();
    s.execute("media.toggleProxies", json!({"enabled": true})).unwrap();
    rename_over(&a, &std::fs::read(&b).unwrap());
    assert_eq!(s.execute("media.refreshChanged", json!({})).unwrap()["refreshed"], json!([item.0]), "the watcher's first look reads the file again");
    assert_stale(&mut s, item, &proxy);
    let _ = std::fs::remove_dir_all(&root);
}

/// A stale proxy made current by attaching it again, then stale again by undoing that: no source
/// changes with the undo, yet the item's pictures are keyed apart from the proxy's, so none cached
/// from the proxy stands for the original the monitors read after it.
#[test]
fn undoing_an_attach_that_made_a_proxy_current_keys_the_pictures_apart_from_the_proxy() {
    let Proxied { mut s, item, root, a, b, proxy, .. } = proxied("proxy-stale-by-undo");
    rename_over(&a, &std::fs::read(&b).unwrap());
    s.execute("media.refreshChanged", json!({})).unwrap();
    assert!(reported_stale(&mut s, item), "made from the file before it was replaced");
    s.execute("media.attachProxies", json!({"item": item.0, "path": proxy})).unwrap();
    assert!(!reported_stale(&mut s, item), "attached again, made from the file as it is now");
    let key = |s: &Session| s.media.picture_key(&s.project, item, &*s.services);
    let read_from_the_proxy = key(&s);
    s.execute("edit.undo", json!({})).unwrap();
    assert_stale(&mut s, item, &proxy);
    assert_ne!(key(&s), read_from_the_proxy, "no picture cached from the proxy stands for the original read now");
    let _ = std::fs::remove_dir_all(&root);
}
