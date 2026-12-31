use super::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

fn source() -> LinkSource {
    LinkSource {
        app: "effectcraft".into(),
        document: LinkDocument { path: "/tmp/hero.ecproj".into(), id: Some("doc-1".into()), revision: Some(revision_of(b"project")) },
        target: LinkTarget { kind: "composition".into(), id: "1".into(), name: Some("Hero".into()) },
    }
}

fn request() -> RenderRequest {
    RenderRequest {
        request_id: "req-1".into(),
        source: source(),
        time: 1000,
        width: 960,
        height: 540,
        quality: RenderQuality::Proxy,
        color_space: "rec709".into(),
        format: "png".into(),
    }
}

#[test]
fn render_cache_key_and_path_change_with_every_input_that_changes_the_pixels() {
    let base = request();
    let key = render_cache_key(&base).expect("valid request has a key");
    validate_cache_key(&key).expect("key is lower-case hex");
    let mut other = base.clone();
    other.source.document.revision = Some(revision_of(b"project edited"));
    assert_ne!(key, render_cache_key(&other).unwrap(), "a new document revision is a new cache entry");
    let mut other = base.clone();
    other.time += 1;
    assert_ne!(key, render_cache_key(&other).unwrap(), "time is part of the key");
    let mut other = base.clone();
    other.quality = RenderQuality::Full;
    assert_ne!(key, render_cache_key(&other).unwrap(), "quality is part of the key");
    let mut other = base.clone();
    other.width = 1920;
    assert_ne!(key, render_cache_key(&other).unwrap(), "size is part of the key");
    assert_eq!(key, render_cache_key(&base).unwrap(), "the same request keeps its key");
    let root = std::path::Path::new("/cache");
    let path = render_cache_path(root, "effectcraft", &key).unwrap();
    assert_eq!(path, root.join("effectcraft").join(&key[..2]).join(format!("{key}.png")));
}

#[test]
fn cache_paths_and_requests_reject_traversal_and_bad_fields() {
    let key = render_cache_key(&request()).unwrap();
    assert!(render_cache_path(std::path::Path::new("/cache"), "../outside", &key).is_err());
    assert!(render_cache_path(std::path::Path::new("/cache"), "effectcraft", "../etc/passwd").is_err());
    let mut bad = request();
    bad.source.document.revision = None;
    assert!(bad.validate().is_err(), "a render request needs a source revision");
    let mut bad = request();
    bad.width = 0;
    assert!(bad.validate().is_err());
    let mut bad = request();
    bad.format = "jpg".into();
    assert!(bad.validate().is_err());
    let mut bad = request();
    bad.source.app = "bad app".into();
    assert!(bad.validate().is_err());
}

#[test]
fn client_and_server_authenticate_and_exchange_a_render_result() {
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&calls);
    let server = LinkServer::spawn("127.0.0.1:0", "secret-token", "effectcraft", "1.2.3", &["render", "open"], move |request| {
        assert!(matches!(request, LinkRequest::Render(_)));
        let count = seen.fetch_add(1, Ordering::SeqCst) + 1;
        let request = match request {
            LinkRequest::Render(request) => request,
            _ => unreachable!(),
        };
        let key = render_cache_key(&request).unwrap();
        LinkResponse::Render(RenderResult {
            request_id: request.request_id,
            cache_key: key,
            revision: request.source.document.revision.unwrap_or_default(),
            path: format!("/cache/frame-{count}.png"),
            width: request.width,
            height: request.height,
            format: "png".into(),
        })
    })
    .expect("server binds");
    let client = LinkClient::connect(server.endpoint(), "secret-token", "filmcraft", Duration::from_secs(2)).expect("client authenticates");
    assert_eq!((client.app.as_str(), client.version.as_str()), ("effectcraft", "1.2.3"));
    assert_eq!(client.capabilities, ["render", "open"]);
    let response = client.request(&LinkRequest::Render(request())).expect("render round trip");
    let LinkResponse::Render(result) = response else { panic!("render result expected") };
    assert_eq!(result.cache_key, render_cache_key(&request()).unwrap());
    assert_eq!(result.path, "/cache/frame-1.png");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn lease_records_validate_expire_and_keep_their_sidecar_name() {
    let record = LeaseRecord {
        protocol: LEASE_PROTOCOL,
        document: "/tmp/hero.ecproj".into(),
        owner: "effectcraft".into(),
        instance: "instance-1".into(),
        pid: 42,
        acquired_at_ms: 1_000,
        expires_at_ms: 31_000,
    };
    record.validate().expect("valid lease");
    assert!(!record.is_expired(30_999));
    assert!(record.is_expired(31_000));
    assert_eq!(record.remaining_ms(1_500), 29_500);
    assert!(record.matches("/tmp/hero.ecproj", "instance-1"));
    assert!(!record.matches("/tmp/hero.ecproj", "other"));
    let mut bad = record.clone();
    bad.protocol = LEASE_PROTOCOL + 1;
    assert!(bad.validate().is_err(), "a newer lease protocol is refused");
    let mut bad = record.clone();
    bad.expires_at_ms = bad.acquired_at_ms;
    assert!(bad.validate().is_err(), "a lease must expire after it was acquired");
    let mut bad = record.clone();
    bad.owner = "bad owner".into();
    assert!(bad.validate().is_err());
    assert_eq!(lease_path(std::path::Path::new("/tmp/hero.ecproj")), std::path::PathBuf::from("/tmp/hero.ecproj.lock"));
}

#[test]
fn wrong_token_and_protocol_errors_do_not_reach_the_handler() {
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&calls);
    let server = LinkServer::spawn("127.0.0.1:0", "secret-token", "effectcraft", "1.2.3", &["render"], move |_| {
        seen.fetch_add(1, Ordering::SeqCst);
        LinkResponse::Status(PeerStatus { app: "effectcraft".into(), version: "1.2.3".into(), protocol: PROTOCOL_VERSION, capabilities: vec!["render".into()] })
    })
    .expect("server binds");
    let error = LinkClient::connect(server.endpoint(), "wrong-token", "filmcraft", Duration::from_secs(2)).err().expect("wrong token refused");
    assert!(matches!(error, LinkError::Auth(_)), "{error}");
    let client = LinkClient::connect(server.endpoint(), "secret-token", "filmcraft", Duration::from_secs(2)).expect("right token authenticates");
    let LinkResponse::Status(status) = client.request(&LinkRequest::Status).expect("status") else { panic!("status expected") };
    assert_eq!(status.app, "effectcraft");
    assert_eq!(calls.load(Ordering::SeqCst), 1, "the rejected client never invoked the handler");
}
