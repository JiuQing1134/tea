//! Installer license-page text: Tea's license agreement in six languages — Simplified
//! Chinese first, then English (verbatim from the repository `LICENSE`), German, French,
//! Korean and Japanese.
//!
//! The NSIS license page renders this document above a mandatory "I agree" checkbox
//! (`MUI_LICENSEPAGE_CHECKBOX` in the NSIS template; see `NSIS_TEMPLATE`), so the user
//! cannot continue installing until the agreement is accepted.
//!
//! The English section is `include_str!`-ed from the repository root `LICENSE` so the
//! authoritative wording cannot drift from the license shipped in the package; the five
//! translations live next to this crate in `assets/installer-license/`.

use std::path::{Path, PathBuf};

/// Translations of `LICENSE` (Simplified Chinese, German, French, Korean, Japanese).
const ZH: &str = include_str!("../assets/installer-license/zh.txt");
const DE: &str = include_str!("../assets/installer-license/de.txt");
const FR: &str = include_str!("../assets/installer-license/fr.txt");
const KO: &str = include_str!("../assets/installer-license/ko.txt");
const JA: &str = include_str!("../assets/installer-license/ja.txt");
/// The authoritative English license text (repository root `LICENSE`).
const EN: &str = include_str!("../../../LICENSE");

/// Language labels in the order the agreement is laid out on the license page:
/// Chinese first, then English, German, French, Korean and Japanese.
pub(crate) const LANGUAGE_LABELS: [&str; 6] = ["简体中文", "English", "Deutsch", "Français", "한국어", "日本語"];

const RULE: &str = "======================================================================";

/// Assemble the plain-text agreement shown on the installer's license page.
pub(crate) fn agreement_text() -> String {
    let bodies = [ZH, EN, DE, FR, KO, JA];
    let mut out = String::new();
    out.push_str("Tea 许可协议 / Tea License Agreement (MITNC-1.0-NC)\n");
    out.push_str(RULE);
    out.push('\n');
    out.push_str("本页按 简体中文、English、Deutsch、Français、한국어、日本語 的顺序列出 Tea 许可协议全文；\n");
    out.push_str("非英文文本为译文，仅供参考；如与英文原文存在歧义，以英文原文为准。\n");
    out.push_str("This page lists the full Tea license agreement in Simplified Chinese, English, German,\n");
    out.push_str("French, Korean and Japanese, in that order. Non-English texts are translations for\n");
    out.push_str("convenience only; where they differ, the authoritative English text prevails.\n");
    for (i, (label, body)) in LANGUAGE_LABELS.iter().zip(bodies).enumerate() {
        out.push('\n');
        out.push_str(RULE);
        out.push('\n');
        out.push_str(&format!("[{}/6] {label}\n", i + 1));
        out.push_str(RULE);
        out.push_str("\n\n");
        // On Windows, git usually checks the texts out with CRLF.
        out.push_str(&body.trim().replace("\r\n", "\n"));
        out.push('\n');
    }
    out
}

/// Write the license-page text into `dir` as `installer-license.txt` (UTF-8 with BOM so
/// NSIS `LicenseData` reads it as Unicode) and return the file path.
pub(crate) fn write_license_page(dir: &Path) -> Result<PathBuf, String> {
    let path = dir.join("installer-license.txt");
    let mut bytes = vec![0xEFu8, 0xBB, 0xBF];
    bytes.extend_from_slice(agreement_text().as_bytes());
    std::fs::write(&path, bytes).map_err(|e| format!("write {}: {e}", path.display()))?;
    Ok(path)
}

/// Byte range of language section `index` (0-based) in the assembled agreement.
#[cfg(test)]
fn section_bounds(text: &str, index: usize) -> (usize, usize) {
    let heading = |i: usize| format!("[{}/6] {}", i + 1, LANGUAGE_LABELS[i]);
    let start = text.find(&heading(index)).unwrap_or_else(|| panic!("missing heading {}", heading(index)));
    let end = if index + 1 < LANGUAGE_LABELS.len() {
        text.find(&heading(index + 1)).unwrap_or_else(|| panic!("missing heading {}", heading(index + 1)))
    } else {
        text.len()
    };
    (start, end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agreement_lists_six_languages_in_required_order() {
        let text = agreement_text();
        let mut last = 0usize;
        for (i, label) in LANGUAGE_LABELS.iter().enumerate() {
            let (start, _) = section_bounds(&text, i);
            assert!(start >= last, "language section {label} is out of order");
            last = start;
        }
        // Chinese is first and English second.
        assert!(text.find("[1/6] 简体中文").unwrap() < text.find("[2/6] English").unwrap());
        assert!(!text.contains('\r'), "agreement text must use LF line endings");
    }

    #[test]
    fn every_language_section_keeps_license_anchors() {
        let text = agreement_text();
        for (i, label) in LANGUAGE_LABELS.iter().enumerate() {
            let (start, end) = section_bounds(&text, i);
            let section = &text[start..end];
            for anchor in [
                "SPDX-License-Identifier: LicenseRef-MITNC-1.0-NC",
                "MITNC-1.0",
                "Anthropic",
                "Claude",
                "50%",
                "30",
                "2019/790",
                "https://github.com/the-shop/mitnc",
            ] {
                assert!(section.contains(anchor), "section {label} is missing `{anchor}`");
            }
            for n in ["1.", "2.", "3.", "4."] {
                assert!(section.contains(n), "section {label} is missing clause marker `{n}`");
            }
            // Each section body is a substantial text (the English license is ~7.8 KB).
            assert!(section.len() > 6_000, "section {label} looks truncated ({} bytes)", section.len());
        }
    }

    #[test]
    fn write_license_page_adds_utf8_bom() {
        let dir = std::env::temp_dir().join(format!("tea_xtask_license_page_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = write_license_page(&dir).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[..3], &[0xEF, 0xBB, 0xBF]);
        let text = std::str::from_utf8(&bytes[3..]).unwrap();
        assert!(text.contains("[1/6] 简体中文"));
        assert!(text.contains("[6/6] 日本語"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
