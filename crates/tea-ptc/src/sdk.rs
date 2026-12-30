//! PTC SDK projection: turn the registry's [`ToolSpec`]s into the model-facing
//! TypeScript declarations embedded in the system prompt, plus the `run_code`
//! tool definition itself.
//!
//! The projection is deterministic (tools sorted by name, no timestamps, no
//! workspace paths) so the generated section is cache-stable across turns and
//! across workspaces with the same tool set.

use serde_json::{json, Value};
use std::collections::BTreeSet;
use tea_protocol::ToolSpec;

/// The single direct tool the model sees in PTC mode.
pub const RUN_CODE_NAME: &str = "run_code";

/// Default per-program wall-clock budget (covers tool calls and approval waits).
pub const DEFAULT_TIMEOUT_MS: u64 = 120_000;
/// Upper bound for a configured per-program timeout.
pub const MAX_TIMEOUT_MS: u64 = 600_000;
/// Default total tool calls allowed inside one program.
pub const DEFAULT_MAX_SUBCALLS: usize = 200;
/// Default number of read-only subcalls allowed to overlap inside one program.
pub const DEFAULT_MAX_PARALLEL: usize = 8;
/// Default cap on captured program output returned to the model.
pub const DEFAULT_MAX_OUTPUT_CHARS: usize = 24_000;
/// Default VM loop-iteration budget (bounds synchronous runaway loops).
pub const DEFAULT_LOOP_ITERATION_LIMIT: u64 = 20_000_000;

/// Resource limits for one `run_code` program execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PtcLimits {
    /// Wall-clock deadline for the whole program, including awaited tool calls
    /// and approval prompts.
    pub timeout_ms: u64,
    /// Maximum number of tool calls (including rejected/denied attempts).
    pub max_subcalls: usize,
    /// Maximum number of parallel-safe subcalls that may overlap.
    pub max_parallel: usize,
    /// Maximum characters of program output returned to the model.
    pub max_output_chars: usize,
    /// Maximum VM loop iterations (guards synchronous infinite loops).
    pub loop_iteration_limit: u64,
}

impl Default for PtcLimits {
    fn default() -> Self {
        Self {
            timeout_ms: DEFAULT_TIMEOUT_MS,
            max_subcalls: DEFAULT_MAX_SUBCALLS,
            max_parallel: DEFAULT_MAX_PARALLEL,
            max_output_chars: DEFAULT_MAX_OUTPUT_CHARS,
            loop_iteration_limit: DEFAULT_LOOP_ITERATION_LIMIT,
        }
    }
}

impl PtcLimits {
    /// Clamp every value into a safe range so bad config cannot disable the
    /// guards (timeout ≥ 1 s, at least one subcall, at least one parallel slot).
    pub fn normalized(mut self) -> Self {
        self.timeout_ms = self.timeout_ms.clamp(1_000, MAX_TIMEOUT_MS);
        self.max_subcalls = self.max_subcalls.clamp(1, 10_000);
        self.max_parallel = self.max_parallel.clamp(1, 64);
        self.max_output_chars = self.max_output_chars.clamp(256, 1_000_000);
        self.loop_iteration_limit = self.loop_iteration_limit.clamp(1, u64::MAX / 2);
        self
    }
}

/// The `run_code` tool definition: the only direct tool exposed to the model
/// when PTC mode is active.
pub fn run_code_spec() -> ToolSpec {
    ToolSpec {
        name: RUN_CODE_NAME.to_string(),
        description: concat!(
            "Run a short async program (JavaScript; TypeScript type annotations are allowed and erased) that calls the available tools ",
            "through the generated `tools` SDK. Only what the program passes to `inspect(...)` or `console.log(...)` and its `return` ",
            "value are returned to you; intermediate tool results stay inside the program. Tool calls inside the program still go through ",
            "the normal permission policy and approval prompts."
        )
        .to_string(),
        schema: json!({
            "type": "object",
            "properties": {
                "code": {
                    "type": "string",
                    "description": "The body of an async function. Top-level `await` and `return` work. Call tools as `await tools.<name>(args)` and show selected values with `inspect(...)`."
                },
                "description": {
                    "type": "string",
                    "description": "A short summary of what the program does (shown as the call label)."
                }
            },
            "required": ["code", "description"]
        }),
        read_only: false,
        parallel_safe: false,
        irreversible: false,
    }
}

fn collapse_prose(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Neutralize prose that could break out of a JSDoc comment or markdown fence.
fn safe_prose(text: &str) -> String {
    let collapsed = collapse_prose(text);
    let guarded = collapsed.replace("*/", "*\\/");
    if guarded.starts_with('#') || guarded.starts_with("```") {
        format!("\\{guarded}")
    } else {
        guarded
    }
}

fn is_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' || c == '$' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
}

fn literal(value: &Value) -> String {
    match value {
        Value::String(s) => serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string()),
        other => other.to_string(),
    }
}

fn scalar_type(name: &str) -> &'static str {
    match name {
        "string" => "string",
        "number" | "integer" => "number",
        "boolean" => "boolean",
        "null" => "null",
        _ => "unknown",
    }
}

fn render_union(parts: Vec<String>) -> String {
    let mut unique: Vec<String> = Vec::new();
    for part in parts {
        if !unique.contains(&part) {
            unique.push(part);
        }
    }
    if unique.is_empty() {
        "unknown".to_string()
    } else {
        unique.join(" | ")
    }
}

/// Map one JSON-Schema node to a TypeScript type literal. Unsupported or
/// malformed nodes degrade to `unknown` instead of failing the prompt build.
pub fn json_schema_to_ts(schema: &Value, indent: usize) -> String {
    render_schema(schema, indent, 0)
}

fn render_schema(schema: &Value, indent: usize, depth: usize) -> String {
    if depth > 8 {
        return "unknown".to_string();
    }
    let Some(obj) = schema.as_object() else {
        return "unknown".to_string();
    };
    for key in ["anyOf", "oneOf"] {
        if let Some(members) = obj.get(key).and_then(|v| v.as_array()) {
            let parts: Vec<String> = members.iter().map(|m| render_schema(m, indent, depth + 1)).collect();
            return render_union(parts);
        }
    }
    if let Some(v) = obj.get("const") {
        return literal(v);
    }
    if let Some(values) = obj.get("enum").and_then(|v| v.as_array()) {
        let parts: Vec<String> = values.iter().map(literal).collect();
        return render_union(parts);
    }
    match obj.get("type") {
        Some(Value::Array(types)) => {
            let parts: Vec<String> = types.iter().filter_map(|t| t.as_str()).map(|t| render_typed(obj, t, indent, depth)).collect();
            render_union(parts)
        }
        Some(Value::String(t)) => render_typed(obj, t, indent, depth),
        _ => {
            if obj.contains_key("properties") || obj.contains_key("additionalProperties") {
                render_object(obj, indent, depth)
            } else if obj.contains_key("items") {
                render_typed(obj, "array", indent, depth)
            } else {
                "unknown".to_string()
            }
        }
    }
}

fn render_typed(obj: &serde_json::Map<String, Value>, ty: &str, indent: usize, depth: usize) -> String {
    match ty {
        "object" => render_object(obj, indent, depth),
        "array" => {
            let item = match obj.get("items") {
                Some(items) => render_schema(items, indent, depth + 1),
                None => "unknown".to_string(),
            };
            let needs_parens = item.contains(" | ") || item.contains(" & ");
            if needs_parens {
                format!("({item})[]")
            } else {
                format!("{item}[]")
            }
        }
        "string" | "number" | "integer" | "boolean" | "null" => scalar_type(ty).to_string(),
        _ => "unknown".to_string(),
    }
}

fn render_object(obj: &serde_json::Map<String, Value>, indent: usize, depth: usize) -> String {
    let props = obj.get("properties").and_then(|v| v.as_object());
    let required: BTreeSet<&str> = obj.get("required").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|v| v.as_str()).collect()).unwrap_or_default();
    let extra = obj.get("additionalProperties").and_then(|v| v.as_object()).map(|v| render_schema(&Value::Object(v.clone()), indent + 2, depth + 1));

    let Some(props) = props.filter(|p| !p.is_empty()) else {
        return match extra {
            Some(t) => format!("{{ [key: string]: {t} }}"),
            None => "Record<string, unknown>".to_string(),
        };
    };

    let mut fields: Vec<(Option<String>, String, String)> = Vec::new();
    for (name, schema) in props {
        let ty = render_schema(schema, indent + 2, depth + 1);
        let doc = schema.get("description").and_then(|v| v.as_str()).map(safe_prose).filter(|d| !d.is_empty());
        let key = if is_identifier(name) { name.clone() } else { serde_json::to_string(name).unwrap_or_else(|_| name.clone()) };
        let opt = if required.contains(name.as_str()) { "" } else { "?" };
        fields.push((doc, format!("{key}{opt}"), ty));
    }

    // Inline when every field is simple (no doc, single line, short total).
    let has_docs = fields.iter().any(|(doc, _, _)| doc.is_some());
    let single = fields.iter().map(|(_, k, t)| format!("{k}: {t}")).collect::<Vec<_>>().join("; ");
    let inline_len = single.chars().count();
    if !has_docs && !single.contains('\n') && inline_len <= 68 {
        return format!("{{ {single} }}");
    }

    let pad = " ".repeat(indent + 2);
    let close_pad = " ".repeat(indent);
    let mut out = String::from("{\n");
    for (doc, key, ty) in fields {
        if let Some(doc) = doc {
            out.push_str(&format!("{pad}/** {doc} */\n"));
        }
        out.push_str(&format!("{pad}{key}: {ty};\n"));
    }
    out.push_str(&format!("{close_pad}}}"));
    out
}

fn binding_expr(name: &str) -> String {
    if is_identifier(name) {
        format!("tools.{name}")
    } else {
        format!("tools[{}]", serde_json::to_string(name).unwrap_or_else(|_| format!("\"{name}\"")))
    }
}

/// Render the complete PTC SDK section for the system prompt: fixed usage
/// instructions plus one declaration block per binding tool (sorted by name,
/// excluding `run_code` itself).
pub fn render_sdk(tools: &[ToolSpec], limits: &PtcLimits) -> String {
    let mut sorted: Vec<&ToolSpec> = tools.iter().filter(|t| t.name != RUN_CODE_NAME).collect();
    sorted.sort_by(|a, b| a.name.cmp(&b.name));

    let timeout_secs = limits.timeout_ms / 1000;
    let mut out = String::new();
    out.push_str("## PTC mode — writing programs for run_code\n\n");
    out.push_str(
        "In this session you call tools only through `run_code`. `run_code` takes two required arguments: \
`code` — the body of an async function (JavaScript; TypeScript type annotations are allowed and erased, \
erasable syntax only: no `enum`, `namespace`, `declare` or parameter properties) — and `description`, a short \
summary of what the program does. Top-level `await` and `return` work.\n\n",
    );
    out.push_str("Inside the program:\n\n");
    out.push_str(
        "- Call tools as `await tools.<name>(args)` (use `tools[\"weird-name\"](args)` for names that are not plain identifiers). \
A successful call resolves to the tool's text result; a failed or denied call rejects with a `ToolCallError` whose `toolName` \
and `message` explain why — wrap it in try/catch to handle the failure and continue.\n",
    );
    out.push_str(
        "- Independent read-only calls may overlap under `Promise.all`; mutating or exclusive calls run one at a time in \
submission order. Sequence dependent work with `await`.\n",
    );
    out.push_str(
        "- Only values passed to `inspect(...values)` or `console.log(...)` and the program's final `return` value are returned \
to you. Every other intermediate result stays inside the program, so extract just what you need. Inspecting a tool result \
directly shows the text that tool call returns.\n",
    );
    out.push_str("- Tool calls inside the program still go through the normal permission policy, approval prompts and audit events.\n");
    out.push_str(&format!(
        "- Limits per program: {timeout_secs} s wall time (including tool calls and approval waits) and {} tool calls; output \
beyond {} characters is truncated.\n\n",
        limits.max_subcalls, limits.max_output_chars
    ));
    out.push_str("```ts\ndeclare function inspect(...values: unknown[]): void;\n");
    out.push_str("declare class ToolCallError extends Error { readonly toolName: string; }\n```\n\n");
    out.push_str("Program-only SDK bindings (only `run_code` is directly callable; these names are not):\n");

    for tool in sorted {
        let desc = safe_prose(&tool.description);
        let args = render_schema(&tool.schema, 0, 0);
        let expr = binding_expr(&tool.name);
        out.push_str(&format!("\n### `{}`\n", tool.name));
        if !desc.is_empty() {
            out.push_str(&format!("{desc}\n"));
        }
        out.push_str(&format!("```ts\n{expr}: (args: {args}) => Promise<string>\n```\n"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(name: &str, description: &str, schema: Value) -> ToolSpec {
        ToolSpec { name: name.into(), description: description.into(), schema, read_only: true, parallel_safe: true, irreversible: false }
    }

    #[test]
    fn schema_renders_scalars_enums_arrays_and_objects() {
        let schema = json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "File to read"},
                "offset": {"type": "integer"},
                "mode": {"type": "string", "enum": ["view", "drop"]},
                "tags": {"type": "array", "items": {"type": "string"}},
                "env": {"type": "object", "additionalProperties": {"type": "string"}},
                "either": {"anyOf": [{"type": "string"}, {"type": "null"}]}
            },
            "required": ["path"]
        });
        let ts = json_schema_to_ts(&schema, 0);
        assert!(ts.contains("/** File to read */"), "{ts}");
        assert!(ts.contains("path: string;"), "{ts}");
        assert!(ts.contains("offset?: number;"), "{ts}");
        assert!(ts.contains("mode?: \"view\" | \"drop\";"), "{ts}");
        assert!(ts.contains("tags?: string[];"), "{ts}");
        assert!(ts.contains("env?: { [key: string]: string };"), "{ts}");
        assert!(ts.contains("either?: string | null;"), "{ts}");
    }

    #[test]
    fn simple_args_render_inline_and_union_arrays_are_parenthesized() {
        assert_eq!(json_schema_to_ts(&json!({"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}), 0), "{ path: string }");
        let arr = json_schema_to_ts(&json!({"type": "array", "items": {"type": ["string", "number"]}}), 0);
        assert_eq!(arr, "(string | number)[]");
        assert_eq!(json_schema_to_ts(&json!({"type": "array"}), 0), "unknown[]");
        assert_eq!(json_schema_to_ts(&json!({"nonsense": true}), 0), "unknown");
    }

    #[test]
    fn sdk_is_deterministic_sorted_and_excludes_run_code() {
        let tools = vec![
            spec("write", "Write a file.", json!({"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]})),
            spec("read", "Read a file.", json!({"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]})),
            run_code_spec(),
        ];
        let limits = PtcLimits::default();
        let sdk = render_sdk(&tools, &limits);
        assert!(sdk.contains("### `read`"));
        assert!(sdk.contains("tools.read: (args: { path: string }) => Promise<string>"));
        assert!(sdk.contains("tools.write: (args: { path: string }) => Promise<string>"));
        assert!(!sdk.contains("### `run_code`"));
        assert!(sdk.find("### `read`").unwrap() < sdk.find("### `write`").unwrap());
        assert!(sdk.contains("declare function inspect"), "{sdk}");
        assert!(sdk.contains("ToolCallError"), "{sdk}");
        // Same inputs -> byte-identical text (cache-stable prompt prefix).
        assert_eq!(sdk, render_sdk(&tools, &limits));
        // A reordered registry does not change the SDK bytes.
        let mut reordered = tools.clone();
        reordered.reverse();
        assert_eq!(sdk, render_sdk(&reordered, &limits));
    }

    #[test]
    fn non_identifier_tool_names_are_quoted_and_docs_neutralized() {
        let tools = vec![
            spec(
                "mcp.srv/tool",
                "Does */ weird ``` stuff\non two lines.",
                json!({"type": "object", "properties": {"q": {"type": "string", "description": "query */ end"}}}),
            ),
            spec("mcp__srv__plain", "Plain.", json!({"type": "object", "properties": {}})),
        ];
        let sdk = render_sdk(&tools, &PtcLimits::default());
        assert!(sdk.contains("tools[\"mcp.srv/tool\"]: (args:"), "{sdk}");
        assert!(sdk.contains("tools.mcp__srv__plain: (args:"), "{sdk}");
        assert!(!sdk.contains("Does */"), "doc comment closer must be escaped: {sdk}");
        assert!(sdk.contains("query *\\/ end"), "{sdk}");
        assert!(sdk.contains("on two lines."), "prose collapsed to one line: {sdk}");
    }

    #[test]
    fn run_code_spec_requires_code_and_description() {
        let spec = run_code_spec();
        assert_eq!(spec.name, "run_code");
        assert_eq!(spec.schema["required"], json!(["code", "description"]));
        assert!(spec.schema["properties"]["code"].is_object());
        assert!(!spec.read_only);
        assert!(!spec.parallel_safe);
    }

    #[test]
    fn limits_normalize_into_safe_ranges() {
        let wild = PtcLimits { timeout_ms: 0, max_subcalls: 0, max_parallel: 0, max_output_chars: 1, loop_iteration_limit: 0 }.normalized();
        assert_eq!(wild.timeout_ms, 1_000);
        assert_eq!(wild.max_subcalls, 1);
        assert_eq!(wild.max_parallel, 1);
        assert_eq!(wild.max_output_chars, 256);
        assert_eq!(wild.loop_iteration_limit, 1);
        let huge = PtcLimits {
            timeout_ms: u64::MAX,
            max_subcalls: usize::MAX,
            max_parallel: usize::MAX,
            max_output_chars: usize::MAX,
            loop_iteration_limit: u64::MAX,
        }
        .normalized();
        assert_eq!(huge.timeout_ms, MAX_TIMEOUT_MS);
        assert_eq!(huge.max_subcalls, 10_000);
        assert_eq!(huge.max_parallel, 64);
        assert_eq!(huge.max_output_chars, 1_000_000);
    }
}
