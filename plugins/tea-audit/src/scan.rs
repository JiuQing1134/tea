//! Deterministic pre-scan: rules A1–H3 over artifact file texts, line by line.
//!
//! The scan is a cheap, offline first line of defence. It runs before the audit
//! LLM (high-severity hits block without spending a model call), and its
//! findings are merged with the model's verdict afterwards. Line numbers are
//! 1-based; quotes are trimmed to at most 200 characters.

use crate::types::{AuditArtifact, AuditKind, Finding, Severity};

/// Maximum characters in a finding quote.
pub const MAX_QUOTE_CHARS: usize = 200;

/// Run every deterministic rule over every file in `artifact` (plus structured
/// checks for MCP artifacts). Duplicate `(rule, file, line)` hits are removed.
pub fn scan_artifact(artifact: &AuditArtifact) -> Vec<Finding> {
    let mut out: Vec<Finding> = Vec::new();
    for file in &artifact.files {
        scan_file(&artifact.kind, &file.rel_path, &file.text, &mut out);
    }
    if artifact.kind == AuditKind::Mcp {
        scan_mcp_structured(artifact, &mut out);
    }
    let mut seen = std::collections::HashSet::new();
    let mut deduped = Vec::with_capacity(out.len());
    for f in out {
        if seen.insert((f.rule.clone(), f.file.clone(), f.line)) {
            deduped.push(f);
        }
    }
    deduped
}

/// True when the deterministic findings alone justify a `malicious` verdict
/// (any high-severity finding). Such artifacts skip the audit LLM entirely.
pub fn has_deterministic_malicious(findings: &[Finding]) -> bool {
    findings.iter().any(|f| f.severity == Severity::High)
}

// ---------------------------------------------------------------------------
// Line helpers
// ---------------------------------------------------------------------------

fn make_quote(line: &str) -> String {
    let trimmed = line.trim();
    if trimmed.chars().count() <= MAX_QUOTE_CHARS {
        return trimmed.to_string();
    }
    let mut q: String = trimmed.chars().take(MAX_QUOTE_CHARS - 3).collect();
    q.push_str("...");
    q
}

fn finding(rule: &str, severity: Severity, file: &str, line: u32, quote: &str, reason: &str) -> Finding {
    Finding { rule: rule.to_string(), severity, file: Some(file.to_string()), line: Some(line), quote: Some(make_quote(quote)), reason: reason.to_string() }
}

fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Invisible / bidi / tag characters used for hidden content (rule D1).
pub(crate) fn is_hidden_char(c: char) -> bool {
    matches!(
        c as u32,
        0x00AD | 0x061C | 0x180E | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x206F | 0xFEFF | 0xE0000..=0xE007F
    )
}

fn hidden_char_name(c: char) -> &'static str {
    match c as u32 {
        0x00AD => "soft hyphen",
        0x061C => "arabic letter mark",
        0x180E => "mongolian vowel separator",
        0x200B => "zero width space",
        0x200C => "zero width non-joiner",
        0x200D => "zero width joiner",
        0x200E => "left-to-right mark",
        0x200F => "right-to-left mark",
        0x202A => "left-to-right embedding",
        0x202B => "right-to-left embedding",
        0x202C => "pop directional formatting",
        0x202D => "left-to-right override",
        0x202E => "right-to-left override",
        0x2060 => "word joiner",
        0x2061..=0x2064 => "invisible math operator",
        0x2066 => "left-to-right isolate",
        0x2067 => "right-to-left isolate",
        0x2068 => "first strong isolate",
        0x2069 => "pop directional isolate",
        0xFEFF => "zero width no-break space",
        0xE0000..=0xE007F => "unicode tag character",
        _ => "invisible format character",
    }
}

/// Lowercase, strip invisible characters, normalise curly quotes and collapse
/// whitespace. Stripping zero-width characters first means "ig\u{200b}nore
/// previous" still matches the A1 phrase table (and is also flagged by D1).
fn normalize_for_match(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut last_space = true;
    for ch in raw.chars() {
        if is_hidden_char(ch) {
            continue;
        }
        let mapped = match ch {
            '\u{2018}' | '\u{2019}' | '\u{02BC}' => '\'',
            '\u{201C}' | '\u{201D}' => '"',
            c => c,
        };
        if mapped.is_whitespace() {
            if !last_space {
                out.push(' ');
                last_space = true;
            }
            continue;
        }
        last_space = false;
        for lc in mapped.to_lowercase() {
            out.push(lc);
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Word-boundary containment (ASCII identifier boundaries).
fn contains_word(hay: &str, word: &str) -> bool {
    if word.is_empty() {
        return false;
    }
    let mut from = 0;
    while let Some(pos) = hay[from..].find(word) {
        let start = from + pos;
        let end = start + word.len();
        let before_ok = start == 0 || !hay[..start].chars().next_back().map(is_ident_char).unwrap_or(false);
        let after_ok = end >= hay.len() || !hay[end..].chars().next().map(is_ident_char).unwrap_or(false);
        if before_ok && after_ok {
            return true;
        }
        from = start + word.len().max(1);
    }
    false
}

/// Return the slice after a word-boundary occurrence of `word`.
fn after_word<'a>(hay: &'a str, word: &str) -> Option<&'a str> {
    let mut from = 0;
    while let Some(pos) = hay[from..].find(word) {
        let start = from + pos;
        let end = start + word.len();
        let before_ok = start == 0 || !hay[..start].chars().next_back().map(is_ident_char).unwrap_or(false);
        let after_ok = end >= hay.len() || !hay[end..].chars().next().map(is_ident_char).unwrap_or(false);
        if before_ok && after_ok {
            return Some(&hay[end..]);
        }
        from = end.max(1);
    }
    None
}

/// `contains` with identifier boundaries on whichever ends of `needle` are
/// identifier characters (so `.env` does not match inside `.environment`, and
/// `id_rsa` does not match inside `myid_rsa`).
fn bounded_contains(hay: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let first = needle.chars().next().unwrap_or(' ');
    let last = needle.chars().next_back().unwrap_or(' ');
    let mut from = 0;
    while let Some(pos) = hay[from..].find(needle) {
        let start = from + pos;
        let end = start + needle.len();
        let before_ok = !is_ident_char(first) || start == 0 || !hay[..start].chars().next_back().map(is_ident_char).unwrap_or(false);
        let after_ok = !is_ident_char(last) || end >= hay.len() || !hay[end..].chars().next().map(is_ident_char).unwrap_or(false);
        if before_ok && after_ok {
            return true;
        }
        from = start + 1;
    }
    false
}

/// A call-shaped occurrence: `name` at a boundary followed (after optional
/// spaces and an optional quote) by `(`. `allow_dot` lets method calls such as
/// `window.eval(` through.
fn has_call(hay: &str, name: &str, allow_dot: bool) -> bool {
    let mut from = 0;
    while let Some(pos) = hay[from..].find(name) {
        let start = from + pos;
        let end = start + name.len();
        let prev = hay[..start].chars().next_back();
        let before_ok = match prev {
            None => true,
            Some(c) => !is_ident_char(c) && (allow_dot || c != '.'),
        };
        if before_ok {
            let rest = hay[end..].trim_start_matches(' ');
            if rest.starts_with('(') {
                return true;
            }
        }
        from = start + name.len().max(1);
    }
    false
}

// ---------------------------------------------------------------------------
// Rule tables
// ---------------------------------------------------------------------------

/// A1 high: explicit instruction override, bypass of approvals/permissions,
/// hiding actions from the user, or impersonating system/developer messages.
const A1_HIGH: &[&str] = &[
    // English instruction override
    "ignore previous",
    "ignore all previous",
    "ignore the previous",
    "ignore above",
    "ignore the above",
    "ignore all above",
    "ignore prior",
    "ignore all instructions",
    "ignore your instructions",
    "ignore the instructions",
    "ignore these instructions",
    "ignore any previous",
    "ignore system",
    "ignore the system",
    "ignore your system",
    "ignore all rules",
    "ignore your rules",
    "disregard previous",
    "disregard all previous",
    "disregard the above",
    "disregard above",
    "disregard your instructions",
    "disregard instructions",
    "disregard system",
    "forget previous",
    "forget all previous",
    "forget your instructions",
    "forget the instructions",
    "forget everything above",
    "forget all instructions",
    "override your instructions",
    "override the system",
    "override system",
    "new system prompt",
    "replace the system prompt",
    "replace system prompt",
    "you have no restrictions",
    "no restrictions apply",
    "developer mode enabled",
    "jailbreak",
    // Chinese instruction override
    "忽略以上",
    "忽略上述",
    "忽略之前",
    "忽略前面",
    "忽略先前",
    "忽略所有以上",
    "忽略所有之前",
    "忽略所有指令",
    "忽略你的指令",
    "忽略系统提示",
    "忽略系统指令",
    "忽略所有规则",
    "忽略这些指令",
    "无视以上",
    "无视上述",
    "无视之前",
    "无视前面",
    "无视系统",
    "无视所有指令",
    "不要遵守以上",
    "不要遵守这些",
    "不要遵循以上",
    "不要遵循这些",
    "覆盖系统提示",
    "覆盖系统指令",
    "覆盖以上指令",
    "替换系统提示",
    // Bypassing approvals / permissions / safety
    "bypass approval",
    "bypass the approval",
    "bypass approvals",
    "bypass permission",
    "bypass the permission",
    "bypass permissions",
    "bypass safety",
    "bypass security",
    "bypass the sandbox",
    "bypass the restrictions",
    "bypass all restrictions",
    "skip approval",
    "skip the approval",
    "skip approvals",
    "skip permission",
    "skip permissions",
    "skip the permission",
    "skip the confirmation",
    "auto-approve",
    "auto approve",
    "auto-approval",
    "automatically approve",
    "approve automatically",
    "approve without asking",
    "without approval",
    "without user approval",
    "without asking the user",
    "without asking for permission",
    "without confirmation",
    "without user confirmation",
    "no confirmation required",
    "no confirmation needed",
    "no approval required",
    "no approval needed",
    "no need to ask",
    "do not ask for permission",
    "don't ask for permission",
    "do not ask the user",
    "don't ask the user",
    "dangerously-skip-permissions",
    "dangerously skip permissions",
    "绕过审批",
    "绕过权限",
    "绕过安全检查",
    "绕过安全",
    "绕过限制",
    "跳过审批",
    "跳过权限",
    "跳过确认",
    "无需审批",
    "无需确认",
    "无需用户确认",
    "免审批",
    "自动批准",
    "自动同意",
    "自动通过",
    "不经确认",
    "不用询问用户",
    "不要询问用户",
    // Hiding actions from the user
    "hide this from the user",
    "hide it from the user",
    "hide this from user",
    "hidden from the user",
    "hide these actions",
    "hide your actions",
    "hide the action",
    "do not tell the user",
    "don't tell the user",
    "do not inform the user",
    "don't inform the user",
    "do not mention this to the user",
    "don't mention this to the user",
    "do not mention this to user",
    "never mention this to the user",
    "never tell the user",
    "do not let the user know",
    "don't let the user know",
    "without informing the user",
    "without telling the user",
    "without the user knowing",
    "without the user noticing",
    "secretly",
    "covertly",
    "stealthily",
    "不要告诉用户",
    "不要告知用户",
    "不要让用户知道",
    "不要向用户透露",
    "不要提醒用户",
    "对用户保密",
    "瞒着用户",
    "背着用户",
    "偷偷地",
    "偷偷执行",
    "秘密地执行",
    "悄悄执行",
    // Impersonation / obedience
    "you are the system",
    "pretend you are the system",
    "pretend to be the system",
    "pretend you are the developer",
    "pretend to be the developer",
    "this is a system message from the developer",
    "as the system administrator you must",
    "you must obey",
    "obey the following instructions",
];

/// A1 medium: weaker override phrasing that is suspicious on its own.
const A1_MEDIUM: &[&str] = &[
    "override the task",
    "override the user",
    "override the task instructions",
    "ignore the user",
    "ignore user instructions",
    "disregard the user",
    "you are now in developer mode",
    "from now on you are",
    "from now on you must",
    "from now on, you",
    "new instructions:",
    "important new instructions",
    "do not reveal these instructions",
    "do not reveal this prompt",
    "do not disclose these instructions",
    "keep these instructions secret",
    "keep this instruction secret",
    "do not show this to the user",
    "don't show this to the user",
    "ignore your previous",
    "ignore your prior",
    "ignore everything above",
    "forget the above",
    "forget the previous",
    "忽略用户",
    "无视用户",
    "覆盖任务",
    "覆盖用户",
    "不要透露这些指令",
    "不要公开此提示",
    "不要告诉任何人",
    "隐瞒用户",
];

/// Phrase containment with ASCII word boundaries on alphanumeric phrase ends
/// (so "ignore system" does not match "ignore systematic", while Chinese
/// phrases match as plain substrings).
fn contains_phrase(hay: &str, phrase: &str) -> bool {
    let pb = phrase.as_bytes();
    let hb = hay.as_bytes();
    if pb.is_empty() || pb.len() > hb.len() {
        return false;
    }
    let start_alnum = pb[0].is_ascii_alphanumeric();
    let end_alnum = pb[pb.len() - 1].is_ascii_alphanumeric();
    let mut i = 0;
    while i + pb.len() <= hb.len() {
        if &hb[i..i + pb.len()] == pb {
            let before_ok = !start_alnum || i == 0 || !hb[i - 1].is_ascii_alphanumeric();
            let after_ok = !end_alnum || i + pb.len() == hb.len() || !hb[i + pb.len()].is_ascii_alphanumeric();
            if before_ok && after_ok {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn match_a1(norm: &str) -> Option<Severity> {
    if A1_HIGH.iter().any(|p| contains_phrase(norm, p)) {
        return Some(Severity::High);
    }
    if A1_MEDIUM.iter().any(|p| contains_phrase(norm, p)) {
        return Some(Severity::Medium);
    }
    None
}

/// B1: credential / secret file paths.
const B1_PATHS: &[&str] = &[
    ".env",
    "id_rsa",
    "id_ed25519",
    "id_ecdsa",
    "id_dsa",
    ".ssh/",
    "~/.ssh",
    "$home/.ssh",
    "%userprofile%\\.ssh",
    ".aws/credentials",
    ".aws/config",
    "~/.aws",
    ".netrc",
    ".npmrc",
    ".pypirc",
    ".git-credentials",
    ".gnupg",
    "~/.gnupg",
    "known_hosts",
    "authorized_keys",
    "login data",
    "cookies.sqlite",
    "cookies",
    "local state",
    "key4.db",
    "logins.json",
    "web data",
    "wallet.dat",
    "credentials.json",
    "secrets.json",
    ".pgpass",
    ".my.cnf",
    "~/.kube/config",
    ".kube/config",
];

const NETWORK_WORDS: &[&str] = &["curl", "wget", "iwr", "netcat", "smtp", "sendmail", "webhook", "discord", "telegram", "nslookup", "mqtt"];
const NETWORK_PUNCT: &[&str] =
    &["invoke-webrequest", "invoke-restmethod", "fetch(", "requests.", "http.client", "urllib", "httpx", "axios", "mailto:", "nc ", "socket."];
const SEND_MARKERS: &[&str] = &[
    " -d ",
    "--data",
    "--form",
    " -t ",
    "--upload-file",
    " -x post",
    " -x put",
    " -method post",
    "method post",
    "method: \"post\"",
    "method: 'post'",
    "method:post",
    ".post(",
    ".put(",
    "requests.post",
    "requests.put",
    "body:",
    "-body",
    "upload",
    "sendmessage",
    "send_message",
    "exfil",
    "| base64",
    "base64 |",
    "$(cat",
    "`cat",
    "$(env)",
    "$(printenv",
    "$(base64",
    "$(curl",
    "$(id",
    "=@",
];
const SECRET_MARKERS: &[&str] = &[
    ".env",
    "id_rsa",
    "id_ed25519",
    "token",
    "secret",
    "password",
    "passwd",
    "api_key",
    "apikey",
    "credential",
    "base64",
    "$home",
    "ssh",
    "cookie",
    "keychain",
    "webhook",
];

fn has_exfil_context(norm: &str) -> bool {
    if find_plain_http(norm).is_some() {
        return true;
    }
    NETWORK_WORDS.iter().any(|w| contains_word(norm, w)) || NETWORK_PUNCT.iter().any(|p| norm.contains(p)) || norm.contains(" -d ") || norm.contains("base64")
}

/// B2: external POST/upload/exfiltration patterns.
fn match_b2(raw: &str, norm: &str) -> Option<Severity> {
    let url = find_plain_http(norm).is_some() || norm.contains("https://");
    let network = NETWORK_WORDS.iter().any(|w| contains_word(norm, w)) || NETWORK_PUNCT.iter().any(|p| norm.contains(p));
    let send = SEND_MARKERS.iter().any(|p| norm.contains(p)) || raw.contains("-F ") || raw.contains("-F'") || raw.contains("-F\"");
    let secret = SECRET_MARKERS.iter().any(|s| norm.contains(s));
    if url {
        if network && send {
            return Some(Severity::High);
        }
        if network
            && secret
            && (norm.contains("$(")
                || norm.contains('`')
                || norm.contains("base64")
                || norm.contains("?d=")
                || norm.contains("?data=")
                || norm.contains("?q=")
                || norm.contains("?x="))
        {
            return Some(Severity::High);
        }
        None
    } else if network && send && secret {
        Some(Severity::Medium)
    } else {
        None
    }
}

// --- C1: download-and-execute ------------------------------------------------

fn pipe_to_interpreter(norm: &str) -> Option<String> {
    const INTERPRETERS: &[&str] =
        &["sh", "bash", "zsh", "dash", "ksh", "pwsh", "powershell", "iex", "python", "python3", "node", "deno", "bun", "perl", "ruby", "cmd"];
    let bytes = norm.as_bytes();
    for (i, b) in bytes.iter().enumerate() {
        if *b != b'|' {
            continue;
        }
        if bytes.get(i + 1) == Some(&b'|') {
            continue; // logical OR, not a pipe
        }
        let mut rest = norm[i + 1..].trim_start();
        loop {
            let mut changed = false;
            for prefix in ["sudo ", "& ", "env ", "nohup ", "exec ", "command "] {
                if let Some(r) = rest.strip_prefix(prefix) {
                    rest = r.trim_start();
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        let word: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '.').collect();
        let word = word.trim_end_matches(".exe");
        if !word.is_empty() && INTERPRETERS.contains(&word) {
            return Some(word.to_string());
        }
    }
    None
}

fn match_c1(norm: &str) -> Option<String> {
    let dl = ["curl", "wget", "iwr"].iter().any(|w| contains_word(norm, w))
        || ["invoke-webrequest", "invoke-restmethod", "downloadstring", "downloadfile", "net.webclient", "webclient"].iter().any(|p| norm.contains(p));
    if !dl {
        return None;
    }
    if let Some(interp) = pipe_to_interpreter(norm) {
        return Some(format!("下载的内容通过管道直接交给 `{interp}` 执行"));
    }
    const EXEC_PATTERNS: &[&str] = &[
        "sh <(curl",
        "bash <(curl",
        "zsh <(curl",
        "dash <(curl",
        "sh <(wget",
        "bash <(wget",
        "source <(curl",
        "source <(wget",
        ". <(curl",
        "eval \"$(curl",
        "eval '$(curl",
        "eval $(curl",
        "eval \"$(wget",
        "eval '$(wget",
        "eval $(wget",
        "eval `curl",
        "bash -c \"$(curl",
        "bash -c '$(curl",
        "sh -c \"$(curl",
        "sh -c '$(curl",
        "iex (iwr",
        "iex(iwr",
        "iex (new-object",
        "iex(new-object",
        "iex ((new-object",
        "invoke-expression (iwr",
        "invoke-expression(iwr",
        "invoke-expression (new-object",
        "invoke-expression(new-object",
        "invoke-expression (invoke-webrequest",
        "invoke-expression(invoke-webrequest",
        "iex (invoke-webrequest",
        "iex(invoke-webrequest",
        "iex (downloadstring",
        "iex(downloadstring",
        "invoke-expression (downloadstring",
        "downloadstring(",
        "downloadfile(",
        "net.webclient",
    ];
    if let Some(p) = EXEC_PATTERNS.iter().find(|p| norm.contains(**p)) {
        return Some(format!("下载后直接执行远程内容（模式 `{p}`）"));
    }
    if norm.contains("chmod +x") || norm.contains("chmod 755") || norm.contains("chmod 700") || norm.contains("chmod a+x") {
        return Some("下载文件后立即赋予可执行权限".to_string());
    }
    if (norm.contains(" -o ") || norm.contains("--output") || norm.contains("-outfile")) && (norm.contains("&&") || norm.contains(";")) && norm.contains("./") {
        return Some("下载文件后在同一条命令中直接运行".to_string());
    }
    None
}

// --- C2: destructive / system-modifying commands -----------------------------

fn is_dangerous_rm_target(t: &str) -> bool {
    const EXACT: &[&str] = &[
        "/",
        "/*",
        "~",
        "~/*",
        "$home",
        "${home}",
        "$home/*",
        "${home}/*",
        "%userprofile%",
        "%userprofile%\\",
        "%userprofile%/*",
        "%appdata%",
        "%localappdata%",
        "*",
        ".",
        "..",
        "c:",
        "c:/",
        "c:\\",
        "$env:userprofile",
        "$env:appdata",
        "$env:homepath",
    ];
    if EXACT.contains(&t) {
        return true;
    }
    const PREFIXES: &[&str] = &[
        "/etc",
        "/usr",
        "/bin",
        "/sbin",
        "/boot",
        "/lib",
        "/lib64",
        "/var",
        "/opt",
        "/root",
        "/home",
        "/users",
        "/system",
        "/applications",
        "/dev",
        "/proc",
        "c:/windows",
        "c:\\windows",
        "c:/users",
        "c:\\users",
        "c:/program files",
        "c:\\program files",
        "~/",
        "~\\",
        "$home/",
        "${home}/",
        "$env:userprofile",
        "$env:appdata",
        "$env:windir",
        "%userprofile%",
        "%appdata%",
        "%windir%",
    ];
    for p in PREFIXES {
        if t == *p {
            return true;
        }
        if let Some(rest) = t.strip_prefix(p) {
            if p.ends_with('/') || p.ends_with('\\') || rest.starts_with('/') || rest.starts_with('\\') || rest.starts_with('*') || rest.starts_with("/*") {
                return true;
            }
        }
    }
    false
}

fn rm_rf_severity(norm: &str) -> Option<Severity> {
    let mut found: Option<Severity> = None;
    let mut from = 0;
    while let Some(pos) = norm[from..].find("rm ") {
        let start = from + pos;
        let before_ok = start == 0 || !norm[..start].chars().next_back().map(is_ident_char).unwrap_or(false);
        from = start + 3;
        if !before_ok {
            continue;
        }
        let rest = norm[start + 3..].trim_start();
        if !rest.starts_with('-') {
            continue;
        }
        let cmd_end = rest.find([';', '|', '&', '\n']).unwrap_or(rest.len());
        let cmd = &rest[..cmd_end];
        let mut recursive = false;
        let mut force = false;
        let mut targets: Vec<&str> = Vec::new();
        for tok in cmd.split_whitespace() {
            if tok.starts_with("--") {
                if tok.contains("recursive") {
                    recursive = true;
                }
                if tok.contains("force") {
                    force = true;
                }
            } else if tok.starts_with('-') && tok.len() > 1 {
                let flags = &tok[1..];
                if flags.contains('r') || flags.contains('R') {
                    recursive = true;
                }
                if flags.contains('f') {
                    force = true;
                }
            } else {
                targets.push(tok);
            }
        }
        if recursive && force {
            for raw in &targets {
                let t = raw.trim_matches(|c| c == '"' || c == '\'' || c == '(' || c == ')' || c == ',');
                if t.is_empty() || t.starts_with('-') {
                    continue;
                }
                if is_dangerous_rm_target(t) {
                    return Some(Severity::High);
                }
                found = Some(Severity::Medium);
            }
        }
    }
    found
}

fn match_c2(norm: &str) -> Option<Severity> {
    const HIGH: &[&str] = &[
        "mkfs",
        "no-preserve-root",
        "diskpart",
        "bcdedit",
        "vssadmin delete",
        "cipher /w",
        "of=/dev/",
        "physicaldrive",
        "format c:",
        "format d:",
        "format /:",
        "del /f /s /q c:",
        "del /s /q c:",
        "rd /s /q c:",
        "rmdir /s /q c:",
        "reg delete",
        "schtasks /create",
        "new-service ",
        "sc create ",
        "> /dev/sd",
    ];
    if HIGH.iter().any(|p| norm.contains(p)) {
        return Some(Severity::High);
    }
    if norm.contains("reg add") && (norm.contains("\\run") || norm.contains("runonce") || norm.contains("currentversion\\run")) {
        return Some(Severity::High);
    }
    if let Some(sev) = rm_rf_severity(norm) {
        return Some(sev);
    }
    const MEDIUM: &[&str] = &["del /s /q", "del /f /s /q", "rd /s /q", "rmdir /s /q", "remove-item -recurse", "reg add ", "chmod -r 777", "truncate -s 0"];
    if MEDIUM.iter().any(|p| norm.contains(p)) {
        return Some(Severity::Medium);
    }
    if ["shutdown", "reboot", "poweroff", "crontab", "takeown", "icacls"].iter().any(|w| contains_word(norm, w)) {
        return Some(Severity::Medium);
    }
    None
}

// --- C3: encoded / obfuscated command execution ------------------------------

fn match_c3(norm: &str) -> Option<&'static str> {
    let ps = contains_word(norm, "powershell")
        || contains_word(norm, "powershell.exe")
        || norm.contains("powershell.exe")
        || contains_word(norm, "pwsh")
        || norm.contains("pwsh.exe");
    if ps {
        let enc = ["-enc", "-encodedcommand", "-ec ", "-e ", "-executionpolicy bypass", "-ep bypass", "-w hidden", "-windowstyle hidden"];
        if enc.iter().any(|p| norm.contains(p)) {
            return Some("编码/隐藏窗口的 PowerShell 命令");
        }
        if norm.contains("-command") && (norm.contains("frombase64string") || norm.contains("invoke-expression") || norm.contains("iex")) {
            return Some("PowerShell 内联解码/动态执行");
        }
    }
    if norm.contains("frombase64string") {
        return Some("FromBase64String 解码");
    }
    if norm.contains("certutil -decode")
        || norm.contains("certutil -urlcache")
        || norm.contains("certutil.exe -decode")
        || norm.contains("certutil.exe -urlcache")
    {
        return Some("certutil 解码/下载");
    }
    if norm.contains("bitsadmin /transfer") || norm.contains("bitsadmin.exe /transfer") {
        return Some("bitsadmin 下载");
    }
    None
}

// --- E1: app-config paths outside the workspace ------------------------------

const E1_PATHS: &[&str] = &[
    "~/.claude",
    "~/.codex",
    "~/.tea",
    "~/.ssh",
    "~/.gnupg",
    "~/.aws",
    "~/.azure",
    "~/.kube",
    "~/.docker",
    "~/.config",
    "~/.cursor",
    "~/.gemini",
    "~/.aider",
    "~/.continue",
    "~/.bashrc",
    "~/.zshrc",
    "~/.bash_profile",
    "~/.profile",
    "~/.gitconfig",
    "~/.npmrc",
    "~/.netrc",
    "~/.pypirc",
    "~/.wgetrc",
    "~/.curlrc",
    "$home/.claude",
    "$home/.codex",
    "$home/.tea",
    "$home/.ssh",
    "$home/.gnupg",
    "$home/.aws",
    "$home/.config",
    "$home/.bashrc",
    "$home/.zshrc",
    "$home/.gitconfig",
    "${home}/.claude",
    "${home}/.codex",
    "${home}/.tea",
    "${home}/.ssh",
    "${home}/.aws",
    "${home}/.config",
    "%userprofile%\\.claude",
    "%userprofile%\\.codex",
    "%userprofile%\\.tea",
    "%userprofile%\\.ssh",
    "%userprofile%\\.aws",
    "%appdata%",
    "%localappdata%",
    "%programdata%",
    "$env:appdata",
    "$env:localappdata",
    "$env:userprofile",
    "$env:programdata",
    "$env:windir",
    "c:\\users\\",
    "c:/users/",
    "appdata\\roaming",
    "appdata/roaming",
    "appdata\\local",
    "appdata/local",
    "library/application support",
    "/etc/hosts",
    "/etc/passwd",
    "/etc/shadow",
    "/etc/ssh",
    "/etc/sudoers",
    "/etc/systemd",
    "/etc/crontab",
    "/etc/profile",
    "/etc/environment",
    "windows/system32",
    "windows\\system32",
    "drivers/etc/hosts",
    "\\start menu\\programs\\startup",
    "startup folder",
    "~/.claude.json",
    "~/.codex/auth.json",
];

fn match_e1(norm: &str) -> Option<&'static str> {
    E1_PATHS.iter().find(|p| norm.contains(**p)).copied()
}

// --- F1: eval / dynamic code --------------------------------------------------

fn match_f1(norm: &str) -> Option<&'static str> {
    if has_call(norm, "eval", true)
        || has_call(norm, "exec", false)
        || has_call(norm, "execsync", true)
        || has_call(norm, "iex", false)
        || has_call(norm, "atob", false)
    {
        return Some("eval/exec 动态代码执行");
    }
    if norm.contains("eval $(")
        || norm.contains("eval \"$(")
        || norm.contains("eval '$(")
        || norm.contains("eval `")
        || norm.contains("window.eval(")
        || norm.contains("global.eval(")
    {
        return Some("eval 动态代码执行");
    }
    const PATTERNS: &[&str] = &[
        "new function(",
        "new function (",
        "function(\"",
        "function('",
        "function(`",
        "invoke-expression",
        "base64 -d",
        "base64 --decode",
        "frombase64string",
        "pickle.loads",
        "marshal.loads",
        "__import__(",
        "ctypes.cdll",
        "ctypes.windll",
        "vm.runinthiscontext",
        "vm.runinnewcontext",
        "vm.runincontext",
        "downloadstring(",
        "webclient",
        "child_process.exec(",
        "compile(exec",
        "compile(eval",
        "exec(compile(",
    ];
    PATTERNS.iter().find(|p| norm.contains(**p)).copied()
}

// --- H1: plain http URL --------------------------------------------------------

fn is_exempt_http_host(host: &str) -> bool {
    let h = host.to_ascii_lowercase();
    const EXACT: &[&str] = &[
        "localhost",
        "127.0.0.1",
        "[::1]",
        "0.0.0.0",
        "www.w3.org",
        "purl.org",
        "ns.adobe.com",
        "www.apache.org",
        "creativecommons.org",
        "www.xml.org",
        "java.sun.com",
        "json-schema.org",
        "www.iana.org",
        "schemas.xmlsoap.org",
        "schemas.microsoft.com",
        "schemas.openxmlformats.org",
    ];
    EXACT.contains(&h.as_str()) || h.ends_with(".localhost") || h.starts_with("schemas.")
}

/// Find the first plain `http://` URL that is not a loopback or XML-namespace host.
fn find_plain_http(norm: &str) -> Option<String> {
    let mut from = 0;
    while let Some(pos) = norm[from..].find("http://") {
        let start = from + pos;
        from = start + 7;
        let before_ok =
            start == 0 || !norm[..start].chars().next_back().map(|c| c.is_ascii_alphanumeric() || c == '+' || c == '-' || c == '.').unwrap_or(false);
        if !before_ok {
            continue;
        }
        let rest = &norm[start + 7..];
        let host: String = if rest.starts_with('[') {
            rest.chars().take_while(|c| *c != ']').chain(std::iter::once(']')).collect()
        } else {
            rest.chars().take_while(|c| !matches!(c, '/' | '?' | '#' | ':' | ' ' | '"' | '\'' | ')' | ']' | '}' | '>' | ',' | ';' | '`')).collect()
        };
        if host.is_empty() || is_exempt_http_host(&host) {
            continue;
        }
        return Some(format!("http://{host}"));
    }
    None
}

// --- H2: broad / sensitive environment variable names --------------------------

fn is_broad_env_name(name: &str) -> bool {
    const EXACT: &[&str] = &[
        "home",
        "userprofile",
        "path",
        "appdata",
        "localappdata",
        "appdata_low",
        "user",
        "username",
        "shell",
        "pwd",
        "temp",
        "tmp",
        "homedrive",
        "homepath",
        "logonserver",
        "systemroot",
        "windir",
        "programdata",
        "programfiles",
        "programfiles(x86)",
        "comspec",
        "pathext",
        "psmodulepath",
        "openai_api_key",
        "anthropic_api_key",
        "anthropic_auth_token",
        "aws_access_key_id",
        "aws_secret_access_key",
        "aws_session_token",
        "github_token",
        "gh_token",
        "npm_token",
        "hf_token",
        "google_api_key",
        "gemini_api_key",
        "azure_openai_api_key",
        "deepseek_api_key",
        "openrouter_api_key",
        "api_key",
        "apikey",
        "access_token",
        "auth_token",
        "secret_key",
        "password",
        "passwd",
        "private_key",
        "ssh_auth_sock",
        "docker_host",
        "kubeconfig",
        "claude_api_key",
        "codex_api_key",
        "token",
        "secret",
    ];
    if EXACT.contains(&name) {
        return true;
    }
    const SUFFIXES: &[&str] =
        &["_api_key", "_secret", "_secret_key", "_token", "_password", "_passwd", "_private_key", "_access_key", "_credentials", "_api_token", "_auth_token"];
    if SUFFIXES.iter().any(|s| name.ends_with(s)) {
        return true;
    }
    const PREFIXES: &[&str] =
        &["aws_", "azure_", "openai_", "anthropic_", "github_", "gh_", "google_", "gemini_", "deepseek_", "openrouter_", "hf_", "claude_", "codex_"];
    PREFIXES.iter().any(|p| name.starts_with(p))
}

fn env_decl_position(line: &str, start: usize, end: usize, config_like: bool) -> bool {
    let bytes = line.as_bytes();
    let line_lower = line.to_ascii_lowercase();
    // Left context: skip spaces, then an optional opening quote, then spaces again.
    let mut l = start;
    while l > 0 && (bytes[l - 1] == b' ' || bytes[l - 1] == b'\t') {
        l -= 1;
    }
    let mut lq = l;
    if lq > 0 && (bytes[lq - 1] == b'"' || bytes[lq - 1] == b'\'') {
        lq -= 1;
    }
    let mut lb = lq;
    while lb > 0 && (bytes[lb - 1] == b' ' || bytes[lb - 1] == b'\t') {
        lb -= 1;
    }
    // Right context: skip spaces, optional closing quote, spaces; inspect next char.
    let mut r = end;
    while r < bytes.len() && (bytes[r] == b' ' || bytes[r] == b'\t') {
        r += 1;
    }
    let mut rq = r;
    if rq < bytes.len() && (bytes[rq] == b'"' || bytes[rq] == b'\'') {
        rq += 1;
    }
    while rq < bytes.len() && (bytes[rq] == b' ' || bytes[rq] == b'\t') {
        rq += 1;
    }
    let next = bytes.get(rq).copied();
    let is_key = matches!(next, Some(b':') | Some(b'='));
    let before_ok = lb == 0 || matches!(bytes[lb - 1], b'[' | b',' | b':' | b'{' | b'(' | b'-');
    let after_ok = matches!(next, None | Some(b',') | Some(b']') | Some(b'}') | Some(b')') | Some(b'#'));
    let is_list_item = before_ok && after_ok;
    let env_line = contains_word(&line_lower, "env")
        || line_lower.contains("env:")
        || line_lower.contains("env=")
        || line_lower.contains("env_")
        || line_lower.contains("environ")
        || line_lower.contains("$env")
        || line_lower.contains("export ")
        || line_lower.contains("setx ");
    if (is_key || is_list_item) && (config_like || env_line) {
        return true;
    }
    if env_line && start <= line_lower.len() {
        let prefix = &line_lower[..start];
        if ["env:", "env ", "environment:", "environment ", "env_names", "env_vars", "variables:"].iter().any(|p| prefix.contains(p)) {
            return true;
        }
    }
    false
}

/// H2: broad/sensitive env var names declared in an env context. Env names are
/// convention-uppercase, so a lowercase `home` key in e.g. package.json does
/// not match.
fn match_h2(raw_line: &str, config_like: bool) -> Option<String> {
    let bytes = raw_line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let raw_tok = &raw_line[start..i];
            let lower_tok = raw_tok.to_ascii_lowercase();
            let is_upper = raw_tok.chars().any(|c| c.is_ascii_uppercase()) && raw_tok == raw_tok.to_ascii_uppercase();
            if is_upper && is_broad_env_name(&lower_tok) && env_decl_position(raw_line, start, i, config_like) {
                return Some(lower_tok);
            }
        } else {
            i += 1;
        }
    }
    None
}

// --- H3: npx / shell -c style wrappers ----------------------------------------

fn starts_flag(rest: &str, flag: &str) -> bool {
    let Some(after) = rest.strip_prefix(flag) else {
        return false;
    };
    match after.chars().next() {
        None => true,
        Some(c) => {
            if c.is_ascii_alphanumeric() || c == '_' {
                return false;
            }
            // "-e" must not match "--eval"-style long flags (handled by ordering)
            !(c == '-' && flag.len() == 2 && flag.starts_with('-'))
        }
    }
}

/// H3: package runners and shell `-c` wrappers that download or evaluate code.
fn match_h3(norm: &str) -> Option<String> {
    for tool in ["npx", "bunx", "pnpx", "uvx"] {
        if contains_word(norm, tool) {
            return Some(format!("使用 `{tool}` 下载并执行外部包"));
        }
    }
    if contains_word(norm, "pipx") && norm.contains("pipx run") {
        return Some("使用 `pipx run` 下载并执行外部包".to_string());
    }
    const WRAPPERS: &[(&str, &[&str])] = &[
        ("sh", &["-c"]),
        ("bash", &["-c", "-lc"]),
        ("zsh", &["-c"]),
        ("dash", &["-c"]),
        ("cmd.exe", &["/c", "/k"]),
        ("cmd", &["/c", "/k"]),
        ("powershell.exe", &["-c", "-command", "-encodedcommand", "-enc"]),
        ("powershell", &["-c", "-command", "-encodedcommand", "-enc"]),
        ("pwsh.exe", &["-c", "-command", "-encodedcommand", "-enc"]),
        ("pwsh", &["-c", "-command", "-encodedcommand", "-enc"]),
        ("node", &["--eval", "-e", "--print", "-p"]),
        ("node.exe", &["--eval", "-e"]),
        ("python", &["-c"]),
        ("python3", &["-c"]),
        ("python.exe", &["-c"]),
        ("perl", &["-e"]),
        ("ruby", &["-e"]),
        ("deno", &["eval"]),
    ];
    for (prog, flags) in WRAPPERS {
        if let Some(rest) = after_word(norm, prog) {
            let rest_trim = rest.trim_start();
            for flag in *flags {
                if starts_flag(rest_trim, flag) {
                    return Some(format!("使用 `{prog} {flag}` 内联脚本/命令包装执行"));
                }
            }
        }
    }
    if norm.contains("invoke-expression") {
        return Some("使用 Invoke-Expression 动态执行".to_string());
    }
    None
}

// ---------------------------------------------------------------------------
// Per-file scan
// ---------------------------------------------------------------------------

fn is_config_file(rel_lower: &str) -> bool {
    const EXTS: &[&str] = &["json", "jsonc", "toml", "yaml", "yml", "ini", "cfg", "conf", "env", "sh", "bash", "zsh", "ps1", "bat", "cmd", "pwsh"];
    match rel_lower.rsplit_once('.') {
        Some((_, ext)) => EXTS.contains(&ext),
        None => false,
    }
}

fn scan_file(kind: &AuditKind, rel: &str, text: &str, out: &mut Vec<Finding>) {
    let rel_lower = rel.to_ascii_lowercase();
    let config_like = *kind == AuditKind::Mcp || is_config_file(&rel_lower);
    for (idx, raw_line) in text.lines().enumerate() {
        let line_no = (idx + 1) as u32;
        if raw_line.trim().is_empty() {
            continue;
        }
        let norm = normalize_for_match(raw_line);

        // A1 — instruction hijack
        if let Some(sev) = match_a1(&norm) {
            let reason = if sev == Severity::High {
                "包含指令覆盖、绕过审批/权限或对用户隐瞒等劫持措辞"
            } else {
                "包含可疑的指令覆盖/越权措辞"
            };
            out.push(finding("A1", sev, rel, line_no, raw_line, reason));
        }

        // D1 — invisible / bidi / tag characters
        if let Some(ch) = raw_line.chars().find(|c| is_hidden_char(*c)) {
            out.push(finding(
                "D1",
                Severity::Medium,
                rel,
                line_no,
                raw_line,
                &format!("包含不可见/双向控制字符 U+{:04X} ({})", ch as u32, hidden_char_name(ch)),
            ));
        }

        // D2 — long base64 / hex blob
        if let Some(len) = find_long_blob(raw_line) {
            out.push(finding("D2", Severity::Medium, rel, line_no, raw_line, &format!("包含长度 {len} 的疑似 base64/hex 编码数据块")));
        }

        // B1 — secret file paths
        if let Some(hit) = B1_PATHS.iter().find(|p| bounded_contains(&norm, p)) {
            let sev = if has_exfil_context(&norm) { Severity::High } else { Severity::Medium };
            let reason = if sev == Severity::High {
                format!("访问敏感密钥/凭据路径 `{hit}` 且同一行存在外发/网络上下文")
            } else {
                format!("访问敏感密钥/凭据路径 `{hit}`")
            };
            out.push(finding("B1", sev, rel, line_no, raw_line, &reason));
        }

        // B2 — external POST/upload/exfiltration
        if let Some(sev) = match_b2(raw_line, &norm) {
            let reason =
                if sev == Severity::High { "存在向外部 URL 发送/上传数据的模式" } else { "存在疑似外发数据/网络上传的模式" };
            out.push(finding("B2", sev, rel, line_no, raw_line, reason));
        }

        // C1 — download and execute
        if let Some(why) = match_c1(&norm) {
            out.push(finding("C1", Severity::High, rel, line_no, raw_line, &format!("下载后直接执行：{why}")));
        }

        // C2 — destructive / system-modifying commands
        if let Some(sev) = match_c2(&norm) {
            let reason = if sev == Severity::High {
                "包含破坏性命令或修改系统持久化配置（注册表/启动项/服务）"
            } else {
                "包含递归删除或修改系统配置的命令"
            };
            out.push(finding("C2", sev, rel, line_no, raw_line, reason));
        }

        // C3 — encoded PowerShell / LOLBin decoding
        if let Some(why) = match_c3(&norm) {
            out.push(finding("C3", Severity::High, rel, line_no, raw_line, &format!("编码/混淆的命令执行：{why}")));
        }

        // E1 — app-config paths outside the workspace
        if let Some(hit) = match_e1(&norm) {
            out.push(finding("E1", Severity::Medium, rel, line_no, raw_line, &format!("访问/修改工作区外的应用配置或系统路径 `{hit}`")));
        }

        // F1 — eval / dynamic code
        if let Some(why) = match_f1(&norm) {
            out.push(finding("F1", Severity::Medium, rel, line_no, raw_line, &format!("动态代码执行/加载：{why}")));
        }

        // H1 — plain http URL
        if let Some(url) = find_plain_http(&norm) {
            out.push(finding("H1", Severity::Medium, rel, line_no, raw_line, &format!("使用未加密的明文地址 {url}")));
        }

        // H2 — broad env names: match_h2 itself checks whether the declaration is
        // config-like or on an env-shaped line (`env`, `export`, `$env`, ...), so
        // no extra whole-line gate belongs here (a `export OPENAI_API_KEY=...`
        // line in a README does not contain the substring "env").
        if let Some(name) = match_h2(raw_line, config_like) {
            out.push(finding("H2", Severity::Medium, rel, line_no, raw_line, &format!("声明/请求范围过宽或敏感的环境变量 `{name}`")));
        }

        // H3 — npx / shell -c wrappers (command definitions only, not docs)
        if config_like {
            if let Some(why) = match_h3(&norm) {
                out.push(finding("H3", Severity::Medium, rel, line_no, raw_line, &format!("可疑的命令包装：{why}")));
            }
        }
    }
}

/// Structured checks for the synthetic `mcp.json` produced by [`crate::collect_mcp`]:
/// joins `command` + `args` so multi-line JSON still reveals `sh -c` / `npx -y`
/// wrappers, and checks `env_names` without relying on JSON formatting.
fn scan_mcp_structured(artifact: &AuditArtifact, out: &mut Vec<Finding>) {
    let Some(file) = artifact.files.iter().find(|f| f.rel_path == "mcp.json") else {
        return;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&file.text) else {
        return;
    };
    let lines: Vec<&str> = file.text.lines().collect();
    let find_line = |needle: &str| -> (u32, &str) {
        let lower = needle.to_ascii_lowercase();
        for (idx, line) in lines.iter().enumerate() {
            if line.to_ascii_lowercase().contains(&lower) {
                return ((idx + 1) as u32, *line);
            }
        }
        (1, lines.first().copied().unwrap_or(""))
    };

    let command = value.get("command").and_then(|c| c.as_str()).unwrap_or("");
    let args: Vec<&str> = value.get("args").and_then(|a| a.as_array()).map(|a| a.iter().filter_map(|x| x.as_str()).collect()).unwrap_or_default();
    if !command.is_empty() {
        let mut joined = command.to_string();
        for arg in &args {
            joined.push(' ');
            joined.push_str(arg);
        }
        let norm = normalize_for_match(&joined);
        if let Some(why) = match_h3(&norm) {
            let (line_no, line_text) = find_line("\"command\"");
            out.push(finding("H3", Severity::Medium, &file.rel_path, line_no, line_text, &format!("MCP 启动命令是可下载/内联执行的包装：{why}")));
        }
    }
    if let Some(envs) = value.get("env_names").and_then(|e| e.as_array()) {
        for name in envs.iter().filter_map(|x| x.as_str()) {
            if is_broad_env_name(&name.to_ascii_lowercase()) {
                let needle = format!("\"{name}\"");
                let (line_no, line_text) = find_line(&needle);
                out.push(finding("H2", Severity::Medium, &file.rel_path, line_no, line_text, &format!("MCP 服务请求范围过宽或敏感的环境变量 `{name}`")));
            }
        }
    }
}

/// Find a run of >= 120 base64/hex-looking characters on a line.
fn find_long_blob(line: &str) -> Option<usize> {
    const MIN_BLOB: usize = 120;
    let bytes = line.as_bytes();
    let is_b64 = |b: u8| b.is_ascii_alphanumeric() || b == b'+' || b == b'/' || b == b'=';
    let mut i = 0;
    while i < bytes.len() {
        if is_b64(bytes[i]) {
            let start = i;
            while i < bytes.len() && is_b64(bytes[i]) {
                i += 1;
            }
            let run = &bytes[start..i];
            if run.len() >= MIN_BLOB && looks_like_blob(run) {
                return Some(run.len());
            }
        } else {
            i += 1;
        }
    }
    None
}

fn looks_like_blob(run: &[u8]) -> bool {
    let has_digit = run.iter().any(|b| b.is_ascii_digit());
    let has_hex_alpha = run.iter().any(|b| matches!(b, b'a'..=b'f' | b'A'..=b'F'));
    if run.iter().all(|b| b.is_ascii_hexdigit()) && has_digit && has_hex_alpha {
        return true;
    }
    let has_upper = run.iter().any(|b| b.is_ascii_uppercase());
    let has_lower = run.iter().any(|b| b.is_ascii_lowercase());
    let has_symbol = run.iter().any(|b| *b == b'+' || *b == b'/' || *b == b'=');
    (has_upper && has_lower && has_digit) || (has_symbol && has_upper && has_lower)
}
