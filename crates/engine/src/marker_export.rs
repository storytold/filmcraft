//! Sequence review notes as a spreadsheet-safe CSV, or as a self-contained HTML page with a
//! thumbnail per marker (Premiere Pro's Export Markers offers both), written through the host's
//! atomic file service.

use filmcraft_project::{HexColor, ItemId, Label, Marker};
use filmcraft_time::{Tick, format_timecode_frames};
use serde_json::{Value, json};

use crate::commands::bad;
use crate::{EngineError, Result, Session};

const CMD: &str = "markers.exportCsv";
pub(crate) const HTML_CMD: &str = "markers.exportHtml";
const MAX_BYTES: usize = 16 * 1024 * 1024;
const MAX_MARKERS: usize = 100_000;
/// HTML pages: the text rows are bounded like the CSV's (escaping multiplies text by up to six),
/// and thumbnails are added only while the page stays under this size.
const MAX_HTML_BYTES: usize = 64 * 1024 * 1024;
/// Thumbnails rendered for one page: each is a sequence render, so a long marker list does not
/// turn an export into minutes of rendering. Later markers show no picture.
const MAX_THUMBNAILS: usize = 200;
const DEFAULT_THUMBNAIL_WIDTH: u64 = 160;
const MAX_THUMBNAIL_WIDTH: u64 = 320;
/// The largest size a thumbnail is shown at, in either direction.
const MAX_SHOWN: u32 = 4096;

fn label_name(s: &Session, color: Label) -> &str {
    s.prefs.labels.colors.get(&crate::settings::label_id(color)).map(|c| c.name.trim()).filter(|n| !n.is_empty()).unwrap_or(color.name())
}

/// One marker's report columns, shared by the CSV and HTML writers.
struct Row {
    id: u64,
    start: Tick,
    name: String,
    comment: String,
    kind: String,
    color: String,
    /// `#RRGGBB` for the HTML swatch: the custom colour, else the label's colour from Settings ▸
    /// Labels, else the built-in label colour.
    swatch: String,
    start_tc: String,
    end_tc: String,
    duration_frames: i64,
    duration: Tick,
    author: String,
    url: String,
}

struct Report {
    sequence: ItemId,
    name: String,
    /// `num/den`.
    rate: String,
    rows: Vec<Row>,
}

fn path_p<'a>(p: &'a Value, cmd: &str) -> Result<&'a str> {
    p.get("path")
        .and_then(Value::as_str)
        .filter(|v| !v.trim().is_empty() && !v.contains('\0'))
        .ok_or_else(|| bad(cmd, "need a non-empty `path` without NUL characters"))
}

/// The active sequence's markers sorted by start then id, every field checked. `expansion` is how
/// many output bytes one byte of marker text can become once escaped (2 for CSV quoting, 6 for
/// HTML entities); the worst case is bounded by [`MAX_BYTES`] before anything is sorted or built.
/// `header_names` is how many more times the sequence name is written outside the rows (the HTML
/// title and heading), charged even when there are no markers.
fn collect(s: &Session, cmd: &str, expansion: usize, header_names: usize) -> Result<Report> {
    let sequence = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    let seq = s.active_sequence().ok_or(EngineError::NoSequence)?;
    seq.settings.validate().map_err(|e| bad(cmd, e))?;
    let name = s.project.item(sequence).map(|i| i.name.as_str()).unwrap_or("Sequence");
    if seq.markers.len() > MAX_MARKERS {
        return Err(bad(cmd, "too many markers (maximum 100000)"));
    }
    // Bound the worst-case escaped output before sorting or allocating it. 1024 covers numeric,
    // timecode and enum fields; arbitrary text grows by `expansion` at most.
    let mut bound = name
        .len()
        .checked_mul(expansion)
        .and_then(|n| n.checked_mul(header_names))
        .and_then(|n| n.checked_add(512))
        .filter(|n| *n <= MAX_BYTES)
        .ok_or_else(|| bad(cmd, "marker report exceeds the 16 MiB limit"))?;
    for m in &seq.markers {
        let row = name
            .len()
            .checked_add(m.author.len())
            .and_then(|n| n.checked_add(m.name.len()))
            .and_then(|n| n.checked_add(m.comment.len()))
            .and_then(|n| n.checked_add(m.url.len()))
            .and_then(|n| n.checked_add(marker_color_name(s, m).len()))
            .and_then(|n| n.checked_mul(expansion))
            .and_then(|n| n.checked_add(1024));
        bound = row.and_then(|n| bound.checked_add(n)).filter(|n| *n <= MAX_BYTES).ok_or_else(|| bad(cmd, "marker report exceeds the 16 MiB limit"))?;
    }
    let rate = seq.settings.frame_rate;
    let mut markers: Vec<_> = seq.markers.iter().collect();
    markers.sort_by_key(|m| (m.start, m.id));
    let mut rows = Vec::with_capacity(markers.len());
    for m in markers {
        if m.start.0 < 0 || m.duration.0 < 0 {
            return Err(bad(cmd, format!("marker {} has a negative start or duration", m.id.0)));
        }
        let end = m.start.0.checked_add(m.duration.0).ok_or_else(|| bad(cmd, format!("marker {} end overflows", m.id.0)))?;
        let tc = |t: Tick| -> Result<String> {
            let frame = rate.frame_at(t).checked_add(seq.start_timecode).ok_or_else(|| bad(cmd, "sequence timecode overflows"))?;
            Ok(format_timecode_frames(frame, rate, seq.settings.drop_frame))
        };
        rows.push(Row {
            id: m.id.0,
            start: m.start,
            name: m.name.clone(),
            comment: m.comment.clone(),
            kind: format!("{:?}", m.kind),
            color: marker_color_name(s, m),
            swatch: marker_swatch(s, m),
            start_tc: tc(m.start)?,
            end_tc: tc(Tick(end))?,
            // the frames between the start and end timecodes: `frame_at(duration)` reads one short
            // when a frame is not a whole number of ticks (11 fps, #4283)
            duration_frames: rate.frame_at(Tick(end)).saturating_sub(rate.frame_at(m.start)),
            duration: m.duration,
            author: m.author.clone(),
            url: m.url.clone(),
        });
    }
    Ok(Report { sequence, name: name.to_string(), rate: format!("{}/{}", rate.num, rate.den), rows })
}

pub(crate) fn export(s: &mut Session, p: &Value) -> Result<Value> {
    let path = path_p(p, CMD)?;
    let report = collect(s, CMD, 2, 0)?;
    let mut csv = String::from(
        "Sequence,Marker ID,Name,Comment,Kind,Color,Start Timecode,End Timecode,Duration Frames,Start Ticks,Duration Ticks,Frame Rate,Author,URL\r\n",
    );
    for r in &report.rows {
        let fields = [
            report.name.clone(),
            r.id.to_string(),
            r.name.clone(),
            r.comment.clone(),
            r.kind.clone(),
            r.color.clone(),
            r.start_tc.clone(),
            r.end_tc.clone(),
            r.duration_frames.to_string(),
            r.start.0.to_string(),
            r.duration.0.to_string(),
            report.rate.clone(),
            r.author.clone(),
            r.url.clone(),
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
    Ok(json!({"path": path, "markers": report.rows.len(), "bytes": csv.len()}))
}

/// `markers.exportHtml {path, thumbnails?, thumbnailWidth?}`: the same columns as the CSV in a
/// self-contained HTML page (inline styles, thumbnails as PNG `data:` URIs) for clients and
/// reviewers to open in a browser.
pub(crate) fn export_html(s: &mut Session, p: &Value) -> Result<Value> {
    let path = path_p(p, HTML_CMD)?;
    let thumbnails = match p.get("thumbnails") {
        None => true,
        Some(v) => v.as_bool().ok_or_else(|| bad(HTML_CMD, "thumbnails must be true or false"))?,
    };
    let width = match p.get("thumbnailWidth") {
        None => DEFAULT_THUMBNAIL_WIDTH,
        Some(v) => v.as_u64().filter(|w| (16..=MAX_THUMBNAIL_WIDTH).contains(w)).ok_or_else(|| bad(HTML_CMD, "thumbnailWidth must be 16 to 320 pixels"))?,
    };
    let report = collect(s, HTML_CMD, 6, 2)?;
    let mut html = String::new();
    html.push_str("<!DOCTYPE html>\n<html>\n<head>\n<meta charset=\"utf-8\">\n<title>");
    push_escaped(&mut html, &report.name);
    html.push_str(" – Markers</title>\n<style>\n");
    html.push_str(
        "body{font-family:system-ui,sans-serif;margin:24px;color:#1d1d1f}\
         table{border-collapse:collapse;width:100%}\
         th,td{border-bottom:1px solid #d2d2d7;padding:6px 8px;text-align:left;vertical-align:top}\
         th{background:#f5f5f7;font-weight:600}\
         td.tc{font-family:ui-monospace,monospace;white-space:nowrap}\
         .swatch{display:inline-block;width:10px;height:10px;border-radius:2px;margin-right:6px;border:1px solid #0003}\
         img{display:block;border-radius:2px}\n",
    );
    html.push_str("</style>\n</head>\n<body>\n<h1>");
    push_escaped(&mut html, &report.name);
    html.push_str("</h1>\n<p>");
    html.push_str(&format!("{} marker{} · {} fps", report.rows.len(), if report.rows.len() == 1 { "" } else { "s" }, report.rate));
    html.push_str("</p>\n<table>\n<thead><tr>");
    let mut headers = vec!["Name", "Start", "End", "Duration (frames)", "Kind", "Color", "Comment", "Author", "URL"];
    if thumbnails {
        headers.insert(0, "Thumbnail");
    }
    for h in headers {
        html.push_str("<th>");
        html.push_str(h);
        html.push_str("</th>");
    }
    html.push_str("</tr></thead>\n<tbody>\n");
    let shots = if thumbnails { thumbnails_for(s, &report, width)? } else { Vec::new() };
    let drawn = shots.iter().flatten().count();
    for (i, r) in report.rows.iter().enumerate() {
        html.push_str("<tr>");
        if thumbnails {
            html.push_str("<td>");
            if let Some(Some(shot)) = shots.get(i) {
                html.push_str("<img alt=\"\" src=\"");
                html.push_str(&shot.uri);
                // the picture's display size: non-square pixels are drawn at their aspect, as the
                // Program monitor shows them
                html.push_str(&format!("\" width=\"{}\" height=\"{}\">", shot.width, shot.height));
            }
            html.push_str("</td>");
        }
        let cell = |html: &mut String, text: &str, class: &str| {
            html.push_str(if class.is_empty() { "<td>" } else { "<td class=\"tc\">" });
            push_escaped(html, text);
            html.push_str("</td>");
        };
        cell(&mut html, &r.name, "");
        cell(&mut html, &r.start_tc, "tc");
        cell(&mut html, &r.end_tc, "tc");
        cell(&mut html, &r.duration_frames.to_string(), "tc");
        cell(&mut html, &r.kind, "");
        // the swatch is a validated `#RRGGBB`, never marker text
        html.push_str(&format!("<td><span class=\"swatch\" style=\"background:{}\"></span>", r.swatch));
        push_escaped(&mut html, &r.color);
        html.push_str("</td>");
        cell(&mut html, &r.comment, "");
        cell(&mut html, &r.author, "");
        // shown as text, not a link: a marker URL is whatever the project (or a received file) holds
        cell(&mut html, &r.url, "");
        html.push_str("</tr>\n");
    }
    html.push_str("</tbody>\n</table>\n</body>\n</html>\n");
    if html.len() > MAX_HTML_BYTES {
        return Err(bad(HTML_CMD, "marker report exceeds the 64 MiB limit"));
    }
    s.services.write_file(path, html.as_bytes()).map_err(|e| EngineError::Other(format!("{path}: {e}")))?;
    Ok(json!({"path": path, "markers": report.rows.len(), "thumbnails": drawn, "bytes": html.len()}))
}

/// A marker thumbnail: a PNG `data:` URI and the size to show it at.
#[derive(Clone, Debug, PartialEq)]
struct Shot {
    uri: String,
    width: u32,
    height: u32,
}

/// One thumbnail render: a picture (`None`: nothing to draw there), or a frame still decoding.
enum Thumb {
    Ready(Option<Shot>),
    Pending,
}

/// What the thumbnails of an export were rendered from: the project, its revision, the sequence
/// and the scale. Thumbnails kept from an earlier attempt are reused only for the same key. The
/// project is held weakly: its allocation stays, so another project can never take its address.
#[derive(Clone)]
struct MemoKey {
    project: std::sync::Weak<filmcraft_project::Project>,
    revision: u64,
    sequence: u64,
    scale: u32,
}

impl PartialEq for MemoKey {
    fn eq(&self, o: &Self) -> bool {
        self.project.ptr_eq(&o.project) && (self.revision, self.sequence, self.scale) == (o.revision, o.sequence, o.scale)
    }
}

/// Thumbnails an export rendered before it stopped for frames still decoding (the web build),
/// kept for the next attempt so it goes on from there instead of from the first marker.
struct Memo {
    key: MemoKey,
    shots: Vec<(Tick, Option<Shot>)>,
}

static MEMO: std::sync::Mutex<Option<Memo>> = std::sync::Mutex::new(None);

/// At most this many frames are left decoding by one attempt: fewer than the web decoder keeps
/// (40), so all of them are still there for the next attempt.
const MAX_PENDING: usize = 32;

/// The thumbnails of `report`'s rows (the first [`MAX_THUMBNAILS`], and while they stay under half
/// of [`MAX_HTML_BYTES`]; later rows get none).
fn thumbnails_for(s: &Session, report: &Report, width: u64) -> Result<Vec<Option<Shot>>> {
    let (seq_width, par) = s.active_sequence().map_or((1920, 1.0), |q| (q.settings.width, filmcraft_project::par_ratio(q.settings.par)));
    let par = if par.is_finite() && par > 0.0 { par } else { 1.0 };
    // the picture is rendered at its storage size and shown `par` times as wide: render it so
    // that it shows `width` wide, never above the sequence's own size
    let scale = ((width as f64 / par) / f64::from(seq_width.max(1))).min(1.0) as f32;
    let provider = s.media.provider(s.project.clone(), s.services.clone());
    let key = MemoKey { project: std::sync::Arc::downgrade(&s.project), revision: s.revision, sequence: report.sequence.0, scale: scale.to_bits() };
    let times: Vec<Tick> = report.rows.iter().map(|r| r.start).collect();
    render_thumbnails(&times, key, |t| thumbnail(s, report.sequence, t, scale, par, &provider))
}

/// Render the thumbnail of each of `times` with `render`, reusing those an earlier attempt with the
/// same `key` kept. A frame still decoding does not stop the attempt at once: up to
/// [`MAX_PENDING`] are requested, the rendered ones are kept, and the attempt then fails so that
/// the next one finds those frames decoded.
fn render_thumbnails(times: &[Tick], key: MemoKey, mut render: impl FnMut(Tick) -> Result<Thumb>) -> Result<Vec<Option<Shot>>> {
    // only this export's own thumbnails: another project's stay for it
    let mut memo = {
        let mut kept = MEMO.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if kept.as_ref().is_some_and(|m| m.key == key) { kept.take().map(|m| m.shots).unwrap_or_default() } else { Vec::new() }
    };
    let mut out = Vec::with_capacity(times.len().min(MAX_THUMBNAILS));
    let (mut bytes, mut pending) = (0usize, 0usize);
    for &t in times.iter().take(MAX_THUMBNAILS) {
        if bytes >= MAX_HTML_BYTES / 2 {
            break;
        }
        let shot = match memo.iter().find(|(at, _)| *at == t) {
            Some((_, shot)) => shot.clone(),
            None => match render(t)? {
                Thumb::Ready(shot) => {
                    memo.push((t, shot.clone()));
                    shot
                }
                Thumb::Pending => {
                    pending += 1;
                    if pending >= MAX_PENDING {
                        break;
                    }
                    out.push(None);
                    continue;
                }
            },
        };
        bytes = bytes.saturating_add(shot.as_ref().map_or(0, |s| s.uri.len()));
        out.push(shot);
    }
    if pending > 0 {
        *MEMO.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Memo { key, shots: memo });
        return Err(EngineError::Other("marker thumbnails are still loading; export the markers again in a moment".into()));
    }
    Ok(out)
}

/// The size a `w` x `h` picture with pixels `par` times as wide as tall is shown at. A size over
/// [`MAX_SHOWN`] in either direction is scaled down by one factor for both, keeping the aspect.
fn shown_size(w: usize, h: usize, par: f64) -> (u32, u32) {
    let par = if par.is_finite() && par > 0.0 { par } else { 1.0 };
    let (w, h) = (w as f64 * par, h as f64);
    let fit = (f64::from(MAX_SHOWN) / w.max(h).max(1.0)).min(1.0);
    let side = |v: f64| (v * fit).round().clamp(1.0, f64::from(MAX_SHOWN)) as u32;
    (side(w), side(h))
}

/// The program frame at `t` as a PNG, shown `par` times as wide as it is stored.
fn thumbnail(s: &Session, sequence: ItemId, t: Tick, scale: f32, par: f64, provider: &dyn filmcraft_render::SourceProvider) -> Result<Thumb> {
    // On the web a frame can still be decoding: report it rather than embed a blank picture,
    // as Export Frame does (#228).
    let _ = filmcraft_media::pending::take();
    let opts = filmcraft_render::RenderOptions { scale, captions: true, ..Default::default() };
    let img = filmcraft_render::render_sequence(&s.project, sequence, t, opts, provider);
    if filmcraft_media::pending::take() {
        return Ok(Thumb::Pending);
    }
    if img.w == 0 || img.h == 0 {
        return Ok(Thumb::Ready(None));
    }
    let png = filmcraft_export::still::encode(&img, filmcraft_export::still::StillFormat::Png, 8).map_err(|e| EngineError::Other(e.to_string()))?;
    let (width, height) = shown_size(img.w, img.h, par);
    Ok(Thumb::Ready(Some(Shot { uri: format!("data:image/png;base64,{}", filmcraft_project::gtemplate::base64_encode(&png)), width, height })))
}

/// Append `text` with the five HTML-significant characters escaped, and line breaks as `<br>`.
fn push_escaped(out: &mut String, text: &str) {
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push_str("<br>");
            }
            '\n' => out.push_str("<br>"),
            c => out.push(c),
        }
    }
}

fn marker_color_name(s: &Session, marker: &Marker) -> String {
    marker.custom_color.map_or_else(|| label_name(s, marker.color).to_string(), HexColor::hex)
}

fn marker_swatch(s: &Session, marker: &Marker) -> String {
    marker
        .custom_color
        .or_else(|| s.prefs.labels.colors.get(&crate::settings::label_id(marker.color)).and_then(|c| HexColor::parse(&c.color)))
        .unwrap_or(HexColor(marker.color.rgb()))
        .hex()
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
    fn html_session(files: Arc<Files>) -> Session {
        let mut s = session(files);
        let item = crate::demo::add_generator(
            Arc::make_mut(&mut s.project),
            &s.media,
            filmcraft_media::generators::GeneratorSource::new(
                filmcraft_media::Generator::Demo(filmcraft_media::DemoScene::Aurora),
                128,
                72,
                FrameRate::FPS_24,
                Tick(5 * filmcraft_time::TICKS_PER_SECOND),
            ),
            "Aurora",
            Label::Iris,
            None,
        );
        s.execute("timeline.place", json!({"item": item.0, "track": "V1"})).unwrap();
        s
    }

    fn png_size(uri: &str) -> (u32, u32) {
        let b64 = uri.strip_prefix("data:image/png;base64,").unwrap();
        let png = filmcraft_project::gtemplate::base64_decode(b64).unwrap();
        let img = image::load_from_memory_with_format(&png, image::ImageFormat::Png).unwrap();
        (img.width(), img.height())
    }

    fn data_uris(html: &str) -> Vec<&str> {
        html.split("src=\"").skip(1).filter_map(|rest| rest.split('"').next()).collect()
    }

    #[test]
    fn html_escapes_marker_text_and_lists_markers_in_order() {
        let files = Arc::new(Files::default());
        let mut s = session(files.clone());
        let rate = FrameRate::FPS_24;
        let mut hostile = marker(100, rate.tick_of(48), rate.tick_of(24), "<script>alert(1)</script>");
        hostile.comment = "Tom's \"take\" & <b>B</b>\r\nsecond line\nthird".into();
        hostile.author = "<img src=x onerror=alert(1)>".into();
        hostile.url = "javascript:alert(1)".into();
        set_markers(&mut s, vec![hostile, marker(101, rate.tick_of(24), Tick::ZERO, "早い")]);
        let before = s.project.clone();
        let undo = s.history.undo.len();
        s.saved_revision = s.revision;
        let r = s.execute(HTML_CMD, json!({"path": "review.html", "thumbnails": false})).unwrap();
        let html = written(&files);
        assert_eq!(r["markers"], 2);
        assert_eq!(r["thumbnails"], 0);
        assert_eq!(r["bytes"], html.len());
        assert!(html.starts_with("<!DOCTYPE html>"));
        assert!(html.contains("<meta charset=\"utf-8\">"));
        // no marker text becomes markup
        assert!(!html.contains("<script>") && !html.contains("<img src=x") && !html.contains("<b>B</b>"));
        assert!(!html.contains("href="));
        assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(html.contains("Tom&#39;s &quot;take&quot; &amp; &lt;b&gt;B&lt;/b&gt;<br>second line<br>third"));
        assert!(html.contains("&lt;img src=x onerror=alert(1)&gt;"));
        // the sequence name is escaped in the title and heading too; no thumbnail column
        assert!(html.contains("<title>Review, 日本語 – Markers</title>"));
        assert!(!html.contains("<th>Thumbnail</th>"));
        // sorted by start: 早い (1 s) before the hostile marker (2 s), with timecodes and frames
        assert!(html.find("早い").unwrap() < html.find("&lt;script&gt;").unwrap());
        assert!(html.contains("<td class=\"tc\">00:00:02:00</td><td class=\"tc\">00:00:03:00</td><td class=\"tc\">24</td>"));
        assert!(html.contains("2 markers · 24/1 fps"));
        assert!(html.contains(&format!("background:{}", filmcraft_project::HexColor(Label::Iris.rgb()).hex())));
        // a report, not an edit
        assert_eq!(*s.project, *before);
        assert_eq!(s.history.undo.len(), undo);
        assert!(!s.is_dirty());
    }

    #[test]
    fn html_thumbnails_are_png_pictures_of_each_marker_frame() {
        let files = Arc::new(Files::default());
        let mut s = html_session(files.clone());
        let rate = FrameRate::FPS_24;
        set_markers(&mut s, vec![marker(100, rate.tick_of(12), Tick::ZERO, "A"), marker(101, rate.tick_of(36), Tick::ZERO, "B")]);
        let r = s.execute(HTML_CMD, json!({"path": "thumbs.html"})).unwrap();
        assert_eq!(r["thumbnails"], 2);
        let html = written(&files);
        assert!(html.contains("<th>Thumbnail</th>"));
        let uris = data_uris(&html);
        assert_eq!(uris.len(), 2);
        // 160 px wide by default, at the sequence's aspect ratio
        let seq = s.active_sequence().unwrap();
        let (w, h) = (seq.settings.width, seq.settings.height);
        for uri in &uris {
            let (tw, th) = png_size(uri);
            assert_eq!(tw, 160.min(w));
            assert!((i64::from(th) - i64::from(160.min(w) * h / w)).abs() <= 1, "{tw}x{th} for {w}x{h}");
        }
        // two different frames of a moving generator are two different pictures
        assert_ne!(uris[0], uris[1]);
        s.execute(HTML_CMD, json!({"path": "small.html", "thumbnailWidth": 64})).unwrap();
        let small = written(&files);
        assert!(data_uris(&small).iter().all(|u| png_size(u).0 == 64));
    }

    #[test]
    fn html_swatch_never_takes_text_from_label_settings() {
        let files = Arc::new(Files::default());
        let mut s = session(files.clone());
        set_markers(&mut s, vec![marker(100, Tick::ZERO, Tick::ZERO, "Note")]);
        // a damaged or hostile settings file: the swatch falls back to the built-in colour
        s.prefs.labels.colors.get_mut("iris").unwrap().color = "red;background:url(https://example.com/x)".into();
        s.prefs.labels.colors.get_mut("iris").unwrap().name = "</td><script>x</script>".into();
        s.execute(HTML_CMD, json!({"path": "labels.html", "thumbnails": false})).unwrap();
        let html = written(&files);
        assert!(!html.contains("url(") && !html.contains("<script>"));
        assert!(
            html.contains(&format!("background:{}\"></span>&lt;/td&gt;&lt;script&gt;x&lt;/script&gt;", filmcraft_project::HexColor(Label::Iris.rgb()).hex()))
        );
        // a valid label colour from Settings ▸ Labels is used as is
        s.prefs.labels.colors.get_mut("iris").unwrap().color = "#12ab34".into();
        s.execute(HTML_CMD, json!({"path": "labels.html", "thumbnails": false})).unwrap();
        assert!(written(&files).contains("background:#12AB34"));
    }

    #[test]
    fn html_hostile_parameters_fail_before_writing_and_the_command_is_listed() {
        let files = Arc::new(Files::default());
        let mut s = session(files.clone());
        for p in [
            Value::Null,
            json!({}),
            json!({"path": 0}),
            json!({"path": " "}),
            json!({"path": "bad\0.html"}),
            json!({"path": "a.html", "thumbnails": "yes"}),
            json!({"path": "a.html", "thumbnailWidth": 0}),
            json!({"path": "a.html", "thumbnailWidth": 15}),
            json!({"path": "a.html", "thumbnailWidth": 321}),
            json!({"path": "a.html", "thumbnailWidth": -1}),
            json!({"path": "a.html", "thumbnailWidth": u64::MAX}),
            json!({"path": "a.html", "thumbnailWidth": "160"}),
        ] {
            assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.execute(HTML_CMD, p.clone()))).unwrap().is_err(), "{p}");
        }
        let id = s.state.active_sequence.unwrap();
        Arc::make_mut(&mut s.project).sequence_mut(id).unwrap().markers = vec![marker(100, Tick(-1), Tick::ZERO, "Bad")];
        assert!(s.execute(HTML_CMD, json!({"path": "bad.html"})).is_err());
        assert!(files.writes.lock().unwrap().is_empty());
        q_reset(&mut s, id);
        assert_eq!(s.execute(HTML_CMD, json!({"path": "empty.html"})).unwrap()["markers"], 0);
        assert!(written(&files).contains("0 markers"));
        let spec = crate::find_command(HTML_CMD).unwrap();
        assert_eq!(spec.menu, ["Markers"]);
        assert_eq!(spec.label, "Export Markers as HTML…");
        assert!(spec.params.contains("thumbnailWidth"));
        assert!(matches!(Session::default().execute(HTML_CMD, json!({"path": "none.html"})), Err(EngineError::Disabled(..))));
    }

    #[test]
    fn html_sequence_name_counts_in_the_text_budget() {
        let files = Arc::new(Files::default());
        let mut s = session(files.clone());
        // no markers: the name alone is written twice (title and heading), escaped sixfold
        let seq = s.state.active_sequence.unwrap();
        Arc::make_mut(&mut s.project).item_mut(seq).unwrap().name = "\"".repeat(1_500_000);
        assert!(s.execute(CMD, json!({"path": "empty.csv"})).is_ok(), "the CSV writes no row, so no name");
        assert!(s.execute(HTML_CMD, json!({"path": "name.html"})).unwrap_err().to_string().contains("16 MiB"));
        assert_eq!(files.writes.lock().unwrap().len(), 1);
    }

    #[test]
    fn html_thumbnails_show_non_square_pixels_at_their_aspect() {
        let files = Arc::new(Files::default());
        let mut s = html_session(files.clone());
        let rate = FrameRate::FPS_24;
        set_markers(&mut s, vec![marker(100, rate.tick_of(12), Tick::ZERO, "A")]);
        s.edit_sequence("Anamorphic", |q, _, _| {
            q.settings.par = (4, 3);
            Ok(())
        })
        .unwrap();
        s.execute(HTML_CMD, json!({"path": "par.html"})).unwrap();
        let html = written(&files);
        let uri = data_uris(&html)[0];
        let (pw, ph) = png_size(uri);
        // stored 4:3 narrower, shown 160 wide at the program monitor's aspect
        assert!((i64::from(pw) - 120).abs() <= 1, "{pw}x{ph}");
        assert!(html.contains(&format!("width=\"{}\" height=\"{ph}\"", (f64::from(pw) * 4.0 / 3.0).round() as u32)), "{}", &html[html.len() - 600..]);
        // square pixels: shown at the stored size
        s.edit_sequence("Square", |q, _, _| {
            q.settings.par = (1, 1);
            Ok(())
        })
        .unwrap();
        s.execute(HTML_CMD, json!({"path": "square.html"})).unwrap();
        let html = written(&files);
        let (pw, ph) = png_size(data_uris(&html)[0]);
        assert!(html.contains(&format!("width=\"{pw}\" height=\"{ph}\"")));
    }

    #[test]
    fn shown_sizes_keep_the_aspect_when_they_are_limited() {
        assert_eq!(shown_size(160, 90, 1.0), (160, 90), "within the limit: unchanged");
        assert_eq!(shown_size(120, 90, 4.0 / 3.0), (160, 90));
        assert_eq!(shown_size(64, 8192, 1.0), (32, MAX_SHOWN), "a tall picture keeps its shape");
        assert_eq!(shown_size(100, 10, 1000.0), (MAX_SHOWN, 1), "a hostile pixel aspect too");
        assert_eq!(shown_size(100, 50, f64::NAN), (100, 50));
        assert_eq!(shown_size(100, 50, -2.0), (100, 50));
        assert_eq!(shown_size(0, 0, 1.0), (1, 1));
    }

    /// On the web frames decode after the call that asked for them, and the decoder keeps 40: an
    /// export over more distinct frames than that still finishes, each attempt going on from the
    /// last instead of starting again at the first marker.
    #[test]
    fn thumbnails_still_loading_go_on_from_where_the_last_attempt_stopped() {
        let project = Arc::new(filmcraft_project::Project::new("p"));
        let key = MemoKey { project: Arc::downgrade(&project), revision: 7, sequence: 1, scale: 1.0f32.to_bits() };
        let times: Vec<Tick> = (0..150).map(|i| Tick(i * 1000)).collect();
        // what the decoder holds: the frames asked for in the attempt before (at most 40)
        let mut decoded: Vec<Tick> = Vec::new();
        let mut renders = 0usize;
        let mut attempts = 0;
        let out = loop {
            attempts += 1;
            assert!(attempts <= 10, "the export never finished");
            let mut asked = Vec::new();
            let r = render_thumbnails(&times, key.clone(), |t| {
                if decoded.contains(&t) {
                    renders += 1;
                    Ok(Thumb::Ready(Some(Shot { uri: format!("data:{}", t.0), width: 1, height: 1 })))
                } else {
                    asked.push(t);
                    Ok(Thumb::Pending)
                }
            });
            assert!(asked.len() <= MAX_PENDING, "an attempt leaves at most {MAX_PENDING} frames decoding");
            decoded = asked;
            decoded.truncate(40);
            match r {
                Ok(out) => break out,
                Err(e) => assert!(e.to_string().contains("still loading"), "{e}"),
            }
        };
        assert_eq!(out.len(), times.len().min(MAX_THUMBNAILS));
        assert!(out.iter().zip(&times).all(|(shot, t)| shot.as_ref().is_some_and(|s| s.uri == format!("data:{}", t.0))));
        assert_eq!(renders, times.len(), "each frame is rendered once, then kept");
        // another project's export does not take them
        let other = Arc::new(filmcraft_project::Project::new("q"));
        let other_key = MemoKey { project: Arc::downgrade(&other), ..key.clone() };
        assert!(render_thumbnails(&times[..1], other_key, |_| Ok(Thumb::Pending)).is_err());
        assert!(render_thumbnails(&times[..1], key, |_| Ok(Thumb::Ready(None))).unwrap() == vec![None], "a finished export kept nothing");
    }

    /// Writing a report is not an edit: it is not journaled, so it never commits a dynamic trim
    /// in progress (or ends a held multicam pass), even when its parameters are refused.
    #[test]
    fn marker_reports_are_not_journaled() {
        for id in [CMD, HTML_CMD] {
            let spec = crate::commands::command_specs().iter().find(|c| c.id == id).unwrap();
            assert!(!spec.journal, "{id}");
        }
        let files = Arc::new(Files::default());
        let mut s = session(files);
        let journal = s.journal.len();
        s.execute(HTML_CMD, json!({"path": "a.html", "thumbnails": false})).unwrap();
        assert!(s.execute(HTML_CMD, json!({"path": ""})).is_err());
        assert_eq!(s.journal.len(), journal);
    }

    #[test]
    fn html_text_is_bounded_like_the_csv() {
        let files = Arc::new(Files::default());
        let mut s = session(files.clone());
        // escaping can grow text sixfold, so a report the CSV still writes can be refused here
        set_markers(&mut s, vec![marker(100, Tick::ZERO, Tick::ZERO, &"\"".repeat(MAX_BYTES / 5))]);
        assert!(s.execute(CMD, json!({"path": "quotes.csv"})).is_ok());
        assert!(s.execute(HTML_CMD, json!({"path": "quotes.html"})).unwrap_err().to_string().contains("16 MiB"));
        assert_eq!(files.writes.lock().unwrap().len(), 1);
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
