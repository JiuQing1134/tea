use crate::ziputil::{self, edit_parts_replace, xml_escape};
use crate::{OfficeError, Result};
use quick_xml::events::Event;
use quick_xml::Reader;
use std::path::Path;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PptxContent {
    /// Per-slide paragraphs in XML order (usually title first, then bullets).
    pub slides: Vec<Vec<String>>,
}

fn content_types(slide_count: usize) -> String {
    let mut out = String::from(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
<Default Extension="xml" ContentType="application/xml"/>
<Override PartName="/ppt/presentation.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml"/>
<Override PartName="/ppt/slideMasters/slideMaster1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slideMaster+xml"/>
<Override PartName="/ppt/slideLayouts/slideLayout1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml"/>
<Override PartName="/ppt/theme/theme1.xml" ContentType="application/vnd.openxmlformats-officedocument.theme+xml"/>
<Override PartName="/docProps/core.xml" ContentType="application/vnd.openxmlformats-package.core-properties+xml"/>
<Override PartName="/docProps/app.xml" ContentType="application/vnd.openxmlformats-officedocument.extended-properties+xml"/>
"#,
    );
    for i in 1..=slide_count {
        out.push_str(&format!(
            r#"<Override PartName="/ppt/slides/slide{i}.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slide+xml"/>"#
        ));
    }
    out.push_str("</Types>");
    out
}

fn root_rels() -> String {
    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="ppt/presentation.xml"/>
<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties" Target="docProps/core.xml"/>
<Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/extended-properties" Target="docProps/app.xml"/>
</Relationships>"#.to_string()
}

fn presentation_xml(slide_count: usize) -> String {
    let mut ids = String::new();
    for i in 0..slide_count {
        ids.push_str(&format!(
            r#"<p:sldId id="{}" r:id="rId{}"/>"#,
            256 + i,
            i + 2
        ));
    }
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:presentation xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main">
<p:sldMasterIdLst><p:sldMasterId id="2147483648" r:id="rId1"/></p:sldMasterIdLst>
<p:sldIdLst>{ids}</p:sldIdLst>
<p:sldSz cx="12192000" cy="6858000"/><p:notesSz cx="6858000" cy="9144000"/>
</p:presentation>"#
    )
}

fn presentation_rels(slide_count: usize) -> String {
    let mut out = String::from(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideMaster" Target="slideMasters/slideMaster1.xml"/>
"#,
    );
    for i in 0..slide_count {
        out.push_str(&format!(
            r#"<Relationship Id="rId{}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide{}.xml"/>
"#,
            i + 2,
            i + 1
        ));
    }
    out.push_str("</Relationships>");
    out
}

const GROUP_SHAPE_EMPTY: &str = r#"<p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="0" cy="0"/><a:chOff x="0" y="0"/><a:chExt cx="0" cy="0"/></a:xfrm></p:grpSpPr>"#;

fn slide_master_xml() -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sldMaster xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main">
<p:cSld><p:spTree>{GROUP_SHAPE_EMPTY}</p:spTree></p:cSld>
<p:clrMap bg1="lt1" tx1="dk1" bg2="lt2" tx2="dk2" accent1="accent1" accent2="accent2" accent3="accent3" accent4="accent4" accent5="accent5" accent6="accent6" hlink="hlink" folHlink="folHlink"/>
<p:sldLayoutIdLst><p:sldLayoutId id="2147483649" r:id="rId1"/></p:sldLayoutIdLst>
</p:sldMaster>"#
    )
}

fn slide_master_rels() -> String {
    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout" Target="../slideLayouts/slideLayout1.xml"/>
<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/theme" Target="../theme/theme1.xml"/>
</Relationships>"#.to_string()
}

fn slide_layout_xml() -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sldLayout xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" type="blank" preserve="1">
<p:cSld name="Blank"><p:spTree>{GROUP_SHAPE_EMPTY}</p:spTree></p:cSld>
<p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr>
</p:sldLayout>"#
    )
}

fn slide_layout_rels() -> String {
    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideMaster" Target="../slideMasters/slideMaster1.xml"/>
</Relationships>"#.to_string()
}

fn slide_rels() -> String {
    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout" Target="../slideLayouts/slideLayout1.xml"/>
</Relationships>"#.to_string()
}

fn theme_xml() -> String {
    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" name="Tessera">
<a:themeElements>
<a:clrScheme name="Tessera"><a:dk1><a:sysClr val="windowText" lastClr="000000"/></a:dk1><a:lt1><a:sysClr val="window" lastClr="FFFFFF"/></a:lt1><a:dk2><a:srgbClr val="1F2937"/></a:dk2><a:lt2><a:srgbClr val="F3F4F6"/></a:lt2><a:accent1><a:srgbClr val="2563EB"/></a:accent1><a:accent2><a:srgbClr val="7C3AED"/></a:accent2><a:accent3><a:srgbClr val="059669"/></a:accent3><a:accent4><a:srgbClr val="D97706"/></a:accent4><a:accent5><a:srgbClr val="DC2626"/></a:accent5><a:accent6><a:srgbClr val="0891B2"/></a:accent6><a:hlink><a:srgbClr val="0563C1"/></a:hlink><a:folHlink><a:srgbClr val="954F72"/></a:folHlink></a:clrScheme>
<a:fontScheme name="Tessera"><a:majorFont><a:latin typeface="Calibri"/><a:ea typeface=""/><a:cs typeface=""/></a:majorFont><a:minorFont><a:latin typeface="Calibri"/><a:ea typeface=""/><a:cs typeface=""/></a:minorFont></a:fontScheme>
<a:fmtScheme name="Tessera"><a:fillStyleLst><a:solidFill><a:schemeClr val="phClr"/></a:solidFill><a:solidFill><a:schemeClr val="phClr"/></a:solidFill><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:fillStyleLst><a:lnStyleLst><a:ln w="6350"><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:ln><a:ln w="12700"><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:ln><a:ln w="19050"><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:ln></a:lnStyleLst><a:effectStyleLst><a:effectStyle><a:effectLst/></a:effectStyle><a:effectStyle><a:effectLst/></a:effectStyle><a:effectStyle><a:effectLst/></a:effectStyle></a:effectStyleLst><a:bgFillStyleLst><a:solidFill><a:schemeClr val="phClr"/></a:solidFill><a:solidFill><a:schemeClr val="phClr"/></a:solidFill><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:bgFillStyleLst></a:fmtScheme>
</a:themeElements><a:objectDefaults/><a:extraClrSchemeLst/>
</a:theme>"#.to_string()
}

fn text_box_xml(id: u32, name: &str, x: i64, y: i64, cx: i64, cy: i64, paragraphs: &[(i64, bool, String)], anchor: &str) -> String {
    let mut body = String::new();
    for (size, bold, text) in paragraphs {
        let b = if *bold { r#" b="1""# } else { "" };
        body.push_str(&format!(
            r#"<a:p><a:r><a:rPr lang="zh-CN" sz="{}"{} dirty="0"/><a:t>{}</a:t></a:r></a:p>"#,
            size,
            b,
            xml_escape(text)
        ));
    }
    format!(
        r#"<p:sp><p:nvSpPr><p:cNvPr id="{id}" name="{name}"/><p:cNvSpPr txBox="1"/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="{x}" y="{y}"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom><a:noFill/></p:spPr><p:txBody><a:bodyPr wrap="square" anchor="{anchor}"/><a:lstStyle/>{body}</p:txBody></p:sp>"#
    )
}

fn slide_xml(title: &str, bullets: &[String]) -> String {
    let title_paras = vec![(3600, true, title.to_string())];
    let title_box = text_box_xml(2, "Title", 838200, 457200, 10515600, 1200150, &title_paras, "b");
    let mut body = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sld xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main">
<p:cSld><p:spTree>{GROUP_SHAPE_EMPTY}{title_box}"#
    );
    if !bullets.is_empty() {
        let paras: Vec<(i64, bool, String)> = bullets
            .iter()
            .map(|b| (2200, false, format!("• {b}")))
            .collect();
        let body_box = text_box_xml(3, "Body", 838200, 1828800, 10515600, 4140200, &paras, "t");
        body.push_str(&body_box);
    }
    body.push_str("</p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sld>");
    body
}

fn core_xml(title: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>{}</dc:title><dc:creator>Tessera</dc:creator></cp:coreProperties>"#,
        xml_escape(title)
    )
}

fn app_xml() -> String {
    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties"><Application>Tessera</Application></Properties>"#.to_string()
}

/// Parse outline syntax: `# Title` starts a slide, `- bullet` / plain lines are
/// bullets. Returns (title, bullets) pairs.
pub fn parse_outline(outline: &str) -> Vec<(String, Vec<String>)> {
    let mut slides: Vec<(String, Vec<String>)> = Vec::new();
    for raw in outline.lines() {
        let t = raw.trim();
        if t.is_empty() {
            continue;
        }
        if let Some(title) = t.strip_prefix("## ").or_else(|| t.strip_prefix("# ")) {
            slides.push((title.trim().to_string(), Vec::new()));
        } else {
            let text = t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")).unwrap_or(t).to_string();
            if let Some(last) = slides.last_mut() {
                last.1.push(text);
            } else {
                slides.push((text, Vec::new()));
            }
        }
    }
    if slides.is_empty() {
        slides.push(("Presentation".to_string(), Vec::new()));
    }
    slides
}

pub fn pptx_bytes_from_outline(outline: &str) -> Result<Vec<u8>> {
    let slides = parse_outline(outline);
    let n = slides.len();
    let mut parts: Vec<(String, String)> = vec![
        ("[Content_Types].xml".to_string(), content_types(n)),
        ("_rels/.rels".to_string(), root_rels()),
        ("docProps/core.xml".to_string(), core_xml(&slides[0].0)),
        ("docProps/app.xml".to_string(), app_xml()),
        ("ppt/presentation.xml".to_string(), presentation_xml(n)),
        ("ppt/_rels/presentation.xml.rels".to_string(), presentation_rels(n)),
        ("ppt/slideMasters/slideMaster1.xml".to_string(), slide_master_xml()),
        ("ppt/slideMasters/_rels/slideMaster1.xml.rels".to_string(), slide_master_rels()),
        ("ppt/slideLayouts/slideLayout1.xml".to_string(), slide_layout_xml()),
        ("ppt/slideLayouts/_rels/slideLayout1.xml.rels".to_string(), slide_layout_rels()),
        ("ppt/theme/theme1.xml".to_string(), theme_xml()),
    ];
    for (i, (title, bullets)) in slides.iter().enumerate() {
        let idx = i + 1;
        parts.push((format!("ppt/slides/slide{idx}.xml"), slide_xml(title, bullets)));
        parts.push((format!("ppt/slides/_rels/slide{idx}.xml.rels"), slide_rels()));
    }
    let owned: Vec<(String, Vec<u8>)> = parts.into_iter().map(|(n, s)| (n, s.into_bytes())).collect();
    ziputil::write_parts(&owned)
}

/// Create a PPTX from outline text. Returns slide count.
pub fn create_pptx_outline(path: &Path, outline: &str) -> Result<usize> {
    let slides = parse_outline(outline);
    let n = slides.len();
    let bytes = pptx_bytes_from_outline(outline)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, bytes)?;
    Ok(n)
}

fn slide_index(name: &str) -> Option<usize> {
    let base = name.strip_prefix("ppt/slides/slide")?.strip_suffix(".xml")?;
    base.parse::<usize>().ok()
}

fn parse_slide_xml(xml: &str) -> Result<Vec<String>> {
    let mut reader = Reader::from_str(xml);
    let mut paragraphs = Vec::new();
    let mut in_para = false;
    let mut in_text = false;
    let mut buf = String::new();
    loop {
        let ev = reader.read_event().map_err(|e| OfficeError::Xml(e.to_string()))?;
        match ev {
            Event::Eof => break,
            Event::Start(e) => match e.name().as_ref() {
                b"a:p" => {
                    in_para = true;
                    buf.clear();
                }
                b"a:t" => in_text = true,
                _ => {}
            },
            Event::End(e) => match e.name().as_ref() {
                b"a:p" => {
                    in_para = false;
                    let t = buf.trim().to_string();
                    if !t.is_empty() {
                        paragraphs.push(t);
                    }
                    buf.clear();
                }
                b"a:t" => in_text = false,
                _ => {}
            },
            Event::Text(e) if in_text && in_para => {
                let s = e.decode().map_err(|e| OfficeError::Xml(e.to_string()))?;
                buf.push_str(&ziputil::xml_unescape(&s));
            }
            Event::GeneralRef(e) if in_text && in_para => {
                let s = e.decode().map_err(|e| OfficeError::Xml(e.to_string()))?;
                buf.push_str(&ziputil::resolve_entity(&s));
            }
            _ => {}
        }
    }
    Ok(paragraphs)
}

pub fn read_pptx_bytes(bytes: &[u8]) -> Result<PptxContent> {
    let mut archive = ziputil::open_zip(bytes)?;
    let names: Vec<String> = archive.file_names().map(str::to_string).collect();
    let mut slides: Vec<(usize, String)> = names
        .iter()
        .filter_map(|n| slide_index(n).map(|idx| (idx, n.clone())))
        .collect();
    slides.sort_by_key(|(idx, _)| *idx);
    let mut out = Vec::new();
    for (_, name) in slides {
        let xml = ziputil::read_required(&mut archive, &name)?;
        out.push(parse_slide_xml(&xml)?);
    }
    Ok(PptxContent { slides: out })
}

pub fn read_pptx(path: &Path) -> Result<PptxContent> {
    let bytes = std::fs::read(path)?;
    read_pptx_bytes(&bytes)
}

/// Replace text/placeholders across all slide (and notes) XML parts.
pub fn edit_pptx_bytes(bytes: &[u8], replacements: &[(String, String)]) -> Result<(Vec<u8>, usize)> {
    edit_parts_replace(bytes, &[], replacements, |name| {
        (name.starts_with("ppt/slides/slide") && name.ends_with(".xml"))
            || (name.starts_with("ppt/notesSlides/") && name.ends_with(".xml"))
            || name == "docProps/core.xml"
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outline_roundtrip_and_edit() {
        let outline = "# Roadmap {{year}}\n- Ship RPC\n- Ship Desktop\n# Metrics\n- Latency < 100ms & stable\n";
        let bytes = pptx_bytes_from_outline(outline).unwrap();
        let content = read_pptx_bytes(&bytes).unwrap();
        assert_eq!(content.slides.len(), 2);
        assert_eq!(content.slides[0][0], "Roadmap {{year}}");
        assert!(content.slides[0].iter().any(|p| p == "• Ship RPC"));
        assert!(content.slides[1].iter().any(|p| p.contains("• Latency < 100ms & stable")));

        let (edited, changes) =
            edit_pptx_bytes(&bytes, &[("{{year}}".into(), "2027".into())]).unwrap();
        // Placeholder lives in both slide1.xml and docProps/core.xml (title metadata).
        assert_eq!(changes, 2);
        let after = read_pptx_bytes(&edited).unwrap();
        assert_eq!(after.slides[0][0], "Roadmap 2027");
        assert!(!after.slides[0][0].contains("{{year}}"));
    }

    #[test]
    fn outline_without_heading_uses_first_line_as_title() {
        let slides = parse_outline("Standalone title");
        assert_eq!(slides, vec![("Standalone title".to_string(), vec![])]);
    }
}
