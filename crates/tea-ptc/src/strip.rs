//! TypeScript → JavaScript type stripping for `run_code` programs (pure Rust,
//! via `oxc`). Programs are wrapped in an async IIFE so top-level `await`,
//! `return` and TypeScript syntax are all accepted; the wrapper's promise
//! settles the program's completion value.

use std::path::Path;

use oxc::allocator::Allocator;
use oxc::codegen::Codegen;
use oxc::parser::Parser;
use oxc::semantic::SemanticBuilder;
use oxc::span::SourceType;
use oxc::transformer::{TransformOptions, Transformer};

/// Strip TypeScript syntax from `source` and return generated JavaScript.
pub fn strip_typescript(source: &str) -> Result<String, String> {
    let allocator = Allocator::default();
    // `SourceType::ts()` accepts both scripts and modules (ESM syntax wins).
    let source_type = SourceType::ts();

    let parsed = Parser::new(&allocator, source, source_type).parse();
    if !parsed.diagnostics.is_empty() {
        let msgs: Vec<String> = parsed.diagnostics.iter().map(ToString::to_string).collect();
        return Err(format!("syntax error: {}", msgs.join("; ")));
    }
    let mut program = parsed.program;

    // The transformer needs scoping information from semantic analysis.
    let semantic = SemanticBuilder::new().with_excess_capacity(2.0).with_enum_eval(true).build(&program);
    if !semantic.diagnostics.is_empty() {
        let msgs: Vec<String> = semantic.diagnostics.iter().map(ToString::to_string).collect();
        return Err(format!("semantic error: {}", msgs.join("; ")));
    }
    let scoping = semantic.semantic.into_scoping();

    // Default TransformOptions = TypeScript strip only; no ES downleveling.
    let options = TransformOptions::default();
    let transformed = Transformer::new(&allocator, Path::new("program.ts"), &options).build_with_scoping(scoping, &mut program);
    if !transformed.diagnostics.is_empty() {
        let msgs: Vec<String> = transformed.diagnostics.iter().map(ToString::to_string).collect();
        return Err(format!("transform error: {}", msgs.join("; ")));
    }

    Ok(Codegen::new().build(&program).code)
}

/// Compile a `run_code` program body (TypeScript or JavaScript statements)
/// into the JavaScript source evaluated by the engine: wrap in an async IIFE
/// first (so top-level `await` / `return` and TS syntax parse), then strip.
pub fn compile_program(source: &str) -> Result<String, String> {
    let wrapped = format!("(async () => {{\n{source}\n}})()");
    strip_typescript(&wrapped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_erasable_typescript_and_keeps_runtime_code() {
        let ts = r#"
interface Task { id: number; title: string; done?: boolean }
type TaskId = number;

function pick<T, K extends keyof T>(items: T[], key: K): T[K] {
  const first = items[0]!;
  return first[key];
}

const raw = { id: 1 as TaskId, title: "demo", done: false };
const task = raw as unknown as Task;
const config = { retries: 3 } satisfies Record<string, number>;
const title: string = pick([task], "title");
return title!.toUpperCase() + ":" + config.retries;
"#;
        let js = compile_program(ts).expect("strip");
        assert!(js.contains("async () =>"), "{js}");
        assert!(js.contains("toUpperCase"), "{js}");
        assert!(!js.contains("interface Task"), "types must be erased: {js}");
        assert!(!js.contains("satisfies"), "satisfies must be erased: {js}");
        assert!(!js.contains("TaskId"), "type alias must be erased: {js}");
        assert!(js.contains("\"demo\""), "string literals preserved: {js}");
    }

    #[test]
    fn accepts_plain_javascript_with_top_level_await_and_return() {
        let js_src = r#"
const items = await fetchItems();
const hits = items.filter((x) => x > 1);
return hits.length;
"#;
        let js = compile_program(js_src).expect("strip");
        assert!(js.contains("await fetchItems()"), "{js}");
        assert!(js.contains("return hits.length"), "{js}");
        assert!(js.contains("=>"), "arrow function preserved: {js}");
    }

    #[test]
    fn type_only_statements_are_removed_completely() {
        let js = compile_program("type A = string;\ninterface B { x: number }\nconst x: A = 'ok';\nreturn x;").expect("strip");
        assert!(!js.contains("type A"), "{js}");
        assert!(!js.contains("interface B"), "{js}");
        assert!(js.contains("const x = \"ok\""), "{js}");
        assert!(js.contains("return x"), "{js}");
    }

    #[test]
    fn syntax_errors_are_reported() {
        let err = compile_program("const = ;").unwrap_err();
        assert!(err.contains("syntax error"), "{err}");
    }

    #[test]
    fn template_literals_and_regex_are_not_mangled() {
        let js = compile_program("const name: string = `a${1 + 1}b`;\nconst r = /a: b/.test(name);\nreturn r;").expect("strip");
        assert!(js.contains("`a${1 + 1}b`"), "{js}");
        assert!(js.contains("/a: b/"), "{js}");
    }
}
