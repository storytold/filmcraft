//! `transcript.export`: the sequence transcript as a script document to open in a word processor or
//! a text editor. Plain text (`.txt`, UTF-8 with a byte order mark and CRLF line ends, so Windows
//! Notepad and older editors read Korean and other non-Latin text correctly), Word (`.docx`, Office
//! Open XML, ECMA-376) and Hangul (`.hwpx`, OWPML, KS X 6101).
//!
//! The document has the sequence name as its title and one paragraph per transcript paragraph (the
//! Text panel's: split where the speaker changes or at a pause of 1.5 s). Each paragraph can start
//! with its sequence time (`[00:01:23]`) and its speaker (`Speaker 1:`).

mod docx;
mod hwpx;
mod zip;

use serde_json::{Value, json};

use filmcraft_edit::transcript as tx;
use filmcraft_time::{TICKS_PER_SECOND, Tick};

use crate::commands::{bad, bool_p, f64_p, str_p};
use crate::{EngineError, Result, Session};

/// One paragraph of the script.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Paragraph {
    /// Sequence time of its first word.
    pub start: Tick,
    pub speaker: Option<String>,
    pub text: String,
}

/// The script to write: what every format writer gets.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Script {
    pub title: String,
    pub paragraphs: Vec<Paragraph>,
    pub timecodes: bool,
    pub speakers: bool,
}

impl Script {
    /// The paragraph's leading label, `[00:01:23] Speaker 1: `, with the parts that are on.
    pub(crate) fn prefix(&self, p: &Paragraph) -> String {
        let mut s = String::new();
        if self.timecodes {
            s.push('[');
            s.push_str(&timecode(p.start));
            s.push_str("] ");
        }
        if self.speakers
            && let Some(name) = p.speaker.as_deref().filter(|n| !n.trim().is_empty())
        {
            // a speaker name is one line: a renamed speaker could carry line breaks
            s.push_str(&name.split(['\r', '\n']).filter(|part| !part.trim().is_empty()).collect::<Vec<_>>().join(" "));
            s.push_str(": ");
        }
        s
    }
}

/// `HH:MM:SS` of a sequence time (negative times read as zero).
pub(crate) fn timecode(t: Tick) -> String {
    let secs = t.0.max(0) / TICKS_PER_SECOND;
    format!("{:02}:{:02}:{:02}", secs / 3600, (secs / 60) % 60, secs % 60)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Txt,
    Docx,
    Hwpx,
}

impl Format {
    pub const ALL: [Format; 3] = [Format::Txt, Format::Docx, Format::Hwpx];

    pub fn extension(self) -> &'static str {
        match self {
            Format::Txt => "txt",
            Format::Docx => "docx",
            Format::Hwpx => "hwpx",
        }
    }

    /// What the file-type menu and the save dialog's filter call it.
    pub fn name(self) -> &'static str {
        match self {
            Format::Txt => "Plain Text (.txt)",
            Format::Docx => "Word Document (.docx)",
            Format::Hwpx => "Hangul Document (.hwpx)",
        }
    }

    /// `txt` / `docx` / `hwpx` in any case, with or without the dot.
    pub fn from_name(s: &str) -> Option<Format> {
        let s = s.trim().trim_start_matches('.');
        Format::ALL.into_iter().find(|f| f.extension().eq_ignore_ascii_case(s))
    }
}

/// The script of the active sequence.
pub(crate) fn script(s: &Session, timecodes: bool, speakers: bool, gap: Tick) -> Result<Script> {
    let seq = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    let title = s.project.item(seq).map(|i| i.name.clone()).unwrap_or_default();
    let words = crate::transcript::sequence_words(s);
    let paragraphs = tx::paragraphs(&words, gap)
        .into_iter()
        .filter_map(|r| {
            let run = words.get(r)?;
            let first = run.first()?;
            let text = run.iter().map(|w| w.text.trim()).filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" ");
            Some(Paragraph { start: first.start, speaker: first.speaker.clone(), text })
        })
        .collect();
    Ok(Script { title, paragraphs, timecodes, speakers })
}

/// The file's bytes in `format`.
pub(crate) fn render(script: &Script, format: Format) -> std::result::Result<Vec<u8>, String> {
    match format {
        Format::Txt => Ok(txt(script)),
        Format::Docx => docx::write(script),
        Format::Hwpx => hwpx::write(script),
    }
}

/// UTF-8 with a BOM and CRLF line ends; a blank line between paragraphs.
fn txt(script: &Script) -> Vec<u8> {
    let mut s = String::from("\u{FEFF}");
    let title = script.title.split(['\r', '\n']).map(str::trim).filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" ");
    if !title.is_empty() {
        s.push_str(&title);
        s.push_str("\r\n\r\n");
    }
    for (i, p) in script.paragraphs.iter().enumerate() {
        if i > 0 {
            s.push_str("\r\n\r\n");
        }
        let line = format!("{}{}", script.prefix(p), p.text);
        s.push_str(&line.replace("\r\n", "\n").replace(['\r', '\n'], "\r\n"));
    }
    s.push_str("\r\n");
    s.into_bytes()
}

/// Escape text for XML character data and attribute values, dropping characters XML 1.0 cannot
/// hold (most C0 controls), which a transcript could carry from an imported file.
pub(crate) fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\t' | '\n' | '\r' => out.push(c),
            c if (c as u32) < 0x20 || c == '\u{FFFE}' || c == '\u{FFFF}' => {}
            c => out.push(c),
        }
    }
    out
}

pub(crate) fn export(s: &mut Session, p: &Value) -> Result<Value> {
    let path = str_p(p, "path").ok_or_else(|| bad("transcript.export", "need `path`"))?.to_string();
    let ext = std::path::Path::new(&path).extension().and_then(|e| e.to_str()).unwrap_or("");
    let format = match str_p(p, "format") {
        Some(f) => Format::from_name(f).ok_or_else(|| bad("transcript.export", format!("unknown format `{f}` (txt, docx or hwpx)")))?,
        None => Format::from_name(ext).unwrap_or(Format::Txt),
    };
    let timecodes = bool_p(p, "timecodes").unwrap_or(false);
    let speakers = bool_p(p, "speakers").unwrap_or(true);
    let gap_secs = f64_p(p, "paragraphGapSeconds").filter(|g| g.is_finite() && *g >= 0.0).unwrap_or(1.5);
    let script = script(s, timecodes, speakers, Tick::from_seconds_f64(gap_secs.min(3600.0)))?;
    if script.paragraphs.is_empty() {
        return Err(bad("transcript.export", "the sequence has no transcript"));
    }
    let bytes = render(&script, format).map_err(|e| bad("transcript.export", e))?;
    s.services.write_file(&path, &bytes).map_err(|e| EngineError::Other(format!("{path}: {e}")))?;
    Ok(json!({"path": path, "format": format.extension(), "paragraphs": script.paragraphs.len(), "bytes": bytes.len()}))
}

#[cfg(test)]
mod tests;
