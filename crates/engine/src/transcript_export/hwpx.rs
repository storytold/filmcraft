//! Minimal Hangul (`.hwpx`, OWPML / KS X 6101) script writer.

use super::Script;

const MIMETYPE: &str = "application/hwp+zip";
const CONTAINER: &str = r##"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<ocf:container xmlns:ocf="urn:oasis:names:tc:opendocument:xmlns:container" version="1.0"><ocf:rootfiles><ocf:rootfile full-path="Contents/content.hpf" media-type="application/hwpml-package+xml"/></ocf:rootfiles></ocf:container>"##;
const CONTENT: &str = r##"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<opf:package xmlns:opf="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="uid"><opf:metadata><opf:dc-metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:identifier id="uid">filmcraft-transcript</dc:identifier><dc:title>FilmCraft transcript</dc:title><dc:language>ko</dc:language></opf:dc-metadata></opf:metadata><opf:manifest><opf:item id="header" href="Contents/header.xml" media-type="application/xml"/><opf:item id="section0" href="Contents/section0.xml" media-type="application/xml"/><opf:item id="settings" href="settings.xml" media-type="application/xml"/><opf:item id="version" href="version.xml" media-type="application/xml"/></opf:manifest><opf:spine><opf:itemref idref="section0"/></opf:spine></opf:package>"##;
const HEADER: &str = r##"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<hh:head xmlns:hh="http://www.hancom.co.kr/hwpml/2011/head" xmlns:hp="http://www.hancom.co.kr/hwpml/2011/paragraph" xmlns:hc="http://www.hancom.co.kr/hwpml/2011/core" xmlns:ha="http://www.hancom.co.kr/hwpml/2011/app" version="1.4" secCnt="1"><hh:beginNum page="1" footnote="1" endnote="1" pic="1" tbl="1" equation="1"/><hh:refList><hh:fontfaces itemCnt="7"><hh:fontface lang="HANGUL" fontCnt="1"><hh:font id="0" face="한컴바탕" type="TTF" isEmbedded="0"><hh:typeInfo familyType="FCAT_ROMAN" weight="5" proportion="3" contrast="0" strokeVariation="1" armStyle="1" letterform="1" midline="1" xHeight="1"/></hh:font></hh:fontface><hh:fontface lang="LATIN" fontCnt="1"><hh:font id="0" face="한컴바탕" type="TTF" isEmbedded="0"><hh:typeInfo familyType="FCAT_ROMAN" weight="5" proportion="3" contrast="0" strokeVariation="1" armStyle="1" letterform="1" midline="1" xHeight="1"/></hh:font></hh:fontface><hh:fontface lang="HANJA" fontCnt="1"><hh:font id="0" face="한컴바탕" type="TTF" isEmbedded="0"><hh:typeInfo familyType="FCAT_ROMAN" weight="5" proportion="3" contrast="0" strokeVariation="1" armStyle="1" letterform="1" midline="1" xHeight="1"/></hh:font></hh:fontface><hh:fontface lang="JAPANESE" fontCnt="1"><hh:font id="0" face="한컴바탕" type="TTF" isEmbedded="0"><hh:typeInfo familyType="FCAT_ROMAN" weight="5" proportion="3" contrast="0" strokeVariation="1" armStyle="1" letterform="1" midline="1" xHeight="1"/></hh:font></hh:fontface><hh:fontface lang="OTHER" fontCnt="1"><hh:font id="0" face="한컴바탕" type="TTF" isEmbedded="0"><hh:typeInfo familyType="FCAT_ROMAN" weight="5" proportion="3" contrast="0" strokeVariation="1" armStyle="1" letterform="1" midline="1" xHeight="1"/></hh:font></hh:fontface><hh:fontface lang="SYMBOL" fontCnt="1"><hh:font id="0" face="한컴바탕" type="TTF" isEmbedded="0"><hh:typeInfo familyType="FCAT_ROMAN" weight="5" proportion="3" contrast="0" strokeVariation="1" armStyle="1" letterform="1" midline="1" xHeight="1"/></hh:font></hh:fontface><hh:fontface lang="USER" fontCnt="1"><hh:font id="0" face="한컴바탕" type="TTF" isEmbedded="0"><hh:typeInfo familyType="FCAT_ROMAN" weight="5" proportion="3" contrast="0" strokeVariation="1" armStyle="1" letterform="1" midline="1" xHeight="1"/></hh:font></hh:fontface></hh:fontfaces><hh:borderFills itemCnt="1"><hh:borderFill id="0" threeD="0" shadow="0" breakCellSeparateLine="0"><hh:slash none="1"/><hh:backSlash none="1"/><hh:leftBorder type="NONE" width="0.1 mm" color="#000000"/><hh:rightBorder type="NONE" width="0.1 mm" color="#000000"/><hh:topBorder type="NONE" width="0.1 mm" color="#000000"/><hh:bottomBorder type="NONE" width="0.1 mm" color="#000000"/><hh:diagonal type="SOLID" width="0.1 mm" color="#000000"/><hh:fillBrush><hc:winBrush faceColor="none" hatchColor="#000000" alpha="0"/></hh:fillBrush></hh:borderFill></hh:borderFills><hh:charProperties itemCnt="2"><hh:charPr id="0" height="1000" textColor="#000000" shadeColor="none" useFontSpace="0" useKerning="0" symMark="NONE" borderFillIDRef="0"><hh:fontRef hangul="0" latin="0" hanja="0" japanese="0" other="0" symbol="0" user="0"/><hh:ratio hangul="100" latin="100" hanja="100" japanese="100" other="100" symbol="100" user="100"/><hh:spacing hangul="0" latin="0" hanja="0" japanese="0" other="0" symbol="0" user="0"/><hh:relSz hangul="100" latin="100" hanja="100" japanese="100" other="100" symbol="100" user="100"/><hh:offset hangul="0" latin="0" hanja="0" japanese="0" other="0" symbol="0" user="0"/><hh:underline type="NONE" shape="SOLID" color="#000000"/><hh:strikeout shape="NONE" color="#000000"/><hh:outline type="NONE" color="#000000"/><hh:shadow type="NONE" color="#B2B2B2" offsetX="0" offsetY="0"/></hh:charPr><hh:charPr id="1" height="1800" textColor="#000000" shadeColor="none" useFontSpace="0" useKerning="0" symMark="NONE" borderFillIDRef="0"><hh:fontRef hangul="0" latin="0" hanja="0" japanese="0" other="0" symbol="0" user="0"/><hh:ratio hangul="100" latin="100" hanja="100" japanese="100" other="100" symbol="100" user="100"/><hh:spacing hangul="0" latin="0" hanja="0" japanese="0" other="0" symbol="0" user="0"/><hh:relSz hangul="100" latin="100" hanja="100" japanese="100" other="100" symbol="100" user="100"/><hh:offset hangul="0" latin="0" hanja="0" japanese="0" other="0" symbol="0" user="0"/><hh:bold/><hh:underline type="NONE" shape="SOLID" color="#000000"/><hh:strikeout shape="NONE" color="#000000"/><hh:outline type="NONE" color="#000000"/><hh:shadow type="NONE" color="#B2B2B2" offsetX="0" offsetY="0"/></hh:charPr></hh:charProperties><hh:tabProperties itemCnt="1"><hh:tabPr id="0" autoTabLeft="0" autoTabRight="0"/></hh:tabProperties><hh:numberings itemCnt="0"/><hh:bullets itemCnt="0"/><hh:paraProperties itemCnt="1"><hh:paraPr id="0" tabPrIDRef="0" condense="0" fontLineHeight="0" snapToGrid="1" suppressLineNumbers="0" checked="0" textDir="LTR"><hh:align horizontal="JUSTIFY" vertical="BASELINE"/><hh:heading type="NONE" idRef="0" level="0"/><hh:breakSetting breakLatinWord="KEEP_WORD" breakNonLatinWord="KEEP_WORD" widowOrphan="0" keepWithNext="0" keepLines="0" pageBreakBefore="0" lineWrap="BREAK"/><hh:autoSpacing eAsianEng="0" eAsianNum="0"/><hh:lineSpacing type="PERCENT" value="160"/></hh:paraPr></hh:paraProperties><hh:styles itemCnt="1"><hh:style id="0" type="PARA" name="Normal" engName="Normal" paraPrIDRef="0" charPrIDRef="0" nextStyleIDRef="0" langID="1042" lockForm="0"/></hh:styles></hh:refList><hh:compatibleDocument targetProgram="HWP"/><hh:docOption/></hh:head>"##;
const SETTINGS: &str = r##"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><ha:setting xmlns:ha="http://www.hancom.co.kr/hwpml/2011/app"><ha:CaretPosition listIDRef="0" paraIDRef="0" pos="0"/></ha:setting>"##;
const VERSION: &str =
    r##"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><hv:version xmlns:hv="http://www.hancom.co.kr/hwpml/2011/version" appVersion="12.0.0.0"/>"##;

fn paragraph(text: &str, id: usize, char_pr_id: usize) -> String {
    let mut content = String::new();
    // A CRLF is one line break, not two.
    for (index, line) in text.replace("\r\n", "\n").split(['\r', '\n']).enumerate() {
        if index > 0 {
            content.push_str("<hp:lineBreak/>");
        }
        content.push_str("<hp:t>");
        content.push_str(&super::xml_escape(line));
        content.push_str("</hp:t>");
    }
    format!(
        "<hp:p id=\"{id}\" paraPrIDRef=\"0\" styleIDRef=\"0\" pageBreak=\"0\" columnBreak=\"0\" merged=\"0\"><hp:run charPrIDRef=\"{char_pr_id}\">{content}</hp:run></hp:p>"
    )
}

/// Build the OWPML ZIP package. Text is XML-escaped and emitted as one run per paragraph.
pub(crate) fn write(script: &Script) -> Result<Vec<u8>, String> {
    let mut body = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><hs:sec xmlns:hs=\"http://www.hancom.co.kr/hwpml/2011/section\" xmlns:hp=\"http://www.hancom.co.kr/hwpml/2011/paragraph\" xmlns:hc=\"http://www.hancom.co.kr/hwpml/2011/core\" xmlns:ha=\"http://www.hancom.co.kr/hwpml/2011/app\">",
    );
    let mut id = 0usize;
    if !script.title.trim().is_empty() {
        let title = script.title.trim().replace("\r\n", "\n").replace('\r', "\n");
        body.push_str(&paragraph(&title, id, 1));
        id = id.checked_add(1).ok_or_else(|| "too many paragraphs".to_string())?;
        body.push_str(&paragraph("\u{00a0}", id, 0));
        id = id.checked_add(1).ok_or_else(|| "too many paragraphs".to_string())?;
    }
    for (paragraph_index, p) in script.paragraphs.iter().enumerate() {
        if paragraph_index > 0 {
            body.push_str(&paragraph("\u{00a0}", id, 0));
            id = id.checked_add(1).ok_or_else(|| "too many paragraphs".to_string())?;
        }
        let text = format!("{}{}", script.prefix(p), p.text);
        body.push_str(&paragraph(&text, id, 0));
        id = id.checked_add(1).ok_or_else(|| "too many paragraphs".to_string())?;
    }
    body.push_str("</hs:sec>");
    let entries: [(&str, &[u8]); 7] = [
        ("mimetype", MIMETYPE.as_bytes()),
        ("META-INF/container.xml", CONTAINER.as_bytes()),
        ("Contents/content.hpf", CONTENT.as_bytes()),
        ("Contents/header.xml", HEADER.as_bytes()),
        ("Contents/section0.xml", body.as_bytes()),
        ("settings.xml", SETTINGS.as_bytes()),
        ("version.xml", VERSION.as_bytes()),
    ];
    let mut writer = craft_zip::Writer::new();
    for (index, (name, data)) in entries.into_iter().enumerate() {
        let compression = if index == 0 { craft_zip::Compression::Stored } else { craft_zip::Compression::Deflated };
        writer.add(name, data, compression).map_err(|error| error.to_string())?;
    }
    writer.finish().map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use filmcraft_time::Tick;

    fn section(bytes: &[u8]) -> String {
        let mut archive = craft_zip::Archive::open(bytes, craft_zip::Limits { max_entries: 10, max_total_bytes: 1 << 20 }).unwrap();
        String::from_utf8(archive.read("Contents/section0.xml", 1 << 20).unwrap().unwrap()).unwrap()
    }

    fn script(title: &str, text: &str) -> Script {
        Script {
            title: title.into(),
            paragraphs: vec![super::super::Paragraph { start: Tick(0), speaker: Some("화자".into()), text: text.into() }],
            timecodes: false,
            speakers: true,
        }
    }

    #[test]
    fn package_starts_with_mimetype_and_has_ordered_parts() {
        let bytes = write(&script("제목", "대사")).unwrap();
        assert_eq!(&bytes[30..38], b"mimetype");
        let s = String::from_utf8_lossy(&bytes);
        let names = ["META-INF/container.xml", "Contents/content.hpf", "Contents/header.xml", "Contents/section0.xml"];
        let positions: Vec<_> = names.iter().filter_map(|n| s.find(n)).collect();
        assert_eq!(positions.len(), names.len());
        assert!(positions.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn mimetype_is_the_first_stored_entry_with_the_hwpx_media_type() {
        let bytes = write(&script("Title", "Body")).unwrap();
        let mut archive = craft_zip::Archive::open(&bytes, craft_zip::Limits { max_entries: 10, max_total_bytes: 1 << 20 }).unwrap();
        assert_eq!(archive.entry_name(0).unwrap().as_deref(), Some("mimetype"));
        assert_eq!(u16::from_le_bytes([bytes[8], bytes[9]]), 0, "mimetype must be stored");
        assert_eq!(archive.read("mimetype", 64).unwrap().as_deref(), Some(b"application/hwp+zip".as_slice()));
    }

    #[test]
    fn text_is_escaped_and_empty_title_is_omitted() {
        let bytes = write(&script(" ", "<대사 & \"인용\">\u{0001}")).unwrap();
        let s = section(&bytes);
        assert!(s.contains("&lt;대사 &amp; &quot;인용&quot;&gt;"));
        assert!(!s.contains("<hp:run charPrIDRef=\"1\">"), "a blank title must not emit a title-styled run");
    }

    #[test]
    fn line_breaks_stay_in_their_paragraph_as_one_break_each() {
        let bytes = write(&script("First\r\nSecond\nThird", "One\r\nTwo")).unwrap();
        let s = section(&bytes);
        let title = "<hp:run charPrIDRef=\"1\"><hp:t>First</hp:t><hp:lineBreak/><hp:t>Second</hp:t><hp:lineBreak/><hp:t>Third</hp:t></hp:run>";
        assert!(s.contains(title), "the title's lines are one paragraph with a break between each: {s}");
        assert!(s.contains("One</hp:t><hp:lineBreak/><hp:t>Two</hp:t>"), "a CRLF in the body is one break: {s}");
        assert!(!s.contains('\r'), "no carriage return reaches the text: {s}");
    }

    #[test]
    fn character_styles_have_plain_body_and_hancom_batang_for_all_scripts() {
        let xml = roxmltree::Document::parse(HEADER).unwrap();
        let root = xml.root_element();
        assert!(!HEADER.contains("<hh:outline type=\"SOLID\""));

        let styles: Vec<_> = root.descendants().filter(|node| node.tag_name().name() == "charPr").collect();
        let body = styles.iter().find(|node| node.attribute("id") == Some("0")).unwrap();
        for effect in ["bold", "italic"] {
            assert!(body.children().all(|child| child.tag_name().name() != effect));
        }
        assert_eq!(body.descendants().find(|node| node.tag_name().name() == "outline").and_then(|node| node.attribute("type")), Some("NONE"));
        assert_eq!(body.descendants().find(|node| node.tag_name().name() == "underline").and_then(|node| node.attribute("type")), Some("NONE"));
        assert_eq!(body.descendants().find(|node| node.tag_name().name() == "strikeout").and_then(|node| node.attribute("shape")), Some("NONE"));
        assert_eq!(body.descendants().find(|node| node.tag_name().name() == "shadow").and_then(|node| node.attribute("type")), Some("NONE"));

        let title = styles.iter().find(|node| node.attribute("id") == Some("1")).unwrap();
        assert!(title.children().any(|child| child.tag_name().name() == "bold"));
        assert_eq!(title.descendants().find(|node| node.tag_name().name() == "outline").and_then(|node| node.attribute("type")), Some("NONE"));

        let fonts: Vec<_> = root.descendants().filter(|node| node.tag_name().name() == "fontface").collect();
        let expected = ["HANGUL", "LATIN", "HANJA", "JAPANESE", "OTHER", "SYMBOL", "USER"];
        assert_eq!(fonts.len(), expected.len());
        for language in expected {
            let face = fonts.iter().find(|node| node.attribute("lang") == Some(language)).unwrap();
            assert_eq!(face.attribute("fontCnt"), Some("1"));
            assert_eq!(face.descendants().find(|node| node.tag_name().name() == "font").and_then(|node| node.attribute("face")), Some("한컴바탕"));
        }
    }
}
