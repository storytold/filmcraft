use super::*;
use std::net::TcpListener;

const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

#[test]
fn missing_or_invalid_token_leaves_the_listener_closed() {
    let missing = std::env::temp_dir().join(format!("filmcraft-missing-token-{}", std::process::id())).join("token");
    for options in [
        ControlOptions { port: Some(0), ..Default::default() },
        ControlOptions { port: Some(0), token: Some("short".into()), ..Default::default() },
        ControlOptions { port: Some(0), token: Some("z".repeat(64)), ..Default::default() },
        ControlOptions { port: Some(0), token_file: Some(missing.clone()), ..Default::default() },
    ] {
        let (_, listener, why) = start(&options, &egui::Context::default());
        assert!(listener.is_none());
        assert_eq!(why, Some(DisabledWhy::Token));
        assert!(!missing.exists());
    }
}

#[test]
fn a_refused_bind_is_reported_and_leaves_the_listener_closed() {
    let held = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = held.local_addr().unwrap().port();
    let options = ControlOptions { port: Some(port), token: Some(TOKEN.into()), ..Default::default() };
    let (_, listener, why) = start(&options, &egui::Context::default());
    assert!(listener.is_none());
    assert!(matches!(&why, Some(DisabledWhy::Bind { port: p, .. }) if *p == port));
    assert!(why.unwrap().reason().contains("in use"));
}
