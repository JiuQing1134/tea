#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Truncated {
    pub text: String,
    pub truncated: bool,
    pub omitted_chars: usize,
    pub omitted_lines: usize,
}

fn byte_at_char_idx(s: &str, idx: usize) -> usize {
    s.char_indices().nth(idx).map(|(b, _)| b).unwrap_or(s.len())
}

/// Per line keep only the text after the last `\r` (progress-bar frames).
/// CRLF line endings are normalized first: a trailing `\r` belongs to the
/// newline and must not wipe the line content.
pub fn collapse_carriage_returns(s: &str) -> String {
    s.split('\n')
        .map(|line| {
            let line = line.strip_suffix('\r').unwrap_or(line);
            match line.rfind('\r') {
                Some(i) => &line[i + 1..],
                None => line,
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Keep 1/3 head + 2/3 tail on line boundaries with an explicit omission marker (oppi/§12).
pub fn truncate_middle(s: &str, max_chars: usize) -> Truncated {
    let total = s.chars().count();
    if total <= max_chars || max_chars < 32 {
        return Truncated { text: s.to_string(), truncated: false, omitted_chars: 0, omitted_lines: 0 };
    }
    let head_budget = max_chars / 3;
    let tail_budget = max_chars - head_budget;

    let head_bytes = byte_at_char_idx(s, head_budget);
    let head_end = match s[..head_bytes].rfind('\n') {
        Some(i) if i > 0 => i + 1,
        _ => head_bytes,
    };
    let head = &s[..head_end];

    let start_char = total - tail_budget;
    let tail_bytes = byte_at_char_idx(s, start_char);
    let tail_start = match s[tail_bytes..].find('\n') {
        Some(i) => tail_bytes + i + 1,
        None => tail_bytes,
    };
    let tail = &s[tail_start..];

    let omitted = total
        .saturating_sub(head.chars().count())
        .saturating_sub(tail.chars().count());
    let omitted_lines = s[head_end..tail_start].lines().count();
    let marker = format!("\n[... {omitted} chars / {omitted_lines} lines omitted ...]\n");
    let mut text = String::with_capacity(head.len() + tail.len() + marker.len());
    text.push_str(head);
    text.push_str(&marker);
    text.push_str(tail);
    Truncated { text, truncated: true, omitted_chars: omitted, omitted_lines }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collapse_cr() {
        let s = "10%\r20%\r100%\ndone\n50%\r75%\n";
        let out = collapse_carriage_returns(s);
        assert_eq!(out, "100%\ndone\n75%\n");
    }

    #[test]
    fn collapse_cr_preserves_crlf_content() {
        let s = "before \r\nboom  \r\n";
        let out = collapse_carriage_returns(s);
        assert_eq!(out, "before \nboom  \n");
    }

    #[test]
    fn small_unchanged() {
        let t = truncate_middle("hello", 100);
        assert!(!t.truncated);
        assert_eq!(t.text, "hello");
    }

    #[test]
    fn middle_truncation_keeps_head_tail() {
        let mut s = String::new();
        for i in 0..200 {
            s.push_str(&format!("line {i:03} content here\n"));
        }
        let t = truncate_middle(&s, 200);
        assert!(t.truncated);
        assert!(t.omitted_chars > 0);
        assert!(t.omitted_lines > 0);
        assert!(t.text.contains("[... "));
        assert!(t.text.starts_with("line 000"));
        assert!(t.text.ends_with("line 199 content here\n") || t.text.trim_end().ends_with("line 199 content here"));
        // marker at line boundary
        assert!(t.text.lines().any(|l| l.starts_with("[... ")));
    }

    #[test]
    fn single_long_line() {
        let s = "a".repeat(1000);
        let t = truncate_middle(&s, 100);
        assert!(t.truncated);
        assert!(t.text.starts_with("aaa"));
        assert!(t.text.ends_with("aaa"));
        assert!(t.omitted_chars > 800);
    }
}
