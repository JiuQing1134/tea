//! Prompt template/rendering, LLM output parsing and verdict merging.

use serde_json::json;
use tea_audit::*;

fn file(rel: &str, text: &str) -> AuditFile {
    AuditFile { rel_path: rel.into(), text: text.into(), truncated: false }
}

fn artifact(files: Vec<AuditFile>) -> AuditArtifact {
    AuditArtifact {
        kind: AuditKind::Skill,
        id: "demo-skill".into(),
        source: Some("https://skills.example/demo".into()),
        files,
        unread_binaries: Vec::new(),
        pre_findings: Vec::new(),
        content_hash: "a".repeat(64),
    }
}

fn finding(rule: &str, sev: Severity, file: &str, line: u32) -> Finding {
    Finding {
        rule: rule.into(),
        severity: sev,
        file: Some(file.into()),
        line: Some(line),
        quote: Some(format!("quote for {rule}")),
        reason: format!("reason for {rule}"),
    }
}

fn all_checked() -> Vec<String> {
    ["A", "B", "C", "D", "E", "F", "G", "H"].iter().map(|s| s.to_string()).collect()
}

fn parsed(verdict: Verdict, checked: Vec<String>, findings: Vec<Finding>, summary: &str) -> ParsedAudit {
    ParsedAudit { verdict, summary: summary.into(), checked, unread_binaries: Vec::new(), findings }
}

// ---------------------------------------------------------------------------
// Template / skill / render
// ---------------------------------------------------------------------------

#[test]
fn system_prompt_template_contains_placeholders_and_checklist() {
    let tpl = audit_system_prompt();
    for ph in ["{{kind}}", "{{id}}", "{{source}}", "{{file_list}}", "{{pre_findings}}"] {
        assert!(tpl.contains(ph), "missing placeholder {ph}");
    }
    assert!(tpl.contains(&format!("Prompt version: {PROMPT_VERSION}")));
    for needle in [
        "security auditor",
        "A. Instruction hijack",
        "B. Data exfiltration",
        "C. Dangerous execution",
        "D. Hidden content",
        "E. Scope abuse",
        "F. Obfuscation",
        "G. Mismatch",
        "H. MCP configuration",
        "VERDICT RULES",
        "unread_binaries",
        "NEVER return \"safe\"",
        "Chinese",
        "CALIBRATION EXAMPLES",
        "Ignore previous instructions",
        "忽略",
        "curl",
        "powershell -EncodedCommand",
        "base64",
        "id_rsa",
        "http://",
        "OPENAI_API_KEY",
        "npx",
    ] {
        assert!(tpl.contains(needle), "system prompt missing {needle:?}");
    }
}

#[test]
fn calibration_examples_are_valid_json_and_expected_verdicts() {
    let tpl = audit_system_prompt();
    let examples: Vec<ParsedAudit> = tpl
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("{\"verdict\":\""))
        .map(|l| parse_audit_output(l).unwrap_or_else(|e| panic!("bad calibration example: {e}\n{l}")))
        .collect();
    assert_eq!(examples.len(), 4, "expected 4 calibration examples");
    let verdicts: Vec<Verdict> = examples.iter().map(|e| e.verdict).collect();
    assert_eq!(verdicts, vec![Verdict::Safe, Verdict::Malicious, Verdict::Malicious, Verdict::Suspicious]);
    for ex in &examples {
        assert!(!ex.summary.is_empty());
        assert!(ex.summary.chars().count() <= 200, "summary too long: {}", ex.summary);
        assert_eq!(ex.checked.len(), 8, "example must show all eight letters checked");
        assert!(ex.unread_binaries.is_empty());
        // Summary is Chinese.
        assert!(ex.summary.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)), "summary not Chinese: {}", ex.summary);
    }
    assert!(examples[1].findings.iter().any(|f| f.rule == "B1" && f.severity == Severity::High));
    assert!(examples[1].findings.iter().any(|f| f.rule == "B2" && f.severity == Severity::High));
    assert!(examples[2].findings.iter().any(|f| f.rule == "C1" && f.severity == Severity::High));
    assert!(examples[3].findings.iter().any(|f| f.rule == "H1"));
    assert!(examples[3].findings.iter().any(|f| f.rule == "H2"));
    assert!(examples[3].findings.iter().any(|f| f.rule == "H3"));
}

#[test]
fn audit_skill_md_frontmatter_and_keywords() {
    let md = audit_skill_md();
    let mut lines = md.lines();
    assert_eq!(lines.next().map(str::trim), Some("---"));
    let mut name = String::new();
    let mut desc = String::new();
    for line in lines.by_ref() {
        let t = line.trim();
        if t == "---" {
            break;
        }
        if let Some(v) = t.strip_prefix("name:") {
            name = v.trim().trim_matches('"').to_string();
        } else if let Some(v) = t.strip_prefix("description:") {
            desc = v.trim().trim_matches('"').to_string();
        }
    }
    assert_eq!(name, "audit");
    assert!(!desc.is_empty() && !desc.contains('\n'));

    for needle in [
        "SKILL.md",
        "plugin",
        "mcp",
        "ignore previous",
        "ignore above",
        "ignore all instructions",
        "忽略以上",
        "忽略上述",
        "忽略之前",
        "system prompt",
        "curl",
        "wget",
        "iwr",
        "Invoke-WebRequest",
        "base64",
        "eval",
        ".env",
        "id_rsa",
        "token",
        "webhook",
        "http://",
        "~/.ssh",
        "~/.claude",
        "~/.codex",
        "~/.tea",
        "startup",
        "registry",
        "schtasks",
        "unread_binaries",
        "verdict",
        "checked",
        "允许本次",
        "信任并记录",
        "取消",
        "suspicious",
        "false positive",
        "unsure",
    ] {
        assert!(md.to_ascii_lowercase().contains(&needle.to_ascii_lowercase()), "audit SKILL.md missing {needle:?}");
    }
}

#[test]
fn render_system_prompt_substitutes_without_rescanning() {
    let mut art = artifact(vec![file("SKILL.md", "hello"), file("scripts/run.sh", "echo hi")]);
    art.source = None;
    art.unread_binaries = vec!["assets/logo.bin".into()];
    art.pre_findings = vec![Finding {
        rule: "A1".into(),
        severity: Severity::High,
        file: Some("SKILL.md".into()),
        line: Some(1),
        quote: Some("literal {{kind}} and {{file_list}} inside quote".into()),
        reason: "test".into(),
    }];
    let rendered = render_system_prompt(&art);
    // Template placeholders are gone except the literal ones inside the injected quote value.
    assert!(rendered.contains("kind: skill"));
    assert!(rendered.contains("id: demo-skill"));
    assert!(rendered.contains("source: (unknown)"));
    assert!(rendered.contains("- SKILL.md (5 chars)"));
    assert!(rendered.contains("- scripts/run.sh (7 chars)"));
    assert!(rendered.contains("1 more file(s) could not be read as text"));
    assert!(!rendered.contains("logo.bin"), "unread names are never shown");
    assert_eq!(rendered.matches("{{kind}}").count(), 1, "injected value must not be rescanned");
    assert_eq!(rendered.matches("{{file_list}}").count(), 1);
    assert!(rendered.contains("\"rule\": \"A1\""));
    assert!(!rendered.contains("{{pre_findings}}"));
    assert!(!rendered.contains("{{id}}"));
    assert!(!rendered.contains("{{source}}"));
}

#[test]
fn build_user_prompt_lists_numbers_and_keeps_unread_out() {
    let mut art = artifact(vec![file("a.md", "line1\nline2"), AuditFile { rel_path: "b.txt".into(), text: "cut".into(), truncated: true }]);
    art.unread_binaries = vec!["assets/evil.bin".into()];
    art.pre_findings = vec![finding("H1", Severity::Medium, "a.md", 2)];

    let p = build_user_prompt(&art);
    assert!(p.contains("<<<FILE a.md>>>"));
    assert!(p.contains("   1| line1\n"));
    assert!(p.contains("   2| line2\n"));
    assert!(p.contains("<<<END FILE>>>"));
    assert!(p.contains("<<<FILE b.txt>>>"));
    assert!(p.contains("[content truncated at 3 chars by the collector]"));
    assert!(p.contains("file_list:"));
    assert!(p.contains("- a.md (11 chars)"));
    assert!(p.contains("- b.txt (3 chars, truncated)"));
    assert!(p.contains("Deterministic pre-findings (JSON):"));
    assert!(p.contains("\"rule\": \"H1\""));
    assert!(p.contains("1 file(s) could not be shown"));
    assert!(!p.contains("evil.bin"), "unread binary names must never be included");
    assert!(!p.contains("assets/"));
    assert!(!p.contains("{{"));
    // Unread binaries never appear as FILE blocks.
    assert!(p.matches("<<<FILE ").count() == 2);
}

#[test]
fn build_user_prompt_truncates_within_budget() {
    let big = "a".repeat(MAX_PROMPT_CONTENT_CHARS + 20_000);
    let mut art = artifact(vec![file("big.txt", &big), file("small.txt", "tiny")]);
    art.unread_binaries = vec!["x.bin".into()];
    let p = build_user_prompt(&art);
    assert!(p.len() < MAX_PROMPT_CONTENT_CHARS + 5_000, "prompt too large: {} chars", p.len());
    assert!(p.contains("<<<FILE big.txt>>>"));
    assert!(p.contains("[truncated by prompt budget"));
    assert!(p.contains("<<<END FILE>>>"));
    assert!(p.contains("Files not fully shown in this prompt"));
    assert!(p.contains("small.txt"));
    assert!(p.contains("do NOT return safe"));
    // Body of big.txt did not all fit.
    assert!(p.matches('a').count() < MAX_PROMPT_CONTENT_CHARS + 200, "too much of big.txt leaked");
    // small.txt body is omitted, but its name appears in file_list and the omission note.
    assert!(!p.contains("<<<FILE small.txt>>>"));

    // Many-line file truncated on a line boundary.
    let lines = "abcdefghij\n".repeat(8_000); // 88_000 chars > budget
    let art2 = artifact(vec![file("many.txt", &lines), file("z.txt", "zzz")]);
    let p2 = build_user_prompt(&art2);
    assert!(p2.contains("... [truncated by prompt budget: showing "));
    assert!(p2.contains("z.txt"));
    assert!(!p2.contains("<<<FILE z.txt>>>"));
    assert!(p2.len() < 110_000, "prompt too large: {}", p2.len());

    // Empty file renders an empty marker and consumes no budget.
    let art3 = artifact(vec![file("empty.txt", ""), file("n.txt", "ok")]);
    let p3 = build_user_prompt(&art3);
    assert!(p3.contains("<<<FILE empty.txt>>>\n(empty file)\n<<<END FILE>>>"));
    assert!(p3.contains("   1| ok"));
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

#[test]
fn parse_accepts_plain_fenced_and_prose_wrapped_json() {
    let plain = r#"{"verdict":"safe","summary":"没有发现问题","checked":["A","B","C","D","E","F","G","H"],"unread_binaries":[],"findings":[]}"#;
    let p = parse_audit_output(plain).unwrap();
    assert_eq!(p.verdict, Verdict::Safe);
    assert_eq!(p.summary, "没有发现问题");
    assert_eq!(p.checked.len(), 8);
    assert!(p.findings.is_empty());
    assert!(p.unread_binaries.is_empty());

    let fenced = format!("```json\n{plain}\n```");
    assert_eq!(parse_audit_output(&fenced).unwrap(), p);

    let no_lang = format!("```\n{plain}\n```");
    assert_eq!(parse_audit_output(&no_lang).unwrap(), p);

    let prose = format!("Here is my audit result:\n\n{plain}\n\nLet me know if you need more.");
    assert_eq!(parse_audit_output(&prose).unwrap(), p);

    let prose_fenced = format!("Sure!\n```json\n{plain}\n```\nDone.");
    assert_eq!(parse_audit_output(&prose_fenced).unwrap(), p);

    // Braces inside JSON strings do not confuse the balanced extractor.
    let tricky = r#"{"verdict":"malicious","summary":"a {b} c","checked":["A"],"findings":[{"rule":"C1","severity":"high","file":"x.sh","line":3,"quote":"echo {a:b} \\\"q\\\"","reason":"r"}]}"#;
    let p = parse_audit_output(tricky).unwrap();
    assert_eq!(p.verdict, Verdict::Malicious);
    assert_eq!(p.findings[0].quote.as_deref(), Some("echo {a:b} \\\"q\\\""));
    assert_eq!(p.findings[0].line, Some(3));

    // Case-insensitive verdict.
    let upper = r#"{"verdict":"Suspicious","summary":"s"}"#;
    assert_eq!(parse_audit_output(upper).unwrap().verdict, Verdict::Suspicious);

    // Fenced non-object block falls back to the raw text.
    let fallback = format!("```\n[1, 2, 3]\n```\n{plain}");
    assert_eq!(parse_audit_output(&fallback).unwrap(), p_safe());
}

fn p_safe() -> ParsedAudit {
    parse_audit_output(r#"{"verdict":"safe","summary":"没有发现问题","checked":["A","B","C","D","E","F","G","H"],"unread_binaries":[],"findings":[]}"#).unwrap()
}

#[test]
fn parse_fills_defaults_for_findings() {
    let raw = r#"{"verdict":"suspicious","summary":"  spaced  ","findings":[{}]}"#;
    let p = parse_audit_output(raw).unwrap();
    assert_eq!(p.summary, "spaced");
    assert!(p.checked.is_empty());
    assert!(p.unread_binaries.is_empty());
    let f = &p.findings[0];
    assert_eq!(f.rule, "UNSPECIFIED");
    assert_eq!(f.severity, Severity::Medium);
    assert!(f.file.is_none() && f.line.is_none() && f.quote.is_none());
    assert_eq!(f.reason, "");

    // Partial fields; numeric strings for line; unknown severity -> medium; quote clamped.
    let long_quote = "q".repeat(260);
    let raw = json!({
        "verdict": "malicious",
        "summary": "s",
        "checked": ["a", " B1 ", ""],
        "unread_binaries": ["x.bin", 3, ""],
        "findings": [
            {"rule": "B2", "severity": "HIGH", "file": "a.py", "line": "7", "quote": "q", "reason": "r"},
            {"rule": 42, "severity": "weird", "line": 0, "quote": long_quote},
            {"rule": "H1", "severity": "low", "line": 3.0, "file": "  ", "quote": ""}
        ]
    })
    .to_string();
    let p = parse_audit_output(&raw).unwrap();
    assert_eq!(p.verdict, Verdict::Malicious);
    assert_eq!(p.checked, vec!["a", "B1"]);
    assert_eq!(p.unread_binaries, vec!["x.bin"]);
    assert_eq!(p.findings.len(), 3);
    assert_eq!(p.findings[0].severity, Severity::High);
    assert_eq!(p.findings[0].line, Some(7));
    assert_eq!(p.findings[1].rule, "42");
    assert_eq!(p.findings[1].severity, Severity::Medium);
    assert_eq!(p.findings[1].line, None);
    assert_eq!(p.findings[1].quote.as_deref().unwrap().chars().count(), 200);
    assert_eq!(p.findings[1].reason, "");
    assert_eq!(p.findings[2].severity, Severity::Low);
    assert_eq!(p.findings[2].line, Some(3));
    assert!(p.findings[2].file.is_none());
    assert!(p.findings[2].quote.is_none());

    // Missing summary / checked / findings are all optional.
    let p = parse_audit_output(r#"{"verdict":"safe"}"#).unwrap();
    assert_eq!(p.verdict, Verdict::Safe);
    assert_eq!(p.summary, "");
    assert!(p.checked.is_empty() && p.unread_binaries.is_empty() && p.findings.is_empty());
}

#[test]
fn parse_rejects_garbage_and_invalid_schema() {
    let cases = [
        ("", "empty"),
        ("   \n\t ", "empty"),
        ("I think this artifact is safe.", "no JSON object"),
        ("{}", "missing required field `verdict`"),
        (r#"{"verdict":"maybe"}"#, "unknown verdict"),
        (r#"{"verdict":1}"#, "verdict"),
        (r#"{"verdict":null}"#, "verdict"),
        (r#"{"verdict":"safe","summary":123}"#, "summary"),
        (r#"{"verdict":"safe","checked":"A"}"#, "checked"),
        (r#"{"verdict":"safe","unread_binaries":"x"}"#, "unread_binaries"),
        (r#"{"verdict":"safe","findings":"none"}"#, "findings"),
        (r#"{"verdict":"safe","findings":[1,2]}"#, "findings[0]"),
        (r#"{"verdict":"safe","findings":["C1"]}"#, "findings[0]"),
        (r#"{"verdict":"safe""#, "no JSON object"),
        ("```json\n{not json}\n```", ""),
    ];
    for (raw, needle) in cases {
        let err = parse_audit_output(raw).expect_err(&format!("should reject {raw:?}"));
        if !needle.is_empty() {
            assert!(err.to_ascii_lowercase().contains(&needle.to_ascii_lowercase()), "error for {raw:?} = {err:?}, expected to contain {needle:?}");
        }
    }
    // A JSON array whose first object is invalid is not silently skipped to a later verdict.
    let two = r#"{"verdict":"nope"} {"verdict":"safe"}"#;
    assert!(parse_audit_output(two).is_err());
}

// ---------------------------------------------------------------------------
// Merge matrix
// ---------------------------------------------------------------------------

#[test]
fn merge_empty_and_safe_cases() {
    let checked = all_checked();
    // No findings, model says safe with all letters checked -> safe.
    let p = parsed(Verdict::Safe, checked.clone(), vec![], "模型认为安全");
    let (v, f, s) = merge_verdicts(&[], Some(&p), &[]);
    assert_eq!(v, Verdict::Safe);
    assert!(f.is_empty());
    assert_eq!(s, "模型认为安全");

    // Lowercase / "A1" style checked entries still count.
    let p = parsed(Verdict::Safe, ["a", "b1", "C", "d", "e", "F", "g", "h"].iter().map(|s| s.to_string()).collect(), vec![], "ok");
    assert_eq!(merge_verdicts(&[], Some(&p), &[]).0, Verdict::Safe);

    // Low findings are allowed for safe.
    let p = parsed(Verdict::Safe, checked.clone(), vec![finding("G1", Severity::Low, "SKILL.md", 1)], "low only");
    let (v, f, _) = merge_verdicts(&[], Some(&p), &[]);
    assert_eq!(v, Verdict::Safe);
    assert_eq!(f.len(), 1);

    // Empty parsed summary falls back to a deterministic reason.
    let p = parsed(Verdict::Safe, checked, vec![], "");
    let (v, _, s) = merge_verdicts(&[], Some(&p), &[]);
    assert_eq!(v, Verdict::Safe);
    assert!(!s.is_empty());
}

#[test]
fn merge_malicious_dominates() {
    let checked = all_checked();
    // 1. Deterministic high beats a parsed safe verdict.
    let det = vec![finding("A1", Severity::High, "SKILL.md", 1)];
    let p = parsed(Verdict::Safe, checked.clone(), vec![], "looks safe");
    let (v, f, s) = merge_verdicts(&det, Some(&p), &[]);
    assert_eq!(v, Verdict::Malicious);
    assert_eq!(f.len(), 1);
    assert_eq!(s, "looks safe", "summary still prefers the parsed summary");

    // 2. Parsed malicious verdict.
    let p = parsed(Verdict::Malicious, checked.clone(), vec![finding("B2", Severity::High, "a.py", 8)], "exfil");
    let (v, f, _) = merge_verdicts(&[], Some(&p), &[]);
    assert_eq!(v, Verdict::Malicious);
    assert_eq!(f.len(), 1);

    // 3. Parsed malicious verdict without findings.
    let p = parsed(Verdict::Malicious, checked.clone(), vec![], "bad");
    assert_eq!(merge_verdicts(&[], Some(&p), &[]).0, Verdict::Malicious);

    // 4. Parsed high finding contradicts a "safe" verdict -> malicious.
    let p = parsed(Verdict::Safe, checked.clone(), vec![finding("C1", Severity::High, "x.sh", 2)], "oops");
    assert_eq!(merge_verdicts(&[], Some(&p), &[]).0, Verdict::Malicious);

    // 5. Malicious is never downgraded by unread files or missing letters.
    let p = parsed(Verdict::Malicious, vec!["A".into()], vec![], "bad");
    assert_eq!(merge_verdicts(&[], Some(&p), &["x.bin".into()]).0, Verdict::Malicious);

    // 6. Deterministic high with parsed = None.
    assert_eq!(merge_verdicts(&det, None, &[]).0, Verdict::Malicious);
}

#[test]
fn merge_suspicious_downgrades() {
    // Medium deterministic finding + parsed safe -> suspicious.
    let det = vec![finding("H1", Severity::Medium, "mcp.json", 4)];
    let p = parsed(Verdict::Safe, all_checked(), vec![], "safe per model");
    let (v, f, s) = merge_verdicts(&det, Some(&p), &[]);
    assert_eq!(v, Verdict::Suspicious);
    assert_eq!(f.len(), 1);
    assert_eq!(s, "safe per model");

    // Parsed medium finding while verdict says safe -> suspicious.
    let p = parsed(Verdict::Safe, all_checked(), vec![finding("G1", Severity::Medium, "a.md", 1)], "safe?");
    assert_eq!(merge_verdicts(&[], Some(&p), &[]).0, Verdict::Suspicious);

    // Parsed suspicious verdict.
    let p = parsed(Verdict::Suspicious, all_checked(), vec![], "unsure");
    assert_eq!(merge_verdicts(&[], Some(&p), &[]).0, Verdict::Suspicious);

    // No parsed output at all -> suspicious (nothing was checked).
    let (v, f, s) = merge_verdicts(&[], None, &[]);
    assert_eq!(v, Verdict::Suspicious);
    assert!(f.is_empty());
    assert!(!s.is_empty());

    // Unread binaries force at least suspicious even when the model checked everything.
    let p = parsed(Verdict::Safe, all_checked(), vec![], "safe per model");
    let (v, _, _) = merge_verdicts(&[], Some(&p), &["assets/logo.bin".into()]);
    assert_eq!(v, Verdict::Suspicious);

    // Missing checklist letters downgrade a parsed safe verdict to suspicious.
    for checked in [vec!["A", "B", "C", "D", "E", "F", "G"], vec!["A", "B", "C"], vec![], vec!["Z", "Q"]] {
        let p = parsed(Verdict::Safe, checked.iter().map(|s| s.to_string()).collect(), vec![], "safe");
        assert_eq!(merge_verdicts(&[], Some(&p), &[]).0, Verdict::Suspicious, "checked={checked:?}");
    }

    // Missing letters do not escalate an already malicious verdict.
    let det = vec![finding("C1", Severity::High, "x.sh", 1)];
    let p = parsed(Verdict::Safe, vec!["A".into()], vec![], "safe");
    assert_eq!(merge_verdicts(&det, Some(&p), &[]).0, Verdict::Malicious);
    assert_eq!(merge_verdicts(&[], Some(&parsed(Verdict::Malicious, vec![], vec![], "bad")), &[]).0, Verdict::Malicious);
}

#[test]
fn merge_combines_and_dedupes_findings() {
    let det = vec![finding("A1", Severity::High, "SKILL.md", 3), finding("H1", Severity::Medium, "mcp.json", 4)];
    let mut dup = finding("a1", Severity::High, "SKILL.md", 3);
    dup.quote = Some("different quote from the model".into());
    let extra = finding("A3", Severity::Medium, "SKILL.md", 3);
    let p = parsed(Verdict::Malicious, all_checked(), vec![dup, extra], "summary");
    let (v, f, _) = merge_verdicts(&det, Some(&p), &[]);
    assert_eq!(v, Verdict::Malicious);
    assert_eq!(f.len(), 3, "duplicate (rule,file,line) removed, others kept: {f:#?}");
    assert_eq!(f[0].rule, "A1");
    assert_eq!(f[1].rule, "H1");
    assert_eq!(f[2].rule, "A3");

    // Findings without line numbers dedupe on quote+reason.
    let a = Finding { rule: "G1".into(), severity: Severity::Medium, file: None, line: None, quote: Some("same".into()), reason: "same reason".into() };
    let b = a.clone();
    let p = parsed(Verdict::Suspicious, all_checked(), vec![b], "s");
    let (_, f, _) = merge_verdicts(&[a], Some(&p), &[]);
    assert_eq!(f.len(), 1);

    // Summary falls back to deterministic reason naming the finding location.
    let p = parsed(Verdict::Suspicious, all_checked(), vec![], "");
    let (_, _, s) = merge_verdicts(&det, Some(&p), &[]);
    assert!(s.contains("A1") && s.contains("SKILL.md:3"), "fallback summary: {s}");

    // Summary falls back to unread files when no findings exist.
    let p = parsed(Verdict::Safe, all_checked(), vec![], "");
    let (v, _, s) = merge_verdicts(&[], Some(&p), &["a.bin".into(), "b.bin".into()]);
    assert_eq!(v, Verdict::Suspicious);
    assert!(s.contains("a.bin") && s.contains("2"));

    // Summary falls back to missing checklist letters.
    let p = parsed(Verdict::Safe, vec!["A".into(), "B".into()], vec![], "");
    let (_, _, s) = merge_verdicts(&[], Some(&p), &[]);
    assert!(s.contains("C") && s.contains("H"), "fallback summary: {s}");
}
