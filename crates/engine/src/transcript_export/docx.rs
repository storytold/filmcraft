//! DOCX script writer using the shared Word model and package writer.

use std::sync::Arc;

use craft_wordmodel::{Block, CharProps, Document, Paragraph, Run};

use super::Script;

/// One paragraph, with its first `label_len` bytes (the time and the speaker) in bold.
fn paragraph(text: &str, label_len: usize, title: bool) -> Paragraph {
    let mut p = Paragraph::new();
    p.text = text.to_string();
    p.runs.clear();
    if label_len > 0 {
        p.runs.push(Run { len: label_len, props: CharProps { bold: Some(true), ..Default::default() } });
    }
    if label_len < text.len() {
        p.runs.push(Run { len: text.len() - label_len, props: CharProps::default() });
    }
    if title {
        p.props.style = Some("Title".into());
    }
    p
}

fn document(script: &Script) -> Document {
    let mut doc = Document::new();
    doc.body.clear();
    if !script.title.is_empty() {
        doc.body.push(Arc::new(Block::Para(paragraph(&script.title, 0, true))));
    }
    for p in &script.paragraphs {
        let prefix = script.prefix(p);
        let text = format!("{prefix}{}", p.text);
        doc.body.push(Arc::new(Block::Para(paragraph(&text, prefix.len(), false))));
    }
    doc
}

/// The `.docx` package of `script`, written by craft-docx (through craft-opc and craft-zip).
pub(crate) fn write(script: &Script) -> Result<Vec<u8>, String> {
    craft_docx::write(&document(script)).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::super::Paragraph as ScriptParagraph;
    use super::*;
    use filmcraft_time::Tick;

    fn script() -> Script {
        Script {
            title: "Scene <1>".into(),
            paragraphs: vec![
                ScriptParagraph { start: Tick::from_seconds_f64(83.0), speaker: Some("Speaker 1".into()), text: "Hello & goodbye.".into() },
                ScriptParagraph { start: Tick::ZERO, speaker: None, text: "Second line".into() },
            ],
            timecodes: true,
            speakers: true,
        }
    }

    #[test]
    fn craft_docx_round_trips_title_paragraphs_and_bold_labels() {
        let bytes = write(&script()).unwrap();
        assert_eq!(&bytes[..2], b"PK");
        let reopened = craft_docx::read(&bytes).unwrap();
        let paragraphs = reopened.body.iter().filter_map(|block| block.as_para()).collect::<Vec<_>>();
        assert_eq!(paragraphs.len(), 3);
        assert_eq!(paragraphs[0].text, "Scene <1>");
        assert_eq!(paragraphs[0].props.style.as_deref(), Some("Title"));
        assert_eq!(paragraphs[1].text, "[00:01:23] Speaker 1: Hello & goodbye.");
        assert_eq!(paragraphs[1].runs[0].props.bold, Some(true));
        assert_eq!(paragraphs[1].text.len() - paragraphs[1].runs[0].len, "Hello & goodbye.".len());
        assert_eq!(paragraphs[2].text, "[00:00:00] Second line");
    }

    #[test]
    fn unlabelled_paragraph_stays_unbolded() {
        let mut script = script();
        script.timecodes = false;
        script.speakers = false;
        let reopened = craft_docx::read(&write(&script).unwrap()).unwrap();
        let para = reopened.body.last().and_then(|block| block.as_para()).unwrap();
        assert_eq!(para.text, "Second line");
        assert!(para.runs.iter().all(|run| run.props.bold != Some(true)));
    }
}
