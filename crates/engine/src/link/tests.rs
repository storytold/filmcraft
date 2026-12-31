use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use filmcraft_link::{LEASE_PROTOCOL, LeaseRecord, LinkResponse, RenderRequest, RenderResult, lease_path, render_cache_key};
use filmcraft_project::ItemId;
use filmcraft_time::Tick;
use serde_json::json;

use super::*;

fn linked_session(tag: &str) -> (Session, ItemId, tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut source = Session::default();
    let created = source
        .execute("composition.create", json!({"name": "Hero", "width": 64, "height": 36, "durationSeconds": 2.0, "fps": 24, "background": "#0000FF"}))
        .expect("fixture composition");
    let fixture = ItemId(created["item"].as_u64().expect("composition item"));
    source.execute("compositing.layer.add", json!({"kind": "solid", "color": [1.0, 0.0, 0.0, 1.0], "size": 1.0})).expect("red solid");
    let doc = source.project.sequence(fixture).expect("fixture sequence").composition.as_ref().expect("fixture doc").document.clone();
    let text = filmcraft_compositing::export_effectcraft_project(&doc, &std::collections::BTreeMap::new(), None, &[]).expect("export fixture");
    let path = dir.path().join(format!("{tag}.ecproj"));
    std::fs::write(&path, text).expect("write fixture");
    let mut session = Session { prefs_path: Some(dir.path().join("preferences.json")), ..Default::default() };
    let opened = session.execute("composition.openEffectCraft", json!({"path": path.to_string_lossy()})).expect("open linked project");
    let comp = ItemId(opened["item"].as_u64().expect("linked item"));
    (session, comp, dir, path)
}

fn png_bytes(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
    let pixels = rgba.iter().copied().cycle().take(width as usize * height as usize * 4).collect::<Vec<_>>();
    encode_png(width, height, &pixels).expect("encode test png")
}

fn write_registration(dir: &std::path::Path, endpoint: &str, token: &str) -> std::path::PathBuf {
    let path = dir.join("effectcraft.json");
    std::fs::write(
        &path,
        serde_json::to_string(&json!({
            "protocol": filmcraft_link::PROTOCOL_VERSION,
            "app": "effectcraft",
            "name": "EffectCraft",
            "version": "1.2.3",
            "endpoint": endpoint,
            "token": token,
        }))
        .expect("registration json"),
    )
    .expect("write registration");
    path
}

#[test]
fn linked_frame_uses_the_peer_cache_and_invalidates_after_a_new_revision() {
    let (mut session, comp, dir, _project_path) = linked_session("peer");
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&calls);
    let output_dir = dir.path().join("peer-output");
    std::fs::create_dir_all(&output_dir).expect("peer output dir");
    let output = output_dir.join("frame.png");
    let server = filmcraft_link::LinkServer::spawn("127.0.0.1:0", "secret-token", "effectcraft", "1.2.3", &["render"], move |request| {
        let LinkRequest::Render(request) = request else { panic!("render request expected") };
        let count = seen.fetch_add(1, Ordering::SeqCst) + 1;
        let key = render_cache_key(&request).expect("request key");
        write_peer_png(&output, &request, count);
        LinkResponse::Render(RenderResult {
            request_id: request.request_id,
            cache_key: key,
            revision: request.source.document.revision.unwrap_or_default(),
            path: output.to_string_lossy().to_string(),
            width: request.width,
            height: request.height,
            format: "png".into(),
        })
    })
    .expect("peer server");
    let registry = write_registration(dir.path(), server.endpoint(), "secret-token");

    let first = session
        .execute(COMMAND, json!({"item": comp.0, "time": 0, "width": 64, "height": 36, "quality": "proxy", "registry": registry.to_string_lossy()}))
        .expect("peer render");
    assert_eq!(first["source"], json!("peer"), "{first}");
    assert_eq!(first["peer"]["available"], json!(true), "{first}");
    assert_eq!((first["width"].as_u64(), first["height"].as_u64()), (Some(64), Some(36)), "{first}");
    let cached_path = std::path::PathBuf::from(first["path"].as_str().expect("cache path"));
    assert!(cached_path.is_file(), "the peer render is copied into FilmCraft's cache");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let first_key = first["cacheKey"].as_str().expect("cache key").to_owned();

    let second = session
        .execute(COMMAND, json!({"item": comp.0, "time": 0, "width": 64, "height": 36, "quality": "proxy", "registry": registry.to_string_lossy()}))
        .expect("cache hit");
    assert_eq!(second["source"], json!("cache"), "{second}");
    assert_eq!(second["cacheKey"], json!(first_key));
    assert_eq!(calls.load(Ordering::SeqCst), 1, "a cache hit does not call the peer again");

    // A FilmCraft edit writes back a new file revision; the old cache entry no longer matches.
    session.execute("compositing.layer.add", json!({"kind": "solid", "color": [0.0, 1.0, 0.0, 1.0], "size": 0.5})).expect("edit linked comp");
    let third = session
        .execute(COMMAND, json!({"item": comp.0, "time": 0, "width": 64, "height": 36, "quality": "proxy", "registry": registry.to_string_lossy()}))
        .expect("new revision render");
    assert_eq!(third["source"], json!("peer"), "{third}");
    assert_ne!(third["cacheKey"], json!(first_key), "a new revision has a new cache key");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

fn write_peer_png(output: &std::path::Path, request: &RenderRequest, count: usize) {
    let pixels = if count == 1 { [255u8, 0, 0, 255] } else { [0u8, 255, 0, 255] };
    std::fs::write(output, png_bytes(request.width, request.height, pixels)).expect("write peer png");
}

const COMMAND: &str = "composition.renderLinkedFrame";

#[test]
fn linked_frame_falls_back_to_local_render_and_the_preview_cache() {
    let (mut session, comp, dir, _path) = linked_session("local");
    let missing_registry = dir.path().join("missing.json");
    let rendered = session
        .execute(COMMAND, json!({"item": comp.0, "time": 0, "width": 64, "height": 36, "quality": "proxy", "registry": missing_registry.to_string_lossy()}))
        .expect("local fallback");
    assert_eq!(rendered["source"], json!("local"), "{rendered}");
    assert_eq!(rendered["peer"]["available"], json!(false), "{rendered}");
    assert!(rendered["peer"]["error"].as_str().is_some_and(|error| !error.is_empty()), "{rendered}");
    let path = std::path::PathBuf::from(rendered["path"].as_str().expect("cache path"));
    assert!(path.is_file(), "the local fallback is cached");
    let bytes = std::fs::read(&path).expect("cached bytes");
    let (w, h, rgba) = decode_png(&bytes).expect("valid cached png");
    assert_eq!((w, h), (64, 36));
    assert!(rgba[0] > 180 && rgba[1] < 80, "the fixture's red solid renders: {:?}", &rgba[..4]);

    let preview = cached_linked_preview(&session, comp, Tick::ZERO, 64, 36).expect("preview reads the cached proxy frame");
    assert_eq!((preview.0, preview.1), (64, 36));
    assert!(preview.2[0] > 180 && preview.2[1] < 80);

    let cached = session
        .execute(COMMAND, json!({"item": comp.0, "time": 0, "width": 64, "height": 36, "quality": "proxy", "registry": missing_registry.to_string_lossy()}))
        .expect("second call hits the cache");
    assert_eq!(cached["source"], json!("cache"), "{cached}");

    let refused = session.execute(
        COMMAND,
        json!({"item": comp.0, "time": 0, "width": 64, "height": 36, "registry": missing_registry.to_string_lossy(), "allowLocal": false, "refresh": true}),
    );
    assert!(refused.is_err(), "allowLocal:false reports the unavailable peer instead of rendering locally");

    let bad_quality = session.execute(COMMAND, json!({"item": comp.0, "quality": "draft"})).unwrap_err().to_string();
    assert!(bad_quality.contains("`quality`"), "{bad_quality}");
}

#[test]
fn active_link_lease_blocks_writes_and_an_expired_lease_is_reclaimed() {
    let (mut session, comp, dir, project_path) = linked_session("lease");
    let lock_path = lease_path(&project_path);
    let document = project_path.to_string_lossy().to_string();
    let active = LeaseRecord {
        protocol: LEASE_PROTOCOL,
        document: document.clone(),
        owner: "effectcraft".into(),
        instance: "other-instance".into(),
        pid: 4242,
        acquired_at_ms: 1,
        expires_at_ms: u64::MAX,
    };
    std::fs::write(&lock_path, serde_json::to_vec(&active).unwrap()).unwrap();

    let status = session.execute("composition.leaseStatus", json!({"composition": comp.0})).expect("lease status");
    assert_eq!((status["present"].as_bool(), status["active"].as_bool()), (Some(true), Some(true)), "{status}");
    assert_eq!(status["lease"]["owner"], json!("effectcraft"), "{status}");
    assert_eq!(status["lease"]["pid"], json!(4242), "{status}");

    let before = session.project.clone();
    let file_before = std::fs::read(&project_path).unwrap();
    let error = session
        .execute("compositing.layer.add", json!({"composition": comp.0, "kind": "solid", "color": [0.0, 1.0, 0.0, 1.0], "size": 0.5}))
        .expect_err("an active foreign lease blocks the write")
        .to_string();
    assert!(error.contains("locked by effectcraft") && error.contains("4242"), "{error}");
    assert_eq!(session.project.as_ref(), before.as_ref(), "the refused edit is rolled back");
    assert_eq!(std::fs::read(&project_path).unwrap(), file_before, "the linked file is untouched");

    // A crash leaves an expired lease; FilmCraft reclaims it and releases its own lease after the write.
    let expired = LeaseRecord { acquired_at_ms: 1, expires_at_ms: 2, ..active.clone() };
    std::fs::write(&lock_path, serde_json::to_vec(&expired).unwrap()).unwrap();
    let status = session.execute("composition.leaseStatus", json!({"composition": comp.0})).unwrap();
    assert_eq!((status["present"].as_bool(), status["active"].as_bool()), (Some(true), Some(false)), "{status}");
    session
        .execute("compositing.layer.add", json!({"composition": comp.0, "kind": "solid", "color": [0.0, 1.0, 0.0, 1.0], "size": 0.5}))
        .expect("expired lease reclaimed");
    assert!(!lock_path.exists(), "the writer removes its lease after replacing the file");

    // A malformed or newer sidecar fails closed: no write and an explicit status error.
    std::fs::write(&lock_path, b"{ not a lease").unwrap();
    let before = session.project.clone();
    let file_before = std::fs::read(&project_path).unwrap();
    let error = session
        .execute("compositing.layer.add", json!({"composition": comp.0, "kind": "text", "text": "blocked"}))
        .expect_err("an invalid lease blocks the write")
        .to_string();
    assert!(error.contains("invalid link lease"), "{error}");
    assert_eq!(session.project.as_ref(), before.as_ref());
    assert_eq!(std::fs::read(&project_path).unwrap(), file_before);
    assert!(session.execute("composition.leaseStatus", json!({"composition": comp.0})).is_err());
    std::fs::remove_file(&lock_path).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn wrong_peer_token_falls_back_and_bad_link_credentials_are_reported() {
    let (mut session, comp, dir, _path) = linked_session("auth");
    let server = filmcraft_link::LinkServer::spawn("127.0.0.1:0", "right-token", "effectcraft", "1.2.3", &["render"], |_| {
        LinkResponse::error("unexpected", "handler must not run")
    })
    .expect("peer server");
    let registry = write_registration(dir.path(), server.endpoint(), "wrong-token");
    let rendered = session
        .execute(COMMAND, json!({"item": comp.0, "time": 0, "width": 64, "height": 36, "registry": registry.to_string_lossy()}))
        .expect("local fallback after auth failure");
    assert_eq!(rendered["source"], json!("local"), "{rendered}");
    assert!(rendered["peer"]["error"].as_str().is_some_and(|error| !error.is_empty()), "{rendered}");
    let strict = session
        .execute(COMMAND, json!({"item": comp.0, "width": 64, "height": 36, "registry": registry.to_string_lossy(), "allowLocal": false, "refresh": true}));
    assert!(strict.unwrap_err().to_string().contains("EffectCraft"), "the peer error names the source");
}
