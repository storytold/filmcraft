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
fn xml_escape_drops_characters_xml_cannot_hold() {
    assert_eq!(xml_escape("a<b>&\"'\u{1}\u{FFFF}c\t"), "a&lt;b&gt;&amp;&quot;&apos;c\t");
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

#[test]
fn a_speaker_name_with_line_breaks_stays_on_one_line() {
    let s = Script {
        title: String::new(),
        paragraphs: vec![Paragraph { start: Tick::ZERO, speaker: Some("Ann\r\nLee\n".into()), text: "Hi.".into() }],
        timecodes: false,
        speakers: true,
    };
    assert_eq!(s.prefix(&s.paragraphs[0]), "Ann Lee: ");
    assert_eq!(String::from_utf8(txt(&s)).unwrap(), "\u{FEFF}Ann Lee: Hi.\r\n");
}

#[test]
fn txt_normalizes_multiline_titles_and_the_complete_speaker_line() {
    let script = Script {
        title: " First\r\n Scene ".into(),
        paragraphs: vec![Paragraph { start: Tick::ZERO, speaker: Some("Ann\nLee".into()), text: "First\nSecond".into() }],
        timecodes: false,
        speakers: true,
    };
    let output = String::from_utf8(txt(&script)).unwrap();
    assert!(output.starts_with("\u{FEFF}First Scene\r\n\r\nAnn Lee: First\r\nSecond\r\n"), "{output:?}");
    assert!(!output.replace("\r\n", "").contains('\n'), "all line endings are CRLF");
}

#[test]
fn hwpx_keeps_an_embedded_line_break_in_its_transcript_paragraph() {
    let script = Script {
        title: String::new(),
        paragraphs: vec![Paragraph { start: Tick::ZERO, speaker: None, text: "First\nSecond".into() }],
        timecodes: false,
        speakers: false,
    };
    let bytes = hwpx::write(&script).unwrap();
    let mut archive = craft_zip::Archive::open(&bytes, craft_zip::Limits { max_entries: 10, max_total_bytes: 1 << 20 }).unwrap();
    let section = String::from_utf8(archive.read("Contents/section0.xml", 1 << 20).unwrap().unwrap()).unwrap();
    assert_eq!(section.matches("<hp:p ").count(), 1);
    assert!(section.contains("<hp:lineBreak/>"));
}
