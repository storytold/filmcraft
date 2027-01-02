//! Sequence markers as spreadsheet-safe review notes or plain-text chapters.

use std::fmt::Write as _;

use filmcraft_project::Label;
use filmcraft_time::{TICKS_PER_SECOND, Tick, format_timecode_frames};
use serde_json::{Value, json};

use crate::commands::bad;
use crate::{EngineError, Result, Session};

const CMD: &str = "markers.exportCsv";
const CHAPTERS_CMD: &str = "markers.exportChapters";
const MAX_BYTES: usize = 16 * 1024 * 1024;
const MAX_MARKERS: usize = 100_000;

fn label_name(s: &Session, color: Label) -> &str {
    s.prefs.labels.colors.get(&crate::settings::label_id(color)).map(|c| c.name.trim()).filter(|n| !n.is_empty()).unwrap_or(color.name())
}

fn export_path<'a>(p: &'a Value, command: &str) -> Result<&'a str> {
    p.get("path")
        .and_then(Value::as_str)
        .filter(|v| !v.trim().is_empty() && !v.contains('\0'))
        .ok_or_else(|| bad(command, "need a non-empty `path` without NUL characters"))
}

pub(crate) fn export(s: &mut Session, p: &Value) -> Result<Value> {
    let path = export_path(p, CMD)?;
    let seq = s.active_sequence().ok_or(EngineError::NoSequence)?;
    seq.settings.validate().map_err(|e| bad(CMD, e))?;
    let name = s.state.active_sequence.and_then(|id| s.project.item(id)).map(|i| i.name.as_str()).unwrap_or("Sequence");
    if seq.markers.len() > MAX_MARKERS {
        return Err(bad(CMD, "too many markers (maximum 100000)"));
    }
    // Bound the worst-case quoted output before sorting or allocating it. 1024 covers numeric,
    // timecode and enum fields; arbitrary text may double in size when every character is a quote.
    let mut bound = 512usize;
    for m in &seq.markers {
        let row = name
            .len()
            .checked_add(m.author.len())
            .and_then(|n| n.checked_add(m.name.len()))
            .and_then(|n| n.checked_add(m.comment.len()))
            .and_then(|n| n.checked_add(m.url.len()))
            .and_then(|n| n.checked_add(marker_color_name(s, m).len()))
            .and_then(|n| n.checked_mul(2))
            .and_then(|n| n.checked_add(1024));
        bound = row.and_then(|n| bound.checked_add(n)).filter(|n| *n <= MAX_BYTES).ok_or_else(|| bad(CMD, "marker report exceeds the 16 MiB limit"))?;
    }
    let rate = seq.settings.frame_rate;
    let mut markers: Vec<_> = seq.markers.iter().collect();
    markers.sort_by_key(|m| (m.start, m.id));
    let mut csv = String::from(
        "Sequence,Marker ID,Name,Comment,Kind,Color,Start Timecode,End Timecode,Duration Frames,Start Ticks,Duration Ticks,Frame Rate,Author,URL\r\n",
    );
    for m in markers {
        if m.start.0 < 0 || m.duration.0 < 0 {
            return Err(bad(CMD, format!("marker {} has a negative start or duration", m.id.0)));
        }
        let end = m.start.0.checked_add(m.duration.0).ok_or_else(|| bad(CMD, format!("marker {} end overflows", m.id.0)))?;
        let tc = |t: Tick| -> Result<String> {
            let frame = rate.frame_at(t).checked_add(seq.start_timecode).ok_or_else(|| bad(CMD, "sequence timecode overflows"))?;
            Ok(format_timecode_frames(frame, rate, seq.settings.drop_frame))
        };
        let fields = [
            name.to_string(),
            m.id.0.to_string(),
            m.name.clone(),
            m.comment.clone(),
            format!("{:?}", m.kind),
            marker_color_name(s, m),
            tc(m.start)?,
            tc(Tick(end))?,
            // the frames between the start and end timecodes: `frame_at(duration)` reads one short
            // when a frame is not a whole number of ticks (11 fps, #4283)
            rate.frame_at(Tick(end)).saturating_sub(rate.frame_at(m.start)).to_string(),
            m.start.0.to_string(),
            m.duration.0.to_string(),
            format!("{}/{}", rate.num, rate.den),
            m.author.clone(),
            m.url.clone(),
        ];
        for (i, field) in fields.iter().enumerate() {
            if i > 0 {
                csv.push(',');
            }
            csv.push('"');
            // Quoting alone does not stop spreadsheet formulas. Escape only arbitrary text,
            // including formulas preceded by whitespace; numeric/timecode fields stay numeric.
            if matches!(i, 0 | 2 | 3 | 5 | 12 | 13) && field.trim_start().starts_with(['=', '+', '-', '@']) {
                csv.push('\'');
            }
            for ch in field.chars() {
                if ch == '"' {
                    csv.push('"');
                }
                csv.push(ch);
            }
            csv.push('"');
        }
        csv.push_str("\r\n");
    }
    s.services.write_file(path, csv.as_bytes()).map_err(|e| EngineError::Other(format!("{path}: {e}")))?;
    Ok(json!({"path": path, "markers": seq.markers.len(), "bytes": csv.len()}))
}

pub(crate) fn export_chapters(s: &mut Session, p: &Value) -> Result<Value> {
    let path = export_path(p, CHAPTERS_CMD)?;
    let sequence = s.active_sequence().ok_or(EngineError::NoSequence)?;
    if sequence.markers.len() > MAX_MARKERS {
        return Err(bad(CHAPTERS_CMD, "too many markers (maximum 100000)"));
    }
    // Title normalization only shortens the text; 32 bytes cover the timestamp and fallback title.
    let bound = sequence
        .markers
        .iter()
        .try_fold(0usize, |total, marker| total.checked_add(marker.name.len()).and_then(|n| n.checked_add(32)).filter(|&n| n <= MAX_BYTES));
    let mut text = String::with_capacity(bound.ok_or_else(|| bad(CHAPTERS_CMD, "chapter list exceeds the 16 MiB limit"))?);
    let mut markers: Vec<_> = sequence.markers.iter().collect();
    markers.sort_by_key(|m| (m.start, m.id));
    let mut youtube_chapter_warning = markers.len() < 3;
    let mut previous_second = None;
    for (index, marker) in markers.into_iter().enumerate() {
        if marker.start.0 < 0 {
            return Err(bad(CHAPTERS_CMD, format!("marker {} has a negative start", marker.id.0)));
        }
        let seconds = marker.start.0 / TICKS_PER_SECOND;
        youtube_chapter_warning |= previous_second.map_or(seconds != 0, |previous| seconds - previous < 10);
        previous_second = Some(seconds);
        let hours = seconds / 3600;
        if hours > 0 {
            let _ = write!(text, "{hours}:");
        }
        let _ = write!(text, "{:02}:{:02}", seconds / 60 % 60, seconds % 60);
        if marker.name.trim().is_empty() {
            let _ = write!(text, " Chapter {}", index + 1);
        } else {
            for word in marker.name.split_whitespace() {
                text.push(' ');
                text.push_str(word);
            }
        }
        text.push('\n');
    }
    s.services.write_file(path, text.as_bytes()).map_err(|e| EngineError::Other(format!("{path}: {e}")))?;
    Ok(json!({"path": path, "markers": sequence.markers.len(), "bytes": text.len(), "youtube_chapter_warning": youtube_chapter_warning}))
}

fn marker_color_name(s: &Session, marker: &filmcraft_project::Marker) -> String {
    marker.custom_color.map_or_else(|| label_name(s, marker.color).to_string(), filmcraft_project::HexColor::hex)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Services;
    use filmcraft_project::{Label, Marker, MarkerId, MarkerKind};
    use filmcraft_time::FrameRate;
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct Files {
        writes: Mutex<Vec<(String, Vec<u8>)>>,
        fail: bool,
    }
    impl Services for Files {
        fn read_file(&self, _: &str) -> std::io::Result<Vec<u8>> {
            Err(std::io::ErrorKind::NotFound.into())
        }
        fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
            if self.fail {
                return Err(std::io::ErrorKind::PermissionDenied.into());
            }
            self.writes.lock().unwrap().push((path.into(), data.to_vec()));
            Ok(())
        }
    }
    fn session(files: Arc<Files>) -> Session {
        let mut s = Session { services: files, ..Default::default() };
        s.execute("file.newSequence", json!({"name":"Review, 日本語", "fps":24})).unwrap();
        s
    }
    fn marker(id: u64, start: Tick, duration: Tick, name: &str) -> Marker {
        Marker {
            url: String::new(),
            author: String::new(),
            custom_color: None,
            id: MarkerId(id),
            start,
            duration,
            name: name.into(),
            comment: "First line\r\nSecond, \"quoted\"".into(),
            kind: MarkerKind::Chapter,
            color: Label::Iris,
        }
    }
    fn set_markers(s: &mut Session, markers: Vec<Marker>) {
        s.edit_sequence("Review markers", |q, _, _| {
            q.markers = markers;
            Ok(())
        })
        .unwrap();
    }
    fn written(files: &Files) -> String {
        String::from_utf8(files.writes.lock().unwrap().last().unwrap().1.clone()).unwrap()
    }

    #[test]
    fn chapter_export_uses_sorted_elapsed_timestamps_and_single_line_titles() {
        use filmcraft_time::TICKS_PER_SECOND;

        let files = Arc::new(Files::default());
        let mut s = session(files.clone());
        s.edit_sequence("Chapter markers", |q, _, _| {
            q.start_timecode = 24 * 60 * 60;
            q.markers = vec![
                marker(102, Tick(3661 * TICKS_PER_SECOND), Tick::ZERO, "Conclusion"),
                marker(101, Tick(65 * TICKS_PER_SECOND + 1), Tick::ZERO, "Installation\n字幕"),
                marker(104, Tick(50 * TICKS_PER_SECOND), Tick::ZERO, " \t"),
                marker(103, Tick(35 * TICKS_PER_SECOND), Tick::ZERO, ""),
                marker(100, Tick::ZERO, Tick::ZERO, "Introduction"),
            ];
            Ok(())
        })
        .unwrap();

        let result = s.execute("markers.exportChapters", json!({"path":"chapters.txt"})).unwrap();
        assert_eq!(result["youtube_chapter_warning"], false);
        assert_eq!(result["markers"], 5);
        assert_eq!(written(&files), "00:00 Introduction\n00:35 Chapter 2\n00:50 Chapter 3\n01:05 Installation 字幕\n1:01:01 Conclusion\n");
    }

    #[test]
    fn csv_preserves_exact_custom_color_and_author() {
        let files = Arc::new(Files::default());
        let mut s = session(files.clone());
        let mut m = marker(100, Tick::ZERO, Tick::ZERO, "Note");
        m.custom_color = filmcraft_project::HexColor::parse("#ffffff");
        m.author = "Editor 日本語".into();
        m.url = "https://example.com/review?q=1,2&take=\"B\"".into();
        set_markers(&mut s, vec![m]);
        s.execute(CMD, json!({"path":"custom.csv"})).unwrap();
        let csv = written(&files);
        assert!(csv.contains("Frame Rate,Author,URL\r\n"));
        assert!(csv.contains("\"Chapter\",\"#FFFFFF\""));
        assert!(csv.contains("\"Editor 日本語\",\"https://example.com/review?q=1,2&take=\"\"B\"\"\"\r\n"));
    }

    #[test]
    fn command_exports_sorted_unicode_review_notes_without_changing_the_edit() {
        let files = Arc::new(Files::default());
        let mut s = session(files.clone());
        let rate = FrameRate::FPS_24;
        set_markers(&mut s, vec![marker(100, rate.tick_of(48), rate.tick_of(24), "Later"), marker(101, rate.tick_of(24), Tick::ZERO, "早い")]);
        s.execute("markers.markIn", json!({"frame":12})).unwrap();
        s.state.hidden_marker_colors.push(Label::Iris);
        let before = s.project.clone();
        let state = serde_json::to_value(&s.state).unwrap();
        let undo = s.history.undo.len();
        let result = s.execute(CMD, json!({"path":"review.csv"})).unwrap();
        let csv = written(&files);
        assert_eq!(result["markers"], 2);
        assert_eq!(result["bytes"], csv.len());
        assert!(csv.contains("\"Review, 日本語\",\"101\",\"早い\",\"First line\r\nSecond, \"\"quoted\"\"\""));
        assert!(csv.find("\"101\"").unwrap() < csv.find("\"100\"").unwrap());
        assert!(csv.contains("\"00:00:02:00\",\"00:00:03:00\",\"24\",\"508032000000\",\"254016000000\",\"24/1\",\"\",\"\"\r\n"));
        assert_eq!(*s.project, *before);
        assert_eq!(serde_json::to_value(&s.state).unwrap(), state);
        assert_eq!(s.history.undo.len(), undo);
        s.undo();
        s.redo();
        assert_eq!(*s.project, *before);
    }

    /// A marker running from one frame boundary to another at 11 fps (imported, say) counts the
    /// frames between its start and end timecodes, not one fewer.
    #[test]
    fn duration_frames_match_the_timecodes_at_fractional_tick_rates() {
        let files = Arc::new(Files::default());
        let mut s = session(files.clone());
        let rate = FrameRate::new(11, 1);
        s.edit_sequence("Timing", |q, _, _| {
            q.settings.frame_rate = rate;
            Ok(())
        })
        .unwrap();
        let span = |a: i64, b: i64| (rate.tick_of(a), Tick(rate.tick_of(b).0 - rate.tick_of(a).0));
        let (a, b) = (span(1, 2), span(6, 10));
        set_markers(&mut s, vec![marker(100, a.0, a.1, "A"), marker(101, b.0, b.1, "B")]);
        s.execute(CMD, json!({"path":"eleven.csv"})).unwrap();
        let csv = written(&files);
        assert!(csv.contains("\"00:00:00:01\",\"00:00:00:02\",\"1\""), "{csv}");
        assert!(csv.contains("\"00:00:00:06\",\"00:00:00:10\",\"4\""), "{csv}");
    }

    #[test]
    fn drop_frame_and_sequence_start_timecode_are_used_for_both_bounds() {
        let files = Arc::new(Files::default());
        let mut s = session(files.clone());
        let rate = FrameRate::FPS_29_97;
        s.edit_sequence("Timing", |q, _, _| {
            q.settings.frame_rate = rate;
            q.settings.drop_frame = true;
            q.start_timecode = 107892;
            q.markers = vec![marker(100, rate.tick_of(1800), rate.tick_of(30), "DF")];
            Ok(())
        })
        .unwrap();
        s.execute(CMD, json!({"path":"df.csv"})).unwrap();
        assert!(written(&files).contains("\"01;01;00;02\",\"01;01;01;02\",\"30\""));
        assert!(written(&files).contains("\"30000/1001\""));
    }

    #[test]
    fn spreadsheet_formulas_are_escaped_in_all_user_text_columns() {
        let files = Arc::new(Files::default());
        let mut s = session(files.clone());
        for text in ["=1+1", "+1+1", "-1+1", "@SUM(1)", "\t =1+1"] {
            let mut m = marker(100, Tick::ZERO, Tick::ZERO, text);
            m.comment = text.into();
            m.author = text.into();
            m.url = text.into();
            set_markers(&mut s, vec![m]);
            let id = s.state.active_sequence.unwrap();
            s.edit("Name", |p, _| {
                p.items.get_mut(&id).unwrap().name = text.into();
                Ok(())
            })
            .unwrap();
            s.execute(CMD, json!({"path":"safe.csv"})).unwrap();
            assert_eq!(written(&files).matches(&format!("\"'{text}\"")).count(), 5);
            s.prefs.labels.colors.get_mut("iris").unwrap().name = text.into();
            s.execute(CMD, json!({"path":"safe-label.csv"})).unwrap();
            assert!(written(&files).contains(&format!("\"Chapter\",\"'{}\"", text.trim())));
            s.prefs.labels.colors.get_mut("iris").unwrap().name = "Iris".into();
        }
    }

    #[test]
    fn empty_sequence_writes_a_header_and_no_sequence_is_disabled() {
        let files = Arc::new(Files::default());
        let mut s = session(files.clone());
        let spec = crate::find_command(CMD).unwrap();
        assert_eq!(spec.menu, ["Markers"]);
        assert!(spec.params.contains("path"));
        assert!(spec.shortcut.is_none());
        assert_eq!(s.execute(CMD, json!({"path":"empty.csv"})).unwrap()["markers"], 0);
        assert_eq!(written(&files).lines().count(), 1);
        assert!((spec.enabled)(&Session::default()).is_err());
        assert!(matches!(Session::default().execute(CMD, json!({"path":"none.csv"})), Err(EngineError::Disabled(..))));
    }

    #[test]
    fn invalid_chapter_exports_do_not_write_and_allow_a_retry() {
        let files = Arc::new(Files::default());
        let mut s = session(files.clone());
        let reject = |s: &mut Session, params, why: &str| {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.execute(CHAPTERS_CMD, params)));
            assert!(result.unwrap().unwrap_err().to_string().contains(why));
            assert!(files.writes.lock().unwrap().is_empty());
        };
        for params in [json!({}), json!({"path": " "}), json!({"path": "bad\0.txt"})] {
            reject(&mut s, params, "path");
        }
        let id = s.state.active_sequence.unwrap();
        let set = |s: &mut Session, markers| {
            Arc::make_mut(&mut s.project).sequence_mut(id).unwrap().markers = markers;
        };
        let path = json!({"path": "chapters.txt"});
        set(&mut s, vec![marker(1, Tick(-1), Tick::ZERO, "Bad")]);
        reject(&mut s, path.clone(), "negative start");
        set(&mut s, vec![marker(1, Tick::ZERO, Tick::ZERO, ""); MAX_MARKERS + 1]);
        reject(&mut s, path.clone(), "too many markers");
        set(&mut s, vec![marker(1, Tick::ZERO, Tick::ZERO, &"x".repeat(MAX_BYTES))]);
        reject(&mut s, path.clone(), "16 MiB");
        set(&mut s, vec![marker(1, Tick::ZERO, Tick::ZERO, "Intro")]);
        s.execute(CHAPTERS_CMD, path).unwrap();
        assert_eq!(written(&files), "00:00 Intro\n");
    }

    #[test]
    fn hostile_parameters_and_damaged_timing_fail_before_writing() {
        let files = Arc::new(Files::default());
        let mut s = session(files.clone());
        for p in [Value::Null, json!({}), json!({"path":0}), json!({"path":" "}), json!({"path":"bad\0.csv"})] {
            assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.execute(CMD, p))).unwrap().is_err());
        }
        let id = s.state.active_sequence.unwrap();
        for (start, duration) in [(-1, 0), (0, -1), (i64::MAX, 1)] {
            Arc::make_mut(&mut s.project).sequence_mut(id).unwrap().markers = vec![marker(100, Tick(start), Tick(duration), "Bad")];
            assert!(s.execute(CMD, json!({"path":"bad.csv"})).is_err());
        }
        let q = Arc::make_mut(&mut s.project).sequence_mut(id).unwrap();
        q.markers = vec![marker(100, Tick::ZERO, Tick::ZERO, "Bad")];
        q.settings.frame_rate.num = i64::MAX;
        assert!(s.execute(CMD, json!({"path":"bad.csv"})).is_err());
        let q = Arc::make_mut(&mut s.project).sequence_mut(id).unwrap();
        q.settings.frame_rate = FrameRate::FPS_24;
        q.start_timecode = i64::MAX;
        q.markers[0].start = FrameRate::FPS_24.tick_of(1);
        assert!(s.execute(CMD, json!({"path":"bad.csv"})).is_err());
        q_reset(&mut s, id);
        assert!(files.writes.lock().unwrap().is_empty());
        s.execute(CMD, json!({"path":"recovered.csv"})).unwrap();
    }
    fn q_reset(s: &mut Session, id: filmcraft_project::ItemId) {
        let q = Arc::make_mut(&mut s.project).sequence_mut(id).unwrap();
        q.start_timecode = 0;
        q.markers.clear();
    }

    #[test]
    fn oversized_reports_and_write_errors_are_actionable() {
        let files = Arc::new(Files::default());
        let mut s = session(files.clone());
        set_markers(&mut s, vec![marker(100, Tick::ZERO, Tick::ZERO, &"x".repeat(MAX_BYTES / 2))]);
        assert!(s.execute(CMD, json!({"path":"huge.csv"})).unwrap_err().to_string().contains("16 MiB"));
        assert!(files.writes.lock().unwrap().is_empty());
        s.services = Arc::new(Files { fail: true, ..Default::default() });
        set_markers(&mut s, vec![]);
        s.saved_revision = s.revision;
        assert!(!s.is_dirty());
        let before = s.project.clone();
        assert!(s.execute(CMD, json!({"path":"denied.csv"})).unwrap_err().to_string().contains("denied.csv"));
        assert_eq!(*s.project, *before);
        assert!(!s.is_dirty());
    }

    #[test]
    fn locked_tracks_custom_labels_and_unusual_paths_export_without_dirtying() {
        let files = Arc::new(Files::default());
        let mut s = session(files.clone());
        let rate = FrameRate::FPS_23_976;
        s.edit_sequence("Locked review", |q, _, _| {
            q.settings.frame_rate = rate;
            for t in q.video_tracks.iter_mut().chain(&mut q.audio_tracks) {
                t.locked = true;
            }
            q.markers =
                vec![marker(101, Tick(rate.tick_of(24).0 + 1), Tick(1), "A, \"B\"\n字幕"), marker(100, Tick(rate.tick_of(24).0 + 1), Tick::ZERO, "Point")];
            Ok(())
        })
        .unwrap();
        s.prefs.labels.colors.get_mut("iris").unwrap().name = "Review, \"urgent\"\n紫".into();
        let id = s.state.active_sequence.unwrap();
        s.edit("Review name", |p, _| {
            p.items.get_mut(&id).unwrap().name = "Cut, \"night\"\n日本語".into();
            Ok(())
        })
        .unwrap();
        s.saved_revision = s.revision;
        let path = "review, \"notes\"\n日本語.csv";
        s.execute(CMD, json!({"path":path})).unwrap();
        assert_eq!(files.writes.lock().unwrap().last().unwrap().0, path);
        let csv = written(&files);
        assert!(csv.contains("\"Cut, \"\"night\"\"\n日本語\""));
        assert!(csv.contains("\"Review, \"\"urgent\"\"\n紫\""));
        assert!(csv.contains("\"A, \"\"B\"\"\n字幕\""));
        assert!(csv.find("\"100\"").unwrap() < csv.find("\"101\"").unwrap());
        assert!(csv.contains(&format!("\"00:00:01:00\",\"00:00:01:00\",\"0\",\"{}\",\"1\",\"24000/1001\"", rate.tick_of(24).0 + 1)));
        assert!(!s.is_dirty());
    }
}
