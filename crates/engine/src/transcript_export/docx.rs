//! Word (`.docx`, Office Open XML WordprocessingML, ECMA-376 Part 1 and the Open Packaging
//! Conventions of Part 2) script writer: the smallest package Word, Hangul and LibreOffice open
//! (content types, the package relationship, the main document and its styles).

use super::{Script, xml_escape, zip};

const CONTENT_TYPES: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/><Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/></Types>"#;

const PACKAGE_RELS: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#;

const DOCUMENT_RELS: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/></Relationships>"#;

/// Body text 11 pt with East Asian text in Malgun Gothic (on every Windows since Vista, and what
/// Hangul substitutes when missing), paragraphs spaced 8 pt apart; a Title style at 18 pt bold.
const STYLES: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:docDefaults><w:rPrDefault><w:rPr><w:rFonts w:ascii="Calibri" w:hAnsi="Calibri" w:eastAsia="맑은 고딕" w:cs="Calibri"/><w:sz w:val="22"/><w:szCs w:val="22"/><w:lang w:val="en-US" w:eastAsia="ko-KR"/></w:rPr></w:rPrDefault><w:pPrDefault><w:pPr><w:spacing w:after="160" w:line="276" w:lineRule="auto"/></w:pPr></w:pPrDefault></w:docDefaults><w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/><w:qFormat/></w:style><w:style w:type="paragraph" w:styleId="Title"><w:name w:val="Title"/><w:basedOn w:val="Normal"/><w:next w:val="Normal"/><w:qFormat/><w:pPr><w:spacing w:after="320"/></w:pPr><w:rPr><w:b/><w:bCs/><w:sz w:val="36"/><w:szCs w:val="36"/></w:rPr></w:style></w:styles>"#;

/// A run of text; `bold` for the time and speaker label. Spaces at either end are kept.
fn run(out: &mut String, text: &str, bold: bool) {
    // a line break inside a paragraph is a <w:br/> between runs of text
    for (i, line) in text.split('\n').enumerate() {
        out.push_str("<w:r>");
        if bold {
            out.push_str("<w:rPr><w:b/><w:bCs/></w:rPr>");
        }
        if i > 0 {
            out.push_str("<w:br/>");
        }
        out.push_str(r#"<w:t xml:space="preserve">"#);
        out.push_str(&xml_escape(line.trim_end_matches('\r')));
        out.push_str("</w:t></w:r>");
    }
}

fn document(script: &Script) -> String {
    let mut body = String::new();
    let title = script.title.trim();
    if !title.is_empty() {
        body.push_str(r#"<w:p><w:pPr><w:pStyle w:val="Title"/></w:pPr>"#);
        run(&mut body, title, false);
        body.push_str("</w:p>");
    }
    for p in &script.paragraphs {
        body.push_str("<w:p>");
        let prefix = script.prefix(p);
        if !prefix.is_empty() {
            run(&mut body, &prefix, true);
        }
        run(&mut body, &p.text, false);
        body.push_str("</w:p>");
    }
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>{body}<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="708" w:footer="708" w:gutter="0"/></w:sectPr></w:body></w:document>"#
    )
}

/// The `.docx` package of `script` (A4 pages, 2.54 cm margins).
pub(crate) fn write(script: &Script) -> Result<Vec<u8>, String> {
    let doc = document(script);
    zip::stored(&[
        ("[Content_Types].xml", CONTENT_TYPES.as_bytes()),
        ("_rels/.rels", PACKAGE_RELS.as_bytes()),
        ("word/document.xml", doc.as_bytes()),
        ("word/_rels/document.xml.rels", DOCUMENT_RELS.as_bytes()),
        ("word/styles.xml", STYLES.as_bytes()),
    ])
}

#[cfg(test)]
mod tests {
    use super::super::Paragraph;
    use super::*;
    use filmcraft_time::Tick;

    fn script() -> Script {
        Script {
            title: "인터뷰 <1>".into(),
            paragraphs: vec![
                Paragraph { start: Tick::from_seconds_f64(83.0), speaker: Some("화자 1".into()), text: "안녕하세요 & 반갑습니다".into() },
                Paragraph { start: Tick::ZERO, speaker: None, text: "둘째 줄".into() },
            ],
            timecodes: true,
            speakers: true,
        }
    }

    #[test]
    fn the_document_escapes_text_and_bolds_the_label() {
        let xml = document(&script());
        assert!(xml.contains(r#"<w:pStyle w:val="Title"/></w:pPr><w:r><w:t xml:space="preserve">인터뷰 &lt;1&gt;</w:t>"#), "{xml}");
        assert!(xml.contains(r#"<w:rPr><w:b/><w:bCs/></w:rPr><w:t xml:space="preserve">[00:01:23] 화자 1: </w:t>"#), "{xml}");
        assert!(xml.contains("안녕하세요 &amp; 반갑습니다"), "{xml}");
        assert!(xml.contains(r#"[00:00:00] </w:t>"#), "a paragraph without a speaker keeps its time: {xml}");
        assert!(roxmltree::Document::parse(&xml).is_ok(), "document.xml must be well-formed");
    }

    #[test]
    fn every_part_is_well_formed_and_content_types_come_first() {
        let bytes = write(&script()).unwrap();
        assert_eq!(&bytes[30..49], b"[Content_Types].xml");
        for part in [CONTENT_TYPES, PACKAGE_RELS, DOCUMENT_RELS, STYLES] {
            assert!(roxmltree::Document::parse(part).is_ok(), "{part}");
        }
    }

    #[test]
    fn an_untitled_script_has_no_title_paragraph() {
        let mut s = script();
        s.title = "  ".into();
        assert!(!document(&s).contains("Title"));
    }
}
