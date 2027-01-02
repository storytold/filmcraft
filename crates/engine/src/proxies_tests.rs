//! Proxies end to end: create (background job) + attach + toggle gives the same composite modulo
//! resolution (scale-aware effects and Motion), attach checks, export ignores proxies, toggling
//! doesn't dirty the project, ingest copies on import, a proxy of a file the item no longer reads
//! is stale (not read, reported, rebuilt by Create Proxies), also when the replacing file won't
//! open as media, after an undo, and in a project opened again.

use std::path::{Path, PathBuf};

use filmcraft_media::{DemoScene, FrameRequest, SharedSource};
use filmcraft_project::{FileRecord, ItemId, MediaRef, ParamValue, find_effect};
use filmcraft_time::Tick;
use serde_json::json;

use crate::Session;
use crate::media_test_util::{FetchingFirst, frame_rgba, make_movie, make_movie_at, psnr, session_with, tmp_dir};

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
    // The line is shared by every test in this process, so on a loaded machine these two jobs can
    // wait behind many others. Fail only when nothing has moved for a minute: neither the line
    // nor these jobs' own progress.
    let motion = |s: &Session| {
        let done: u64 = s.jobs.iter().filter(|j| jobs.contains(&j.id)).map(|j| j.progress.done.load(std::sync::atomic::Ordering::Relaxed)).sum();
        (crate::media_queue::MEDIA_JOBS.ahead(), done)
    };
    let (mut last, mut since) = (motion(&s), std::time::Instant::now());
    while !all_done(&s) && since.elapsed() < std::time::Duration::from_secs(60) {
        std::thread::sleep(std::time::Duration::from_millis(50));
        let now = motion(&s);
        if now != last {
            (last, since) = (now, std::time::Instant::now());
        }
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
fn attach_partial_preserves_skipped_proxies_and_reports_invalid_or_ambiguous_picks() {
    let root = tmp_dir("proxy-partial");
    let a = root.join("Dawn.mov");
    let b = root.join("Dusk.mov");
    let pa = root.join("Dawn_Proxy.mov");
    let pb = root.join("Dusk_Proxy.mov");
    let old = root.join("previous.mov");
    for path in [&a, &b, &pa, &old] {
        make_movie(path, DemoScene::Aurora, W, H, 12);
    }
    make_movie(&pb, DemoScene::Plasma, W, H, 6);
    let (mut s, items, _) = session_with(&[&a, &b]);
    let proxy = |s: &Session, i: usize| s.project.item(items[i]).unwrap().as_media().unwrap().proxy.clone();
    s.execute("media.attachProxies", json!({"item":items[1].0,"path":old})).unwrap();
    let previous = proxy(&s, 1);
    assert!(previous.is_some());
    let pick = |paths: serde_json::Value| json!({"items":[items[0].0,items[1].0],"paths":paths,"byName":true,"partial":true});
    for paths in [json!([pa]), json!([pa, pb])] {
        let report = s.execute("media.attachProxies", pick(paths.clone())).unwrap();
        assert_eq!(report["attached"], json!([{"item":items[0].0,"path":pa}]));
        assert_eq!(report["skipped"][0]["source"], json!(b));
        if paths.as_array().unwrap().len() == 2 {
            assert_eq!(report["unused"], json!([pb]));
            assert_eq!(report["skipped"][0]["path"], json!(pb));
        }
        assert_eq!(proxy(&s, 1), previous);
        s.execute("edit.undo", json!({})).unwrap();
        assert!(proxy(&s, 0).is_none());
        assert_eq!(proxy(&s, 1), previous);
    }
    for paths in [json!([old]), json!([pa, root.join("other/Dawn_Proxy.mp4")]), json!([root.join("Dawn_Proxy 2.mov"), root.join("Dawn_Proxy 3.mov")])] {
        let revision = s.revision;
        let report = s.execute("media.attachProxies", pick(paths.clone())).unwrap();
        assert_eq!(report["attached"], json!([]));
        assert_eq!(report["unused"], paths);
        assert_eq!(report["skipped"].as_array().unwrap().len(), 2);
        assert_eq!(s.revision, revision);
    }
    let copy = root.join("Dawn_Proxy 2.mov");
    std::fs::copy(&pa, &copy).unwrap();
    s.execute("media.attachProxies", pick(json!([copy, pa, pb]))).unwrap();
    let saved = root.join("partial.fcproj");
    s.execute("file.saveAs", json!({"path":saved})).unwrap();
    let mut reopened = Session::default();
    reopened.execute("file.open", json!({"path":saved})).unwrap();
    assert_eq!(proxy(&reopened, 0), Some(filmcraft_project::MediaRef::File { path: pa.to_string_lossy().into_owned() }));
    assert_eq!(proxy(&reopened, 1), previous);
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

/// A 12-frame MXF OP1a (ProRes) movie of a demo scene at `rate`, its sound in `channels`
/// channels, with its timecode starting at frame `start` (drop-frame or not): a source with a start
/// timecode made by our own encoders.
fn make_mxf(path: &std::path::Path, rate: filmcraft_time::FrameRate, start: i64, drop_frame: bool, channels: u32) {
    use filmcraft_media::generators::GeneratorSource;
    use filmcraft_media::{Generator, MediaSource};
    use filmcraft_project::{ItemKind, Label, MediaClip, MediaRef, Project, SequenceSettings, TrackKind};
    use filmcraft_time::{Tick, TimeRange};
    let dur = rate.tick_of(12);
    let demo = Generator::Demo(DemoScene::Aurora);
    let src = GeneratorSource::new(demo.clone(), W, H, rate, dur);
    let clip = MediaClip {
        media: MediaRef::Generator(demo),
        info: src.info().clone(),
        interpret: Default::default(),
        mark_in: None,
        mark_out: None,
        markers: vec![],
        offline: false,
        proxy: None,
        proxy_made_from: None,
        identity: None,
        last_read: None,
    };
    let mut p = Project::new("fixture");
    let item = p.add_item("scene", Label::Iris, ItemKind::Media(Box::new(clip)), None);
    let seq = p.new_sequence("s", SequenceSettings { width: W, height: H, frame_rate: rate, drop_frame, ..Default::default() }, 1, 1, None);
    let r = TimeRange::new(Tick::ZERO, dur);
    let v = p.make_track_item(item, TrackKind::Video, Tick::ZERO, r, rate).unwrap();
    let a = p.make_track_item(item, TrackKind::Audio, Tick::ZERO, r, rate).unwrap();
    let q = p.sequence_mut(seq).unwrap();
    q.start_timecode = start;
    q.video_tracks[0].items.push(v);
    q.audio_tracks[0].items.push(a);
    let settings = filmcraft_export::ExportSettings {
        format: filmcraft_export::Format::MxfOp1a,
        mxf_video_codec: filmcraft_export::MxfVideoCodec::ProRes,
        path: path.to_string_lossy().into_owned(),
        audio: filmcraft_export::AudioSettings { channels, ..Default::default() },
        ..Default::default()
    };
    let shared: filmcraft_media::SharedSource = std::sync::Arc::new(src);
    let provider = move |id: filmcraft_project::ItemId| (id == item).then(|| shared.clone());
    filmcraft_export::export(&std::sync::Arc::new(p), seq, &settings, &provider, &Default::default()).unwrap();
}

/// One source for [`proxies_keep_the_source_timecode_reel_and_channels`].
struct ProxyCase {
    name: &'static str,
    rate: filmcraft_time::FrameRate,
    drop_frame: bool,
    start: i64,
    channels: u32,
    /// Interpret Footage ▸ frame rate.
    interpret: Option<filmcraft_time::FrameRate>,
    presets: &'static [&'static str],
    /// The proxy's start frame (at the proxy's rate) and whether its timecode track is drop-frame.
    want: (i64, bool),
}

/// A proxy can be traced to its source on its own, as an editor expects of one: it keeps the
/// source's start timecode in a timecode track, with the item's Tape Name as the reel, and mono
/// and 5.1 sound keep their channels instead of becoming stereo. Footage interpreted at another
/// rate keeps its start time, counted at the new rate, and a drop-frame source's track is
/// drop-frame.
#[test]
fn proxies_keep_the_source_timecode_reel_and_channels() {
    use filmcraft_time::FrameRate;
    let root = tmp_dir("proxy-traceable");
    // 14:30:42:00 at 25 fps
    let tc_25 = ((14 * 60 + 30) * 60 + 42) * 25;
    let cases = [
        ProxyCase {
            name: "mono",
            rate: FrameRate::FPS_25,
            drop_frame: false,
            start: tc_25,
            channels: 1,
            interpret: None,
            presets: &["prores_proxy_quarter", "h264_quarter"],
            want: (tc_25, false),
        },
        ProxyCase {
            name: "stereo",
            rate: FrameRate::FPS_25,
            drop_frame: false,
            start: tc_25,
            channels: 2,
            interpret: None,
            presets: &["prores_proxy_quarter"],
            want: (tc_25, false),
        },
        ProxyCase {
            name: "5.1",
            rate: FrameRate::FPS_25,
            drop_frame: false,
            start: tc_25,
            channels: 6,
            interpret: None,
            presets: &["prores_proxy_quarter"],
            want: (tc_25, false),
        },
        // one hour at 24 fps is one hour at 25 fps
        ProxyCase {
            name: "24 as 25",
            rate: FrameRate::FPS_24,
            drop_frame: false,
            start: 86_400,
            channels: 1,
            interpret: Some(FrameRate::FPS_25),
            presets: &["prores_proxy_quarter"],
            want: (90_000, false),
        },
        // 01;00;00;00 drop-frame
        ProxyCase {
            name: "29.97 DF",
            rate: FrameRate::FPS_29_97,
            drop_frame: true,
            start: 107_892,
            channels: 1,
            interpret: None,
            presets: &["prores_proxy_quarter"],
            want: (107_892, true),
        },
    ];
    for c in cases {
        let src = root.join(format!("{}.mxf", c.name.replace(' ', "_")));
        make_mxf(&src, c.rate, c.start, c.drop_frame, c.channels);
        let (mut s, items, _) = session_with(&[&src]);
        let info = s.project.item(items[0]).unwrap().as_media().unwrap().info.clone();
        assert_eq!((info.start_timecode, info.audio().map(|a| a.channels)), (Some(c.start), Some(c.channels)), "{}: the source", c.name);
        if let Some(r) = c.interpret {
            let mut p = (*s.project).clone();
            p.item_mut(items[0]).and_then(|i| i.as_media_mut()).unwrap().interpret.frame_rate = Some(r);
            s.project = std::sync::Arc::new(p);
        }
        s.execute("metadata.set", json!({"item": items[0].0, "field": "Tape Name", "value": "A001"})).unwrap();
        for preset in c.presets {
            let r = s.execute("media.createProxies", json!({"items": [items[0].0], "preset": preset, "wait": true})).unwrap();
            let out = r["outputs"][0]["path"].as_str().unwrap().to_string();
            let bytes = std::fs::read(&out).unwrap();
            let tc = filmcraft_isobmff::open(bytes.as_slice()).unwrap().tracks.iter().find_map(|t| match t.codec() {
                Some(filmcraft_isobmff::CodecConfig::Timecode(tc)) => Some(tc.clone()),
                _ => None,
            });
            let tc = tc.unwrap_or_else(|| panic!("{}, {preset}: no timecode track", c.name));
            assert_eq!((tc.name.as_deref(), tc.drop_frame()), (Some("A001"), c.want.1), "{}, {preset}: the reel and drop-frame", c.name);
            let proxy = filmcraft_codecs::open_bytes(&out, bytes.into()).unwrap();
            assert_eq!(proxy.info().start_timecode, Some(c.want.0), "{}, {preset}", c.name);
            assert_eq!(proxy.info().audio().map(|a| a.channels), Some(c.channels), "{}, {preset}", c.name);
            if c.name == "mono" && *preset == "prores_proxy_quarter" {
                // PCM to PCM: the mono sound comes through as it was, not at another level
                let source = s.media.full_res_source(&s.project, items[0], &*s.services).unwrap();
                let (a, b) = (source.audio(0, 9600, 48_000).unwrap(), proxy.audio(0, 9600, 48_000).unwrap());
                let diff = a.channels[0].iter().zip(&b.channels[0]).map(|(x, y)| (x - y).abs()).fold(0.0f32, f32::max);
                assert!(diff <= 1.0 / 32768.0, "mono sound changed by up to {diff}");
            }
        }
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// Project Manager's trimmed copies go through `transcode` with a range, and the copy's timecode
/// starts at the range's first frame. A source without a timecode gets no timecode track.
#[test]
fn a_trimmed_transcode_starts_at_its_first_frame_and_an_untimed_one_has_no_track() {
    use filmcraft_time::{FrameRate, TimeRange};
    let root = tmp_dir("proxy-range");
    let tc_25 = ((14 * 60 + 30) * 60 + 42) * 25;
    let timed = root.join("timed.mxf");
    make_mxf(&timed, FrameRate::FPS_25, tc_25, false, 1);
    let untimed = root.join("untimed.mov");
    make_movie(&untimed, DemoScene::Aurora, W, H, 12);
    let (s, items, _) = session_with(&[&timed, &untimed]);
    let preset = crate::proxies::preset("prores_proxy_quarter").unwrap();
    let r = FrameRate::FPS_25;
    // (source, range, the copy's start timecode)
    let cases = [(items[0], Some(TimeRange::new(r.tick_of(4), r.tick_of(6))), Some(tc_25 + 4)), (items[0], None, Some(tc_25)), (items[1], None, None)];
    for (k, (item, range, want)) in cases.into_iter().enumerate() {
        let source = s.project.item(item).unwrap().clone();
        let src = s.media.full_res_source(&s.project, item, &*s.services).unwrap();
        let out = root.join(format!("copy{k}.mov"));
        crate::proxies::transcode(&source, src, range, &out.to_string_lossy(), preset, &Default::default()).unwrap();
        let info = filmcraft_codecs::open_bytes("copy.mov", std::fs::read(&out).unwrap().into()).unwrap().info().clone();
        assert_eq!(info.start_timecode, want, "case {k}");
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// A source timecode a timecode track can't hold, a start out of its range or a rate over 255 fps,
/// still gets the proxy, without the track and with a warning that says so, instead of no proxy or
/// a silent loss. A start the track holds is written, and an untimed source has nothing to report.
/// The starts are set as Modify Timecode sets them: the generated source has none of its own.
#[test]
fn a_timecode_the_proxy_cant_hold_is_reported_and_an_untimed_source_is_quiet() {
    use filmcraft_media::generators::GeneratorSource;
    use filmcraft_media::{Generator, MediaSource};
    use filmcraft_project::{ItemKind, Label, MediaClip, Project};
    use filmcraft_time::FrameRate;
    let root = temp_root("proxy-timecode-held");
    let preset = crate::proxies::preset("prores_proxy_quarter").unwrap();
    // (rate, the start Modify Timecode set, written, reported)
    let cases = [
        (FrameRate::new(300, 1), Some(300 * 60), false, true),
        (FrameRate::FPS_25, Some(4_294_967_300), false, true),
        (FrameRate::FPS_25, Some(25 * 60), true, false),
        (FrameRate::FPS_25, None, false, false),
    ];
    for (k, (rate, start, written, reported)) in cases.into_iter().enumerate() {
        let demo = Generator::Demo(DemoScene::Aurora);
        let src = GeneratorSource::new(demo.clone(), W, H, rate, rate.tick_of(12));
        let mut info = src.info().clone();
        info.start_timecode = start;
        let clip = MediaClip {
            media: MediaRef::Generator(demo),
            info,
            interpret: Default::default(),
            mark_in: None,
            mark_out: None,
            markers: vec![],
            offline: false,
            proxy: None,
            proxy_made_from: None,
            identity: None,
            last_read: None,
        };
        let mut p = Project::new("timed");
        let item = p.add_item("timed", Label::Iris, ItemKind::Media(Box::new(clip)), None);
        if start.is_some() {
            p.item_mut(item).unwrap().metadata.insert(crate::clip_ops::FILE_TC.to_string(), "none".into());
        }
        let source = p.item(item).unwrap().clone();
        let out = root.join(format!("timed{k}.mov"));
        let report = crate::proxies::transcode(&source, std::sync::Arc::new(src), None, &out.to_string_lossy(), preset, &Default::default())
            .unwrap_or_else(|e| panic!("case {k}: {e}"));
        let info = filmcraft_codecs::open_bytes("timed.mov", std::fs::read(&out).unwrap().into()).unwrap().info().clone();
        assert!(info.video.is_some(), "case {k}: the proxy has its picture");
        assert_eq!(info.start_timecode.is_some(), written, "case {k}");
        assert_eq!(report.warnings.iter().any(|w| w.contains("timecode")), reported, "case {k}: {:?}", report.warnings);
    }
}

/// A proxy job that stops at a later item keeps the outputs it made, and so what they reported:
/// the warning of the first item's dropped timecode still reaches the job's result.
#[test]
fn a_job_that_fails_later_keeps_the_warnings_of_what_it_made() {
    let root = temp_root("proxy-warn-then-fail");
    let (a, b) = (root.join("a.mov"), root.join("b.mov"));
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    make_movie(&b, DemoScene::CityNight, W, H, 12);
    let (mut s, items, _) = session_with(&[&a, &b]);
    // a start no timecode track holds: the first proxy is made, without its timecode, and says so
    s.execute("clip.modifyTimecode", json!({"item": items[0].0, "frame": 4_294_967_300_i64})).unwrap();
    // the second file goes once the job opens the first, so the job's own open of it fails
    let files = std::sync::Arc::new(TestFiles::default());
    let (gone, away) = (b.clone(), b.with_extension("away"));
    *files.after.lock().unwrap() = Some(Box::new(move || std::fs::rename(&gone, &away).unwrap()));
    s.services = files;
    let dest = root.join("Proxies");
    let r = s.execute("media.createProxies", json!({"items": [items[0].0, items[1].0], "destination": dest, "wait": true, "attach": false})).unwrap();
    let job = r["job"]["job"].as_u64().or_else(|| r["job"].as_u64()).unwrap_or_else(|| panic!("{r}"));
    let listed = s.execute("jobs.list", json!({})).unwrap();
    let result = &listed.as_array().unwrap().iter().find(|j| j["id"] == json!(job)).unwrap_or_else(|| panic!("{listed}"))["result"];
    assert!(result["error"].as_str().is_some_and(|e| e.starts_with("b")), "the premise: the second item failed: {result}");
    assert!(dest.join("a_Proxy.mov").exists(), "the first proxy is kept");
    let warned = result["warnings"].as_array().is_some_and(|w| w.iter().any(|w| w.as_str().is_some_and(|w| w.contains("timecode"))));
    assert!(warned, "{result}");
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

/// What Create Proxies makes of `item` at half size: the proxy's frame size, its sound (channels
/// and sample rate) if it has any, and the picture of its middle frame.
fn proxy_made(s: &mut Session, item: ItemId) -> ((u32, u32), Option<(u32, u32)>, Vec<u8>) {
    let r = s.execute("media.createProxies", json!({"items": [item.0], "preset": "prores_proxy_half", "wait": true})).unwrap();
    let out = r["outputs"][0]["path"].as_str().unwrap_or_else(|| panic!("{r}")).to_string();
    let proxy = filmcraft_codecs::open_bytes(&out, std::fs::read(&out).unwrap().into()).unwrap();
    let info = proxy.info();
    let v = info.video.as_ref().unwrap_or_else(|| panic!("{out}: the proxy has no picture"));
    let frame = proxy.video_frame(FrameRequest { time: v.frame_rate.tick_of(6), scale: 1.0 }).unwrap();
    ((v.width, v.height), info.audio().map(|a| (a.channels, a.sample_rate)), frame.to_rgba8())
}

/// A project can store another description of a file than the file it reads: a file replaced
/// while its project was closed is read anew when the project opens, and that read records the
/// file but keeps what the project stored of it. A proxy is made from the file it encodes, as the
/// proxy of a project that describes the file truly is: at its size, with its pictures unstretched
/// and with its sound. A pixel aspect set in Interpret Footage still decides the frame the
/// pictures are made in, so they are as unstretched as without it.
#[test]
fn a_proxy_is_made_from_its_file_whatever_the_project_stores_of_it() {
    use filmcraft_time::FrameRate;
    let root = temp_root("proxy-stored-info");
    let a = root.join("a.mxf");
    // square pixels, 5.1 sound
    make_mxf(&a, FrameRate::FPS_25, 0, false, 6);
    let (mut s, items, _) = session_with(&[&a]);
    let item = items[0];
    let truly = proxy_made(&mut s, item);
    assert_eq!(truly.1.map(|(channels, _)| channels), Some(6), "the premise: a proxy of a truly described file keeps its 5.1 sound");
    let file = s.project.item(item).unwrap().as_media().unwrap().clone();
    // what a project can store of a file that another has replaced since
    let stored: [(&str, fn(&mut filmcraft_project::MediaClip)); 3] = [
        ("another size, pixel aspect and sound", |m| {
            let v = m.info.video.as_mut().unwrap();
            (v.width, v.height, v.par) = (2 * v.width, 2 * v.height, (4, 3));
            let a = &mut m.info.audio_streams[0];
            (a.channels, a.sample_rate) = (2, 44_100);
        }),
        ("no sound", |m| m.info.audio_streams.clear()),
        ("another pixel aspect, and one set in Interpret Footage", |m| {
            m.info.video.as_mut().unwrap().par = (3, 2);
            m.interpret.par = Some((4, 3));
        }),
    ];
    for (name, store) in stored {
        let mut p = (*s.project).clone();
        let m = p.item_mut(item).and_then(|i| i.as_media_mut()).unwrap();
        (m.info, m.interpret) = (file.info.clone(), file.interpret.clone());
        store(m);
        s.project = std::sync::Arc::new(p);
        let (size, sound, picture) = proxy_made(&mut s, item);
        assert_eq!((size, sound), (truly.0, truly.1), "{name}: the proxy's size and sound are its file's");
        let q = psnr(&picture, &truly.2);
        assert!(q > 40.0, "{name}: the proxy's pictures are its file's, unstretched: {q:.1} dB");
    }
}

/// The proxy `item` has attached, if any.
fn proxy_of(s: &Session, item: ItemId) -> Option<MediaRef> {
    s.project.item(item).unwrap().as_media().unwrap().proxy.clone()
}

/// Whether `text` names `item` and says it has no video.
fn says_no_video(s: &Session, item: ItemId, text: &str) -> bool {
    text.contains(&s.project.item(item).unwrap().name) && text.contains("no video")
}

/// A project can describe a file as a movie after a sound file has replaced it: a read anew records
/// the file but keeps what the project stored of it. Here the sound file's item stores the movie's
/// description, and keeps its file and its record of it. Create Proxies makes a proxy of the file an
/// item opens, so it skips that item and says why, and the movie beside it gets its proxy. A proxy
/// attached by hand is still checked against what the project stores of its item: a sound file of
/// its stored length is refused as the proxy of either item.
#[test]
fn create_proxies_skips_an_item_whose_file_has_no_video_and_proxies_the_rest() {
    let root = temp_root("proxy-file-without-video");
    let (movie_file, sound_file) = (root.join("a.mov"), root.join("b.wav"));
    make_movie(&movie_file, DemoScene::Aurora, W, H, 12);
    crate::media_test_util::write_wav(&sound_file, 1.0);
    let mut s = Session::default();
    let r = s.execute("file.import", json!({"paths": [movie_file.to_string_lossy(), sound_file.to_string_lossy()]})).unwrap();
    let [movie, sound] = [0, 1].map(|k| ItemId(r["items"][k].as_u64().unwrap_or_else(|| panic!("{r}"))));
    let described = s.project.item(movie).unwrap().as_media().unwrap().info.clone();
    std::sync::Arc::make_mut(&mut s.project).item_mut(sound).unwrap().as_media_mut().unwrap().info = described.clone();
    let r = s.execute("media.createProxies", json!({"items": [movie.0, sound.0], "preset": "prores_proxy_half", "wait": true})).unwrap();
    let outputs = r["outputs"].as_array().unwrap_or_else(|| panic!("{r}"));
    let made = outputs.iter().find(|o| o["item"] == json!(movie.0)).and_then(|o| o["path"].as_str()).unwrap_or_else(|| panic!("{r}"));
    assert_eq!(proxy_of(&s, movie), Some(MediaRef::File { path: made.to_string() }), "the movie gets its proxy: {r}");
    assert_eq!(proxy_of(&s, sound), None, "the sound file gets none: {r}");
    assert!(outputs.iter().all(|o| o["item"] != json!(sound.0)), "no proxy of the sound file is made: {r}");
    let skipped = r["skipped"].as_array().unwrap_or_else(|| panic!("{r}"));
    let said = skipped.iter().any(|k| k["item"] == json!(sound.0) && k["reason"].as_str().is_some_and(|why| says_no_video(&s, sound, why)));
    assert!(said, "the sound file's item is skipped, and the reason says it has no video: {r}");
    let same_length = root.join("same length.wav");
    crate::media_test_util::write_wav(&same_length, described.duration.seconds() as f32);
    for item in [movie, sound] {
        let attached = proxy_of(&s, item);
        let e = s.execute("media.attachProxies", json!({"item": item.0, "path": same_length.to_string_lossy()})).unwrap_err().to_string();
        assert!(e.contains("no video"), "{e}");
        assert_eq!(proxy_of(&s, item), attached, "the item keeps its proxy");
    }
}

/// A movie written over by a sound file that the watcher hasn't read (automatic refresh off): the
/// monitors still hold the movie, so Create Proxies takes the item, but the copy its job opens is
/// the sound file. The job makes no proxy of it and says why, and the other movie gets its proxy.
#[test]
fn a_proxy_job_makes_nothing_of_a_copy_without_video_and_proxies_the_rest() {
    let root = temp_root("proxy-copy-without-video");
    let (a, b) = (root.join("a.mov"), root.join("b.mov"));
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    make_movie(&b, DemoScene::CityNight, W, H, 12);
    let (mut s, items, _) = session_with(&[&a, &b]);
    assert!(s.source(items[0]).is_some_and(|src| src.info().video.is_some()), "the monitors hold the movie");
    crate::media_test_util::write_wav(&a, 1.0);
    let r = s.execute("media.createProxies", json!({"items": [items[0].0, items[1].0], "wait": true})).unwrap();
    assert_eq!(r["skipped"], json!([]), "the premise: Create Proxies takes the item as the monitors show it: {r}");
    let output = |k: usize| PathBuf::from(r["outputs"][k]["path"].as_str().unwrap_or_else(|| panic!("{r}")));
    let job = r["job"].as_u64().unwrap_or_else(|| panic!("{r}"));
    let listed = s.execute("jobs.list", json!({})).unwrap();
    let result = &listed.as_array().unwrap().iter().find(|j| j["id"] == json!(job)).unwrap_or_else(|| panic!("{listed}"))["result"];
    let warned = result["warnings"].as_array().is_some_and(|w| w.iter().any(|w| w.as_str().is_some_and(|w| says_no_video(&s, items[0], w))));
    assert!(warned, "the job says why the first item has no proxy: {result}");
    assert!(!output(0).exists(), "nothing is written of the sound file");
    assert_eq!(proxy_of(&s, items[0]), None);
    assert_eq!(proxy_of(&s, items[1]), Some(MediaRef::File { path: output(1).to_string_lossy().into_owned() }), "the other movie gets its proxy");
}

/// Ingest's Transcode writes a movie file for each item it takes, so it takes an item by the file
/// it opens: a sound file the project describes as a movie gets no transcode, and no sound is
/// written under a movie file's name.
#[test]
fn ingest_transcode_takes_no_item_whose_file_has_no_video() {
    let root = temp_root("ingest-transcode-without-video");
    let (movie_file, sound_file) = (root.join("a.mov"), root.join("b.wav"));
    make_movie(&movie_file, DemoScene::Aurora, W, H, 12);
    crate::media_test_util::write_wav(&sound_file, 1.0);
    let mut s = Session::default();
    let r = s.execute("file.import", json!({"paths": [movie_file.to_string_lossy(), sound_file.to_string_lossy()]})).unwrap();
    let [movie, sound] = [0, 1].map(|k| ItemId(r["items"][k].as_u64().unwrap_or_else(|| panic!("{r}"))));
    let described = s.project.item(movie).unwrap().as_media().unwrap().info.clone();
    std::sync::Arc::make_mut(&mut s.project).item_mut(sound).unwrap().as_media_mut().unwrap().info = described;
    let dest = root.join("Ingested");
    s.execute("project.ingestSettings", json!({"enabled": true, "action": "transcode", "destination": dest.to_string_lossy(), "preset": "prores_proxy_half"}))
        .unwrap();
    let r = crate::proxies::ingest(&mut s, &[sound]).unwrap();
    assert_eq!(r["job"], json!(null), "no transcode is started of the sound file: {r}");
    let written = std::fs::read_dir(&dest).map_or(0, |d| d.count());
    assert_eq!(written, 0, "nothing is written for it");
}

/// An output made from a file the item no longer is (another length stored, or the file written
/// over and read again while the job ran) is not applied.
#[test]
fn an_item_changed_since_the_job_started_is_not_the_same_source() {
    use crate::proxies::unchanged_since_start;
    let root = tempfile::tempdir().unwrap();
    let a = root.path().join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let (mut s, items, _) = session_with(&[&a]);
    s.execute("media.refreshChanged", json!({})).unwrap();
    let clip = s.project.item(items[0]).unwrap().as_media().unwrap().clone();
    let started = vec![(items[0], a.to_string_lossy().into_owned(), clip.info.duration)];
    let out = job_output(&s, items[0], &root.path().join("a_Proxy.mov"));
    assert!(unchanged_since_start(&s.project, &out, &started));
    let before = s.project.clone();
    std::sync::Arc::make_mut(&mut s.project).item_mut(items[0]).unwrap().as_media_mut().unwrap().info.duration = clip.info.duration + clip.info.duration;
    assert!(!unchanged_since_start(&s.project, &out, &started));
    s.project = before;
    // another movie of the same length written over the first and read again: the stored length
    // is still the first's, and a proxy of the first is not one of it
    let other = root.path().join("other.mov");
    make_movie(&other, DemoScene::CityNight, W / 2, H / 2, 12);
    std::fs::copy(&other, &a).unwrap();
    assert_eq!(s.execute("media.refreshChanged", json!({})).unwrap()["refreshed"], json!([items[0].0]));
    assert_eq!(s.project.item(items[0]).unwrap().duration(), clip.info.duration, "the stored length is the first's");
    assert!(!unchanged_since_start(&s.project, &out, &started));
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
    let output = job_output(&s, items[0], &out);
    let pending = |epoch| crate::proxies::PendingJob {
        job: u64::MAX,
        on_done: crate::proxies::OnDone::ReplaceMedia,
        outputs: std::sync::Arc::new(std::sync::Mutex::new(vec![output.clone()])),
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

/// A folder of a test's files, removed with it whether the test passes or fails. A path itself, so
/// a test that takes it apart keeps it, and the folder, as long as it uses it.
struct TempRoot(tempfile::TempDir);

impl std::ops::Deref for TempRoot {
    type Target = Path;
    fn deref(&self) -> &Path {
        self.0.path()
    }
}

impl AsRef<Path> for TempRoot {
    fn as_ref(&self) -> &Path {
        self.0.path()
    }
}

/// A new [`TempRoot`], its folder named after `name`.
fn temp_root(name: &str) -> TempRoot {
    TempRoot(tempfile::Builder::new().prefix(name).tempdir().unwrap())
}

/// A session reading `a.mov` through `proxy.mp4`, a proxy of other pictures at another size, with
/// the media files' stamps taken as the watcher's first look takes them; beside them `b.mov`, another
/// scene at a third size. All in `root`.
struct Proxied {
    s: Session,
    item: ItemId,
    root: TempRoot,
    a: PathBuf,
    b: PathBuf,
    proxy: String,
    /// What `media.toggleProxies` counted as proxied clips while the proxy was current.
    proxied_count: u64,
}

fn proxied(name: &str) -> Proxied {
    proxied_at(name, 1, 12, Path::to_path_buf)
}

/// An `item` / `items` that is given but is not an item id is refused: it never detaches the
/// proxies of the Project panel's selection.
#[test]
fn detach_proxies_refuses_an_unreadable_item_instead_of_using_the_selection() {
    let Proxied { mut s, item, root: _root, .. } = proxied("proxy-detach-unreadable");
    s.state.project_selection = vec![item];
    for bad in [json!({"item": [item.0]}), json!({"items": item.0.to_string()})] {
        let e = s.execute("media.detachProxies", bad.clone()).unwrap_err().to_string();
        assert!(e.contains("`item"), "{bad}: the error names the key: {e}");
        assert!(s.project.item(item).and_then(|i| i.as_media()).is_some_and(|m| m.proxy.is_some()), "{bad} detached the selection's proxy");
    }
    // with no target, the selection's proxy is detached, as before
    s.execute("media.detachProxies", json!({})).unwrap();
    assert!(s.project.item(item).and_then(|i| i.as_media()).is_some_and(|m| m.proxy.is_none()));
}

/// [`proxied`] with `a.mov` `scale` times as wide and high, all three movies `frames` long, and
/// `a.mov` imported under the path `named` gives it.
fn proxied_at(name: &str, scale: u32, frames: i64, named: fn(&Path) -> PathBuf) -> Proxied {
    let mut p = proxied_unwatched(name, scale, frames, named);
    p.s.execute("media.refreshChanged", json!({})).unwrap();
    p
}

/// [`proxied_at`] before the watcher's first look at its files.
fn proxied_unwatched(name: &str, scale: u32, frames: i64, named: fn(&Path) -> PathBuf) -> Proxied {
    let root = temp_root(name);
    let (a, b, proxy) = (root.join("a.mov"), root.join("b.mov"), root.join("proxy.mp4"));
    make_movie(&a, DemoScene::Aurora, scale * W, scale * H, frames);
    make_movie(&b, DemoScene::CityNight, W / 2, H / 2, frames);
    make_movie(&proxy, DemoScene::Plasma, W / 4, H / 4, frames);
    let (mut s, items, _) = session_with(&[&named(&a)]);
    let item = items[0];
    let proxy = proxy.to_string_lossy().into_owned();
    s.execute("media.attachProxies", json!({"item": item.0, "path": proxy})).unwrap();
    let proxied_count = s.execute("media.toggleProxies", json!({"enabled": true})).unwrap()["clipsWithProxies"].as_u64().unwrap();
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

/// Wait, for a bounded time, until the jobs of `s` that `of` takes have finished. A match still
/// running when the wait ran out fails the test with its ids: what polls after this assumes the
/// jobs it waited for did their work, and says nothing about reads that never arrived.
fn jobs_finished(s: &Session, of: impl Fn(&crate::Job) -> bool) {
    let waiting =
        |s: &Session| s.jobs.iter().filter(|j| of(j) && !j.progress.finished.load(std::sync::atomic::Ordering::Relaxed)).map(|j| j.id).collect::<Vec<_>>();
    for _ in 0..6000 {
        if waiting(s).is_empty() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let still = waiting(s);
    assert!(still.is_empty(), "jobs {still:?} were still running when the wait ran out");
}

/// Wait for the jobs reading anew the files a project opened (or an import found again) to finish,
/// and land their reads, as the app does between frames.
fn reads_landed(s: &mut Session) {
    jobs_finished(s, |_| true);
    s.poll_persistence();
    assert!(s.pending_reads.is_empty(), "the reads landed");
}

/// Copy `from` to `to` as Finder or `cp -p` copies a file: the copy keeps the time `from` has.
fn copy_keeping_its_time(from: &Path, to: &Path) {
    std::fs::copy(from, to).unwrap();
    let modified = |f: &Path| std::fs::metadata(f).unwrap().modified().unwrap();
    std::fs::File::options().write(true).open(to).unwrap().set_modified(modified(from)).unwrap();
    assert_eq!(modified(to), modified(from), "the copy keeps its time");
}

/// Write over `file` another file at its size and time: the same bytes but the last, so a stat
/// tells it apart by nothing, and its identity is another.
fn another_at_its_size_and_time(file: &Path) {
    let (mut bytes, modified) = (std::fs::read(file).unwrap(), std::fs::metadata(file).unwrap().modified().unwrap());
    let last = bytes.len() - 1;
    bytes[last] = !bytes[last];
    std::fs::write(file, &bytes).unwrap();
    std::fs::File::options().write(true).open(file).unwrap().set_modified(modified).unwrap();
}

/// The watcher (`media.refreshChanged`) reads a file written over the original again.
fn replace_on_disk(s: &mut Session, item: ItemId, a: &Path, b: &Path) {
    std::fs::copy(b, a).unwrap();
    assert_eq!(s.execute("media.refreshChanged", json!({})).unwrap()["refreshed"], json!([item.0]));
}

#[test]
fn a_proxy_of_a_file_replaced_on_disk_is_stale_and_not_read() {
    stale_after("proxy-stale-replaced", replace_on_disk);
}

#[test]
fn a_proxy_of_a_file_linked_to_another_is_stale_and_not_read() {
    stale_after("proxy-stale-relinked", |s, item, _, b| {
        s.execute("media.relink", json!({"item": item.0, "path": b.to_string_lossy(), "force": true})).unwrap();
    });
}

#[test]
fn create_proxies_rebuilds_a_stale_proxy() {
    let Proxied { mut s, item, root: _root, .. } = stale_after("proxy-stale-rebuilt", replace_on_disk);
    let r = s.execute("media.createProxies", json!({"items": [item.0], "preset": "prores_proxy_half", "wait": true})).unwrap();
    let out = r["outputs"][0]["path"].as_str().unwrap_or_else(|| panic!("{r}")).to_string();
    assert_eq!(s.project.item(item).unwrap().as_media().unwrap().proxy, Some(MediaRef::File { path: out.clone() }), "the new proxy is attached");
    assert_ne!(file_width(&s, &out), file_width(&s, &media_file(&s, item)), "the new proxy is smaller than the file");
    assert_eq!(monitor_width(&s, item), file_width(&s, &out), "the new proxy is read");
    assert_eq!((listed_status(&mut s, item), reported_stale(&mut s, item)), (None, false));
}

/// Reconnect Full Resolution Media keeps a proxy as current as the records prove it. Linked to a
/// copy of the file it was made from that kept its time (Finder, `cp -p`), a current proxy stays
/// current, now made from the copy, so the copy edited in place later makes it stale; a copy of
/// another date (`cp` without `-p`) proves nothing, and the proxy is stale on it. Linked to another
/// file, or to the file at its own path written over since FilmCraft last read it (automatic
/// refresh off), it is stale; and a stale proxy stays stale.
#[test]
fn reconnecting_full_resolution_media_keeps_a_proxy_as_current_as_it_was() {
    // current: linked to a copy of its file, the proxy is still read
    let Proxied { mut s, item, root, a, proxy, .. } = proxied_at("proxy-reconnect", 2, 48, Path::to_path_buf);
    let copy = root.join("copy.mov");
    copy_keeping_its_time(&a, &copy);
    s.execute("media.reconnectFullRes", json!({"item": item.0, "path": copy.to_string_lossy(), "force": true})).unwrap();
    assert_eq!(media_file(&s, item), copy.to_string_lossy(), "linked");
    assert_eq!(monitor_width(&s, item), file_width(&s, &proxy), "the proxy is still read");
    assert_eq!((listed_status(&mut s, item), reported_stale(&mut s, item)), (None, false));
    s.execute("media.refreshChanged", json!({})).unwrap();
    edit_in_place(&copy, None);
    assert_eq!(s.execute("media.refreshChanged", json!({})).unwrap()["refreshed"], json!([item.0]));
    assert_stale(&mut s, item, &proxy);
    // a copy of another date
    let Proxied { mut s, item, root, a, proxy, .. } = proxied("proxy-reconnect-dated");
    let copy = root.join("copy.mov");
    std::fs::copy(&a, &copy).unwrap();
    let day = std::time::Duration::from_secs(86_400);
    std::fs::File::options().write(true).open(&copy).unwrap().set_modified(std::time::UNIX_EPOCH + day).unwrap();
    s.execute("media.reconnectFullRes", json!({"item": item.0, "path": copy.to_string_lossy(), "force": true})).unwrap();
    assert_stale(&mut s, item, &proxy);
    // another file
    let Proxied { mut s, item, root: _root, b, proxy, .. } = proxied("proxy-reconnect-other");
    s.execute("media.reconnectFullRes", json!({"item": item.0, "path": b.to_string_lossy(), "force": true})).unwrap();
    assert_eq!(media_file(&s, item), b.to_string_lossy(), "linked");
    assert_stale(&mut s, item, &proxy);
    // the file at its own path, written over in place since it was last read
    let Proxied { mut s, item, root: _root, a, proxy, .. } = proxied_at("proxy-reconnect-same-path", 2, 48, Path::to_path_buf);
    edit_in_place(&a, None);
    s.execute("media.reconnectFullRes", json!({"item": item.0, "path": a.to_string_lossy(), "force": true})).unwrap();
    assert_stale(&mut s, item, &proxy);
    // stale: linked to a copy of the file it reads now, which is still not what the proxy was made from
    let Proxied { mut s, item, root, .. } = stale_after("proxy-reconnect-stale", replace_on_disk);
    let copy = root.join("copy.mov");
    std::fs::copy(media_file(&s, item), &copy).unwrap();
    s.execute("media.reconnectFullRes", json!({"item": item.0, "path": copy.to_string_lossy()})).unwrap();
    assert_eq!(media_file(&s, item), copy.to_string_lossy(), "linked");
    assert_eq!(monitor_width(&s, item), file_width(&s, &copy.to_string_lossy()), "the stale proxy is still not read");
    assert_eq!(listed_status(&mut s, item).as_deref(), Some("proxyStale"));
}

/// An original edited in place where its identity can't see, and read again, has a stale proxy. A
/// copy of the edited file that kept its time, or a hard link to it, carries the edit under another
/// name: reconnected to either, the proxy stays stale. The hard link is made only where the file
/// system has hard links.
#[test]
fn a_copy_or_a_hard_link_of_an_original_edited_in_place_keeps_its_proxy_stale() {
    for hard_link in [false, true] {
        let Proxied { mut s, item, root, a, proxy, .. } = proxied_at("proxy-edited-elsewhere", 2, 48, Path::to_path_buf);
        edit_in_place(&a, None);
        assert_eq!(s.execute("media.refreshChanged", json!({})).unwrap()["refreshed"], json!([item.0]));
        assert!(reported_stale(&mut s, item), "the premise: the edit is seen at the original's path");
        let other = root.join("other.mov");
        if !hard_link {
            copy_keeping_its_time(&a, &other);
        } else if let Err(e) = std::fs::hard_link(&a, &other) {
            assert!(filmcraft_format::atomic::is_unsupported(&e), "a hard link where the file system has them: {e}");
            eprintln!("SKIPPED (the hard link case): this file system has no hard links ({e})");
            continue;
        }
        s.execute("media.reconnectFullRes", json!({"item": item.0, "path": other.to_string_lossy(), "force": true})).unwrap();
        assert_eq!(media_file(&s, item), other.to_string_lossy(), "linked");
        assert_stale(&mut s, item, &proxy);
    }
}

/// A file written over the original that won't open as media (bad bytes, media FilmCraft can't
/// read): the item records what the watcher saw of it all the same, so the proxy made from the old
/// file is stale and the monitors stand down from it, as export already does.
#[test]
fn a_proxy_of_a_file_replaced_by_one_that_wont_open_is_stale() {
    let mut p = proxied("proxy-stale-unreadable");
    let gone = file_width(&p.s, &media_file(&p.s, p.item));
    std::fs::write(&p.a, b"not a movie, and not the file the proxy was made from").unwrap();
    let revision = p.s.revision;
    let key = |s: &Session| s.media.picture_key(&s.project, p.item);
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
}

/// Undoing an edit made before the file was written over brings the project back as it was, but
/// not the file: the proxy made from the old file stays stale.
#[test]
fn undoing_an_edit_made_before_the_file_was_replaced_keeps_its_proxy_stale() {
    stale_after("proxy-stale-undo", |s, item, a, b| {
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
}

/// A look between the link away and the undo drops the path from the watched set; a file written
/// over `a.mov` meanwhile, while no item names it, is the file the item reads again when the undo
/// brings it back. The next look reads it anew (its record's stamp is what it has of the path), so
/// the proxy made from the old file is stale, not current on a record that predates the replacement.
#[test]
fn undoing_a_link_back_to_a_file_written_over_while_no_item_named_it_makes_its_proxy_stale() {
    let Proxied { mut s, item, root: _root, a, b, proxy, .. } = proxied("proxy-stale-undo-back");
    s.execute("media.relink", json!({"item": item.0, "path": b.to_string_lossy(), "force": true})).unwrap();
    // a look with the item away drops a.mov from the watched set, keeping only its read.
    s.execute("media.refreshChanged", json!({})).unwrap();
    std::fs::copy(&b, &a).unwrap();
    s.undo().unwrap();
    assert_eq!(media_file(&s, item), a.to_string_lossy(), "the item reads a.mov again");
    s.execute("media.refreshChanged", json!({})).unwrap();
    assert_stale(&mut s, item, &proxy);
}

/// The file replaced and read again after the project was saved, and the project, still as saved,
/// opened again: the proxy made from the file before is stale in the project opened again too.
#[test]
fn a_proxy_of_a_file_replaced_since_the_project_was_saved_is_stale_when_it_is_opened_again() {
    stale_after("proxy-stale-reopened", |s, item, a, b| {
        let saved = a.with_file_name("p.fcproj").to_string_lossy().into_owned();
        s.execute("file.saveAs", json!({"path": saved})).unwrap();
        replace_on_disk(s, item, a, b);
        s.execute("file.open", json!({"path": saved})).unwrap();
        reads_landed(s);
        assert!(s.project.item(item).unwrap().as_media().unwrap().proxy.is_some(), "the project as saved, with its proxy");
    });
}

/// A proxy stands in for its original while the file is missing. Another file found at its path
/// once the project checks again (here, on an import) is not the file the proxy was made from.
#[test]
fn a_proxy_of_a_missing_file_that_comes_back_as_another_is_stale() {
    stale_after("proxy-stale-came-back", |s, item, a, b| {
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
        reads_landed(s);
    });
}

/// A file written over the original that won't open as media is not a file the project imported or
/// linked: Make Offline, asked to delete the items' files, leaves it on disk.
#[test]
fn make_offline_leaves_a_file_written_over_the_original_that_wont_open() {
    let Proxied { mut s, item, root: _root, a, .. } = proxied("proxy-unreadable-kept");
    std::fs::write(&a, b"not a movie, and not the file the project imported").unwrap();
    s.execute("media.refreshChanged", json!({})).unwrap();
    assert!(reported_stale(&mut s, item), "the proxy is stale");
    let r = s.execute("media.makeOffline", json!({"items": [item.0], "deleteFiles": true})).unwrap();
    assert_eq!(r["deleted"], json!([]), "{r}");
    assert!(a.exists(), "the file the project never imported is still there");
}

/// A proxy attached to an item without a recorded identity (an interchange import, a file that
/// couldn't be read at import) records the item's record of the file all the same, so a link to
/// another file makes it stale. Where the item's last read took the file's identity, that read
/// proves the proxy current until then; where the read has none either, nothing proves what the
/// proxy was made from, and it is stale from the attach. An attach reads nothing: one made while
/// its original is away records the item's record of it alike, with the same result.
#[test]
fn a_proxy_attached_to_an_item_without_an_identity_is_stale_once_linked_to_another_file() {
    for original_away in [false, true] {
        for read_has_identity in [true, false] {
            stale_after("proxy-no-identity", |s, item, a, b| {
                let proxy = s.project.item(item).unwrap().as_media().unwrap().proxy.clone();
                s.execute("media.detachProxies", json!({"items": [item.0]})).unwrap();
                let m = std::sync::Arc::make_mut(&mut s.project).item_mut(item).unwrap().as_media_mut().unwrap();
                m.identity = None;
                if !read_has_identity {
                    m.last_read.as_mut().unwrap().identity = None;
                }
                let away = a.with_extension("away");
                if original_away {
                    std::fs::rename(a, &away).unwrap();
                }
                let Some(MediaRef::File { path: proxy }) = proxy else { panic!("a proxy file is attached") };
                s.execute("media.attachProxies", json!({"item": item.0, "path": proxy})).unwrap();
                if original_away {
                    std::fs::rename(&away, a).unwrap();
                }
                assert!(s.project.item(item).unwrap().as_media().unwrap().proxy_made_from.is_some(), "the proxy records what it was made from");
                assert_eq!(reported_stale(s, item), !read_has_identity, "a read with the file's identity proves the proxy, one without proves nothing");
                s.execute("media.relink", json!({"item": item.0, "path": b.to_string_lossy(), "force": true})).unwrap();
            });
        }
    }
}

/// `a` named through a folder beside it and back (`sub/../a.mov`): the same file, spelled as a
/// project opened again never spells it.
fn through_a_folder(a: &Path) -> PathBuf {
    let sub = a.with_file_name("sub");
    std::fs::create_dir_all(&sub).unwrap();
    sub.join("..").join(a.file_name().unwrap())
}

/// Write over the middle of `file` in place, at its size with its first and last MiB kept (all an
/// identity reads), and date it two seconds after `dated` (now when None), so it is seen as changed
/// whatever the file system's timestamp resolution: its identity can't tell it from the file before.
fn edit_in_place(file: &Path, dated: Option<std::time::SystemTime>) {
    let identity = || crate::relink::identity_of(&crate::FsServices, &file.to_string_lossy()).unwrap();
    let before = identity();
    let mut bytes = std::fs::read(file).unwrap();
    let span = crate::relink::FINGERPRINT_SPAN;
    assert!(bytes.len() > 2 * span + 64, "a file larger than the two MiB an identity reads: {} bytes", bytes.len());
    let middle = bytes.len() / 2;
    for b in &mut bytes[middle..middle + 64] {
        *b = !*b;
    }
    std::fs::write(file, &bytes).unwrap();
    let at = dated.unwrap_or_else(std::time::SystemTime::now) + std::time::Duration::from_secs(2);
    std::fs::File::options().write(true).open(file).unwrap().set_modified(at).unwrap();
    assert_eq!(identity(), before, "the identity can't tell the edited file from the one before");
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
        edit_in_place(&a, dated);
        assert_eq!(s.execute("media.refreshChanged", json!({})).unwrap()["refreshed"], json!([item.0]));
        assert_stale(&mut s, item, &proxy);
        s.execute("file.open", json!({"path": saved})).unwrap();
        reads_landed(&mut s);
        assert!(s.project.item(item).unwrap().as_media().unwrap().proxy.is_some(), "the project as saved, with its proxy");
        if imported_as.contains("..") {
            assert_ne!(media_file(&s, item), imported_as, "opened again, the item names its file another way");
        }
        assert_stale(&mut s, item, &proxy);
    }
}

/// A proxy attaches only to file media, `force` included: there is no file to record for a
/// generator, so the command refuses it rather than answering `attached` to an attach that
/// records nothing. A batch naming one attaches nothing at all, not some of it.
#[test]
fn a_proxy_never_attaches_to_an_item_that_is_not_file_media() {
    let root = temp_root("attach-not-file");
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
}

/// A proxy attached by an older build records nothing it was made from: it is read whatever becomes
/// of the file, as the build that attached it read it.
#[test]
fn a_proxy_attached_by_an_older_build_is_never_stale() {
    let Proxied { mut s, item, root: _root, a, b, proxy, .. } = proxied("proxy-older-build");
    std::sync::Arc::make_mut(&mut s.project).item_mut(item).unwrap().as_media_mut().unwrap().proxy_made_from = None;
    replace_on_disk(&mut s, item, &a, &b);
    assert_eq!(monitor_width(&s, item), file_width(&s, &proxy), "the proxy is still read");
    assert_eq!((listed_status(&mut s, item), reported_stale(&mut s, item)), (None, false));
}

/// A movie written over by bytes that won't open, which the watcher hasn't read (automatic refresh
/// off): Create Proxies makes no proxy from the decoder the monitors still hold of the file as it
/// was, and the job says why.
#[test]
fn create_proxies_makes_no_proxy_of_a_file_that_no_longer_opens() {
    let root = temp_root("proxy-of-unopenable");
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
}

/// A generated proxy records the copy its job encoded, not the item's record as it is when the job's
/// output is applied: an item with no record of its original yet (no read of this build reached it)
/// whose original is gone by then still gets its proxy, which stands in for it, and another file
/// found at its path later is not what the proxy was made from.
#[test]
fn a_generated_proxy_records_what_its_job_encoded_even_when_the_original_is_gone_by_its_end() {
    let root = temp_root("proxy-encoded-origin");
    let (a, b, out) = (root.join("a.mov"), root.join("b.mov"), root.join("a_Proxy.mov"));
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    make_movie(&b, DemoScene::CityNight, W / 2, H / 2, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let item = items[0];
    s.execute("media.refreshChanged", json!({})).unwrap();
    // what the job read and wrote
    let copy = copy_now(&s, item);
    make_movie(&out, DemoScene::Plasma, W / 4, H / 4, 12);
    std::fs::rename(&a, a.with_extension("away")).unwrap();
    std::sync::Arc::make_mut(&mut s.project).item_mut(item).unwrap().as_media_mut().unwrap().last_read = None;
    queue_finished(&mut s, item, crate::proxies::OnDone::AttachProxies, &out, copy);
    crate::proxies::poll(&mut s);
    assert_eq!(s.project.item(item).unwrap().as_media().unwrap().proxy, Some(MediaRef::File { path: out.to_string_lossy().into_owned() }));
    assert!(!reported_stale(&mut s, item), "the proxy stands in for the missing original");
    std::fs::copy(&b, &a).unwrap();
    assert_eq!(s.execute("media.refreshChanged", json!({})).unwrap()["refreshed"], json!([item.0]));
    assert!(reported_stale(&mut s, item), "another file at the path is not what the proxy was made from");
}

/// `out`, a job's output on `item`, encoded from `copy`, which read the file `origin` describes,
/// opened once `s` had seen the reads anew it has been asked for.
fn output_of(s: &Session, item: ItemId, out: &Path, (copy, origin): (SharedSource, FileRecord)) -> crate::proxies::JobOutput {
    crate::proxies::JobOutput {
        item,
        path: out.to_string_lossy().into_owned(),
        duration: copy.info().duration,
        origin,
        reads_opened: s.pending_reads.asked.load(std::sync::atomic::Ordering::Relaxed),
    }
}

/// A job's copy of `item`'s file, opened now.
fn copy_now(s: &Session, item: ItemId) -> (SharedSource, FileRecord) {
    s.media.open_copy(&s.project, item, &*s.services, s.media.last_change()).unwrap()
}

/// `out`, a job's output on `item`, encoded from a copy of the item's file as it is now.
fn job_output(s: &Session, item: ItemId, out: &Path) -> crate::proxies::JobOutput {
    output_of(s, item, out, copy_now(s, item))
}

/// Queue `outputs` of a finished job on `item`, for the next poll to apply as `on_done`, by a job
/// started while the item named the file and length it names now, after every read anew asked for.
fn queue_outputs(s: &mut Session, item: ItemId, on_done: crate::proxies::OnDone, outputs: Vec<crate::proxies::JobOutput>) {
    let started = (item, media_file(s, item), s.project.item(item).unwrap().duration());
    s.media_jobs.push(crate::proxies::PendingJob {
        job: u64::MAX,
        on_done,
        outputs: std::sync::Arc::new(std::sync::Mutex::new(outputs)),
        started_from: vec![started],
        epoch: s.document_epoch,
    });
}

/// [`queue_outputs`] of `out`, encoded from `copy`.
fn queue_finished(
    s: &mut Session,
    item: ItemId,
    on_done: crate::proxies::OnDone,
    out: &Path,
    copy: (filmcraft_media::SharedSource, filmcraft_project::FileRecord),
) {
    queue_outputs(s, item, on_done, vec![output_of(s, item, out, copy)]);
}

/// Put `bytes` at `at` the way an app saving by rename does: a source opened on the file before
/// still reads the file as it was.
fn rename_over(at: &Path, bytes: &[u8]) {
    let incoming = at.with_extension("incoming");
    std::fs::write(&incoming, bytes).unwrap();
    std::fs::rename(&incoming, at).unwrap();
}

/// Code a [`TestFiles`] runs once, at the next reader it opens.
type Hook = std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>;

/// Run what `hook` holds, once, outside its lock, so the code may set another hook.
fn run_hook(hook: &Hook) {
    let then = hook.lock().unwrap().take();
    if let Some(then) = then {
        then();
    }
}

/// The file system, as other apps and the host change it around FilmCraft's reads: it runs
/// `before` and `after` just before and just after the next reader it opens (another app saving
/// over a file the moment FilmCraft opens it), counts the reads of each file's content by the
/// file's name, and stats the file `untimed` names, while it names one, and opens readers of it,
/// without the time it was last written (a host that can't tell).
#[derive(Default)]
struct TestFiles {
    before: Hook,
    after: Hook,
    /// One-file holds from [`Self::hold_reader_named`]: what the next reader of each named file
    /// waits on, and where (`before` or after its open), while other files' readers open freely.
    holds: std::sync::Mutex<std::collections::HashMap<(std::ffi::OsString, bool), (std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
    read: std::sync::Mutex<std::collections::HashMap<String, usize>>,
    untimed: std::sync::Mutex<Option<String>>,
}

impl TestFiles {
    /// How many times content was read from files of `file`'s name.
    fn reads(&self, file: &Path) -> usize {
        self.read.lock().unwrap().get(&*file.file_name().unwrap().to_string_lossy()).copied().unwrap_or(0)
    }

    /// Whether `path` names the file `untimed` names.
    fn is_untimed(&self, path: &str) -> bool {
        self.untimed.lock().unwrap().as_deref() == Some(crate::doc_path::spelled_out(path).as_str())
    }

    fn count(&self, path: &str) {
        let name = Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        *self.read.lock().unwrap().entry(name).or_default() += 1;
    }

    /// Hold the next reader opened, just before it opens or, `opened`, just after, until the
    /// returned sender sends or goes: a job reading the file is under way, but its read hasn't
    /// landed. The returned receiver hears when the reader is reached.
    fn hold_next_reader(&self, opened: bool) -> (std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>) {
        let ((release, held), (reached, at)) = (std::sync::mpsc::channel(), std::sync::mpsc::channel());
        let hold: Box<dyn FnOnce() + Send> = Box::new(move || {
            let _ = reached.send(());
            let _ = held.recv_timeout(std::time::Duration::from_secs(60));
        });
        *if opened { &self.after } else { &self.before }.lock().unwrap() = Some(hold);
        (release, at)
    }

    /// [`Self::hold_next_reader`] for one file: the next reader opened of the file named `name`
    /// waits (the others open freely) as that hold does. The receiver hears when it's reached.
    fn hold_reader_named(&self, name: &Path, opened: bool) -> (std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>) {
        let (release, held) = std::sync::mpsc::channel();
        let (reached, at) = std::sync::mpsc::channel();
        self.holds.lock().unwrap().insert((name.file_name().unwrap().to_os_string(), opened), (reached, held));
        (release, at)
    }

    /// Wait out the [`Self::hold_reader_named`] armed for this opening of `path`, if one is.
    fn hold_named(&self, path: &str, opened: bool) {
        let waiting = Path::new(path).file_name().map(|n| (n.to_os_string(), opened)).and_then(|key| self.holds.lock().unwrap().remove(&key));
        if let Some((reached, held)) = waiting {
            let _ = reached.send(());
            let _ = held.recv_timeout(std::time::Duration::from_secs(60));
        }
    }
}

/// A reader that can't tell when its file was last written.
struct Untimed(filmcraft_media::SharedReader);

impl filmcraft_media::ByteReader for Untimed {
    fn len(&self) -> u64 {
        self.0.len()
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        self.0.read_at(offset, buf)
    }
}

impl crate::Services for TestFiles {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        self.count(path);
        crate::FsServices.read_file(path)
    }
    fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        crate::FsServices.write_file(path, data)
    }
    fn file_size(&self, path: &str) -> std::io::Result<u64> {
        crate::FsServices.file_size(path)
    }
    fn file_stamp(&self, path: &str) -> std::io::Result<Option<filmcraft_project::FileStamp>> {
        Ok(crate::FsServices.file_stamp(path)?.filter(|_| !self.is_untimed(path)))
    }
    fn read_range(&self, path: &str, offset: u64, len: usize) -> std::io::Result<Vec<u8>> {
        self.count(path);
        crate::FsServices.read_range(path, offset, len)
    }
    fn reader(&self, path: &str) -> Option<std::io::Result<filmcraft_media::SharedReader>> {
        run_hook(&self.before);
        self.hold_named(path, false);
        self.count(path);
        let opened = crate::FsServices.reader(path);
        run_hook(&self.after);
        self.hold_named(path, true);
        if !self.is_untimed(path) {
            return opened;
        }
        Some(opened?.map(|r| -> filmcraft_media::SharedReader { std::sync::Arc::new(Untimed(r)) }))
    }
}

/// A job's copy records the file it opened, not the one the path named around the open: another
/// movie put at the path between the job following it and opening it, or just after the open,
/// with the first put back as it was before the job ends. The copy's record describes the movie
/// the copy reads, so a proxy is attached only when that is the first.
#[test]
fn a_copy_records_the_file_it_opened_whatever_its_path_names_before_or_after() {
    for swapped_after_the_open in [false, true] {
        let root = temp_root("proxy-copy-swapped");
        let (a, b, out) = (root.join("a.mov"), root.join("b.mov"), root.join("a_Proxy.mov"));
        make_movie(&a, DemoScene::Aurora, W, H, 12);
        make_movie(&b, DemoScene::CityNight, W / 2, H / 2, 12);
        make_movie(&out, DemoScene::Plasma, W / 4, H / 4, 12);
        let (mut s, items, _) = session_with(&[&a]);
        let item = items[0];
        let away = a.with_extension("away");
        let (at, other, first) = (a.clone(), std::fs::read(&b).unwrap(), away.clone());
        let swap: Box<dyn FnOnce() + Send> = Box::new(move || {
            std::fs::rename(&at, &first).unwrap();
            rename_over(&at, &other);
        });
        let services = TestFiles::default();
        if swapped_after_the_open {
            *services.after.lock().unwrap() = Some(swap);
        } else {
            crate::media_pool::set_seam(&crate::media_pool::BEFORE_COPY_OPENS, swap);
        }
        let (a_width, b_width) = (file_width(&s, &a.to_string_lossy()), file_width(&s, &b.to_string_lossy()));
        let identity = |path: &Path| crate::relink::identity_of(&*s.services, &path.to_string_lossy()).unwrap();
        let (a_identity, b_identity) = (identity(&a), identity(&b));
        let copy = s.media.open_copy(&s.project, item, &services, s.media.last_change()).unwrap();
        let (read, recorded) = (copy.0.info().video.as_ref().unwrap().width, copy.1.identity);
        let (expected, expected_identity) = if swapped_after_the_open { (a_width, a_identity) } else { (b_width, b_identity) };
        assert_eq!((read, recorded), (expected, Some(expected_identity)), "the swap after the open: {swapped_after_the_open}");
        std::fs::rename(&away, &a).unwrap();
        queue_finished(&mut s, item, crate::proxies::OnDone::AttachProxies, &out, copy);
        crate::proxies::poll(&mut s);
        let proxy = &s.project.item(item).unwrap().as_media().unwrap().proxy;
        assert_eq!(proxy.is_some(), swapped_after_the_open, "a proxy is attached only as a copy of the first movie: {proxy:?}");
    }
}

/// A file renamed over by bytes that won't open: the item stops reading the file it was through
/// the source still holding it open, and reads the file as it is (the slate) until a movie is
/// there again, which the watcher then reads.
#[test]
fn a_file_renamed_over_by_one_that_wont_open_is_not_read_through_its_old_source() {
    let Proxied { mut s, item, root: _root, a, b, proxy, .. } = proxied("proxy-renamed-over-unreadable");
    rename_over(&a, b"not a movie, and not the file the item's source holds open");
    assert_eq!(s.execute("media.refreshChanged", json!({})).unwrap()["refreshed"], json!([]), "the file won't open");
    assert!(reported_stale(&mut s, item), "the proxy is stale");
    assert!(s.source(item).unwrap().is_offline_slate(), "the item reads the file as it is, not as its old source still holds it");
    rename_over(&a, &std::fs::read(&b).unwrap());
    assert_eq!(s.execute("media.refreshChanged", json!({})).unwrap()["refreshed"], json!([item.0]));
    assert_stale(&mut s, item, &proxy);
}

/// A copy written to disk alone (Create Proxies without attaching) is the job's whole product:
/// its original changing before the job's end, and read again, is no reason to refuse it.
#[test]
fn a_copy_written_to_disk_alone_is_not_refused_when_its_original_changed() {
    let Proxied { mut s, item, root, a, b, .. } = proxied("proxy-disk-only");
    let copy = copy_now(&s, item);
    rename_over(&a, &std::fs::read(&b).unwrap());
    assert_eq!(s.execute("media.refreshChanged", json!({})).unwrap()["refreshed"], json!([item.0]));
    let out = root.join("a_Proxy.mov");
    make_movie(&out, DemoScene::Plasma, W / 4, H / 4, 12);
    queue_finished(&mut s, item, crate::proxies::OnDone::Nothing, &out, copy);
    s.drain_events();
    crate::proxies::poll(&mut s);
    let errors: Vec<_> = s.drain_events().into_iter().filter(|e| matches!(e, crate::Event::Toast { error: true, .. })).collect();
    assert!(errors.is_empty(), "{errors:?}");
}

/// A stale proxy made current by attaching it again, then stale again by undoing that: no source
/// changes with the undo, yet the item's pictures are keyed apart from the proxy's, so none cached
/// from the proxy stands for the original the monitors read after it.
#[test]
fn undoing_an_attach_that_made_a_proxy_current_keys_the_pictures_apart_from_the_proxy() {
    let Proxied { mut s, item, root: _root, a, b, proxy, .. } = proxied("proxy-stale-by-undo");
    rename_over(&a, &std::fs::read(&b).unwrap());
    s.execute("media.refreshChanged", json!({})).unwrap();
    assert!(reported_stale(&mut s, item), "made from the file before it was replaced");
    s.execute("media.attachProxies", json!({"item": item.0, "path": proxy})).unwrap();
    assert!(!reported_stale(&mut s, item), "attached again, made from the file as it is now");
    let key = |s: &Session| s.media.picture_key(&s.project, item);
    let read_from_the_proxy = key(&s);
    s.execute("edit.undo", json!({})).unwrap();
    assert_stale(&mut s, item, &proxy);
    assert_ne!(key(&s), read_from_the_proxy, "no picture cached from the proxy stands for the original read now");
}

/// A job that read one item's file twice (the item named twice, its file written over between the
/// two reads) has two outputs made from two files. Each is checked against the copy it was encoded
/// from: the one made from the file the item records attaches, and the other is never attached in
/// its name, whichever of the two the item records. An item no read of this build reached is
/// recorded by the identity import took, which only the first copy has.
#[test]
fn each_output_of_a_job_is_checked_against_the_copy_it_was_encoded_from() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Item {
        NotReadAgain,
        ReadAgain,
        Unrecorded,
    }
    for case in [Item::NotReadAgain, Item::ReadAgain, Item::Unrecorded] {
        let Proxied { mut s, item, root, a, b, .. } = proxied("proxy-two-outputs");
        let first = job_output(&s, item, &root.join("a_Proxy.mov"));
        rename_over(&a, &std::fs::read(&b).unwrap());
        let second = job_output(&s, item, &root.join("a_Proxy_1.mov"));
        for out in [&first, &second] {
            make_movie(Path::new(&out.path), DemoScene::Plasma, W / 4, H / 4, 12);
        }
        match case {
            Item::NotReadAgain => {}
            Item::ReadAgain => assert_eq!(s.execute("media.refreshChanged", json!({})).unwrap()["refreshed"], json!([item.0])),
            Item::Unrecorded => std::sync::Arc::make_mut(&mut s.project).item_mut(item).unwrap().as_media_mut().unwrap().last_read = None,
        }
        let kept = if case == Item::ReadAgain { &second } else { &first };
        queue_outputs(&mut s, item, crate::proxies::OnDone::AttachProxies, vec![first.clone(), second.clone()]);
        crate::proxies::poll(&mut s);
        let m = s.project.item(item).unwrap().as_media().unwrap();
        assert_eq!(m.proxy, Some(MediaRef::File { path: kept.path.clone() }), "{case:?}");
        assert_eq!(m.proxy_made_from.as_ref(), Some(&kept.origin), "{case:?}");
        assert!(!reported_stale(&mut s, item));
    }
}

/// Two outputs of one job that the records both prove to be the item's file (an item no read of
/// this build reached, recorded by the identity import took, its file edited in place between the
/// two copies where its identity can't see) both attach in turn, and the proxy left records the copy
/// it was encoded from, not the other's.
#[test]
fn each_output_of_a_job_attaches_with_the_record_of_its_own_copy() {
    let Proxied { mut s, item, root, a, .. } = proxied_at("proxy-two-copies", 2, 48, Path::to_path_buf);
    std::sync::Arc::make_mut(&mut s.project).item_mut(item).unwrap().as_media_mut().unwrap().last_read = None;
    let first = job_output(&s, item, &root.join("a_Proxy.mov"));
    edit_in_place(&a, None);
    let second = job_output(&s, item, &root.join("a_Proxy_1.mov"));
    for out in [&first, &second] {
        make_movie(Path::new(&out.path), DemoScene::Plasma, W / 4, H / 4, 48);
    }
    assert_ne!(first.origin, second.origin, "two reads of the file, a stamp apart");
    queue_outputs(&mut s, item, crate::proxies::OnDone::AttachProxies, vec![first, second.clone()]);
    crate::proxies::poll(&mut s);
    let m = s.project.item(item).unwrap().as_media().unwrap();
    assert_eq!(m.proxy, Some(MediaRef::File { path: second.path.clone() }));
    assert_eq!(m.proxy_made_from.as_ref(), Some(&second.origin), "made from its own copy");
}

/// An import's read of a file is the latest at its path, and it is the imported item's: another
/// item on the file keeps its own record and source until FilmCraft reads the file for it. With the
/// item's file written over and imported again before the watcher first looked at it, the
/// watcher's first look reads the file again for the item imported before, whose own record no
/// longer matches the file; and an undo of the import gives that item the newer read, so it lets go
/// of the source opened from the old file. Either way it reads the new file, and its proxy is
/// stale.
#[test]
fn an_import_of_a_file_written_over_leaves_no_item_on_it_reading_the_old_file() {
    for undo in [false, true] {
        let Proxied { mut s, item, root: _root, a, b, proxy, .. } = proxied_unwatched("proxy-imported-again", 1, 12, Path::to_path_buf);
        rename_over(&a, &std::fs::read(&b).unwrap());
        s.execute("file.import", json!({"paths": [a.to_string_lossy()]})).unwrap();
        assert_eq!(monitor_width(&s, item), file_width(&s, &proxy), "the premise: the item imported before keeps its record until its file is read for it");
        if undo {
            s.undo().unwrap();
        } else {
            let refreshed = s.execute("media.refreshChanged", json!({})).unwrap()["refreshed"].clone();
            assert!(refreshed.as_array().unwrap().contains(&json!(item.0)), "the first look reads it again: {refreshed}");
        }
        assert_stale(&mut s, item, &proxy);
    }
}

/// Reconnect Full Resolution Media decides from the project's records alone whether a proxy was
/// made from the item's original. A stale proxy stays stale on a copy of the file the item reads,
/// even once that file is gone and nothing can be read of it; a proxy of an item no read of this
/// build reached keeps what it was made from on another file.
#[test]
fn reconnecting_decides_from_the_records_whatever_can_be_read_of_the_previous_original() {
    let Proxied { mut s, item, root, b, proxy, .. } = stale_after("proxy-reconnect-gone", |s, item, _, b| {
        s.execute("media.relink", json!({"item": item.0, "path": b.to_string_lossy(), "force": true})).unwrap();
    });
    let copy = root.join("copy.mov");
    std::fs::copy(&b, &copy).unwrap();
    std::fs::rename(&b, b.with_extension("away")).unwrap();
    s.execute("media.findMissing", json!({})).unwrap();
    assert!(s.offline.missing.contains(&item), "the file the item reads is gone");
    s.execute("media.reconnectFullRes", json!({"item": item.0, "path": copy.to_string_lossy()})).unwrap();
    assert_eq!(media_file(&s, item), copy.to_string_lossy(), "linked");
    assert_stale(&mut s, item, &proxy);
    // no read of this build: the item is recorded by the identity import took, which the new file
    // doesn't have, so what the proxy was made from is kept
    let Proxied { mut s, item, root: _root, b, proxy, .. } = proxied("proxy-reconnect-unknown");
    let made_from = s.project.item(item).unwrap().as_media().unwrap().proxy_made_from.clone();
    std::sync::Arc::make_mut(&mut s.project).item_mut(item).unwrap().as_media_mut().unwrap().last_read = None;
    s.execute("media.reconnectFullRes", json!({"item": item.0, "path": b.to_string_lossy(), "force": true})).unwrap();
    assert_eq!(s.project.item(item).unwrap().as_media().unwrap().proxy_made_from, made_from, "what the proxy was made from is kept");
    assert_stale(&mut s, item, &proxy);
}

/// A link records the candidate it opened, whatever its path names by the time the link is made:
/// another file renamed over the candidate between its open and the link is neither the item's
/// record of its original nor what its proxy is now made from.
#[test]
fn a_link_records_the_candidate_it_opened_whatever_its_path_names_by_the_link() {
    let Proxied { mut s, item, root, a, b, .. } = proxied("proxy-reconnect-swapped");
    let candidate = root.join("c.mov");
    copy_keeping_its_time(&a, &candidate);
    let identity = |s: &Session| crate::relink::identity_of(&*s.services, &candidate.to_string_lossy()).unwrap();
    let opened = identity(&s);
    let (at, other) = (candidate.clone(), std::fs::read(&b).unwrap());
    crate::media_pool::set_seam(&crate::relink::CANDIDATE_OPENED, move || rename_over(&at, &other));
    s.execute("media.reconnectFullRes", json!({"item": item.0, "path": candidate.to_string_lossy(), "force": true})).unwrap();
    assert!(crate::relink::CANDIDATE_OPENED.with(|seam| seam.borrow().is_none()), "another file was put at the path between the open and the link");
    assert_ne!(identity(&s), opened, "the path names another file now");
    let m = s.project.item(item).unwrap().as_media().unwrap();
    assert_eq!(m.identity, Some(opened), "the item records the file it opened");
    assert_eq!(m.last_read.as_ref().and_then(|read| read.identity), Some(opened), "as its last read");
    assert_eq!(m.proxy_made_from, m.last_read, "and its proxy, current on the copy it opened, as made from it");
}

/// A transcode takes its item's place only when the project's records prove it is a copy of the
/// very file the item records: one whose item records no identity at all (an older build's item no
/// read of this build reached) is refused. One whose item no read of this build reached is that
/// copy by the identity import took, and so is one whose original went missing while it ran, as
/// nothing read it since: it is linked.
#[test]
fn a_transcode_takes_its_items_place_only_when_the_records_say_it_is_a_copy_of_its_file() {
    let root = temp_root("proxy-transcode");
    let (a, out) = (root.join("a.mov"), root.join("a_transcoded.mov"));
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    make_movie(&out, DemoScene::Aurora, W, H, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let item = items[0];
    let transcoded = job_output(&s, item, &out);
    let recorded = s.project.clone();
    let unread = |s: &mut Session| std::sync::Arc::make_mut(&mut s.project).item_mut(item).unwrap().as_media_mut().unwrap().last_read = None;
    unread(&mut s);
    std::sync::Arc::make_mut(&mut s.project).item_mut(item).unwrap().as_media_mut().unwrap().identity = None;
    queue_outputs(&mut s, item, crate::proxies::OnDone::ReplaceMedia, vec![transcoded.clone()]);
    crate::proxies::poll(&mut s);
    assert_eq!(media_file(&s, item), a.to_string_lossy(), "not known to be a copy of the item's file: not linked");
    s.project = recorded.clone();
    unread(&mut s);
    queue_outputs(&mut s, item, crate::proxies::OnDone::ReplaceMedia, vec![transcoded.clone()]);
    crate::proxies::poll(&mut s);
    assert_eq!(media_file(&s, item), out.to_string_lossy(), "a copy by the identity import took: linked");
    s.project = recorded;
    std::sync::Arc::make_mut(&mut s.project).item_mut(item).unwrap().as_media_mut().unwrap().identity = None;
    std::fs::rename(&a, a.with_extension("away")).unwrap();
    queue_outputs(&mut s, item, crate::proxies::OnDone::ReplaceMedia, vec![transcoded]);
    crate::proxies::poll(&mut s);
    assert_eq!(media_file(&s, item), out.to_string_lossy(), "a copy of the file the item records, gone since, takes its place");
}

/// A history change gives each item the latest read of the file at the path it names, whichever
/// edit or look made it: linked away from its file and back, the file written over and read again
/// (by the watcher after the link back, or by the link back itself), undoing both links never
/// brings back the record of the file as it was before, so the proxy made from that stays stale.
#[test]
fn undoing_links_away_and_back_keeps_the_latest_read_of_each_file() {
    for read_by_the_link in [false, true] {
        stale_after("proxy-stale-undo-links", |s, item, a, b| {
            let link = |s: &mut Session, to: &Path| {
                s.execute("media.relink", json!({"item": item.0, "path": to.to_string_lossy(), "force": true})).unwrap();
            };
            link(s, b);
            if read_by_the_link {
                std::fs::copy(b, a).unwrap();
                link(s, a);
            } else {
                link(s, a);
                assert!(!reported_stale(s, item), "linked back to the file it was made from");
                replace_on_disk(s, item, a, b);
            }
            for back_to in [b, a] {
                s.undo().unwrap();
                assert_eq!(media_file(s, item), back_to.to_string_lossy(), "the link undone");
            }
        });
    }
}

/// Opening a project forgets what was read for the project open before it: no history change in
/// the project opened brings back a read made for the other, here of a file since put back as it
/// was, time and all. Nor does the open itself, where the project opened has no read of its own
/// to take instead: an item no read of this build reached, its file missing at the open.
#[test]
fn a_project_opened_takes_back_no_read_made_for_the_project_before() {
    for unread_and_missing in [false, true] {
        let Proxied { mut s, item, root, a, .. } = proxied("proxy-reads-forgotten");
        if unread_and_missing {
            std::sync::Arc::make_mut(&mut s.project).item_mut(item).unwrap().as_media_mut().unwrap().last_read = None;
        }
        let saved = root.join("p.fcproj").to_string_lossy().into_owned();
        s.execute("file.saveAs", json!({"path": saved})).unwrap();
        let (bytes, modified) = (std::fs::read(&a).unwrap(), std::fs::metadata(&a).unwrap().modified().unwrap());
        std::fs::write(&a, b"not a movie, read while the first project is open").unwrap();
        s.execute("media.refreshChanged", json!({})).unwrap();
        assert!(reported_stale(&mut s, item));
        std::fs::write(&a, &bytes).unwrap();
        std::fs::File::options().write(true).open(&a).unwrap().set_modified(modified).unwrap();
        if unread_and_missing {
            std::fs::rename(&a, a.with_extension("away")).unwrap();
        }
        s.execute("file.open", json!({"path": saved})).unwrap();
        assert!(!reported_stale(&mut s, item), "the file as the project saved it");
        let seq = s.state.active_sequence.unwrap();
        s.edit("Rename", |p, _| {
            p.item_mut(seq).unwrap().name = "renamed".into();
            Ok(())
        })
        .unwrap();
        s.undo().unwrap();
        assert!(!reported_stale(&mut s, item), "no read of the project before comes back");
    }
}

/// A project saved with its proxy, its folder copied elsewhere and opened there without the first:
/// a job reads whole each file whose record a proxy needs at a new path, and until its read lands
/// the proxy proves nothing, so the original plays. A copy of the original that kept its time is
/// the file the proxy was made from, current once read, and an edit of it in place later, which
/// its identity can't see, makes the proxy stale; a copy of another date proves nothing, and one
/// written over by another file is another file, also at the original's size and time: the proxy
/// is stale on each, also once read. A copy written over while the job reads it is read again by
/// the watcher, and the job's read, older, takes the place of neither that read nor the item's
/// record, also through an undo.
#[test]
fn a_proxy_of_a_moved_original_is_current_only_on_a_copy_that_kept_its_time() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Copied {
        KeptItsTime,
        OfAnotherDate,
        WrittenOver,
        WrittenOverAtItsSizeAndTime,
        WrittenOverWhileRead,
    }
    for copied in [Copied::KeptItsTime, Copied::OfAnotherDate, Copied::WrittenOver, Copied::WrittenOverAtItsSizeAndTime, Copied::WrittenOverWhileRead] {
        let Proxied { mut s, item, root, a, b, proxy, .. } = proxied_at("proxy-moved-project", 2, 48, Path::to_path_buf);
        let saved = root.join("p.fcproj");
        s.execute("file.saveAs", json!({"path": saved.to_string_lossy()})).unwrap();
        let moved = temp_root("proxy-moved-project-there");
        for file in [&saved, &a, Path::new(&proxy)] {
            copy_keeping_its_time(file, &moved.join(file.file_name().unwrap()));
        }
        std::fs::rename(&a, a.with_extension("away")).unwrap();
        let copy = moved.join("a.mov");
        match copied {
            Copied::KeptItsTime | Copied::WrittenOverWhileRead => {}
            Copied::OfAnotherDate => {
                let day = std::time::Duration::from_secs(86_400);
                std::fs::File::options().write(true).open(&copy).unwrap().set_modified(std::time::UNIX_EPOCH + day).unwrap();
            }
            Copied::WrittenOver => {
                std::fs::copy(&b, &copy).unwrap();
            }
            Copied::WrittenOverAtItsSizeAndTime => another_at_its_size_and_time(&copy),
        }
        let files = std::sync::Arc::new(TestFiles::default());
        let (release, reached) = files.hold_next_reader(copied == Copied::WrittenOverWhileRead);
        let mut t = Session::new(files.clone());
        t.execute("media.toggleProxies", json!({"enabled": true})).unwrap();
        t.execute("file.open", json!({"path": moved.join("p.fcproj").to_string_lossy()})).unwrap();
        reached.recv_timeout(std::time::Duration::from_secs(60)).expect("a job reads the copy");
        assert_eq!(crate::doc_path::spelled_out(&media_file(&t, item)), crate::doc_path::spelled_out(&copy.to_string_lossy()), "the item names the copy");
        // until the job's read lands, the proxy proves nothing
        assert_stale(&mut t, item, &proxy);
        if copied == Copied::WrittenOverWhileRead {
            rename_over(&copy, &std::fs::read(&b).unwrap());
            assert_eq!(t.execute("media.refreshChanged", json!({})).unwrap()["refreshed"], json!([item.0]), "the watcher reads the other movie");
        }
        release.send(()).unwrap();
        reads_landed(&mut t);
        if copied == Copied::WrittenOverWhileRead {
            assert_stale(&mut t, item, &proxy);
            let seq = t.state.active_sequence.unwrap();
            t.edit("Rename", |p, _| {
                p.item_mut(seq).unwrap().name = "renamed".into();
                Ok(())
            })
            .unwrap();
            t.undo().unwrap();
        }
        if copied == Copied::KeptItsTime {
            assert_eq!((listed_status(&mut t, item), reported_stale(&mut t, item)), (None, false), "the copy that kept its time");
            assert_eq!(monitor_width(&t, item), file_width(&t, &proxy), "the proxy is read once its original is");
            t.execute("media.refreshChanged", json!({})).unwrap();
            edit_in_place(&copy, None);
            assert_eq!(t.execute("media.refreshChanged", json!({})).unwrap()["refreshed"], json!([item.0]));
        }
        assert_stale(&mut t, item, &proxy);
    }
}

/// A proxy job's copy opens the file a symbolic link on its item's path names when the path is
/// resolved, and its record names that file, whatever the link names by the open or by the time
/// the record is taken: so the proxy is made from that file, and an edit of it in place that its
/// identity can't see makes it stale. A link that names no file when the path is resolved is
/// opened as given, and the record keeps that name, never the file the link names after the open.
#[cfg(unix)]
#[test]
fn a_copy_through_a_link_retargeted_at_its_open_records_the_file_it_opened() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Retargeted {
        /// to the other movie just after the open
        After,
        /// to the other movie just before the open, once the path is resolved
        Before,
        /// to no file before the path is resolved, to the first movie just before the open and
        /// to the other just after it
        FromNoFile,
    }
    for retargeted in [Retargeted::After, Retargeted::Before, Retargeted::FromNoFile] {
        let root = temp_root("proxy-copy-link");
        let (a, b, link, out) = (root.join("a.mov"), root.join("b.mov"), root.join("link.mov"), root.join("a_Proxy.mov"));
        make_movie(&a, DemoScene::Aurora, 2 * W, 2 * H, 48);
        make_movie(&b, DemoScene::CityNight, W / 2, H / 2, 48);
        make_movie(&out, DemoScene::Plasma, W / 4, H / 4, 48);
        std::os::unix::fs::symlink(&a, &link).unwrap();
        let (mut s, items, _) = session_with(&[&link]);
        let item = items[0];
        s.execute("media.refreshChanged", json!({})).unwrap();
        let retarget = |to: &Path| {
            std::fs::remove_file(&link).unwrap();
            std::os::unix::fs::symlink(to, &link).unwrap();
        };
        let to = |target: &Path| -> Box<dyn FnOnce() + Send> {
            let (target, link) = (target.to_path_buf(), link.clone());
            Box::new(move || {
                std::fs::remove_file(&link).unwrap();
                std::os::unix::fs::symlink(&target, &link).unwrap();
            })
        };
        let services = TestFiles::default();
        match retargeted {
            Retargeted::After => *services.after.lock().unwrap() = Some(to(&b)),
            Retargeted::Before => *services.before.lock().unwrap() = Some(to(&b)),
            Retargeted::FromNoFile => {
                retarget(&root.join("no file"));
                *services.before.lock().unwrap() = Some(to(&a));
                *services.after.lock().unwrap() = Some(to(&b));
            }
        }
        let copy = s.media.open_copy(&s.project, item, &services, s.media.last_change()).unwrap();
        assert!(services.before.lock().unwrap().is_none() && services.after.lock().unwrap().is_none(), "the link was retargeted at the open");
        let opened = if retargeted == Retargeted::FromNoFile { media_file(&s, item) } else { crate::doc_path::spelled_out(&a.to_string_lossy()) };
        assert_eq!(copy.1.file, opened, "the record names the file the copy opened, as it named it ({retargeted:?})");
        assert_eq!(copy.1.identity, crate::relink::identity_of(&crate::FsServices, &a.to_string_lossy()).ok(), "the copy read that file");
        retarget(&a);
        queue_finished(&mut s, item, crate::proxies::OnDone::AttachProxies, &out, copy);
        crate::proxies::poll(&mut s);
        assert!(s.project.item(item).unwrap().as_media().unwrap().proxy.is_some(), "made from the file the item reads");
        assert!(!reported_stale(&mut s, item));
        edit_in_place(&a, None);
        assert_eq!(s.execute("media.refreshChanged", json!({})).unwrap()["refreshed"], json!([item.0]));
        assert!(reported_stale(&mut s, item), "the file it was made from, edited in place");
    }
}

/// A proxy attached by hand to an item no read of this build reached (its project saved by an older
/// build) while its original is missing records the original by what the project saved of it: the
/// path and the identity import took. It stands in for the missing file, and is stale once the item
/// is linked to another file.
#[test]
fn a_proxy_attached_while_its_original_is_missing_is_stale_once_linked_to_another_file() {
    let Proxied { mut s, item, root: _root, a, b, proxy, .. } = proxied("proxy-attached-missing");
    s.execute("media.detachProxies", json!({"items": [item.0]})).unwrap();
    std::sync::Arc::make_mut(&mut s.project).item_mut(item).unwrap().as_media_mut().unwrap().last_read = None;
    std::fs::rename(&a, a.with_extension("away")).unwrap();
    s.execute("media.findMissing", json!({})).unwrap();
    assert!(s.offline.missing.contains(&item), "missing");
    s.execute("media.attachProxies", json!({"item": item.0, "path": proxy})).unwrap();
    assert_eq!(monitor_width(&s, item), file_width(&s, &proxy), "the proxy stands in for the missing file");
    assert!(!reported_stale(&mut s, item));
    s.execute("media.relink", json!({"item": item.0, "path": b.to_string_lossy(), "force": true})).unwrap();
    assert_stale(&mut s, item, &proxy);
}

/// Another file of the size and modification time of the one a proxy was made from, with other
/// bytes, is not that file: linked to it, the proxy is stale.
#[test]
fn a_proxy_is_stale_on_another_file_of_the_same_size_and_time() {
    let Proxied { mut s, item, root, a, .. } = proxied("proxy-same-stamp");
    let twin = root.join("twin.mov");
    let mut bytes = std::fs::read(&a).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle] = !bytes[middle];
    std::fs::write(&twin, &bytes).unwrap();
    let modified = std::fs::metadata(&a).unwrap().modified().unwrap();
    std::fs::File::options().write(true).open(&twin).unwrap().set_modified(modified).unwrap();
    let stamp = |f: &Path| std::fs::metadata(f).map(|m| (m.len(), m.modified().unwrap())).unwrap();
    assert_eq!(stamp(&twin), stamp(&a), "the same size and time");
    let identity = |f: &Path| crate::relink::identity_of(&*s.services, &f.to_string_lossy()).unwrap();
    assert_ne!(identity(&twin), identity(&a), "other bytes");
    s.execute("media.relink", json!({"item": item.0, "path": twin.to_string_lossy(), "force": true})).unwrap();
    assert_eq!(listed_status(&mut s, item).as_deref(), Some("proxyStale"));
    assert!(reported_stale(&mut s, item));
}

/// Collect Files takes a proxy along with its original as the original is on disk, and only while
/// its copy is provably that file. Calculate lists and counts a proxy by a read of the original
/// now, whatever the project last read of it (automatic refresh off): not after another file was
/// put there unseen, and again once the original is back after the project read another, nor on a
/// read that can't tell the file's time, which the job's check would refuse too. The job
/// takes a listed proxy along only where the original stayed that read across the copy, both its
/// stamps known, and the copy is that file. An edit of the original during the copy, which its
/// identity can't see (also where the proxy's record keeps no stamp), a read before or after the
/// copy that can't tell the file's time, or another file copied in its place with the original put
/// back after, leaves the proxy behind, and the job says so, and why. A proxy taken along is a
/// file in the collected folder, online and current on the original's copy, also of an original
/// no one may write to (unix), as archived footage often is.
#[test]
fn collect_files_takes_a_proxy_along_only_while_it_is_current() {
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    enum Case {
        Unchanged,
        EditedAndReadAgain,
        ReplacedUnseen,
        BackAfterAReplacementWasRead,
        EditedWhileCopied,
        EditedWhileCopiedWithNoStampMadeFrom,
        UntimedBeforeTheCopy,
        UntimedAfterTheCopy,
        UntimedFromCalculate,
        AnotherCopiedInItsPlace,
    }
    use Case::*;
    let mut said = std::collections::HashMap::new();
    for case in [
        Unchanged,
        EditedAndReadAgain,
        ReplacedUnseen,
        BackAfterAReplacementWasRead,
        EditedWhileCopied,
        EditedWhileCopiedWithNoStampMadeFrom,
        UntimedBeforeTheCopy,
        UntimedAfterTheCopy,
        UntimedFromCalculate,
        AnotherCopiedInItsPlace,
    ] {
        let Proxied { mut s, item, root, a, b, .. } = proxied_at("proxy-collect", 2, 48, Path::to_path_buf);
        let files = std::sync::Arc::new(TestFiles::default());
        s.services = files.clone();
        let original = crate::doc_path::spelled_out(&a.to_string_lossy());
        let (away, other) = (a.with_extension("away"), std::fs::read(&b).unwrap());
        let (at, back) = (a.clone(), away.clone());
        let in_job = |run: Box<dyn FnOnce()>| crate::media_pool::set_seam(&crate::project_manager::BEFORE_COLLECT_COPIES, run);
        match case {
            Unchanged => {
                #[cfg(unix)]
                std::fs::set_permissions(&a, std::os::unix::fs::PermissionsExt::from_mode(0o444)).unwrap();
            }
            UntimedBeforeTheCopy => {}
            UntimedFromCalculate => *files.untimed.lock().unwrap() = Some(original.clone()),
            EditedAndReadAgain => {
                edit_in_place(&a, None);
                assert_eq!(s.execute("media.refreshChanged", json!({})).unwrap()["refreshed"], json!([item.0]));
                assert!(reported_stale(&mut s, item), "the premise: the edit is read");
            }
            ReplacedUnseen => rename_over(&a, &other),
            BackAfterAReplacementWasRead => {
                std::fs::rename(&a, &away).unwrap();
                rename_over(&a, &other);
                assert_eq!(s.execute("media.refreshChanged", json!({})).unwrap()["refreshed"], json!([item.0]));
                assert!(reported_stale(&mut s, item), "the premise: the project read the other file");
                std::fs::rename(&away, &a).unwrap();
            }
            EditedWhileCopied | EditedWhileCopiedWithNoStampMadeFrom => {
                if case == EditedWhileCopiedWithNoStampMadeFrom {
                    let m = std::sync::Arc::make_mut(&mut s.project).item_mut(item).unwrap().as_media_mut().unwrap();
                    m.proxy_made_from.as_mut().unwrap().stamp = None;
                    assert!(!reported_stale(&mut s, item), "the premise: current by its identity");
                }
                in_job(Box::new(move || edit_in_place(&at, None)));
            }
            UntimedAfterTheCopy => {
                let (files, original) = (files.clone(), original.clone());
                in_job(Box::new(move || *files.untimed.lock().unwrap() = Some(original)));
            }
            AnotherCopiedInItsPlace => {
                let files = files.clone();
                in_job(Box::new(move || {
                    std::fs::rename(&at, &back).unwrap();
                    rename_over(&at, &other);
                    // the original back once the copy is made, at its time: the job reads the copy first
                    *files.after.lock().unwrap() = Some(Box::new(move || std::fs::rename(&back, &at).unwrap()));
                }));
            }
        }
        let dest = root.join("Collected");
        let mut estimate = |include: bool| {
            let dry = s.execute("file.projectManager", json!({"destination": dest.to_string_lossy(), "includeProxies": include, "dryRun": true})).unwrap();
            dry["resultBytes"].as_u64().unwrap()
        };
        let counted = estimate(true) > estimate(false);
        // a read of the original without its time can't prove a copy, so Calculate counts none on it
        let listed = !matches!(case, EditedAndReadAgain | ReplacedUnseen | UntimedFromCalculate);
        assert_eq!(counted, listed, "Calculate counts the proxy by the original on disk ({case:?})");
        if case == UntimedBeforeTheCopy {
            *files.untimed.lock().unwrap() = Some(original.clone());
            let files = files.clone();
            in_job(Box::new(move || *files.untimed.lock().unwrap() = None));
        }
        let r = s.execute("file.projectManager", json!({"destination": dest.to_string_lossy(), "includeProxies": true, "wait": true})).unwrap();
        assert!(crate::project_manager::BEFORE_COLLECT_COPIES.with(|seam| seam.borrow().is_none()), "the seam ran, if set");
        assert!(files.after.lock().unwrap().is_none(), "the original was put back, if moved");
        let job = s.jobs.iter().find(|j| json!(j.id) == r["job"]).unwrap();
        let warnings = job.result.lock().unwrap().clone().unwrap().unwrap().warnings;
        let collected = matches!(case, Unchanged | BackAfterAReplacementWasRead);
        let made_from_it = !matches!(case, EditedAndReadAgain | ReplacedUnseen);
        assert_eq!(
            warnings.len(),
            usize::from(made_from_it && !collected),
            "the job says when a proxy made from the original stays behind ({case:?}): {warnings:?}"
        );
        said.insert(case, warnings);
        let mut t = Session::default();
        t.execute("file.open", json!({"path": r["project"]})).unwrap();
        assert!(Path::new(&media_file(&t, item)).starts_with(&dest), "the original's copy");
        match t.project.item(item).unwrap().as_media().unwrap().proxy.clone() {
            None => assert!(!collected, "a proxy of the file copied is collected ({case:?})"),
            Some(MediaRef::File { path }) => {
                assert!(collected, "a proxy the copy can't be proved to be made from is not collected ({case:?})");
                assert!(Path::new(&path).starts_with(&dest), "the proxy's copy: {path}");
                assert!(Path::new(&path).is_file(), "the proxy's file is collected");
                let proxy = &t.execute("media.status", json!({"item": item.0})).unwrap()[0]["proxy"];
                assert_eq!((&proxy["online"], &proxy["stale"]), (&json!(true), &json!(false)), "online and current on the original's copy: {proxy}");
            }
            Some(other) => panic!("{other:?}"),
        }
    }
    // the job says why: a time it can't read is not a change
    for untimed in [UntimedBeforeTheCopy, UntimedFromCalculate] {
        assert_eq!(said[&untimed], said[&UntimedAfterTheCopy], "{untimed:?}");
    }
    for changed in [EditedWhileCopiedWithNoStampMadeFrom, AnotherCopiedInItsPlace] {
        assert_eq!(said[&changed], said[&EditedWhileCopied], "{changed:?}");
    }
    assert_ne!(said[&UntimedBeforeTheCopy], said[&EditedWhileCopied]);
}

/// What a project saved of each file is the last read of it: a file replaced after the project
/// opens, there at the open or missing then, is read again at the watcher's first look, so the
/// proxy made from the file before is stale. With proxies off, the item then reads the new file,
/// not the old one through the decoder the pool opened before the replacement.
#[test]
fn a_file_replaced_after_its_project_opens_is_read_at_the_watchers_first_look() {
    for missing_at_open in [false, true] {
        let Proxied { mut s, item, root, a, b, proxy, .. } = proxied("proxy-first-look");
        let saved = root.join("p.fcproj").to_string_lossy().into_owned();
        s.execute("file.saveAs", json!({"path": saved})).unwrap();
        if missing_at_open {
            std::fs::rename(&a, a.with_extension("away")).unwrap();
        }
        let mut t = Session::default();
        t.execute("file.open", json!({"path": saved})).unwrap();
        assert!(!t.media.use_proxies(), "the premise: proxies off");
        if missing_at_open {
            assert_eq!(t.execute("media.refreshChanged", json!({})).unwrap()["refreshed"], json!([]), "a look while the file is missing");
        } else {
            assert_eq!(monitor_width(&t, item), file_width(&t, &a.to_string_lossy()), "the pool holds a decoder of the file before");
        }
        rename_over(&a, &std::fs::read(&b).unwrap());
        assert_eq!(t.execute("media.refreshChanged", json!({})).unwrap()["refreshed"], json!([item.0]), "missing at the open: {missing_at_open}");
        assert_stale(&mut t, item, &proxy);
    }
}

/// A project opened from another folder, its file copied there without its time: what it saved
/// describes the file at the old path, not the copy, so the watcher's first look only remembers
/// the copy and reads nothing, as for any file it sees first.
#[test]
fn the_first_look_at_a_moved_projects_files_reads_none_of_them() {
    let root = temp_root("moved-first-look");
    let a = root.join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let saved = root.join("p.fcproj");
    s.execute("file.saveAs", json!({"path": saved.to_string_lossy()})).unwrap();
    let moved = temp_root("moved-first-look-there");
    for file in [&saved, &a] {
        std::fs::copy(file, moved.join(file.file_name().unwrap())).unwrap();
    }
    let day = std::time::Duration::from_secs(86_400);
    std::fs::File::options().write(true).open(moved.join("a.mov")).unwrap().set_modified(std::time::UNIX_EPOCH + day).unwrap();
    std::fs::rename(&a, a.with_extension("away")).unwrap();
    let mut t = Session::default();
    t.execute("file.open", json!({"path": moved.join("p.fcproj").to_string_lossy()})).unwrap();
    assert!(Path::new(&media_file(&t, items[0])).starts_with(&moved), "the item names the copy");
    assert_eq!(t.execute("media.refreshChanged", json!({})).unwrap()["refreshed"], json!([]));
}

/// A read the watcher couldn't finish (the file wouldn't open) records no identity. Opening the
/// project again reads the file anew once it opens, even at the size and time it had then, so a
/// proxy attached after that is made from a file the project knows, and is current.
#[test]
fn an_unfinished_read_is_read_again_when_the_project_opens() {
    let Proxied { mut s, item, root, a, proxy, .. } = proxied("proxy-unfinished-read");
    let movie = std::fs::read(&a).unwrap();
    std::fs::write(&a, vec![0; movie.len()]).unwrap();
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(2);
    std::fs::File::options().write(true).open(&a).unwrap().set_modified(later).unwrap();
    assert_eq!(s.execute("media.refreshChanged", json!({})).unwrap()["refreshed"], json!([]), "the file won't open");
    assert!(reported_stale(&mut s, item), "the premise: a read without an identity");
    std::fs::write(&a, &movie).unwrap();
    std::fs::File::options().write(true).open(&a).unwrap().set_modified(later).unwrap();
    let saved = root.join("p.fcproj").to_string_lossy().into_owned();
    s.execute("file.saveAs", json!({"path": saved})).unwrap();
    let mut t = Session::default();
    t.execute("file.open", json!({"path": saved})).unwrap();
    reads_landed(&mut t);
    t.execute("media.attachProxies", json!({"item": item.0, "path": proxy})).unwrap();
    assert!(!reported_stale(&mut t, item), "made from the file as the project opened it");
}

/// Opening a project reads no file's content before it returns, and the job it starts reads whole
/// only the files whose records a proxy needs read again, each once: a file named by two items with
/// proxies, dated anew since the save, is opened once, and a file dated anew that no proxy was made
/// from is not read at all.
#[test]
fn opening_a_project_reads_only_the_files_its_proxies_need_once_each() {
    let Proxied { mut s, item, root, a, b, proxy, .. } = proxied("proxy-open-reads");
    let twin = ItemId(s.execute("file.import", json!({"paths": [a.to_string_lossy()]})).unwrap()["items"][0].as_u64().unwrap());
    assert_ne!(twin, item, "the premise: two items on one file");
    s.execute("media.attachProxies", json!({"item": twin.0, "path": proxy})).unwrap();
    s.execute("file.import", json!({"paths": [b.to_string_lossy()]})).unwrap();
    let saved = root.join("p.fcproj").to_string_lossy().into_owned();
    s.execute("file.saveAs", json!({"path": saved})).unwrap();
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(2);
    for file in [&a, &b] {
        std::fs::File::options().write(true).open(file).unwrap().set_modified(later).unwrap();
    }
    let files = std::sync::Arc::new(TestFiles::default());
    let (release, _) = files.hold_next_reader(false);
    let mut t = Session::new(files.clone());
    t.execute("file.open", json!({"path": saved})).unwrap();
    assert_eq!((files.reads(&a), files.reads(&b)), (0, 0), "opening the project reads no content");
    release.send(()).unwrap();
    reads_landed(&mut t);
    assert_eq!((files.reads(&a), files.reads(&b)), (1, 0), "{:?}", files.read.lock().unwrap());
}

/// The item's record of its file, saved without the file's identity, as a read that couldn't take
/// it leaves it: a project opened, or an import that finds the file again, reads it anew.
fn forget_identity_read(s: &mut Session, item: ItemId) {
    std::sync::Arc::make_mut(&mut s.project).item_mut(item).unwrap().as_media_mut().unwrap().last_read.as_mut().unwrap().identity = None;
}

/// `item`'s original, moved away and found missing, comes back as another file at its size and
/// time, which no stat tells from it, and an import (of `b`) finds it again: the import asks for a
/// read anew of it.
fn back_as_another_at_its_size_and_time(s: &mut Session, item: ItemId, a: &Path, b: &Path) {
    let away = a.with_extension("away");
    std::fs::rename(a, &away).unwrap();
    s.execute("media.findMissing", json!({})).unwrap();
    assert!(s.offline.missing.contains(&item), "the premise: the file went missing");
    copy_keeping_its_time(&away, a);
    another_at_its_size_and_time(a);
    let asked = s.pending_reads.asked.load(std::sync::atomic::Ordering::Relaxed);
    s.execute("file.import", json!({"paths": [b.to_string_lossy()]})).unwrap();
    assert!(s.pending_reads.asked.load(std::sync::atomic::Ordering::Relaxed) > asked, "the premise: the import asks for a read anew");
}

/// Two reads anew of one file: the one a project's open asked for, and the one an import asked
/// for when it found the file again after it went missing, as another file at the first's size
/// and time. Whichever finishes first, only the newer lands, so the item records the file at its
/// path now, and the proxy made from the first is stale. The branch where the older finishes
/// first holds the newer's reader, and checks on its own that the older lands nowhere: the item
/// keeps recording what it was holding while the path still awaits the newer read.
#[test]
fn only_the_newer_of_two_reads_anew_of_a_file_lands() {
    for older_finishes_first in [true, false] {
        let Proxied { mut s, item, root, a, b, proxy, .. } = proxied("proxy-reads-superseded");
        forget_identity_read(&mut s, item);
        let saved = root.join("p.fcproj").to_string_lossy().into_owned();
        s.execute("file.saveAs", json!({"path": saved})).unwrap();
        let files = std::sync::Arc::new(TestFiles::default());
        let (release, reached) = files.hold_next_reader(true);
        let mut t = Session::new(files.clone());
        t.execute("media.toggleProxies", json!({"enabled": true})).unwrap();
        t.execute("file.open", json!({"path": saved})).unwrap();
        reached.recv_timeout(std::time::Duration::from_secs(60)).expect("the open's job has the first file open");
        // so the older read lands alone: the import's read job waits at its reader's opening,
        // which the import (below) starts but can't reach before this arm
        let newer = older_finishes_first.then(|| files.hold_reader_named(&a, false));
        back_as_another_at_its_size_and_time(&mut t, item, &a, &b);
        let reads: Vec<u64> = t.jobs.iter().filter(|j| j.label == "Checking proxies are up to date").map(|j| j.id).collect();
        assert_eq!(reads.len(), 2, "the premise: two reads anew of the file");
        if let Some((hold_newer, reached_newer)) = newer {
            reached_newer.recv_timeout(std::time::Duration::from_secs(60)).expect("the import's job is about to read the file");
            release.send(()).unwrap();
            jobs_finished(&t, |j| j.id == reads[0]);
            t.poll_persistence();
            assert_eq!(
                t.project.item(item).unwrap().as_media().unwrap().last_read.as_ref().and_then(|r| r.identity),
                None,
                "the older read lands nowhere: while the newer is on its way the item still records its stat-only read"
            );
            hold_newer.send(()).unwrap();
        } else {
            jobs_finished(&t, |j| j.id == reads[1]);
            t.poll_persistence();
            release.send(()).unwrap();
        }
        reads_landed(&mut t);
        let now = crate::relink::identity_of(&crate::FsServices, &a.to_string_lossy()).unwrap();
        let recorded = t.project.item(item).unwrap().as_media().unwrap().last_read.clone().unwrap();
        assert_eq!(recorded.identity, Some(now), "the item records the file at its path now (older finished first: {older_finishes_first})");
        assert_stale(&mut t, item, &proxy);
    }
}

/// A proxy job whose copy is opened while a project's read anew of the file is still on its way:
/// the copy read the file the item's stat names, at its stamp, after the read was asked for, so its
/// read is that read. The job's proxy attaches, current, and nothing says the clip changed, whether
/// the job's end is taken at once (`wait`) or by the frame's poll; the read anew, landing after,
/// changes nothing.
#[test]
fn a_proxy_made_before_its_files_read_anew_lands_attaches() {
    for wait in [true, false] {
        let Proxied { mut s, item, root, a, proxy, .. } = proxied("proxy-made-before-the-read");
        let saved = root.join("p.fcproj").to_string_lossy().into_owned();
        s.execute("file.saveAs", json!({"path": saved})).unwrap();
        // dated anew since the save: the open reads the file anew
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(2);
        std::fs::File::options().write(true).open(&a).unwrap().set_modified(later).unwrap();
        let files = std::sync::Arc::new(TestFiles::default());
        let (release, reached) = files.hold_next_reader(false);
        let mut t = Session::new(files.clone());
        t.execute("media.toggleProxies", json!({"enabled": true})).unwrap();
        t.execute("file.open", json!({"path": saved})).unwrap();
        reached.recv_timeout(std::time::Duration::from_secs(60)).expect("the open's job is about to read the file");
        assert_stale(&mut t, item, &proxy);
        t.drain_events();
        let r = t.execute("media.createProxies", json!({"items": [item.0], "wait": wait})).unwrap();
        if !wait {
            jobs_finished(&t, |j| j.label != "Checking proxies are up to date");
            t.poll_persistence();
        }
        let errors: Vec<_> = t.drain_events().into_iter().filter(|e| matches!(e, crate::Event::Toast { error: true, .. })).collect();
        assert!(errors.is_empty(), "nothing says the clip changed (wait: {wait}): {errors:?}");
        assert!(!t.pending_reads.is_empty(), "the premise: the open's read is still on its way (wait: {wait})");
        let out = r["outputs"][0]["path"].as_str().unwrap_or_else(|| panic!("{r}")).to_string();
        assert_eq!(
            t.project.item(item).unwrap().as_media().unwrap().proxy,
            Some(MediaRef::File { path: out.clone() }),
            "the job's proxy is attached (wait: {wait})"
        );
        assert_eq!((listed_status(&mut t, item), reported_stale(&mut t, item)), (None, false), "made from the file the item records (wait: {wait})");
        release.send(()).unwrap();
        reads_landed(&mut t);
        assert_eq!((listed_status(&mut t, item), reported_stale(&mut t, item)), (None, false), "the read anew changes nothing (wait: {wait})");
        assert_eq!(monitor_width(&t, item), file_width(&t, &out), "the job's proxy is read (wait: {wait})");
    }
}

/// A proxy job's copy opened before a read anew of its file was asked for is older than that read,
/// and never lands in its place, though it read a file at the stat's size and time: here the file
/// came back after it went missing as another at the first's size and time. The job's output, made
/// from the first, is not attached, and the read anew lands, so the proxy made from the first is
/// stale.
#[test]
fn a_copy_opened_before_a_read_anew_was_asked_for_never_lands_in_its_place() {
    let Proxied { mut s, item, root, a, b, proxy, .. } = proxied("proxy-copy-before-the-read");
    forget_identity_read(&mut s, item);
    let early = root.join("early.mp4");
    std::fs::copy(&proxy, &early).unwrap();
    let copy = copy_now(&s, item);
    let opened = s.pending_reads.asked.load(std::sync::atomic::Ordering::Relaxed);
    back_as_another_at_its_size_and_time(&mut s, item, &a, &b);
    queue_finished(&mut s, item, crate::proxies::OnDone::AttachProxies, &early, copy);
    // the copy opened before the request the import made: its output carries the count of then
    s.media_jobs.last_mut().unwrap().outputs.lock().unwrap().last_mut().unwrap().reads_opened = opened;
    crate::proxies::poll(&mut s);
    let attached = s.project.item(item).unwrap().as_media().unwrap().proxy.clone();
    assert_eq!(attached, Some(MediaRef::File { path: proxy.clone() }), "the output of a copy older than the read is not attached");
    reads_landed(&mut s);
    assert_stale(&mut s, item, &proxy);
}

/// A proxy job queued behind another media job opens its copy only when its turn comes. While it
/// waits its file goes missing and comes back as another at its size and time, which an import
/// finds again; that asks for a read anew. The copy, opened after the request, at the file and the
/// stamp it names, is that read: the proxy attaches, current, though the job was queued before the
/// request, and nothing says the clip changed.
#[test]
fn a_copy_a_queued_media_job_opens_after_a_read_anew_was_asked_for_lands_in_its_place() {
    let Proxied { mut s, item, root, a, b, .. } = proxied("proxy-copy-queued-behind");
    let second = root.join("second.mov");
    make_movie(&second, DemoScene::OceanSunset, W / 2, H / 2, 12);
    let saved = root.join("p.fcproj").to_string_lossy().into_owned();
    s.execute("file.saveAs", json!({"path": saved})).unwrap();
    let files = std::sync::Arc::new(TestFiles::default());
    let mut t = Session::new(files.clone());
    t.execute("media.toggleProxies", json!({"enabled": true})).unwrap();
    t.execute("file.open", json!({"path": saved})).unwrap();
    assert!(t.pending_reads.is_empty(), "the premise: the saved project asks for no read at its open");
    forget_identity_read(&mut t, item);
    let r = t.execute("file.import", json!({"paths": [second.to_string_lossy()]})).unwrap();
    let other = ItemId(r["items"][0].as_u64().unwrap());
    // open the sources both jobs resolve on their main-thread start, so the next reader opened
    // after this is the held job's own copy, nothing else
    assert!(t.media.full_res_source(&t.project, item, &*t.services).is_some(), "the premise: the proxied file is open");
    assert!(t.media.full_res_source(&t.project, other, &*t.services).is_some(), "the premise: the second file is open");
    let (release_hold, at_copy_open) = files.hold_next_reader(false);
    t.execute("media.createProxies", json!({"items": [other.0], "wait": false})).unwrap();
    let r = t.execute("media.createProxies", json!({"items": [item.0], "wait": false})).unwrap();
    at_copy_open.recv_timeout(std::time::Duration::from_secs(60)).expect("the premise: the first job holds the queue at its copy's open");
    back_as_another_at_its_size_and_time(&mut t, item, &a, &b);
    assert!(!t.pending_reads.is_empty(), "the premise: the read the import asked for is still on its way");
    release_hold.send(()).unwrap();
    jobs_finished(&t, |j| j.label != "Checking proxies are up to date");
    t.poll_persistence();
    let errors: Vec<_> = t.drain_events().into_iter().filter(|e| matches!(e, crate::Event::Toast { error: true, .. })).collect();
    assert!(errors.is_empty(), "nothing says the clip changed: {errors:?}");
    let out = PathBuf::from(r["outputs"][0]["path"].as_str().unwrap_or_else(|| panic!("{r}")));
    assert_eq!(
        t.project.item(item).unwrap().as_media().unwrap().proxy,
        Some(MediaRef::File { path: out.to_string_lossy().into_owned() }),
        "the queued job's proxy attaches"
    );
    assert_eq!((listed_status(&mut t, item), reported_stale(&mut t, item)), (None, false), "current against the file that came back");
    assert_eq!(monitor_width(&t, item), file_width(&t, &out.to_string_lossy()), "the monitors read the attached proxy");
    reads_landed(&mut t);
    assert_eq!((listed_status(&mut t, item), reported_stale(&mut t, item)), (None, false), "the import's own read changes nothing");
}

/// On a host that keeps no modification times (the browser) a look at a file can't show it
/// unchanged: opening a project reads anew the file of every item with a recorded proxy, whether
/// its records were taken where files have times or where they have none, and until that read
/// lands the proxy proves nothing. Another movie put in the original's place before the open is so
/// seen, and the proxy made from the first is stale; the original itself, once read, proves its
/// proxy current.
#[test]
fn opening_a_project_on_a_host_without_file_times_reads_each_proxied_file_anew() {
    for (replaced, recorded_without_times) in [(false, false), (true, false), (false, true), (true, true)] {
        let Proxied { mut s, item, root, a, b, proxy, .. } = proxied("proxy-untimed-open");
        if recorded_without_times {
            let m = std::sync::Arc::make_mut(&mut s.project).item_mut(item).unwrap().as_media_mut().unwrap();
            for record in [m.last_read.as_mut(), m.proxy_made_from.as_mut()].into_iter().flatten() {
                record.stamp = None;
            }
        }
        let saved = root.join("p.fcproj").to_string_lossy().into_owned();
        s.execute("file.saveAs", json!({"path": saved})).unwrap();
        if replaced {
            rename_over(&a, &std::fs::read(&b).unwrap());
        }
        let files = std::sync::Arc::new(TestFiles::default());
        *files.untimed.lock().unwrap() = Some(crate::doc_path::spelled_out(&a.to_string_lossy()));
        let (release, reached) = files.hold_next_reader(false);
        let mut t = Session::new(files.clone());
        t.execute("media.toggleProxies", json!({"enabled": true})).unwrap();
        t.execute("file.open", json!({"path": saved})).unwrap();
        assert!(!t.pending_reads.is_empty(), "the open reads the file anew (replaced: {replaced}, recorded without times: {recorded_without_times})");
        reached.recv_timeout(std::time::Duration::from_secs(60)).expect("the open's job is about to read the file");
        assert_stale(&mut t, item, &proxy);
        release.send(()).unwrap();
        reads_landed(&mut t);
        if replaced {
            assert_stale(&mut t, item, &proxy);
        } else {
            assert_eq!((listed_status(&mut t, item), reported_stale(&mut t, item)), (None, false), "the original, once read, proves its proxy");
            assert_eq!(monitor_width(&t, item), file_width(&t, &proxy), "the proxy is read");
        }
    }
}

/// A symbolic link to `a` beside it, the path a test imports the movie under (unix).
fn link_to(a: &Path) -> PathBuf {
    let link = a.with_file_name("link.mov");
    #[cfg(unix)]
    std::os::unix::fs::symlink(a, &link).unwrap();
    link
}

/// A proxy job's copy is the read its item's path awaits only where it read the file the path's
/// stat names, at its stamp. A copy of the file edited in place since the stat, or of another file
/// at the stat's size and time put behind the path's link (unix), is no such read: the job's
/// output, made from a file the item doesn't record yet, is refused, and the job says so. The read
/// anew then lands: the proxy made from the first file is stale on the file edited since, and
/// current once the link names the first file again.
#[test]
fn a_copy_of_another_file_or_stamp_than_its_path_awaits_never_lands_in_its_place() {
    #[derive(Debug, Clone, Copy)]
    enum Copied {
        EditedSince,
        AnotherFileBehindItsLink,
    }
    for case in [Copied::EditedSince, Copied::AnotherFileBehindItsLink] {
        if matches!(case, Copied::AnotherFileBehindItsLink) && !cfg!(unix) {
            continue;
        }
        let named = match case {
            Copied::EditedSince => Path::to_path_buf,
            Copied::AnotherFileBehindItsLink => link_to,
        };
        let Proxied { mut s, item, root, a, proxy, .. } = proxied_at("proxy-copy-of-another", 2, 48, named);
        forget_identity_read(&mut s, item);
        let saved = root.join("p.fcproj").to_string_lossy().into_owned();
        s.execute("file.saveAs", json!({"path": saved})).unwrap();
        let files = std::sync::Arc::new(TestFiles::default());
        let (release, reached) = files.hold_next_reader(false);
        let mut t = Session::new(files.clone());
        t.execute("media.toggleProxies", json!({"enabled": true})).unwrap();
        t.execute("file.open", json!({"path": saved})).unwrap();
        // held once it has resolved the path, so its read is of the first file whatever the link
        // names after
        reached.recv_timeout(std::time::Duration::from_secs(60)).expect("the open's job is about to read the file");
        let (link, other) = (a.with_file_name("link.mov"), root.join("other.mov"));
        let retarget = |to: &Path| {
            std::fs::remove_file(&link).unwrap();
            #[cfg(unix)]
            std::os::unix::fs::symlink(to, &link).unwrap();
            #[cfg(not(unix))]
            unreachable!("links are made on unix only: {}", to.display());
        };
        match case {
            Copied::EditedSince => edit_in_place(&a, None),
            Copied::AnotherFileBehindItsLink => {
                copy_keeping_its_time(&a, &other);
                another_at_its_size_and_time(&other);
                retarget(&other);
            }
        }
        t.drain_events();
        t.execute("media.createProxies", json!({"items": [item.0], "wait": true})).unwrap();
        let errors: Vec<_> = t.drain_events().into_iter().filter(|e| matches!(e, crate::Event::Toast { error: true, .. })).collect();
        assert!(!errors.is_empty(), "the job says its copy was not applied ({case:?})");
        let attached = t.project.item(item).unwrap().as_media().unwrap().proxy.clone();
        assert_eq!(attached, Some(MediaRef::File { path: proxy.clone() }), "the copy's output is not attached ({case:?})");
        if matches!(case, Copied::AnotherFileBehindItsLink) {
            retarget(&a);
        }
        release.send(()).unwrap();
        reads_landed(&mut t);
        match case {
            Copied::EditedSince => assert_stale(&mut t, item, &proxy),
            Copied::AnotherFileBehindItsLink => {
                assert_eq!((listed_status(&mut t, item), reported_stale(&mut t, item)), (None, false), "made from the first file");
                assert_eq!(monitor_width(&t, item), file_width(&t, &proxy), "the proxy is read");
            }
        }
    }
}

/// On a host without file times, a read anew that can't read its file (here the file is away while
/// it reads; in the browser, the file's bytes still loading) tells no more than the stat, so the path still awaits a read: a proxy job's copy of the file, once it
/// opens again, is that read, and its proxy attaches, current, with nothing saying the clip
/// changed.
#[test]
fn a_read_anew_that_cant_read_its_file_leaves_it_awaiting_one() {
    let Proxied { mut s, item, root, a, .. } = proxied("proxy-read-cant-read");
    let saved = root.join("p.fcproj").to_string_lossy().into_owned();
    s.execute("file.saveAs", json!({"path": saved})).unwrap();
    let files = std::sync::Arc::new(TestFiles::default());
    *files.untimed.lock().unwrap() = Some(crate::doc_path::spelled_out(&a.to_string_lossy()));
    let (release, reached) = files.hold_next_reader(false);
    let mut t = Session::new(files.clone());
    t.execute("media.toggleProxies", json!({"enabled": true})).unwrap();
    t.execute("file.open", json!({"path": saved})).unwrap();
    reached.recv_timeout(std::time::Duration::from_secs(60)).expect("the open's job is about to read the file");
    let away = a.with_extension("away");
    std::fs::rename(&a, &away).unwrap();
    release.send(()).unwrap();
    reads_landed(&mut t);
    assert_eq!(
        t.project.item(item).unwrap().as_media().unwrap().last_read.as_ref().and_then(|r| r.identity),
        None,
        "the premise: the read couldn't take the file's identity"
    );
    std::fs::rename(&away, &a).unwrap();
    t.drain_events();
    let r = t.execute("media.createProxies", json!({"items": [item.0], "wait": true})).unwrap();
    let errors: Vec<_> = t.drain_events().into_iter().filter(|e| matches!(e, crate::Event::Toast { error: true, .. })).collect();
    assert!(errors.is_empty(), "nothing says the clip changed: {errors:?}");
    let out = r["outputs"][0]["path"].as_str().unwrap_or_else(|| panic!("{r}")).to_string();
    assert_eq!(t.project.item(item).unwrap().as_media().unwrap().proxy, Some(MediaRef::File { path: out.clone() }), "the job's proxy is attached");
    assert_eq!((listed_status(&mut t, item), reported_stale(&mut t, item)), (None, false), "made from the file the item records");
}

/// The read asked for last at a path came and told nothing, and a proxy job's own copy stands in
/// for it at that record: no read coming can change what the copy says — the copy reads as the
/// very file the awaited read named. A finished transcode job's copy on the other item, at the
/// file and stamp it names, is applied, and nothing says it was refused: the settled read waits
/// on no read any more, so no copy can wait for a replacement of it forever. While that read is
/// still on its way the same transcode is refused —
/// `a_transcode_is_refused_while_its_path_awaits_a_read_though_another_items_copy_landed`.
#[test]
fn a_settled_wait_lets_the_transcodes_copy_of_the_file_the_read_couldnt_reach_apply() {
    let Proxied { mut s, item, root, a, .. } = proxied("transcode-after-settled-read");
    let twin = ItemId(s.execute("file.import", json!({"paths": [a.to_string_lossy()]})).unwrap()["items"][0].as_u64().unwrap());
    assert_ne!(twin, item, "the premise: two items on one file");
    let out = root.join("b_Transcode.mov");
    make_movie(&out, DemoScene::Aurora, W, H, 12);
    let saved = root.join("p.fcproj").to_string_lossy().into_owned();
    s.execute("file.saveAs", json!({"path": saved})).unwrap();
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(2);
    std::fs::File::options().write(true).open(&a).unwrap().set_modified(later).unwrap(); // so the open reads the file anew
    let files = std::sync::Arc::new(TestFiles::default());
    let (release, reached) = files.hold_next_reader(false);
    let mut t = Session::new(files.clone());
    t.execute("media.toggleProxies", json!({"enabled": true})).unwrap();
    t.execute("file.open", json!({"path": saved})).unwrap();
    reached.recv_timeout(std::time::Duration::from_secs(60)).expect("the open's job is about to read the file");
    // the read asked for last there can't read its file: the file is away while it reads.
    let away = a.with_extension("away");
    std::fs::rename(&a, &away).unwrap();
    release.send(()).unwrap();
    reads_landed(&mut t);
    std::fs::rename(&away, &a).unwrap();
    assert_eq!(
        t.project.item(item).unwrap().as_media().unwrap().last_read.as_ref().and_then(|r| r.identity),
        None,
        "the premise: the read told nothing of the file"
    );
    // a proxy job's copy stands in for the read, at the very record the read named; the copy
    // reads as the file there, so the job made its proxy from what the awaited read couldn't tell.
    t.execute("media.createProxies", json!({"items": [item.0], "wait": true})).unwrap();
    // the read asked for last there came and went: the copy is as current as a read can make it.
    assert!(t.pending_reads.is_empty(), "the premise: the read that was asked for last there is over");
    assert!(!t.project.item(item).unwrap().as_media().unwrap().proxy_is_stale(), "the premise: the standing-in copy is current");
    // a finished transcode job's copy on the second item, opened after the settled read was asked
    // for, at the file and stamp it names: nothing can replace what the copy stands for.
    let copy = copy_now(&t, twin);
    queue_finished(&mut t, twin, crate::proxies::OnDone::ReplaceMedia, &out, copy);
    t.drain_events();
    crate::proxies::poll(&mut t);
    assert_eq!(media_file(&t, twin), out.to_string_lossy(), "the transcode is applied: no read of the file can still land");
    assert!(
        !t.drain_events().iter().any(|e| matches!(e, crate::Event::Toast { message, error: true } if message.contains("not applied"))),
        "nothing says the copy was refused"
    );
}

/// A new project replaces the open one while the open's read is still on its way. That read is
/// the project before's: it lands in no other, and the next poll drops its job, though what it
/// awaited at the path is left. It holds nothing back in the new project: the same file imported
/// there and transcoded is linked.
#[test]
fn a_read_left_on_its_way_by_the_project_before_holds_back_no_transcode() {
    let Proxied { mut s, root, a, .. } = proxied("transcode-after-project-replacement");
    let saved = root.join("p.fcproj").to_string_lossy().into_owned();
    s.execute("file.saveAs", json!({"path": saved})).unwrap();
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(2);
    std::fs::File::options().write(true).open(&a).unwrap().set_modified(later).unwrap(); // so the open reads the file anew
    let files = std::sync::Arc::new(TestFiles::default());
    let (release, reached) = files.hold_next_reader(false);
    let mut t = Session::new(files.clone());
    t.execute("file.open", json!({"path": saved})).unwrap();
    reached.recv_timeout(std::time::Duration::from_secs(60)).expect("the open's job is about to read the file");
    t.execute("file.newProject", json!({"force": true})).unwrap();
    let again = ItemId(t.execute("file.import", json!({"paths": [a.to_string_lossy()]})).unwrap()["items"][0].as_u64().unwrap());
    let out = root.join("t_Transcode.mov");
    make_movie(&out, DemoScene::Aurora, W, H, 12);
    let copy = copy_now(&t, again);
    queue_finished(&mut t, again, crate::proxies::OnDone::ReplaceMedia, &out, copy);
    t.drain_events();
    crate::proxies::poll(&mut t);
    assert_eq!(media_file(&t, again), out.to_string_lossy(), "the new project's transcode is linked");
    assert!(
        !t.drain_events().iter().any(|e| matches!(e, crate::Event::Toast { message, error: true } if message.contains("not applied"))),
        "nothing says the copy was refused"
    );
    release.send(()).unwrap();
    reads_landed(&mut t);
}

/// Run Create Proxies on `item` to its end (`wait`) while the open's read of its file is still on
/// its way, and check that the job's copy stood in for that read: the job's own proxy, not the one
/// the project saved, is attached and current.
fn job_proxy_current_before_the_read(t: &mut Session, item: ItemId) {
    let r = t.execute("media.createProxies", json!({"items": [item.0], "wait": true})).unwrap();
    let out = r["outputs"][0]["path"].as_str().unwrap_or_else(|| panic!("{r}")).to_string();
    assert!(!t.pending_reads.is_empty(), "the premise: the open's read is still on its way");
    let m = t.project.item(item).unwrap().as_media().unwrap();
    assert_eq!(m.proxy, Some(MediaRef::File { path: out }), "the job's proxy is attached");
    assert!(!m.proxy_is_stale(), "the job's proxy is current on its copy, which stands in for the read");
}

/// A proxy job's own copy lands as the read anew a project's open asked for, and the job reads
/// the file anew itself only after. When the original is replaced between the copy opening and
/// that read, the job's read tells of a newer file than the copy did: it lands, the item records
/// it, and the proxy made from the copy is stale, not current for a file FilmCraft hasn't read.
#[test]
fn a_read_anew_of_a_file_replaced_after_a_jobs_copy_still_lands() {
    let Proxied { mut s, item, root, a, b, .. } = proxied("read-after-copy");
    let saved = root.join("p.fcproj").to_string_lossy().into_owned();
    s.execute("file.saveAs", json!({"path": saved})).unwrap();
    let dated = |secs| {
        let at = std::time::SystemTime::now() + std::time::Duration::from_secs(secs);
        std::fs::File::options().write(true).open(&a).unwrap().set_modified(at).unwrap();
    };
    dated(2); // so the open reads the file anew
    let files = std::sync::Arc::new(TestFiles::default());
    let (release, reached) = files.hold_next_reader(false);
    let mut t = Session::new(files.clone());
    t.execute("file.open", json!({"path": saved})).unwrap();
    reached.recv_timeout(std::time::Duration::from_secs(60)).expect("the open's job is about to read the file");
    job_proxy_current_before_the_read(&mut t, item);
    std::fs::rename(&b, &a).unwrap();
    dated(9);
    release.send(()).unwrap();
    reads_landed(&mut t);
    assert!(t.project.item(item).unwrap().as_media().unwrap().proxy_is_stale());
}

/// A saved project's original was replaced, while the project was closed, by another movie of the
/// same length and rate with another start timecode. A proxy made before the open's read of it
/// lands carries the replacement's start, as it shows its pictures, and not the start the project
/// saved. So it does where Modify Timecode had set a start that a read anew has since replaced,
/// also in a project saved by a version that kept what Modify Timecode noted.
#[test]
fn a_proxy_made_while_a_replacements_read_is_held_carries_the_replacements_start() {
    use filmcraft_time::FrameRate;
    // two movies of one length and rate, one start apiece
    let (saved_start, new_start) = (((14 * 60 + 30) * 60 + 42) * 25, ((19 * 60 + 5) * 60 + 33) * 25);
    for (what, modified, note_kept) in [("as imported", false, false), ("modified, then read anew", true, false), ("the same, by an older version", true, true)]
    {
        let root = temp_root("proxy-replacement-start");
        let (a, b, px) = (root.join("a.mxf"), root.join("b.mxf"), root.join("proxy.mp4"));
        make_mxf(&a, FrameRate::FPS_25, saved_start, false, 1);
        make_mxf(&b, FrameRate::FPS_25, new_start, false, 1);
        make_movie_at(&px, DemoScene::Plasma, W / 4, H / 4, FrameRate::FPS_25, 12, 0);
        let (mut s, items, _) = session_with(&[&a]);
        let item = items[0];
        if modified {
            s.execute("clip.modifyTimecode", json!({"item": item.0, "timecode": "01:02:03:04"})).unwrap();
            date_later(&a, 2);
            s.execute("media.refreshChanged", json!({})).unwrap();
        }
        if note_kept {
            keep_an_older_note(&mut s, item, saved_start);
        }
        assert_eq!(s.project.item(item).unwrap().as_media().unwrap().info.start_timecode, Some(saved_start), "{what}: the project saves the original's start");
        s.execute("media.attachProxies", json!({"item": item.0, "path": px.to_string_lossy()})).unwrap();
        let saved = root.join("p.fcproj").to_string_lossy().into_owned();
        s.execute("file.saveAs", json!({"path": saved})).unwrap();
        // the path names the other movie now, at a newer stamp: the open reads it anew, and that read
        // is held while the proxy job opens its own copy of it
        std::fs::rename(&b, &a).unwrap();
        date_later(&a, 4);
        let files = std::sync::Arc::new(TestFiles::default());
        let (release, reached) = files.hold_next_reader(false);
        let mut t = Session::new(files.clone());
        t.execute("file.open", json!({"path": saved})).unwrap();
        reached.recv_timeout(std::time::Duration::from_secs(60)).expect("the open is about to read the replacement");
        job_proxy_current_before_the_read(&mut t, item);
        // the proxy the job attached was made from the copy that read the replacement, and says so
        let out = match &t.project.item(item).unwrap().as_media().unwrap().proxy {
            Some(MediaRef::File { path }) => path.clone(),
            other => panic!("{what}: the job's proxy is attached: {other:?}"),
        };
        let info = filmcraft_codecs::open_bytes(&out, std::fs::read(&out).unwrap().into()).unwrap().info().clone();
        assert_eq!(info.start_timecode, Some(new_start), "{what}: the proxy carries the replacement's start, not the one the project saved");
        release.send(()).unwrap();
        reads_landed(&mut t);
        assert!(
            !t.project.item(item).unwrap().as_media().unwrap().proxy_is_stale(),
            "{what}: the read told the same replacement the copy did: the proxy stays current"
        );
    }
}

/// Leaves `item` as an older version did whose Modify Timecode kept `start`, the own start of a file
/// that was then read anew or replaced with another.
fn keep_an_older_note(s: &mut Session, item: ItemId, start: i64) {
    let p = std::sync::Arc::make_mut(&mut s.project);
    p.item_mut(item).unwrap().metadata.insert(crate::clip_ops::FILE_TC.to_string(), start.to_string());
}

/// Dates the file at `path` `secs` seconds from now, as a later write of it would.
fn date_later(path: &std::path::Path, secs: u64) {
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(secs);
    std::fs::File::options().write(true).open(path).unwrap().set_modified(later).unwrap();
}

/// A proxy carries the start Modify Timecode set, counted at the rate the footage is interpreted
/// at, as it was typed. Once the file is read anew, which puts the file's own start back, a proxy
/// carries that one, counted at the file's rate and carried over to the footage's. So it does where
/// an older version still keeps the start of a file it was linked to before.
#[test]
fn a_proxy_carries_a_start_modify_timecode_set_until_the_file_is_read_anew() {
    use filmcraft_time::FrameRate;
    let root = temp_root("proxy-modified-start");
    let a = root.join("a.mxf");
    // one hour at 24 fps
    make_mxf(&a, FrameRate::FPS_24, 86_400, false, 1);
    let (mut s, items, _) = session_with(&[&a]);
    let item = items[0];
    let mut p = (*s.project).clone();
    p.item_mut(item).and_then(|i| i.as_media_mut()).unwrap().interpret.frame_rate = Some(FrameRate::FPS_25);
    s.project = std::sync::Arc::new(p);
    s.execute("clip.modifyTimecode", json!({"item": item.0, "timecode": "01:02:03:04"})).unwrap();
    assert_eq!(made_proxys_start(&mut s, item), Some((62 * 60 + 3) * 25 + 4), "the start the user set");

    date_later(&a, 2);
    s.execute("media.refreshChanged", json!({})).unwrap();
    assert_eq!(s.project.item(item).unwrap().as_media().unwrap().info.start_timecode, Some(86_400), "the file's own start is back");
    assert_eq!(made_proxys_start(&mut s, item), Some(90_000), "one hour, the file's own start, at 25 fps");

    keep_an_older_note(&mut s, item, 100);
    assert_eq!(made_proxys_start(&mut s, item), Some(90_000), "the same, with a start kept of another file");
}

/// A command that makes a master clip of another gives it the start Modify Timecode set on that one.
/// A proxy of the new clip carries it, and a reset brings the file's own start back there too.
#[test]
fn a_clip_made_of_another_keeps_the_start_modify_timecode_set_and_its_reset() {
    use filmcraft_time::FrameRate;
    let root = temp_root("proxy-copied-start");
    let a = root.join("a.mxf");
    // one hour at 24 fps
    make_mxf(&a, FrameRate::FPS_24, 86_400, false, 1);
    let (mut s, items, _) = session_with(&[&a]);
    let item = items[0];
    s.execute("clip.modifyTimecode", json!({"item": item.0, "timecode": "01:02:03:04"})).unwrap();
    s.execute("project.select", json!({"items": [item.0]})).unwrap();
    let duplicate = s.execute("edit.duplicate", json!({})).unwrap()["items"][0].clone();
    let mono = s.execute("clip.breakoutToMono", json!({"items": [item.0]})).unwrap()["items"][0].clone();
    let master = s.execute("clip.makeSubclip", json!({"item": item.0})).unwrap()["item"].clone();
    s.execute("clip.editSubclip", json!({"item": master, "convertToMaster": true})).unwrap();
    for (what, made) in [("Duplicate", duplicate), ("Breakout to Mono", mono), ("Convert to Master", master)] {
        let made = ItemId(made.as_u64().unwrap());
        assert_eq!(made_proxys_start(&mut s, made), Some((62 * 60 + 3) * 24 + 4), "{what}: the start the user set");
        s.execute("clip.modifyTimecode", json!({"item": made.0, "reset": true})).unwrap();
        assert_eq!(s.project.item(made).unwrap().as_media().unwrap().info.start_timecode, Some(86_400), "{what}: the reset");
    }
}

/// Makes a proxy of `item` and reads the start timecode it carries.
fn made_proxys_start(s: &mut Session, item: ItemId) -> Option<i64> {
    let r = s.execute("media.createProxies", json!({"items": [item.0], "wait": true})).unwrap();
    let out = r["outputs"][0]["path"].as_str().unwrap_or_else(|| panic!("{r}")).to_string();
    filmcraft_codecs::open_bytes(&out, std::fs::read(&out).unwrap().into()).unwrap().info().start_timecode
}

/// Modify Timecode's reset brings back the start of the file it was set on. Once that file is read
/// anew or another is linked, the item has that file's own start, and a reset leaves it alone. So it
/// does on a duplicate, and in a project of an older version, which still keeps the first file's.
/// Only where the file can't be read is what was kept all there is.
#[test]
fn a_modify_timecode_reset_never_brings_back_the_start_of_a_file_since_replaced() {
    use filmcraft_time::FrameRate;
    for (linked, older_version) in [(false, false), (true, false), (true, true)] {
        let root = temp_root("modified-start-replaced");
        let (a, b) = (root.join("a.mxf"), root.join("b.mxf"));
        make_mxf(&a, FrameRate::FPS_25, 100, false, 1);
        make_mxf(&b, FrameRate::FPS_25, 300, false, 1);
        let (mut s, items, _) = session_with(&[&a]);
        let item = items[0];
        s.execute("clip.modifyTimecode", json!({"item": item.0, "timecode": "01:02:03:04"})).unwrap();
        if linked {
            s.execute("media.relink", json!({"item": item.0, "path": b.to_string_lossy(), "force": true})).unwrap();
        } else {
            std::fs::rename(&b, &a).unwrap();
            date_later(&a, 2);
            s.execute("media.refreshChanged", json!({})).unwrap();
        }
        if older_version {
            keep_an_older_note(&mut s, item, 100);
        }
        s.execute("project.select", json!({"items": [item.0]})).unwrap();
        let made = s.execute("edit.duplicate", json!({})).unwrap()["items"][0].as_u64().unwrap();
        for id in [item, ItemId(made)] {
            let start = |s: &Session| s.project.item(id).unwrap().as_media().unwrap().info.start_timecode;
            assert_eq!(start(&s), Some(300), "linked {linked}, older {older_version}: the new file's own start");
            s.execute("clip.modifyTimecode", json!({"item": id.0, "reset": true})).unwrap();
            assert_eq!(start(&s), Some(300), "linked {linked}, older {older_version}: after a reset");
        }

        s.execute("clip.modifyTimecode", json!({"item": item.0, "timecode": "01:02:03:04"})).unwrap();
        std::fs::remove_file(if linked { &b } else { &a }).unwrap();
        s.execute("clip.modifyTimecode", json!({"item": item.0, "reset": true})).unwrap();
        assert_eq!(s.project.item(item).unwrap().as_media().unwrap().info.start_timecode, Some(300), "linked {linked}, older {older_version}: offline");
    }
}

/// A project of an older version keeps the start of a file a relink has replaced since. A start set
/// by hand to exactly that one is still one set by hand, which a proxy carries, on a copy of the clip
/// too, whether or not the file could be read when it was set. Where it could, the file's own start is
/// kept beside it: a reset with that file gone brings that one back.
#[test]
fn a_start_set_to_one_an_older_version_kept_of_another_file_is_still_set_by_hand() {
    use filmcraft_time::FrameRate;
    let (replaced, own) = (100, 300);
    for readable in [true, false] {
        let root = temp_root("set-to-older-note");
        let (a, away) = (root.join("a.mxf"), root.join("away.mxf"));
        make_mxf(&a, FrameRate::FPS_25, own, false, 1);
        let (mut s, items, _) = session_with(&[&a]);
        let item = items[0];
        keep_an_older_note(&mut s, item, replaced);
        if !readable {
            std::fs::rename(&a, &away).unwrap();
        }
        // the second time sets the start the clip already has
        for _ in 0..2 {
            s.execute("clip.modifyTimecode", json!({"item": item.0, "frame": replaced})).unwrap();
        }
        if !readable {
            std::fs::rename(&away, &a).unwrap();
        }
        assert_eq!(made_proxys_start(&mut s, item), Some(replaced), "readable {readable}: the start the user set");
        let mono = s.execute("clip.breakoutToMono", json!({"items": [item.0]})).unwrap()["items"][0].as_u64().unwrap();
        assert_eq!(made_proxys_start(&mut s, ItemId(mono)), Some(replaced), "readable {readable}: on a copy");
        std::fs::remove_file(&a).unwrap();
        s.execute("clip.modifyTimecode", json!({"item": item.0, "reset": true})).unwrap();
        let start = s.project.item(item).unwrap().as_media().unwrap().info.start_timecode;
        assert_eq!(start, Some(if readable { own } else { replaced }), "readable {readable}: the start kept beside it");
    }
}

/// A reset while the host is still fetching the file's bytes (the browser) changes nothing and says
/// so: what was kept may be another file's start, and the file is there to ask in a moment. It
/// leaves no mark for the next read to be taken for one still loading, and keeps another's. A start
/// set by hand meanwhile doesn't wait, and leaves no mark either.
#[test]
fn a_modify_timecode_reset_waits_for_a_file_still_being_fetched() {
    use filmcraft_media::pending;
    use filmcraft_time::FrameRate;
    let root = temp_root("reset-still-fetching");
    let a = root.join("a.mxf");
    make_mxf(&a, FrameRate::FPS_25, 1234, false, 1);
    let (mut s, items, _) = session_with(&[&a]);
    let item = items[0];
    let reset = json!({"item": item.0, "reset": true});
    for earlier in [false, true] {
        s.execute("clip.modifyTimecode", json!({"item": item.0, "frame": 500})).unwrap();
        keep_an_older_note(&mut s, item, 100);
        s.services = std::sync::Arc::new(FetchingFirst(std::fs::read(&a).unwrap().into(), Default::default()));
        let before = s.project.item(item).unwrap().clone();
        if earlier {
            pending::mark();
        }
        let e = s.execute("clip.modifyTimecode", reset.clone()).unwrap_err().to_string();
        assert!(e.contains("still loading"), "{e}");
        assert_eq!(s.project.item(item).unwrap(), &before, "nothing changed");
        assert_eq!(pending::take(), earlier, "only another read's mark is left");

        s.execute("clip.modifyTimecode", reset.clone()).unwrap();
        assert_eq!(s.project.item(item).unwrap().as_media().unwrap().info.start_timecode, Some(1234), "the file's own start, once it is there");
    }

    s.services = std::sync::Arc::new(FetchingFirst(std::fs::read(&a).unwrap().into(), Default::default()));
    s.execute("clip.modifyTimecode", json!({"item": item.0, "frame": 500})).unwrap();
    assert_eq!(s.project.item(item).unwrap().as_media().unwrap().info.start_timecode, Some(500), "a start set while the file is fetched");
    assert!(!pending::take(), "no mark is left of the set's read");
}

/// A file put at a clip's path that is not read anew yet: a reset takes its start where it counts its
/// timecode as the clip does. One counted at another rate or drop-frame would read as another start
/// in the clip's count, so the reset brings back what was kept beside the clip's, until the read.
#[test]
fn a_modify_timecode_reset_takes_a_start_counted_as_the_clips() {
    use filmcraft_time::FrameRate;
    let (kept, other) = (100, 400);
    for (what, rate, drop_frame, counted_alike) in [
        ("the same count", FrameRate::FPS_29_97, false, true),
        ("drop-frame", FrameRate::FPS_29_97, true, false),
        ("another rate", FrameRate::FPS_25, false, false),
    ] {
        let root = temp_root("reset-other-count");
        let (a, b) = (root.join("a.mxf"), root.join("b.mxf"));
        make_mxf(&a, FrameRate::FPS_29_97, kept, false, 1);
        make_mxf(&b, rate, other, drop_frame, 1);
        let (mut s, items, _) = session_with(&[&a]);
        let item = items[0];
        s.execute("clip.modifyTimecode", json!({"item": item.0, "frame": 500})).unwrap();
        std::fs::rename(&b, &a).unwrap();
        s.execute("clip.modifyTimecode", json!({"item": item.0, "reset": true})).unwrap();
        let start = s.project.item(item).unwrap().as_media().unwrap().info.start_timecode;
        assert_eq!(start, Some(if counted_alike { other } else { kept }), "{what}");
    }
}

/// A proxy job's own copy lands as the read anew the open asked for, then the original is
/// replaced by another file at the copy's very stamp: whether the job's own read of the file is
/// before or after the copy can't be known from what either tells. The read is taken too: a
/// proxy left stale by mistake is read again, one left current for a file FilmCraft never read
/// is not.
#[test]
fn a_read_at_the_stats_stamp_with_another_identity_than_the_copy_still_lands() {
    let Proxied { mut s, item, root, a, .. } = proxied("read-same-stamp-after-copy");
    let saved = root.join("p.fcproj").to_string_lossy().into_owned();
    s.execute("file.saveAs", json!({"path": saved})).unwrap();
    let stamp = std::time::SystemTime::now() + std::time::Duration::from_secs(2);
    let dated = |at: std::time::SystemTime| {
        std::fs::File::options().write(true).open(&a).unwrap().set_modified(at).unwrap();
    };
    dated(stamp); // so the open reads the file anew
    let files = std::sync::Arc::new(TestFiles::default());
    let (release, reached) = files.hold_next_reader(false);
    let mut t = Session::new(files.clone());
    t.execute("file.open", json!({"path": saved})).unwrap();
    reached.recv_timeout(std::time::Duration::from_secs(60)).expect("the open's job is about to read the file");
    job_proxy_current_before_the_read(&mut t, item);
    // another file of the very size and time the copy read, a different file: whether the job's
    // own read of it came before or after the copy opened can't be known from what either tells
    another_at_its_size_and_time(&a);
    release.send(()).unwrap();
    reads_landed(&mut t);
    let m = t.project.item(item).unwrap().as_media().unwrap().clone();
    assert!(m.proxy_is_stale(), "the job's read of the replacement is taken, not the copy's");
    assert_eq!(
        m.last_read.as_ref().and_then(|r| r.identity),
        Some(crate::relink::identity_of(&*t.services, &a.to_string_lossy()).unwrap()),
        "the item records the file its path names now"
    );
}

/// The open's read is still on its way and a proxy job's copy stands in for it when the original
/// goes missing and comes back as another file at the very size and time the copy recorded, which
/// no stat tells from what the copy says. A path still awaiting a read is unsettled whatever its
/// record matches: recovering the file there asks a read anew, and when the reads land the item
/// records the returned file and the proxy made from the copy is stale.
#[test]
fn a_file_returning_over_a_standing_in_copy_asks_a_new_read() {
    let Proxied { mut s, item, root, a, b, proxy, .. } = proxied("proxy-return-over-copy");
    let saved = root.join("p.fcproj").to_string_lossy().into_owned();
    s.execute("file.saveAs", json!({"path": saved})).unwrap();
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(2);
    std::fs::File::options().write(true).open(&a).unwrap().set_modified(later).unwrap(); // so the open reads the file anew
    let files = std::sync::Arc::new(TestFiles::default());
    let (release, reached) = files.hold_next_reader(false);
    let mut t = Session::new(files.clone());
    t.execute("media.toggleProxies", json!({"enabled": true})).unwrap();
    t.execute("file.open", json!({"path": saved})).unwrap();
    reached.recv_timeout(std::time::Duration::from_secs(60)).expect("the open's job is about to read the file");
    // the proxy job attaches: its copy lands in the awaited read's place, and the path awaits it still
    job_proxy_current_before_the_read(&mut t, item);
    back_as_another_at_its_size_and_time(&mut t, item, &a, &b);
    release.send(()).unwrap();
    reads_landed(&mut t);
    assert_eq!(
        t.project.item(item).unwrap().as_media().unwrap().last_read.as_ref().and_then(|r| r.identity),
        Some(crate::relink::identity_of(&*t.services, &a.to_string_lossy()).unwrap()),
        "the item records the returned file, not the copy's"
    );
    assert_stale(&mut t, item, &proxy);
}

/// A transcode job's copy of the file a project's open is reading anew, opened since the read was
/// asked for, at the file and stamp the stat names: a proxy job's copy so made stands in for the
/// read, a transcode's never does. A relinked transcode becomes the clip's own file, which no later
/// read corrects, so while the read is on its way the item records only the stat, which proves no
/// copy: the transcode is refused as changed and the clip keeps its file. The read, once it comes,
/// lands on the item as any read anew does, and nothing is left to relink.
#[test]
fn a_transcodes_copy_never_stands_in_for_an_awaited_read() {
    let Proxied { mut s, item, root, a, .. } = proxied("transcode-never-stands-in");
    forget_identity_read(&mut s, item);
    let saved = root.join("p.fcproj").to_string_lossy().into_owned();
    s.execute("file.saveAs", json!({"path": saved})).unwrap();
    let out = root.join("a_transcoded.mov");
    make_movie(&out, DemoScene::Aurora, W, H, 12);
    let files = std::sync::Arc::new(TestFiles::default());
    let (release, reached) = files.hold_next_reader(false);
    let mut t = Session::new(files.clone());
    t.execute("file.open", json!({"path": saved})).unwrap();
    reached.recv_timeout(std::time::Duration::from_secs(60)).expect("the open's job is about to read the file");
    let recorded = |t: &Session| t.project.item(item).unwrap().as_media().unwrap().last_read.clone();
    let stat = recorded(&t);
    assert_eq!(stat.as_ref().map(|r| r.identity), Some(None), "the premise: until the read lands the item records the stat alone");
    let copy = copy_now(&t, item);
    queue_finished(&mut t, item, crate::proxies::OnDone::ReplaceMedia, &out, copy);
    t.drain_events();
    crate::proxies::poll(&mut t);
    assert_eq!(media_file(&t, item), a.to_string_lossy(), "the clip keeps its file");
    let refused = t.drain_events().iter().any(|e| matches!(e, crate::Event::Toast { message, error: true } if message.contains("not applied")));
    assert!(refused, "the job says its copy was not applied");
    assert!(!t.pending_reads.is_empty(), "the open's read is still on its way");
    assert_eq!(recorded(&t), stat, "the transcode's copy doesn't land: the item still records the stat");
    release.send(()).unwrap();
    reads_landed(&mut t);
    crate::proxies::poll(&mut t);
    assert_eq!(media_file(&t, item), a.to_string_lossy(), "nothing waited to relink once the read landed");
    assert_eq!(
        recorded(&t).and_then(|r| r.identity),
        Some(crate::relink::identity_of(&*t.services, &a.to_string_lossy()).unwrap()),
        "the read lands on the item"
    );
}

/// A proxy job's copy of a path a project's open is reading anew lands in that read's place, and
/// every item of the path takes its record — the item that got its proxy and the path's other
/// items alike. A transcode job on another item of that path must not relink on the strength of
/// a record so landed: a path still awaiting its read is unsettled however its records look, and
/// a relinked transcode is the clip's own file, which no later read corrects. The transcode is
/// refused as one made from a stat alone is: its clip keeps its own file, the toast is out, and
/// the awaited read, once it lands, is what settles the path.
#[test]
fn a_transcode_is_refused_while_its_path_awaits_a_read_though_another_items_copy_landed() {
    let Proxied { mut s, item, root, a, .. } = proxied("transcode-awaiting-copy");
    let twin = ItemId(s.execute("file.import", json!({"paths": [a.to_string_lossy()]})).unwrap()["items"][0].as_u64().unwrap());
    assert_ne!(twin, item, "the premise: two items on one file");
    let out = root.join("b_Transcode.mov");
    make_movie(&out, DemoScene::Aurora, W, H, 12);
    let saved = root.join("p.fcproj").to_string_lossy().into_owned();
    s.execute("file.saveAs", json!({"path": saved})).unwrap();
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(2);
    std::fs::File::options().write(true).open(&a).unwrap().set_modified(later).unwrap(); // so the open reads the file anew
    let files = std::sync::Arc::new(TestFiles::default());
    let (release, reached) = files.hold_next_reader(false);
    let mut t = Session::new(files.clone());
    t.execute("media.toggleProxies", json!({"enabled": true})).unwrap();
    t.execute("file.open", json!({"path": saved})).unwrap();
    reached.recv_timeout(std::time::Duration::from_secs(60)).expect("the open's job is about to read the file");
    job_proxy_current_before_the_read(&mut t, item);
    let copy = copy_now(&t, twin);
    queue_finished(&mut t, twin, crate::proxies::OnDone::ReplaceMedia, &out, copy);
    t.drain_events();
    crate::proxies::poll(&mut t);
    assert_eq!(media_file(&t, twin), a.to_string_lossy(), "the transcode kept the clip its own file: its path still awaited its read");
    assert!(
        t.drain_events().iter().any(|e| matches!(e, crate::Event::Toast { message, error: true } if message.contains("not applied"))),
        "the job says its copy was not applied"
    );
    assert!(!t.pending_reads.is_empty(), "the open's read is still on its way");
    release.send(()).unwrap();
    reads_landed(&mut t);
    crate::proxies::poll(&mut t);
    assert_eq!(media_file(&t, twin), a.to_string_lossy(), "nothing waited to relink once the read landed");
    assert!(!reported_stale(&mut t, item), "the proxy still stands in, current");
}

/// Two copies of one path landing in one batch, the second of another file at the stat's stamp
/// (as when one job copies two items on that path and the file is replaced between the two
/// opens): the items take the later copy, so the read asked for there still lands over it.
#[test]
fn two_copies_of_a_path_landing_together_both_reach_its_items() {
    let Proxied { mut s, item, root, a, .. } = proxied("two-copies-one-batch");
    let saved = root.join("p.fcproj").to_string_lossy().into_owned();
    s.execute("file.saveAs", json!({"path": saved})).unwrap();
    let stamp = std::time::SystemTime::now() + std::time::Duration::from_secs(2);
    std::fs::File::options().write(true).open(&a).unwrap().set_modified(stamp).unwrap(); // so the open reads the file anew
    let files = std::sync::Arc::new(TestFiles::default());
    let (release, reached) = files.hold_next_reader(false);
    let mut t = Session::new(files.clone());
    t.execute("file.open", json!({"path": saved})).unwrap();
    reached.recv_timeout(std::time::Duration::from_secs(60)).expect("the open's job is about to read the file");
    let recorded = |t: &Session| t.project.item(item).unwrap().as_media().unwrap().last_read.clone();
    let stat = recorded(&t).expect("the item records the stat until a read lands");
    let copy = |fingerprint| filmcraft_project::FileRecord { identity: Some(filmcraft_project::MediaIdentity { size: 1, fingerprint }), ..stat.clone() };
    let opened = t.pending_reads.asked.load(std::sync::atomic::Ordering::Acquire);
    let path = a.to_string_lossy().into_owned();
    t.land_reads(vec![(path.clone(), copy(1), crate::media_watch::Made::Since(opened)), (path, copy(2), crate::media_watch::Made::Since(opened))]);
    assert_eq!(recorded(&t), Some(copy(2)), "the item takes the later copy, not the stat's record");
    release.send(()).unwrap();
    reads_landed(&mut t);
    assert_eq!(
        recorded(&t).and_then(|r| r.identity),
        Some(crate::relink::identity_of(&*t.services, &a.to_string_lossy()).unwrap()),
        "the read asked for lands over the copies"
    );
}

/// Two proxy jobs on one item finishing together, the second's copy of another file at the
/// first's size and time (replaced in place between the two opens): the jobs apply in the order
/// they were queued, so the item records the later copy and keeps the later job's proxy, and the
/// read asked for there, finding that file, leaves the proxy current.
#[test]
fn proxy_jobs_finishing_together_apply_in_the_order_they_were_queued() {
    let Proxied { mut s, item, root, a, proxy, .. } = proxied("jobs-in-queue-order");
    let saved = root.join("p.fcproj").to_string_lossy().into_owned();
    s.execute("file.saveAs", json!({"path": saved})).unwrap();
    let stamp = std::time::SystemTime::now() + std::time::Duration::from_secs(2);
    std::fs::File::options().write(true).open(&a).unwrap().set_modified(stamp).unwrap(); // so the open reads the file anew
    let files = std::sync::Arc::new(TestFiles::default());
    let (release, reached) = files.hold_next_reader(false);
    let mut t = Session::new(files.clone());
    t.execute("file.open", json!({"path": saved})).unwrap();
    reached.recv_timeout(std::time::Duration::from_secs(60)).expect("the open's job is about to read the file");
    let (first, second) = (root.join("first.mp4"), root.join("second.mp4"));
    std::fs::copy(&proxy, &first).unwrap();
    std::fs::copy(&proxy, &second).unwrap();
    let earlier = copy_now(&t, item);
    another_at_its_size_and_time(&a);
    let later = copy_now(&t, item);
    queue_finished(&mut t, item, crate::proxies::OnDone::AttachProxies, &first, earlier);
    queue_finished(&mut t, item, crate::proxies::OnDone::AttachProxies, &second, later);
    crate::proxies::poll(&mut t);
    let m = t.project.item(item).unwrap().as_media().unwrap().clone();
    assert_eq!(m.proxy, Some(MediaRef::File { path: second.to_string_lossy().into_owned() }), "the job queued last is applied last");
    release.send(()).unwrap();
    reads_landed(&mut t);
    let m = t.project.item(item).unwrap().as_media().unwrap().clone();
    assert!(!m.proxy_is_stale(), "the read finds the file the later copy read, so its proxy is current");
}

/// The read that lands over a proxy job's copy is the path's latest read thereafter: an undo
/// takes that read, not the copy's, so a history change can't make the copy's file current
/// again behind the read that replaced it.
#[test]
fn undoing_an_edit_after_a_read_landed_over_a_copy_takes_the_read_not_the_copy() {
    let Proxied { mut s, item, root, a, b, .. } = proxied("read-after-copy-undo");
    let saved = root.join("p.fcproj").to_string_lossy().into_owned();
    s.execute("file.saveAs", json!({"path": saved})).unwrap();
    let dated = |secs| {
        let at = std::time::SystemTime::now() + std::time::Duration::from_secs(secs);
        std::fs::File::options().write(true).open(&a).unwrap().set_modified(at).unwrap();
    };
    dated(2); // so the open reads the file anew
    let files = std::sync::Arc::new(TestFiles::default());
    let (release, reached) = files.hold_next_reader(false);
    let mut t = Session::new(files.clone());
    t.execute("file.open", json!({"path": saved})).unwrap();
    reached.recv_timeout(std::time::Duration::from_secs(60)).expect("the open's job is about to read the file");
    job_proxy_current_before_the_read(&mut t, item);
    // the edit to undo, taken while the item records the job's copy: what an undo brings back is
    // this project, copy record and all, and only re-taking the latest read keeps the read that
    // lands later on the item
    let late = root.join("late.mov");
    make_movie(&late, DemoScene::OceanSunset, W, H, 12);
    t.execute("file.import", json!({"paths": [late.to_string_lossy()]})).unwrap();
    std::fs::rename(&b, &a).unwrap();
    dated(9);
    release.send(()).unwrap();
    reads_landed(&mut t);
    assert!(t.project.item(item).unwrap().as_media().unwrap().proxy_is_stale());
    t.execute("edit.undo", json!({})).unwrap();
    let m = t.project.item(item).unwrap().as_media().unwrap().clone();
    assert_eq!(
        m.last_read.as_ref().and_then(|r| r.identity),
        Some(crate::relink::identity_of(&*t.services, &a.to_string_lossy()).unwrap()),
        "the undo takes the read that landed, not the copy's older one"
    );
    assert!(m.proxy_is_stale(), "the undo leaves the read's file current, not the copy's");
}

/// A proxy whose header is still being fetched (the browser) is not attached and not refused for
/// good: the command says it is still loading, whatever words the reader's own error uses, and leaves
/// the pending flag set, so its caller runs it again once the bytes are there. A file that is not
/// media is refused as before.
#[test]
fn attaching_a_proxy_still_loading_says_so() {
    let root = tmp_dir("proxy-still-loading");
    let (a, proxy) = (root.join("a.mov"), root.join("proxy.mxf"));
    make_movie(&a, DemoScene::OceanSunset, W, H, 12);
    make_movie_at(&proxy, DemoScene::OceanSunset, W / 2, H / 2, filmcraft_time::FrameRate::FPS_24, 12, 0);
    let (mut s, items, _) = session_with(&[&a]);
    s.services = std::sync::Arc::new(crate::relink_tests::OpenLoadingOnce::worded(".mxf"));
    let params = json!({"item": items[0].0, "path": proxy.to_string_lossy()});

    let _ = filmcraft_media::pending::take();
    let first = s.execute("media.attachProxies", params.clone());
    assert!(filmcraft_media::pending::take(), "the proxy's read was still loading: {first:?}");
    let error = first.expect_err("not attached yet").to_string();
    assert!(error.contains("still loading"), "{error}");
    assert_eq!(s.project.item(items[0]).unwrap().as_media().unwrap().proxy, None);

    s.execute("media.attachProxies", params).unwrap();
    assert!(s.project.item(items[0]).unwrap().as_media().unwrap().proxy.is_some(), "attached once it has loaded");
    assert!(!filmcraft_media::pending::take(), "nothing was left loading");

    let not_media = root.join("notes.txt");
    std::fs::write(&not_media, b"not media").unwrap();
    let refused = s.execute("media.attachProxies", json!({"item": items[0].0, "path": not_media.to_string_lossy()})).expect_err("not a proxy").to_string();
    assert!(!refused.contains("still loading"), "{refused}");
    assert!(!filmcraft_media::pending::take(), "a refusal is no deferral");
    let _ = std::fs::remove_dir_all(&root);
}

/// `file.mediaPropertiesFile` of a file whose header is still being fetched (the browser) says so,
/// whatever words the reader's own error uses, and leaves the pending flag set, where its caller can
/// run it again; once the bytes are there it answers.
#[test]
fn media_properties_file_reports_a_deferred_open_as_still_loading() {
    let root = tmp_dir("properties-still-loading");
    let a = root.join("a.mxf");
    make_movie_at(&a, DemoScene::OceanSunset, W, H, filmcraft_time::FrameRate::FPS_24, 12, 0);
    let mut s = Session { services: std::sync::Arc::new(crate::relink_tests::OpenLoadingOnce::worded(".mxf")), ..Session::default() };
    let params = json!({"path": a.to_string_lossy()});

    let _ = filmcraft_media::pending::take();
    let first = s.execute("file.mediaPropertiesFile", params.clone());
    assert!(filmcraft_media::pending::take(), "the header's read was still loading: {first:?}");
    let error = first.expect_err("no answer yet").to_string();
    assert!(error.contains("still loading"), "{error}");

    let info = s.execute("file.mediaPropertiesFile", params).unwrap();
    assert_eq!(info["video"]["width"], json!(W), "{info}");
    assert!(!filmcraft_media::pending::take());

    let not_media = root.join("notes.txt");
    std::fs::write(&not_media, b"not media").unwrap();
    let refused = s.execute("file.mediaPropertiesFile", json!({"path": not_media.to_string_lossy()})).expect_err("not media").to_string();
    assert!(!refused.contains("still loading"), "{refused}");
    assert!(!filmcraft_media::pending::take(), "a refusal is no deferral");
    let _ = std::fs::remove_dir_all(&root);
}

/// Always Deinterlace reads the original; when the pool has recorded the original missing, the monitors
/// show the clip's current proxy as it is (the stage is bypassed, and the clip says so), not the
/// missing slate. Export and previews keep to the original.
#[test]
fn always_deinterlace_shows_the_proxy_when_the_original_is_missing() {
    use filmcraft_render::{SourceProvider, StageSource};
    let Proxied { mut s, item, root, a, proxy, .. } = proxied("deinterlace-proxy-missing");
    let clip = s.active_sequence().unwrap().video_tracks[0].items[0].id.0;
    let field_options = |s: &mut Session, processing: &str| s.execute("clip.fieldOptions", json!({"clips": [clip], "processing": processing})).unwrap();
    field_options(&mut s, "alwaysDeinterlace");
    let monitor = |s: &Session| s.media.provider(s.project.clone(), s.services.clone());
    // what the source is: its kind, and the width of the pictures it gives
    let width = |source: Option<StageSource>| {
        let picture = |src: SharedSource| src.video_frame(FrameRequest { time: Tick::ZERO, scale: 1.0 }).unwrap().width;
        match source {
            Some(StageSource::Original(src)) => ("original", picture(src)),
            Some(StageSource::Bypassed(src)) => ("bypassed", picture(src)),
            None => ("none", 0),
        }
    };

    // the original is there: the stage reads it, whatever the proxy
    assert_eq!(width(monitor(&s).stage_source(item)), ("original", W), "original first");
    assert_eq!(s.execute("clip.fieldOptions", json!({"clips": [clip], "processing": "alwaysDeinterlace"})).unwrap()["status"][0]["bypassed"], json!(false));

    // the project opened again with its original missing, as when its drive is disconnected
    let saved = root.join("p.fcproj").to_string_lossy().into_owned();
    s.execute("file.saveAs", json!({"path": saved})).unwrap();
    std::fs::rename(&a, root.join("away.mov")).unwrap();
    s.execute("file.open", json!({"path": saved})).unwrap();
    s.execute("media.toggleProxies", json!({"enabled": true})).unwrap();
    let original = width(monitor(&s).full_res_source(item).map(StageSource::Original));
    assert_eq!(original.0, "original");
    assert_eq!(
        s.media.offline_status(item).map(|status| status.reason),
        Some(filmcraft_render::offline::OfflineReason::Missing),
        "setup: the pool recorded the original missing"
    );

    let proxy_width = file_width(&s, &proxy);
    assert_ne!(proxy_width, W, "setup: the proxy has its own size");
    assert_eq!(width(monitor(&s).stage_source(item)), ("bypassed", proxy_width), "the proxy, not the slate");
    let shown = frame_rgba(&mut s, 5, 1.0);
    field_options(&mut s, "none");
    assert_eq!(shown, frame_rgba(&mut s, 5, 1.0), "the proxy as it is: the same as without the stage");
    field_options(&mut s, "alwaysDeinterlace");

    // exports and previews read the original only: its slate, at the original's size
    let export = s.media.full_res_provider(s.project.clone(), s.services.clone());
    assert_eq!(width(export.stage_source(item)), ("original", W));
    assert!(export.stage_source(item).is_some_and(|source| matches!(source, StageSource::Original(src) if src.is_offline_slate())), "the slate");

    // what a frame reports as drawn offline is the same for the clip whose stage is bypassed as for one that shows its
    // proxy over the missing original without a stage
    let reported = |s: &Session| {
        let (_, offline) = s.try_render_program_with_offline_at(1.0, Tick::ZERO).unwrap();
        offline.iter().map(|m| (m.item, m.status)).collect::<Vec<_>>()
    };
    let bypassed = reported(&s);
    field_options(&mut s, "none");
    let ordinary = reported(&s);
    field_options(&mut s, "alwaysDeinterlace");
    assert_eq!(bypassed, vec![(item.0, "missing")], "the missing original is reported");
    assert_eq!(bypassed, ordinary, "a bypassed clip is reported as an ordinarily proxied one with a missing original");

    let status = s.execute("clip.fieldOptions", json!({"clips": [clip], "processing": "alwaysDeinterlace"})).unwrap();
    assert_eq!(status["status"][0]["bypassed"], json!(true), "{status}");
    let notes = status["status"][0]["notes"].as_array().unwrap();
    assert!(notes.iter().any(|n| n.as_str().is_some_and(|n| n.contains("proxy is shown as it is"))), "{notes:?}");
}

/// The Deinterlace effect's notes say, as Field Options' status does, that the monitors show the
/// proxy of a clip whose original is missing, both for commands and for the Effect Controls (which
/// never open a file: they only know of a proxy that is already open).
#[test]
fn deinterlace_effect_notes_say_the_proxy_is_shown_when_the_original_is_missing() {
    use filmcraft_render::{SourceProvider, StageSource};
    let note = filmcraft_render::deinterlace::Note::ProxyShownOriginalMissing;
    let Proxied { mut s, item, root, a, .. } = proxied("deinterlace-effect-proxy-missing");
    let clip = s.active_sequence().unwrap().video_tracks[0].items[0].id.0;
    s.execute("effects.apply", json!({"clips": [clip], "effect": "Deinterlace"})).unwrap();
    let saved = root.join("p.fcproj").to_string_lossy().into_owned();
    s.execute("file.saveAs", json!({"path": saved})).unwrap();
    std::fs::rename(&a, root.join("away.mov")).unwrap();
    s.execute("file.open", json!({"path": saved})).unwrap();
    s.execute("media.toggleProxies", json!({"enabled": true})).unwrap();
    let notes = |s: &Session| {
        let track_item = s.active_sequence().unwrap().video_tracks[0].items[0].clone();
        let at = track_item.effects.iter().position(|e| e.effect == "deinterlace").expect("the effect");
        (crate::clip_ops::deinterlace_instance_notes(s, &track_item, at), crate::clip_ops::deinterlace_instance_notes_cached(s, &track_item, at))
    };
    let cached_notes = |s: &Session| {
        let track_item = s.active_sequence().unwrap().video_tracks[0].items[0].clone();
        let at = track_item.effects.iter().position(|e| e.effect == "deinterlace").expect("the effect");
        crate::clip_ops::deinterlace_instance_notes_cached(s, &track_item, at)
    };
    // nothing has read the original yet: the cached lookup doesn't know that it is missing
    let cached = cached_notes(&s);
    assert!(!cached.contains(&note), "{cached:?}");

    let monitor = s.media.provider(s.project.clone(), s.services.clone());
    assert!(matches!(monitor.stage_source(item), Some(StageSource::Bypassed(_))), "the monitors show the proxy");
    let (asked, cached) = notes(&s);
    assert!(asked.contains(&note), "{asked:?}");
    assert!(cached.contains(&note), "the proxy is open now: {cached:?}");
}

/// Resumed ingest uses the import's original settings, not the project's current ingest action.
#[test]
fn ingest_with_uses_the_supplied_settings() {
    let root = tmp_dir("ingest-explicit-settings");
    let source = root.join("a.mov");
    make_movie(&source, DemoScene::Aurora, 160, 96, 4);
    let (mut s, items, _) = session_with(&[&source]);
    let original = filmcraft_project::IngestSettings { enabled: true, action: filmcraft_project::IngestAction::Copy, destination: None, preset: String::new() };
    s.execute(
        "project.ingestSettings",
        json!({"enabled": true, "action": "transcode", "destination": root.join("Changed").to_string_lossy(), "preset": "prores_proxy_half"}),
    )
    .unwrap();
    let r = crate::proxies::ingest_with(&mut s, &items[..1], &original).unwrap();
    assert!(!r["copied"].as_array().unwrap().is_empty(), "the original copy action must run: {r}");
    assert!(r["job"].is_null(), "a transcode job must not start with the original copy settings: {r}");
    let _ = std::fs::remove_dir_all(&root);
}
