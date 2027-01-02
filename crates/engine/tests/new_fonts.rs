//! Fonts installed while a session runs (#5083). Its own test binary: the test starts it again with
//! a home folder of its own, so the user's fonts stay out of it.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::Ordering;

use filmcraft_engine::{Job, JobKind, Session};
use serde_json::json;

const TEST: &str = "fonts_list_finds_a_font_installed_while_the_session_runs";
const HOME: &str = "FILMCRAFT_TEST_FONT_HOME";

#[test]
fn fonts_list_finds_a_font_installed_while_the_session_runs() {
    match std::env::var_os(HOME) {
        Some(home) => install_while_the_session_runs(&user_fonts(Path::new(&home))),
        None => run_with_an_empty_home(),
    }
}

fn run_with_an_empty_home() {
    let home = tempfile::tempdir().unwrap();
    let mut test = Command::new(std::env::current_exe().unwrap());
    test.args(["--exact", TEST, "--nocapture"]);
    for name in [HOME, "HOME", "LOCALAPPDATA"] {
        test.env(name, home.path());
    }
    let run = test.output().unwrap();
    assert!(run.status.success(), "{}{}", String::from_utf8_lossy(&run.stdout), String::from_utf8_lossy(&run.stderr));
}

fn install_while_the_session_runs(fonts: &Path) {
    std::fs::create_dir_all(fonts).unwrap();
    std::fs::write(fonts.join("old.ttf"), inter_named("Oldfn")).unwrap();
    let mut session = Session::default();
    let lists = |session: &mut Session, family: &str| session.execute("fonts.list", json!({})).unwrap().to_string().contains(family);
    let listed = |session: &mut Session| lists(session, "Newfn");
    let export = Job::new(1, "Export".into(), JobKind::Other);
    session.jobs.push(export.clone());
    assert!(lists(&mut session, "Oldfn"), "the first scan is made during a job too");
    export.progress.finished.store(true, Ordering::Relaxed);
    assert!(!listed(&mut session));
    let revision = session.render_revision();
    assert!(!listed(&mut session));
    assert_eq!(session.render_revision(), revision, "no new font, nothing to draw again");

    std::fs::write(fonts.join("new.ttf"), inter_named("Newfn")).unwrap();
    assert!(listed(&mut session));
    assert!(session.render_revision() > revision, "the titles are drawn again");
    assert!(!session.is_dirty(), "a new font is not an edit");
}

/// The folder of the fonts a user installs, in `home`.
fn user_fonts(home: &Path) -> PathBuf {
    home.join(if cfg!(target_os = "macos") {
        "Library/Fonts"
    } else if cfg!(windows) {
        "Microsoft\\Windows\\Fonts"
    } else {
        ".local/share/fonts"
    })
}

/// The bundled Inter under another family name of 5 letters.
fn inter_named(family: &str) -> Vec<u8> {
    let utf16 = |name: &str| name.encode_utf16().flat_map(u16::to_be_bytes).collect::<Vec<u8>>();
    let (from, to) = (utf16("Inter"), utf16(family));
    let mut data = filmcraft_text::fonts::INTER_REGULAR.to_vec();
    for at in 0..data.len() - from.len() {
        if data[at..].starts_with(&from) {
            data[at..at + to.len()].copy_from_slice(&to);
        }
    }
    data
}
