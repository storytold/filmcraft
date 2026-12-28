use serde_json::json;

use super::*;
use crate::Session;

/// The demo project with the first A1 clip transcribed: "Hello & <world>." (Speaker 1), a pause,
/// "A greeting A reply" (Speaker 2).
fn session() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let q = s.active_sequence().unwrap();
    let a = &q.audio_tracks[0].items[0];
    let (item, sin) = (a.item, a.source_in);
    let sec = |x: f64| sin + Tick::from_seconds_f64(x);
    let words = [("Hello", 0.2, 0.5, 0), ("&", 0.6, 0.7, 0), ("<world>.", 0.8, 1.2, 0), ("A greeting", 3.0, 3.6, 1), ("A reply", 3.7, 4.4, 1)]
        .into_iter()
        .map(|(text, start, end, speaker)| json!({"text": text, "start": sec(start), "end": sec(end), "speaker": speaker}))
        .collect::<Vec<_>>();
    s.execute("transcript.set", json!({"item": item.0, "transcript": {"language": "en", "words": words}})).unwrap();
    s
}

#[test]
fn txt_has_a_bom_crlf_lines_and_one_paragraph_per_speaker() {
    let mut s = session();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("script.txt");
    let r = s.execute("transcript.export", json!({"path": path.to_string_lossy()})).unwrap();
    assert_eq!(r["format"], "txt");
    assert_eq!(r["paragraphs"], 2);
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(&bytes[..3], b"\xEF\xBB\xBF", "a UTF-8 BOM so Notepad reads Korean text");
    let text = String::from_utf8(bytes[3..].to_vec()).unwrap();
    let title = s.project.item(s.state.active_sequence.unwrap()).unwrap().name.clone();
    assert_eq!(text, format!("{title}\r\n\r\nSpeaker 1: Hello & <world>.\r\n\r\nSpeaker 2: A greeting A reply\r\n"));
}

#[test]
fn timecodes_and_speakers_follow_the_options() {
    let s = session();
    let start = s.active_sequence().unwrap().audio_tracks[0].items[0].start;
    let timed = script(&s, true, false, Tick::from_seconds_f64(1.5)).unwrap();
    assert_eq!(timed.prefix(&timed.paragraphs[0]), format!("[{}] ", timecode(start + Tick::from_seconds_f64(0.2))));
    let plain = script(&s, false, false, Tick::from_seconds_f64(1.5)).unwrap();
    assert_eq!(plain.prefix(&plain.paragraphs[1]), "");
    assert_eq!(timecode(Tick::from_seconds_f64(3723.9)), "01:02:03");
    assert_eq!(timecode(Tick(-5)), "00:00:00");
}

#[test]
fn the_format_comes_from_the_parameter_or_the_extension() {
    let mut s = session();
    let dir = tempfile::tempdir().unwrap();
    let docx = dir.path().join("Script.DOCX");
    let r = s.execute("transcript.export", json!({"path": docx.to_string_lossy()})).unwrap();
    assert_eq!(r["format"], "docx");
    assert_eq!(&std::fs::read(&docx).unwrap()[..2], b"PK");
    // a name without a known extension and no `format` is plain text
    let other = dir.path().join("script.out");
    assert_eq!(s.execute("transcript.export", json!({"path": other.to_string_lossy()})).unwrap()["format"], "txt");
    let bad = s.execute("transcript.export", json!({"path": other.to_string_lossy(), "format": "pdf"}));
    assert!(bad.is_err(), "an unknown format is refused, not written as something else");
    assert_eq!(Format::from_name(".HWPX"), Some(Format::Hwpx));
}

#[test]
fn hostile_parameters_give_errors() {
    let mut s = session();
    assert!(s.execute("transcript.export", json!({})).is_err(), "no path");
    assert!(s.execute("transcript.export", json!({"path": 7})).is_err());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.txt");
    for gap in [json!(-1.0), json!(1e300), json!("x")] {
        let r = s.execute("transcript.export", json!({"path": path.to_string_lossy(), "paragraphGapSeconds": gap}));
        assert!(r.is_ok(), "{gap}: {r:?}");
    }
    // a path that cannot be written is an error
    let missing = dir.path().join("no/such/dir/a.txt");
    assert!(s.execute("transcript.export", json!({"path": missing.to_string_lossy()})).is_err());
}

#[test]
fn a_sequence_without_a_transcript_is_refused() {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.txt");
    assert!(s.execute("transcript.export", json!({"path": path.to_string_lossy()})).is_err());
    assert!(!path.exists(), "nothing is written");
}

#[test]
fn text_only_export_has_no_times_or_speakers() {
    let mut s = session();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("words.txt");
    s.execute("transcript.export", json!({"path": path.to_string_lossy(), "timecodes": false, "speakers": false})).unwrap();
    let text = String::from_utf8(std::fs::read(&path).unwrap()[3..].to_vec()).unwrap();
    assert!(text.ends_with("\r\n\r\nHello & <world>.\r\n\r\nA greeting A reply\r\n"), "{text}");
    assert!(!text.contains('[') && !text.contains("Speaker"), "{text}");
    // with times on, each paragraph starts with its time
    s.execute("transcript.export", json!({"path": path.to_string_lossy(), "timecodes": true, "speakers": false})).unwrap();
    let text = String::from_utf8(std::fs::read(&path).unwrap()[3..].to_vec()).unwrap();
    assert_eq!(text.matches("\r\n[").count(), 2, "{text}");
}

/// A transcript, a speaker and a sequence name can all come from a file or an agent with line breaks
/// and control characters in them: every format gets one-line labels, and no character that a word
/// processor takes as a command.
#[test]
fn line_breaks_and_control_characters_reach_no_format() {
    let mut s = session();
    let item = s.active_sequence().unwrap().audio_tracks[0].items[0].item;
    s.execute("sequence.settings", json!({"name": " First\r\n Scene "})).unwrap();
    let mut transcript = filmcraft_project::transcript::Transcript::clone(s.project.transcripts.get(&item).unwrap());
    transcript.words[0].text = "One\r\nTwo\u{C}Three\u{1}\u{FFFC}".into();
    transcript.speakers[0].name = "Ann\r\nLee\n".into();
    s.execute("transcript.set", json!({"item": item.0, "transcript": transcript})).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut export = |name: &str| {
        let path = dir.path().join(name);
        s.execute("transcript.export", json!({"path": path.to_string_lossy()})).unwrap();
        std::fs::read(path).unwrap()
    };
    let txt = String::from_utf8(export("a.txt")).unwrap();
    assert!(txt.starts_with("\u{FEFF}First Scene\r\n\r\nAnn Lee: One\r\nTwo\r\nThree & <world>.\r\n"), "{txt:?}");
    assert!(!txt.replace("\r\n", "").contains(['\r', '\n']), "{txt:?}");
    let docx = craft_docx::read(&export("a.docx")).unwrap();
    let paragraphs: Vec<&str> = docx.body.iter().filter_map(|b| b.as_para()).map(|p| p.text.as_str()).collect();
    assert_eq!(paragraphs[..2], ["First Scene", "Ann Lee: One\nTwo\nThree & <world>."]);
}

#[test]
fn replace_false_leaves_a_file_already_there_alone() {
    let mut s = session();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.txt");
    let params = json!({"path": path.to_string_lossy(), "replace": false});
    s.execute("transcript.export", params.clone()).unwrap();
    std::fs::write(&path, "mine").unwrap();
    assert!(s.execute("transcript.export", params).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "mine");
}
