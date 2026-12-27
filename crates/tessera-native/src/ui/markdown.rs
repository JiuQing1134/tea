//! Small, safe Markdown renderer for assistant replies.
//!
//! This is deliberately a renderer rather than an HTML/JavaScript interpreter:
//! unknown constructs stay literal text. It covers the constructs coding
//! assistants use most often (paragraphs, headings, lists, quotes, tables,
//! inline code, fenced code) and keeps long code lines horizontally scrollable
//! instead of wrapping their indentation into an unreadable block.

use eframe::egui;
use eframe::egui::text::{LayoutJob, TextFormat};
use eframe::egui::{Align, Color32, CornerRadius, FontId, Grid, Label, Margin, RichText, ScrollArea, Stroke, Ui};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use crate::theme::Palette;

const BODY_SIZE: f32 = 13.5;
const INLINE_CODE_SIZE: f32 = 12.5;

fn code_font() -> FontId {
    FontId::monospace(12.2)
}

fn plain_format(font: FontId, color: Color32) -> TextFormat {
    TextFormat { font_id: font, color, ..Default::default() }
}

fn append_plain(job: &mut LayoutJob, text: &str, font: &FontId, pal: &Palette) {
    if !text.is_empty() {
        job.append(text, 0.0, plain_format(font.clone(), pal.text));
    }
}

/// Styled inline text with only visual formatting. Links remain inert strings;
/// HTML tags are displayed literally and are never interpreted.
fn inline_job(text: &str, font: FontId, pal: &Palette) -> LayoutJob {
    let mut job = LayoutJob::default();
    let mut rest = text;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix('\\') {
            let mut chars = after.chars();
            if let Some(ch) = chars.next().filter(|ch| matches!(ch, '`' | '*' | '[' | '\\')) {
                job.append(&ch.to_string(), 0.0, plain_format(font.clone(), pal.text));
                rest = &after[ch.len_utf8()..];
                continue;
            }
        }
        if let Some(after) = rest.strip_prefix('`') {
            if let Some(end) = after.find('`') {
                let mut format = plain_format(FontId::monospace(INLINE_CODE_SIZE), pal.primary_ink);
                format.background = pal.code_bg;
                job.append(&after[..end], 0.0, format);
                rest = &after[end + 1..];
                continue;
            }
        }
        if let Some(after) = rest.strip_prefix("**") {
            if let Some(end) = after.find("**") {
                job.append(&after[..end], 0.0, plain_format(font.clone(), pal.primary_ink));
                rest = &after[end + 2..];
                continue;
            }
        }
        if let Some(after) = rest.strip_prefix('[') {
            if let (Some(label_end), Some(url_start)) = (after.find(']'), after.find("](")) {
                if label_end == url_start {
                    if let Some(url_end) = after[url_start + 2..].find(')') {
                        let mut format = plain_format(font.clone(), pal.primary_ink);
                        format.underline = Stroke::new(1.0_f32, pal.primary_ink);
                        job.append(&after[..label_end], 0.0, format);
                        rest = &after[url_start + 2 + url_end + 1..];
                        continue;
                    }
                }
            }
        }

        let next = rest.char_indices().skip(1).find(|(_, ch)| matches!(ch, '`' | '*' | '[' | '\\')).map(|(index, _)| index).unwrap_or(rest.len());
        append_plain(&mut job, &rest[..next], &font, pal);
        rest = &rest[next..];
    }
    job
}

fn paragraph(ui: &mut Ui, pal: &Palette, lines: &[String], size: f32) {
    if lines.is_empty() {
        return;
    }
    let joined = lines.join("\n");
    let mut job = inline_job(&joined, FontId::proportional(size), pal);
    job.wrap.max_width = ui.available_width().max(80.0);
    ui.add(Label::new(job).wrap().selectable(true));
    ui.add_space(7.0);
}

fn heading(ui: &mut Ui, pal: &Palette, level: usize, text: &str) {
    let size = match level {
        1 => 17.0,
        2 => 15.5,
        3 => 14.5,
        _ => 13.5,
    };
    let text = text.trim_end_matches('#').trim();
    ui.add(Label::new(RichText::new(text).size(size).color(pal.text).strong()).wrap().selectable(true));
    if level <= 2 {
        ui.add_space(4.0);
    } else {
        ui.add_space(2.0);
    }
}

fn list_item(ui: &mut Ui, pal: &Palette, marker: &str, text: &str, indent: usize) {
    ui.horizontal(|ui| {
        ui.add_space((indent.min(4) * 14) as f32 + 4.0);
        ui.add_sized([22.0, 18.0], Label::new(RichText::new(marker).size(12.5).color(pal.primary_ink)).halign(Align::Min));
        let width = (ui.available_width() - 4.0).max(80.0);
        let mut job = inline_job(text, FontId::proportional(BODY_SIZE), pal);
        job.wrap.max_width = width;
        ui.add(Label::new(job).wrap().selectable(true));
    });
    ui.add_space(3.0);
}

fn quote(ui: &mut Ui, pal: &Palette, lines: &[String]) {
    egui::Frame::new()
        .fill(pal.surface_2)
        .stroke(Stroke::new(1.0_f32, pal.border))
        .corner_radius(CornerRadius::same(crate::ui::R_MD))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            let mut job = inline_job(&lines.join("\n"), FontId::proportional(12.8), pal);
            job.wrap.max_width = ui.available_width().max(80.0);
            ui.add(Label::new(job).wrap().selectable(true));
        });
    ui.add_space(7.0);
}

fn code_language_path(lang: &str) -> &'static str {
    match lang.trim().to_ascii_lowercase().as_str() {
        "rust" | "rs" => "snippet.rs",
        "python" | "py" => "snippet.py",
        "javascript" | "js" | "jsx" | "typescript" | "ts" | "tsx" => "snippet.ts",
        "c" | "h" | "cpp" | "c++" | "cc" | "cxx" => "snippet.cpp",
        "json" => "snippet.json",
        "markdown" | "md" => "snippet.md",
        _ => "snippet.txt",
    }
}

fn code_block(ui: &mut Ui, pal: &Palette, lang: &str, code: &str, id: &str) {
    egui::Frame::new()
        .fill(pal.code_bg)
        .stroke(Stroke::new(1.0_f32, pal.border))
        .corner_radius(CornerRadius::same(crate::ui::R_LG))
        .inner_margin(Margin::symmetric(11, 9))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            if !lang.trim().is_empty() {
                ui.label(RichText::new(lang.trim()).size(11.0).color(pal.muted));
                ui.add_space(3.0);
            }
            ScrollArea::horizontal().id_salt(("markdown-code", id)).auto_shrink([false, true]).show(ui, |ui| {
                let job = crate::syntax::highlight(code_language_path(lang), code.trim_end_matches('\n'), &code_font(), pal);
                ui.add(Label::new(job).selectable(true));
            });
        });
    ui.add_space(8.0);
}

fn split_table_row(line: &str) -> Vec<String> {
    line.trim().trim_matches('|').split('|').map(|cell| cell.trim().to_string()).collect()
}

fn is_table_separator(line: &str) -> bool {
    let cells = split_table_row(line);
    !cells.is_empty()
        && cells.iter().all(|cell| {
            let cell = cell.trim_matches(':');
            cell.len() >= 3 && cell.chars().all(|ch| ch == '-')
        })
}

fn table(ui: &mut Ui, pal: &Palette, rows: &[Vec<String>], id: &str) {
    if rows.is_empty() {
        return;
    }
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    if columns == 0 {
        return;
    }
    ScrollArea::horizontal().id_salt(("markdown-table", id)).auto_shrink([false, true]).show(ui, |ui| {
        Grid::new(("markdown-grid", id)).striped(true).spacing([18.0, 7.0]).show(ui, |ui| {
            for (row_index, row) in rows.iter().enumerate() {
                for column in 0..columns {
                    let value = row.get(column).map(String::as_str).unwrap_or("");
                    if row_index == 0 {
                        ui.add(Label::new(RichText::new(value).size(12.2).color(pal.text).strong()).selectable(true));
                    } else {
                        let mut job = inline_job(value, FontId::proportional(12.2), pal);
                        job.wrap.max_width = 230.0;
                        ui.add(Label::new(job).wrap().selectable(true));
                    }
                }
                ui.end_row();
            }
        });
    });
    ui.add_space(8.0);
}

fn stable_id(text: &str) -> String {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    format!("{:x}", hasher.finish())
}

fn list_parts(line: &str) -> Option<(usize, String, String)> {
    let indent = line.chars().take_while(|ch| *ch == ' ' || *ch == '\t').count() / 2;
    let trimmed = line.trim_start();
    for marker in ["- ", "* ", "+ "] {
        if let Some(text) = trimmed.strip_prefix(marker) {
            return Some((indent, "•".to_string(), text.to_string()));
        }
    }
    let digit_count = trimmed.chars().take_while(char::is_ascii_digit).count();
    if digit_count > 0 {
        let (number, tail) = trimmed.split_at(digit_count);
        if let Some(text) = tail.strip_prefix(". ") {
            return Some((indent, format!("{number}."), text.to_string()));
        }
    }
    None
}

/// Render assistant Markdown into `ui` using the active palette.
pub fn draw(ui: &mut Ui, pal: &Palette, text: &str) {
    let lines: Vec<&str> = text.split('\n').collect();
    let id = stable_id(text);
    let mut index = 0usize;
    let mut paragraph_lines: Vec<String> = Vec::new();

    while index < lines.len() {
        let line = lines[index];
        let trimmed = line.trim();

        if trimmed.starts_with("```") {
            paragraph(ui, pal, &paragraph_lines, BODY_SIZE);
            paragraph_lines.clear();
            let language = trimmed.trim_start_matches('`').trim().to_string();
            index += 1;
            let mut code_lines = Vec::new();
            while index < lines.len() && !lines[index].trim_start().starts_with("```") {
                code_lines.push(lines[index]);
                index += 1;
            }
            if index < lines.len() {
                index += 1;
            }
            code_block(ui, pal, &language, &code_lines.join("\n"), &format!("{id}-{index}"));
            continue;
        }

        if trimmed.is_empty() {
            paragraph(ui, pal, &paragraph_lines, BODY_SIZE);
            paragraph_lines.clear();
            index += 1;
            continue;
        }

        let heading_level = trimmed.chars().take_while(|ch| *ch == '#').count();
        if (1..=6).contains(&heading_level) && trimmed.chars().nth(heading_level) == Some(' ') {
            paragraph(ui, pal, &paragraph_lines, BODY_SIZE);
            paragraph_lines.clear();
            heading(ui, pal, heading_level, trimmed.trim_start_matches('#').trim());
            index += 1;
            continue;
        }

        if let Some(item) = list_parts(line) {
            paragraph(ui, pal, &paragraph_lines, BODY_SIZE);
            paragraph_lines.clear();
            let (indent, marker, item_text) = item;
            list_item(ui, pal, &marker, &item_text, indent);
            index += 1;
            continue;
        }

        if trimmed.starts_with('>') {
            paragraph(ui, pal, &paragraph_lines, BODY_SIZE);
            paragraph_lines.clear();
            let mut quoted = Vec::new();
            while index < lines.len() && lines[index].trim_start().starts_with('>') {
                quoted.push(lines[index].trim_start().trim_start_matches('>').trim_start().to_string());
                index += 1;
            }
            quote(ui, pal, &quoted);
            continue;
        }

        if index + 1 < lines.len() && line.contains('|') && is_table_separator(lines[index + 1]) {
            paragraph(ui, pal, &paragraph_lines, BODY_SIZE);
            paragraph_lines.clear();
            let mut rows = vec![split_table_row(line)];
            index += 2;
            while index < lines.len() && lines[index].contains('|') && !lines[index].trim().is_empty() {
                rows.push(split_table_row(lines[index]));
                index += 1;
            }
            table(ui, pal, &rows, &format!("{id}-{index}"));
            continue;
        }

        if matches!(trimmed, "---" | "***" | "___") {
            paragraph(ui, pal, &paragraph_lines, BODY_SIZE);
            paragraph_lines.clear();
            ui.separator();
            ui.add_space(5.0);
            index += 1;
            continue;
        }

        paragraph_lines.push(line.to_string());
        index += 1;
    }
    paragraph(ui, pal, &paragraph_lines, BODY_SIZE);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::ThemeId;

    fn job_text(job: &LayoutJob) -> String {
        job.sections.iter().map(|section| job.text[section.byte_range.clone()].to_string()).collect()
    }

    #[test]
    fn inline_markup_is_visual_but_unknown_html_stays_literal() {
        let pal = ThemeId::Light.palette();
        let job = inline_job("Use `cargo test`, **carefully**, see [docs](https://example.test), <b>raw</b>", FontId::proportional(BODY_SIZE), pal);
        let text = job_text(&job);
        assert_eq!(text, "Use cargo test, carefully, see docs, <b>raw</b>");
        assert!(job.sections.iter().any(|section| section.format.background == pal.code_bg));
        assert!(job.sections.iter().any(|section| section.format.underline.width > 0.0));
    }

    #[test]
    fn table_separator_and_list_markers_parse() {
        assert!(is_table_separator("| --- | :---: | ---: |"));
        assert!(!is_table_separator("| a | b |"));
        assert_eq!(list_parts("  - nested"), Some((1, "•".to_string(), "nested".to_string())));
        assert_eq!(list_parts("12. twelfth"), Some((0, "12.".to_string(), "twelfth".to_string())));
    }
}
