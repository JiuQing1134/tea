//! Tree-sitter based exact symbol extraction for the languages with a bundled
//! grammar: Rust, Python, JavaScript/JSX, TypeScript/TSX, C, C++ and Go.
//!
//! Unlike the line-oriented regex extractor in [`crate::symbols`], this walks
//! the real syntax tree: declarations inside comments or string literals are
//! never reported, multi-line signatures are handled, and each symbol may
//! carry its enclosing scope (impl/class/trait/namespace/module/function) in
//! `SymbolInfo::container`.
//!
//! [`extract_symbols_ts`] returns `None` for unsupported extensions (Java,
//! C#, Ruby, PHP, ...) or if parsing fails, signalling the caller to fall back
//! to the regex extractor. Syntax errors inside supported languages are
//! tolerated (tree-sitter is error-recovering); extraction never panics.

use crate::symbols::{SymbolInfo, MAX_SYMBOLS_PER_FILE};
use std::path::Path;
use tree_sitter::{Language, Node, Parser};

/// Extract symbols from `content` with tree-sitter. `path` is used for the
/// extension and recorded (with forward slashes) in `SymbolInfo::path`.
/// Returns `None` when no tree-sitter grammar handles this file type, so the
/// caller can fall back to the regex extractor.
pub fn extract_symbols_ts(path: &Path, content: &str) -> Option<Vec<SymbolInfo>> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    let language: Language = match ext.as_str() {
        "rs" => tree_sitter_rust::LANGUAGE.into(),
        "py" | "pyi" => tree_sitter_python::LANGUAGE.into(),
        "js" | "mjs" | "cjs" | "jsx" => tree_sitter_javascript::LANGUAGE.into(),
        "ts" | "mts" | "cts" => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        "tsx" => tree_sitter_typescript::LANGUAGE_TSX.into(),
        "c" => tree_sitter_c::LANGUAGE.into(),
        "h" | "hh" | "hpp" | "hxx" | "cc" | "cpp" | "cxx" => tree_sitter_cpp::LANGUAGE.into(),
        "go" => tree_sitter_go::LANGUAGE.into(),
        _ => return None,
    };
    let mut parser = Parser::new();
    parser.set_language(&language).ok()?;
    let tree = parser.parse(content, None)?;
    let mut ex = Extractor::new(path, content);
    let root = tree.root_node();
    match ext.as_str() {
        "rs" => rust::walk_root(&mut ex, root),
        "py" | "pyi" => python::walk_root(&mut ex, root),
        "go" => go::walk_root(&mut ex, root),
        "c" | "h" | "hh" | "hpp" | "hxx" | "cc" | "cpp" | "cxx" => cfamily::walk_root(&mut ex, root),
        _ => js::walk_root(&mut ex, root),
    }
    Some(ex.finish())
}

/// Collects symbols while walking a syntax tree; converts byte offsets /
/// byte columns to 1-based line and character column numbers.
struct Extractor<'a> {
    content: &'a str,
    bytes: &'a [u8],
    line_starts: Vec<usize>,
    path: String,
    out: Vec<SymbolInfo>,
}

impl<'a> Extractor<'a> {
    fn new(path: &Path, content: &'a str) -> Self {
        let mut line_starts = vec![0usize];
        for (i, b) in content.bytes().enumerate() {
            if b == b'\n' {
                line_starts.push(i + 1);
            }
        }
        Self {
            content,
            bytes: content.as_bytes(),
            line_starts,
            path: path.to_string_lossy().replace('\\', "/"),
            out: Vec::new(),
        }
    }

    fn text(&self, node: Node) -> &'a str {
        node.utf8_text(self.bytes).unwrap_or("")
    }

    fn at_limit(&self) -> bool {
        self.out.len() >= MAX_SYMBOLS_PER_FILE
    }

    /// Record the symbol whose name is `name_node` (line/column point at the
    /// start of the name itself).
    fn push(&mut self, name_node: Node, kind: &str, container: Option<&str>) {
        if self.at_limit() {
            return;
        }
        let raw = self.text(name_node).trim();
        let name = strip_quotes(raw);
        if name.is_empty() || is_noise_name(name) {
            return;
        }
        let start = name_node.start_byte();
        let row = name_node.start_position().row;
        let line_start = self.line_starts.get(row).copied().unwrap_or(0);
        let col = if start >= line_start && start <= self.content.len() {
            self.content[line_start..start].chars().count() + 1
        } else {
            1
        };
        self.out.push(SymbolInfo {
            name: name.to_string(),
            kind: kind.to_string(),
            path: self.path.clone(),
            line: row + 1,
            col,
            container: container.filter(|c| !c.is_empty()).map(str::to_string),
        });
    }

    fn finish(mut self) -> Vec<SymbolInfo> {
        self.out.sort_by(|a, b| {
            a.line
                .cmp(&b.line)
                .then(a.col.cmp(&b.col))
                .then_with(|| a.name.cmp(&b.name))
                .then_with(|| a.kind.cmp(&b.kind))
        });
        self.out.dedup_by(|a, b| {
            a.name == b.name && a.kind == b.kind && a.line == b.line && a.col == b.col && a.container == b.container
        });
        self.out.truncate(MAX_SYMBOLS_PER_FILE);
        self.out
    }
}

/// Strip surrounding quotes from string-like names (JS/TS string-named
/// methods, quoted namespace/module names).
fn strip_quotes(raw: &str) -> &str {
    let bytes = raw.as_bytes();
    if bytes.len() >= 2 {
        let first = bytes[0];
        let last = bytes[bytes.len() - 1];
        if first == last && matches!(first, b'"' | b'\'' | b'`') {
            return &raw[1..raw.len() - 1];
        }
    }
    raw
}

fn is_noise_name(name: &str) -> bool {
    matches!(
        name,
        "if" | "for" | "while" | "switch" | "catch" | "return" | "else" | "do" | "try" | "sizeof" | "foreach" | "lock"
    )
}

fn named_children_vec<'t>(node: Node<'t>) -> Vec<Node<'t>> {
    let mut cur = node.walk();
    let v: Vec<Node<'t>> = node.named_children(&mut cur).collect();
    v
}

fn field_children<'t>(node: Node<'t>, field: &str) -> Vec<Node<'t>> {
    let mut cur = node.walk();
    let v: Vec<Node<'t>> = node.children_by_field_name(field, &mut cur).collect();
    v
}

// ---------------------------------------------------------------------------
// Rust
// ---------------------------------------------------------------------------

mod rust {
    use super::*;

    pub(super) fn walk_root(ex: &mut Extractor, root: Node) {
        items(ex, root, None, false);
    }

    /// `in_type` is true inside an `impl` or `trait` body (functions there are
    /// methods); module bodies keep it false (functions there stay functions).
    fn items(ex: &mut Extractor, parent: Node, container: Option<&str>, in_type: bool) {
        for child in named_children_vec(parent) {
            if ex.at_limit() {
                return;
            }
            item(ex, child, container, in_type);
        }
    }

    fn item(ex: &mut Extractor, node: Node, container: Option<&str>, in_type: bool) {
        match node.kind() {
            "function_item" => {
                let kind = if in_type { "method" } else { "function" };
                if let Some(name) = node.child_by_field_name("name") {
                    ex.push(name, kind, container);
                }
            }
            "function_signature_item" => {
                // Trait method / extern function signature without a body.
                let kind = if in_type { "method" } else { "function" };
                if let Some(name) = node.child_by_field_name("name") {
                    ex.push(name, kind, container);
                }
            }
            "struct_item" => named_item(ex, node, "struct", container),
            "enum_item" => named_item(ex, node, "enum", container),
            "union_item" => named_item(ex, node, "union", container),
            "type_item" => named_item(ex, node, "type", container),
            "const_item" => named_item(ex, node, "const", container),
            "static_item" => named_item(ex, node, "static", container),
            "macro_definition" => named_item(ex, node, "macro", container),
            "trait_item" => {
                let name = node.child_by_field_name("name");
                if let Some(n) = name {
                    ex.push(n, "trait", container);
                }
                let cname = name.map(|n| ex.text(n).to_string());
                if let Some(body) = node.child_by_field_name("body") {
                    let c = cname.as_deref().or(container);
                    items(ex, body, c.filter(|s| !s.is_empty()), true);
                }
            }
            "impl_item" => {
                let cname = node
                    .child_by_field_name("type")
                    .map(|t| rust_type_name(ex.content, t))
                    .filter(|s| !s.is_empty());
                if let Some(body) = node.child_by_field_name("body") {
                    let c = cname.as_deref().or(container);
                    items(ex, body, c.filter(|s| !s.is_empty()), true);
                }
            }
            "mod_item" => {
                let name = node.child_by_field_name("name");
                if let Some(n) = name {
                    ex.push(n, "module", container);
                }
                let cname = name.map(|n| ex.text(n).to_string());
                if let Some(body) = node.child_by_field_name("body") {
                    let c = cname.as_deref().or(container);
                    items(ex, body, c.filter(|s| !s.is_empty()), false);
                }
            }
            "foreign_mod_item" => {
                if let Some(body) = node.child_by_field_name("body") {
                    items(ex, body, container, false);
                }
            }
            _ => {}
        }
    }

    fn named_item(ex: &mut Extractor, node: Node, kind: &str, container: Option<&str>) {
        if let Some(name) = node.child_by_field_name("name") {
            ex.push(name, kind, container);
        }
    }

    /// Enclosing type name of an `impl` block: `Engine` for `impl Engine`,
    /// `Engine` for `impl<T> Engine<T>` or `impl Trait for Engine`.
    fn rust_type_name(content: &str, node: Node) -> String {
        let text_of = |n: Node| n.utf8_text(content.as_bytes()).unwrap_or("");
        match node.kind() {
            "generic_type" => node
                .child_by_field_name("type")
                .map(|n| rust_type_name(content, n))
                .unwrap_or_default(),
            "reference_type" | "pointer_type" | "array_type" | "slice_type" | "parenthesized_type" => node
                .child_by_field_name("type")
                .map(|n| rust_type_name(content, n))
                .unwrap_or_default(),
            "scoped_type_identifier" => node.child_by_field_name("name").map(text_of).unwrap_or("").to_string(),
            _ => text_of(node)
                .split('<')
                .next()
                .unwrap_or("")
                .trim()
                .trim_start_matches("r#")
                .to_string(),
        }
    }
}

// ---------------------------------------------------------------------------
// Python
// ---------------------------------------------------------------------------

mod python {
    use super::*;

    pub(super) fn walk_root(ex: &mut Extractor, root: Node) {
        body(ex, root, None, false);
    }

    fn body(ex: &mut Extractor, node: Node, container: Option<&str>, in_class: bool) {
        for child in named_children_vec(node) {
            if ex.at_limit() {
                return;
            }
            stmt(ex, child, container, in_class);
        }
    }

    fn stmt(ex: &mut Extractor, node: Node, container: Option<&str>, in_class: bool) {
        match node.kind() {
            "decorated_definition" => {
                if let Some(def) = node.child_by_field_name("definition") {
                    stmt(ex, def, container, in_class);
                }
            }
            "function_definition" => {
                let name = node.child_by_field_name("name");
                let kind = if in_class { "method" } else { "function" };
                if let Some(n) = name {
                    ex.push(n, kind, container);
                }
                let cname = name.map(|n| ex.text(n).to_string());
                if let Some(b) = node.child_by_field_name("body") {
                    let c = cname.as_deref().or(container);
                    body(ex, b, c.filter(|s| !s.is_empty()), false);
                }
            }
            "class_definition" => {
                let name = node.child_by_field_name("name");
                if let Some(n) = name {
                    ex.push(n, "class", container);
                }
                let cname = name.map(|n| ex.text(n).to_string());
                if let Some(b) = node.child_by_field_name("body") {
                    let c = cname.as_deref().or(container);
                    body(ex, b, c.filter(|s| !s.is_empty()), true);
                }
            }
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------
// JavaScript / TypeScript / TSX
// ---------------------------------------------------------------------------

mod js {
    use super::*;

    pub(super) fn walk_root(ex: &mut Extractor, root: Node) {
        items(ex, root, None);
    }

    fn items(ex: &mut Extractor, parent: Node, container: Option<&str>) {
        for child in named_children_vec(parent) {
            if ex.at_limit() {
                return;
            }
            item(ex, child, container);
        }
    }

    fn item(ex: &mut Extractor, node: Node, container: Option<&str>) {
        match node.kind() {
            "export_statement" => {
                if let Some(decl) = node.child_by_field_name("declaration") {
                    item(ex, decl, container);
                } else if let Some(value) = node.child_by_field_name("value") {
                    // `export default function foo() {}` / `export default class Foo {}`
                    if matches!(
                        value.kind(),
                        "function_expression" | "function" | "arrow_function" | "class" | "class_expression"
                    ) {
                        item(ex, value, container);
                    }
                }
            }
            "ambient_declaration" => {
                // `declare function/class/const/namespace ...`
                for ch in named_children_vec(node) {
                    item(ex, ch, container);
                }
            }
            "function_declaration" | "generator_function_declaration" | "function_signature" | "function" => {
                if let Some(n) = node.child_by_field_name("name") {
                    ex.push(n, "function", container);
                }
            }
            "class_declaration" | "abstract_class_declaration" | "class" | "class_expression" => {
                let name = node.child_by_field_name("name");
                if let Some(n) = name {
                    ex.push(n, "class", container);
                }
                let cname = name.map(|n| ex.text(n).to_string());
                if let Some(body) = node.child_by_field_name("body") {
                    let c = cname.as_deref().or(container);
                    class_body(ex, body, c.filter(|s| !s.is_empty()));
                }
            }
            "interface_declaration" => {
                let name = node.child_by_field_name("name");
                if let Some(n) = name {
                    ex.push(n, "interface", container);
                }
                let cname = name.map(|n| ex.text(n).to_string());
                if let Some(body) = node.child_by_field_name("body") {
                    let c = cname.as_deref().or(container);
                    interface_body(ex, body, c.filter(|s| !s.is_empty()));
                }
            }
            "type_alias_declaration" => {
                if let Some(n) = node.child_by_field_name("name") {
                    ex.push(n, "type", container);
                }
            }
            "enum_declaration" => {
                if let Some(n) = node.child_by_field_name("name") {
                    ex.push(n, "enum", container);
                }
            }
            "expression_statement" => {
                // A plain (non-exported) `namespace Foo { ... }` is parsed as an
                // expression statement wrapping an internal module.
                for ch in named_children_vec(node) {
                    if matches!(ch.kind(), "internal_module" | "namespace_declaration" | "module_declaration") {
                        item(ex, ch, container);
                    }
                }
            }
            "internal_module" | "namespace_declaration" | "module_declaration" => {
                let name = node.child_by_field_name("name");
                if let Some(n) = name {
                    ex.push(n, "namespace", container);
                }
                let cname = name.map(|n| ex.text(n).to_string());
                if let Some(body) = node.child_by_field_name("body") {
                    let c = cname.as_deref().or(container);
                    items(ex, body, c.filter(|s| !s.is_empty()));
                }
            }
            "lexical_declaration" | "variable_declaration" => variables(ex, node, container),
            _ => {}
        }
    }

    fn variables(ex: &mut Extractor, node: Node, container: Option<&str>) {
        let is_const = ex.text(node).trim_start().starts_with("const");
        for decl in named_children_vec(node) {
            if decl.kind() != "variable_declarator" {
                continue;
            }
            let Some(name) = decl.child_by_field_name("name") else { continue };
            if name.kind() != "identifier" {
                continue; // skip destructuring patterns
            }
            let value_kind = decl.child_by_field_name("value").map(|v| v.kind()).unwrap_or("");
            let kind = if matches!(value_kind, "arrow_function" | "function_expression" | "generator_function") {
                "function"
            } else if is_const {
                "const"
            } else {
                "static"
            };
            ex.push(name, kind, container);
        }
    }

    fn class_body(ex: &mut Extractor, body: Node, container: Option<&str>) {
        for child in named_children_vec(body) {
            if ex.at_limit() {
                return;
            }
            match child.kind() {
                "method_definition" | "method_signature" | "abstract_method_signature" => {
                    if let Some(n) = child.child_by_field_name("name") {
                        ex.push(n, "method", container);
                    }
                }
                "public_field_definition" | "field_definition" => {
                    // Class field initialised with an arrow function / function expression.
                    let name = child
                        .child_by_field_name("name")
                        .or_else(|| child.child_by_field_name("property"));
                    let is_fn = child
                        .child_by_field_name("value")
                        .map(|v| matches!(v.kind(), "arrow_function" | "function_expression"))
                        .unwrap_or(false);
                    if let (true, Some(n)) = (is_fn, name) {
                        ex.push(n, "method", container);
                    }
                }
                _ => {}
            }
        }
    }

    fn interface_body(ex: &mut Extractor, body: Node, container: Option<&str>) {
        for child in named_children_vec(body) {
            if ex.at_limit() {
                return;
            }
            if child.kind() == "method_signature" {
                if let Some(n) = child.child_by_field_name("name") {
                    ex.push(n, "method", container);
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// C / C++
// ---------------------------------------------------------------------------

mod cfamily {
    use super::*;

    pub(super) fn walk_root(ex: &mut Extractor, root: Node) {
        items(ex, root, None, false);
    }

    fn items(ex: &mut Extractor, parent: Node, scope: Option<&str>, in_type: bool) {
        for child in named_children_vec(parent) {
            if ex.at_limit() {
                return;
            }
            item(ex, child, scope, in_type);
        }
    }

    fn item(ex: &mut Extractor, node: Node, scope: Option<&str>, in_type: bool) {
        match node.kind() {
            "preproc_def" | "preproc_function_def" => {
                if let Some(n) = node.child_by_field_name("name") {
                    ex.push(n, "macro", scope);
                }
            }
            "function_definition" => {
                let (name, qualified) = c_decl_name(ex.content, node.child_by_field_name("declarator"));
                if let Some(n) = name {
                    let kind = if in_type || qualified.is_some() { "method" } else { "function" };
                    let container = qualified.as_deref().or(scope);
                    ex.push(n, kind, container);
                }
            }
            "struct_specifier" | "class_specifier" | "union_specifier" | "enum_specifier" => {
                tag_item(ex, node, scope, in_type);
            }
            "type_definition" => type_definition(ex, node, scope),
            "declaration" | "field_declaration" | "template_declaration" | "linkage_specification" => {
                // Wrappers: struct/class/enum definitions, nested types and
                // inline methods can appear inside. Prototypes (bare
                // function_declarator) and variables are ignored by `item`.
                if let Some(body) = node.child_by_field_name("body") {
                    item(ex, body, scope, in_type);
                }
                for ch in named_children_vec(node) {
                    if Some(ch) == node.child_by_field_name("body") {
                        continue;
                    }
                    item(ex, ch, scope, in_type);
                }
            }
            "declaration_list" | "field_declaration_list" => items(ex, node, scope, in_type),
            "namespace_definition" => {
                let name = node.child_by_field_name("name");
                if let Some(n) = name {
                    ex.push(n, "namespace", scope);
                }
                let cname = name.map(|n| ex.text(n).to_string());
                let c = cname.as_deref().or(scope);
                if let Some(body) = node.child_by_field_name("body") {
                    items(ex, body, c.filter(|s| !s.is_empty()), false);
                }
            }
            "alias_declaration" => {
                if let Some(n) = node.child_by_field_name("name") {
                    ex.push(n, "type", scope);
                }
            }
            _ => {}
        }
    }

    /// struct/class/union/enum specifier with a body. Forward declarations
    /// (`struct Foo;`) and type references have no body and are skipped.
    fn tag_item(ex: &mut Extractor, node: Node, scope: Option<&str>, _in_type: bool) {
        let Some(body) = node.child_by_field_name("body") else { return };
        let kind = match node.kind() {
            "struct_specifier" => "struct",
            "class_specifier" => "class",
            "union_specifier" => "union",
            _ => "enum",
        };
        let name = node.child_by_field_name("name").and_then(|n| c_type_name_node(n));
        let Some(name) = name else { return };
        ex.push(name, kind, scope);
        let cname = ex.text(name).to_string();
        if kind != "enum" {
            items(ex, body, Some(cname.as_str()), true);
        }
    }

    fn type_definition(ex: &mut Extractor, node: Node, scope: Option<&str>) {
        let type_node = node.child_by_field_name("type");
        let declarator = node.child_by_field_name("declarator");
        if let Some(t) = type_node {
            let tag_kind = match t.kind() {
                "struct_specifier" => Some("struct"),
                "class_specifier" => Some("class"),
                "union_specifier" => Some("union"),
                "enum_specifier" => Some("enum"),
                _ => None,
            };
            if let (Some(kind), Some(body)) = (tag_kind, t.child_by_field_name("body")) {
                let tag_name = t.child_by_field_name("name").and_then(c_type_name_node);
                if let Some(tag) = tag_name {
                    ex.push(tag, kind, scope);
                    let cname = ex.text(tag).to_string();
                    if kind != "enum" {
                        items(ex, body, Some(cname.as_str()), true);
                    }
                    if let Some(alias) = declarator.and_then(c_simple_decl_name) {
                        if ex.text(alias) != cname.as_str() {
                            ex.push(alias, "type", scope);
                        }
                    }
                } else if let Some(alias) = declarator.and_then(c_simple_decl_name) {
                    ex.push(alias, kind, scope);
                    let cname = ex.text(alias).to_string();
                    if kind != "enum" {
                        items(ex, body, Some(cname.as_str()), true);
                    }
                }
                return;
            }
        }
        // `typedef int MyInt;` / `typedef struct Foo Foo;` (no body) → type alias.
        let alias = declarator
            .and_then(c_simple_decl_name)
            .or_else(|| type_node.and_then(|t| t.child_by_field_name("name")));
        if let Some(n) = alias {
            ex.push(n, "type", scope);
        }
    }

    fn c_type_name_node<'t>(name: Node<'t>) -> Option<Node<'t>> {
        match name.kind() {
            "type_identifier" | "identifier" | "namespace_identifier" => Some(name),
            "qualified_identifier" => match name.child_by_field_name("name") {
                Some(n) if n.kind() == "qualified_identifier" => c_type_name_node(n),
                Some(n) => Some(n),
                None => None,
            },
            "template_type" => name.child_by_field_name("name").or_else(|| {
                let mut cur = name.walk();
                let found = name.named_children(&mut cur).find(|c| c.kind() == "type_identifier");
                found
            }),
            _ => Some(name),
        }
    }

    /// Name node of a plain declarator (`Point` in `typedef ... Point;`).
    fn c_simple_decl_name<'t>(declarator: Node<'t>) -> Option<Node<'t>> {
        let mut node = declarator;
        loop {
            match node.kind() {
                "type_identifier" | "identifier" | "field_identifier" => return Some(node),
                "pointer_declarator" | "reference_declarator" | "attributed_declarator" | "parenthesized_declarator"
                | "array_declarator" => {
                    let next = node.child_by_field_name("declarator").or_else(|| {
                        let mut cur = node.walk();
                        let found = node.named_children(&mut cur).find(|c| {
                            matches!(
                                c.kind(),
                                "type_identifier"
                                    | "identifier"
                                    | "pointer_declarator"
                                    | "parenthesized_declarator"
                                    | "array_declarator"
                            )
                        });
                        found
                    });
                    node = next?;
                }
                "qualified_identifier" => {
                    return node.child_by_field_name("name").and_then(c_simple_decl_name);
                }
                _ => return None,
            }
        }
    }

    /// Resolve a (possibly nested) declarator to the declared function name
    /// and, for out-of-line definitions like `Foo::bar`, the qualifying scope.
    fn c_decl_name<'t>(content: &str, declarator: Option<Node<'t>>) -> (Option<Node<'t>>, Option<String>) {
        let Some(mut node) = declarator else { return (None, None) };
        loop {
            match node.kind() {
                "function_declarator" => match node.child_by_field_name("declarator") {
                    Some(n) => node = n,
                    None => return (None, None),
                },
                "pointer_declarator" | "reference_declarator" | "attributed_declarator" | "parenthesized_declarator"
                | "init_declarator" => {
                    let next = node.child_by_field_name("declarator").or_else(|| {
                        let mut cur = node.walk();
                        let found = node.named_children(&mut cur).find(|c| {
                            matches!(
                                c.kind(),
                                "identifier"
                                    | "field_identifier"
                                    | "qualified_identifier"
                                    | "function_declarator"
                                    | "pointer_declarator"
                                    | "reference_declarator"
                                    | "parenthesized_declarator"
                                    | "destructor_name"
                                    | "operator_name"
                                    | "template_function"
                                    | "type_identifier"
                            )
                        });
                        found
                    });
                    match next {
                        Some(n) => node = n,
                        None => return (None, None),
                    }
                }
                "template_function" => return (node.child_by_field_name("name"), None),
                "qualified_identifier" => {
                    let full = node.utf8_text(content.as_bytes()).unwrap_or("");
                    let scope = full.rfind("::").map(|i| full[..i].trim().to_string()).filter(|s| !s.is_empty());
                    let name = match node.child_by_field_name("name") {
                        Some(n) if n.kind() == "qualified_identifier" => c_decl_name(content, Some(n)).0,
                        other => other,
                    };
                    return (name, scope);
                }
                "identifier" | "field_identifier" | "type_identifier" | "destructor_name" | "operator_name" => {
                    return (Some(node), None);
                }
                _ => return (None, None),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Go
// ---------------------------------------------------------------------------

mod go {
    use super::*;

    pub(super) fn walk_root(ex: &mut Extractor, root: Node) {
        for child in named_children_vec(root) {
            if ex.at_limit() {
                return;
            }
            match child.kind() {
                "function_declaration" => {
                    if let Some(n) = child.child_by_field_name("name") {
                        ex.push(n, "function", None);
                    }
                }
                "method_declaration" => {
                    let name = child.child_by_field_name("name");
                    let recv = child
                        .child_by_field_name("receiver")
                        .and_then(|r| go_receiver_type(ex.content, r));
                    if let Some(n) = name {
                        ex.push(n, "method", recv.as_deref());
                    }
                }
                "type_declaration" => {
                    for spec in specs(child) {
                        match spec.kind() {
                            "type_spec" => {
                                let name = spec.child_by_field_name("name");
                                let ty = spec.child_by_field_name("type");
                                let kind = match ty.map(|t| t.kind()) {
                                    Some("struct_type") => "struct",
                                    Some("interface_type") => "interface",
                                    _ => "type",
                                };
                                if let Some(n) = name {
                                    ex.push(n, kind, None);
                                }
                                if let (Some(t), Some(n)) = (ty, name) {
                                    if t.kind() == "interface_type" {
                                        let cname = ex.text(n).to_string();
                                        go_interface_methods(ex, t, Some(cname.as_str()));
                                    }
                                }
                            }
                            "type_alias" => {
                                if let Some(n) = spec.child_by_field_name("name") {
                                    ex.push(n, "type", None);
                                }
                            }
                            _ => {}
                        }
                    }
                }
                "const_declaration" | "var_declaration" => {
                    let is_const = child.kind() == "const_declaration";
                    let kind = if is_const { "const" } else { "static" };
                    for spec in specs(child) {
                        if spec.kind() != "const_spec" && spec.kind() != "var_spec" {
                            continue;
                        }
                        for n in field_children(spec, "name") {
                            ex.push(n, kind, None);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn go_interface_methods(ex: &mut Extractor, iface: Node, container: Option<&str>) {
        for ch in named_children_vec(iface) {
            if ch.kind() == "method_elem" || ch.kind() == "method_spec" {
                if let Some(n) = ch.child_by_field_name("name") {
                    ex.push(n, "method", container);
                }
            }
        }
    }

    /// Flatten (possibly parenthesised) spec lists inside a declaration.
    fn specs<'t>(node: Node<'t>) -> Vec<Node<'t>> {
        fn rec<'t>(node: Node<'t>, out: &mut Vec<Node<'t>>) {
            for ch in named_children_vec(node) {
                match ch.kind() {
                    "const_spec" | "var_spec" | "type_spec" | "type_alias" => out.push(ch),
                    "var_spec_list" | "const_spec_list" | "type_spec_list" => rec(ch, out),
                    _ => {}
                }
            }
        }
        let mut out = Vec::new();
        rec(node, &mut out);
        out
    }

    fn go_receiver_type(content: &str, receiver: Node) -> Option<String> {
        for p in named_children_vec(receiver) {
            let ty = if p.kind() == "parameter_declaration" {
                p.child_by_field_name("type")
            } else {
                Some(p)
            };
            if let Some(t) = ty {
                let name = go_type_name(content, t);
                if !name.is_empty() {
                    return Some(name);
                }
            }
        }
        None
    }

    fn go_type_name(content: &str, node: Node) -> String {
        match node.kind() {
            "pointer_type" => {
                let mut cur = node.walk();
                let child = node.named_children(&mut cur).next();
                child.map(|c| go_type_name(content, c)).unwrap_or_default()
            }
            "generic_type" => node
                .child_by_field_name("type")
                .map(|t| go_type_name(content, t))
                .unwrap_or_default(),
            "qualified_type" => node
                .child_by_field_name("name")
                .and_then(|n| n.utf8_text(content.as_bytes()).ok())
                .unwrap_or("")
                .to_string(),
            _ => node.utf8_text(content.as_bytes()).unwrap_or("").trim().to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::symbols::extract_symbols_detailed;
    use std::path::PathBuf;

    fn names(syms: &[SymbolInfo]) -> Vec<(&str, &str, usize)> {
        syms.iter().map(|s| (s.name.as_str(), s.kind.as_str(), s.line)).collect()
    }

    fn find<'a>(syms: &'a [SymbolInfo], name: &str) -> &'a SymbolInfo {
        syms.iter().find(|s| s.name == name).unwrap_or_else(|| panic!("symbol `{name}` missing: {syms:?}"))
    }

    #[test]
    fn rust_exact_symbols_containers_and_no_comment_or_string_false_positives() {
        let src = r####"// fn fake_in_comment() {}
/* pub struct FakeInBlockComment; */
const MESSAGE: &str = "fn hidden_in_string() {}";
pub const MAX: usize = 10;
pub static mut COUNT: u32 = 0;
macro_rules! shout { () => {} }
pub struct Engine { x: i32 }
pub enum Mode { Fast }
pub union Bits { a: u32 }
pub trait Run {
    fn go(&self);
    fn default_go(&self) {}
}
pub type Alias = usize;
impl Run for Engine {
    fn go(&self) {}
}
impl<T> Container<T> {
    pub fn push(&mut self, item: T) {}
}
mod inner {
    pub fn nested() {}
    mod deeper {
        pub fn deepest() {}
    }
}
pub mod external;
pub enum Shape { Circle { r: f64 } }
"####;
        let syms = extract_symbols_ts(Path::new("src/engine.rs"), src).unwrap();
        assert_eq!(
            names(&syms),
            vec![
                ("MESSAGE", "const", 3),
                ("MAX", "const", 4),
                ("COUNT", "static", 5),
                ("shout", "macro", 6),
                ("Engine", "struct", 7),
                ("Mode", "enum", 8),
                ("Bits", "union", 9),
                ("Run", "trait", 10),
                ("go", "method", 11),
                ("default_go", "method", 12),
                ("Alias", "type", 14),
                ("go", "method", 16),
                ("push", "method", 19),
                ("inner", "module", 21),
                ("nested", "function", 22),
                ("deeper", "module", 23),
                ("deepest", "function", 24),
                ("external", "module", 27),
                ("Shape", "enum", 28),
            ]
        );
        assert_eq!(find(&syms, "Engine").container, None);
        assert_eq!(find(&syms, "go").container.as_deref(), Some("Run"));
        let impl_go = syms.iter().find(|s| s.name == "go" && s.line == 16).unwrap();
        assert_eq!(impl_go.container.as_deref(), Some("Engine"));
        let push = find(&syms, "push");
        assert_eq!(push.container.as_deref(), Some("Container"));
        assert_eq!(find(&syms, "nested").container.as_deref(), Some("inner"));
        assert_eq!(find(&syms, "deeper").container.as_deref(), Some("inner"));
        assert_eq!(find(&syms, "deepest").container.as_deref(), Some("deeper"));
        // Column points at the identifier itself, 1-based.
        assert_eq!(push.line, 19);
        assert_eq!(push.col, "    pub fn ".len() + 1);
        assert!(!syms.iter().any(|s| s.name.contains("fake") || s.name.contains("hidden")));
    }

    #[test]
    fn python_exact_symbols_ignore_docstrings_comments_and_strings() {
        let src = r#""""Module docstring.
def fake_in_docstring():
    pass
"""
# def fake_in_comment():
#     pass

import os

CONSTANT = 42

def top_level(x):
    """def fake_in_function_docstring(): pass"""
    def nested(y):
        return y + 1
    return nested(x)

@decorator
async def decorated(a):
    class Local:
        def local_method(self):
            pass
    return Local()

class Worker:
    """class docstring: def fake():"""

    value = "def hidden_in_string(): pass"

    def __init__(self):
        self.x = 1

    @property
    def name(self):
        return "x"

    class Inner:
        def inner_method(self):
            pass

    async def run(self):
        def helper():
            pass
        return helper()
"#;
        let syms = extract_symbols_ts(Path::new("pkg/worker.py"), src).unwrap();
        assert_eq!(
            names(&syms),
            vec![
                ("top_level", "function", 12),
                ("nested", "function", 14),
                ("decorated", "function", 19),
                ("Local", "class", 20),
                ("local_method", "method", 21),
                ("Worker", "class", 25),
                ("__init__", "method", 30),
                ("name", "method", 34),
                ("Inner", "class", 37),
                ("inner_method", "method", 38),
                ("run", "method", 41),
                ("helper", "function", 42),
            ]
        );
        assert_eq!(find(&syms, "Local").container.as_deref(), Some("decorated"));
        assert_eq!(find(&syms, "local_method").container.as_deref(), Some("Local"));
        assert_eq!(find(&syms, "nested").container.as_deref(), Some("top_level"));
        assert_eq!(find(&syms, "Worker").container, None);
        let init = find(&syms, "__init__");
        assert_eq!(init.container.as_deref(), Some("Worker"));
        assert_eq!(init.col, 9);
        assert_eq!(find(&syms, "run").container.as_deref(), Some("Worker"));
        assert_eq!(find(&syms, "helper").container.as_deref(), Some("run"));
        assert!(!syms.iter().any(|s| s.name.contains("fake") || s.name.contains("hidden") || s.name == "CONSTANT"));
    }

    #[test]
    fn javascript_typescript_tsx_exact_symbols() {
        let js = r#"// function fakeInComment() {}
const msg = "function hiddenInString() {}";
const tpl = `class HiddenInTemplate {}`;
export function makeStore(id) {}
function* gen() { yield 1; }
export const selectItem = (id) => id;
const value = 42;
let mutable = "x";
var legacy = 1;
export class Store {
  constructor(id) { this.id = id; }
  async load(key) {}
  static create() { return new Store(1); }
  handler = (e) => e;
  field = 3;
  "quoted-name"() {}
}
export default class DefaultStore {}
const obj = { method() { return 1; } };
"#;
        let syms = extract_symbols_ts(Path::new("src/store.js"), js).unwrap();
        assert_eq!(
            names(&syms),
            vec![
                ("msg", "const", 2),
                ("tpl", "const", 3),
                ("makeStore", "function", 4),
                ("gen", "function", 5),
                ("selectItem", "function", 6),
                ("value", "const", 7),
                ("mutable", "static", 8),
                ("legacy", "static", 9),
                ("Store", "class", 10),
                ("constructor", "method", 11),
                ("load", "method", 12),
                ("create", "method", 13),
                ("handler", "method", 14),
                ("quoted-name", "method", 16),
                ("DefaultStore", "class", 18),
                ("obj", "const", 19),
            ]
        );
        assert_eq!(find(&syms, "load").container.as_deref(), Some("Store"));
        assert_eq!(find(&syms, "handler").container.as_deref(), Some("Store"));
        assert_eq!(find(&syms, "selectItem").container, None);
        assert!(!syms.iter().any(|s| s.name.contains("fake") || s.name.contains("hidden") || s.name.contains("Hidden")));

        let ts = r#"export interface Options {
  debug?: boolean;
  run(query: string): Promise<void>;
}
export type Id = string | number;
export enum Color { Red, Green }
export abstract class Base {
  abstract draw(): void;
}
namespace Geo {
  export function area(r: number) { return r * r; }
  export const PI = 3.14;
}
declare function externalFn(x: number): void;
declare const GLOBAL_FLAG: boolean;
export namespace Nested {
  export class Point {
    move(dx: number) {}
  }
}
"#;
        let syms = extract_symbols_ts(Path::new("src/types.ts"), ts).unwrap();
        assert_eq!(
            names(&syms),
            vec![
                ("Options", "interface", 1),
                ("run", "method", 3),
                ("Id", "type", 5),
                ("Color", "enum", 6),
                ("Base", "class", 7),
                ("draw", "method", 8),
                ("Geo", "namespace", 10),
                ("area", "function", 11),
                ("PI", "const", 12),
                ("externalFn", "function", 14),
                ("GLOBAL_FLAG", "const", 15),
                ("Nested", "namespace", 16),
                ("Point", "class", 17),
                ("move", "method", 18),
            ]
        );
        assert_eq!(find(&syms, "run").container.as_deref(), Some("Options"));
        assert_eq!(find(&syms, "area").container.as_deref(), Some("Geo"));
        assert_eq!(find(&syms, "move").container.as_deref(), Some("Point"));
        let point = syms.iter().find(|s| s.name == "Point").unwrap();
        assert_eq!(point.container.as_deref(), Some("Nested"));

        let tsx = r#"interface Props { title: string; }
export function Card({ title }: Props) {
  return <div className="card">{title}</div>;
}
export const Badge = ({ label }: { label: string }) => <span>{label}</span>;
export class Panel {
  render() { return <section />; }
}
"#;
        let syms = extract_symbols_ts(Path::new("src/Card.tsx"), tsx).unwrap();
        assert_eq!(
            names(&syms),
            vec![
                ("Props", "interface", 1),
                ("Card", "function", 2),
                ("Badge", "function", 5),
                ("Panel", "class", 6),
                ("render", "method", 7),
            ]
        );
        assert_eq!(find(&syms, "render").container.as_deref(), Some("Panel"));
    }

    #[test]
    fn c_and_cpp_exact_symbols_and_scopes() {
        let c = r#"#include <stdio.h>
#define MAX_LEN 10
#define SQUARE(x) ((x) * (x))
// int fake_comment(void) { return 0; }
const char *msg = "int fake_string(void) {}";

struct Point {
    int x;
    int y;
};

typedef struct {
    float x;
    float y;
} Vec2;

typedef struct Node {
    int value;
    struct Node *next;
} Node;

typedef int MyInt;
enum Color { RED, GREEN };
union Value { int i; float f; };

int add(int a, int b) {
    return a + b;
}

int *make_ptr(void) {
    static int v = 1;
    return &v;
}

static int helper(int x) { return x + 1; }
int compute_total(int a, int b);
int (*callback)(int) = 0;
"#;
        let syms = extract_symbols_ts(Path::new("src/point.c"), c).unwrap();
        assert_eq!(
            names(&syms),
            vec![
                ("MAX_LEN", "macro", 2),
                ("SQUARE", "macro", 3),
                ("Point", "struct", 7),
                ("Vec2", "struct", 15),
                ("Node", "struct", 17),
                ("MyInt", "type", 22),
                ("Color", "enum", 23),
                ("Value", "union", 24),
                ("add", "function", 26),
                ("make_ptr", "function", 30),
                ("helper", "function", 35),
            ]
        );
        assert!(find(&syms, "add").container.is_none());
        assert!(!syms.iter().any(|s| s.name.contains("fake") || s.name == "compute_total" || s.name == "callback"));

        let cpp = r#"#include <string>
#define PI 3.14
// class FakeInComment {};
static const char *s = "class FakeInString {};";

namespace math {
int add(int a, int b) { return a + b; }
struct Pair {
    int a;
    int b;
    int sum() const { return a + b; }
    void reset();
};
}

class Shape {
public:
    Shape() {}
    ~Shape() {}
    double area() const { return 0.0; }
    void draw();
    class Inner {
    public:
        void ping() {}
    };
};

int Shape::area_impl() const { return 1; }
void helper_free() {}

enum class Mode : int { Fast, Slow };
using Real = double;
template <typename T>
T maximum(T a, T b) { return a > b ? a : b; }
template <typename T>
struct Box {
    T value;
    T get() const { return value; }
};
"#;
        let syms = extract_symbols_ts(Path::new("src/shape.cpp"), cpp).unwrap();
        let got = names(&syms);
        assert!(got.contains(&("PI", "macro", 2)), "{got:?}");
        assert!(got.contains(&("math", "namespace", 6)), "{got:?}");
        assert!(got.contains(&("add", "function", 7)), "{got:?}");
        assert!(got.contains(&("Pair", "struct", 8)), "{got:?}");
        assert!(got.contains(&("sum", "method", 11)), "{got:?}");
        assert!(got.contains(&("Shape", "class", 16)), "{got:?}");
        assert!(got.contains(&("Shape", "method", 18)), "{got:?}");
        assert!(got.contains(&("~Shape", "method", 19)), "{got:?}");
        assert!(got.contains(&("area", "method", 20)), "{got:?}");
        assert!(got.contains(&("Inner", "class", 22)), "{got:?}");
        assert!(got.contains(&("ping", "method", 24)), "{got:?}");
        assert!(got.contains(&("area_impl", "method", 28)), "{got:?}");
        assert!(got.contains(&("helper_free", "function", 29)), "{got:?}");
        assert!(got.contains(&("Mode", "enum", 31)), "{got:?}");
        assert!(got.contains(&("Real", "type", 32)), "{got:?}");
        assert!(got.contains(&("maximum", "function", 34)), "{got:?}");
        assert!(got.contains(&("Box", "struct", 36)), "{got:?}");
        assert!(got.contains(&("get", "method", 38)), "{got:?}");
        assert_eq!(find(&syms, "add").container.as_deref(), Some("math"));
        assert_eq!(find(&syms, "sum").container.as_deref(), Some("Pair"));
        let area = find(&syms, "area");
        assert_eq!(area.container.as_deref(), Some("Shape"));
        assert_eq!(find(&syms, "ping").container.as_deref(), Some("Inner"));
        assert_eq!(find(&syms, "get").container.as_deref(), Some("Box"));
        let area_impl = syms.iter().find(|s| s.line == 28).unwrap();
        assert_eq!(area_impl.name, "area_impl");
        assert_eq!(area_impl.kind, "method");
        assert_eq!(area_impl.container.as_deref(), Some("Shape"));
        // Draw() is only declared (no body) → not reported.
        assert!(!syms.iter().any(|s| s.name == "draw"));
        // reset() is declared in Pair without a body → not reported.
        assert!(!syms.iter().any(|s| s.name == "reset"));
        assert!(!syms.iter().any(|s| s.name.contains("Fake")));
    }

    #[test]
    fn go_exact_symbols_and_receiver_containers() {
        let src = r#"package main

// func fakeInComment() {}
const msg = "func hiddenInString() {}"

import "fmt"

const MaxRetries = 3
var globalCount = 0

type Config struct {
    Name string
}

type Runner interface {
    Run() error
    Stop()
}

type MyInt int
type Alias = string

type (
    Grouped struct{}
    Other interface{ Ping() }
)

func main() {
    fmt.Println(msg)
}

func (s *Server) Handle(req string) error {
    helper := func() {}
    _ = helper
    return nil
}

func (s Server) Name() string { return "" }

func (g *Generic[T]) Push(v T) {}

func helper() {}
"#;
        let syms = extract_symbols_ts(Path::new("main.go"), src).unwrap();
        assert_eq!(
            names(&syms),
            vec![
                ("msg", "const", 4),
                ("MaxRetries", "const", 8),
                ("globalCount", "static", 9),
                ("Config", "struct", 11),
                ("Runner", "interface", 15),
                ("Run", "method", 16),
                ("Stop", "method", 17),
                ("MyInt", "type", 20),
                ("Alias", "type", 21),
                ("Grouped", "struct", 24),
                ("Other", "interface", 25),
                ("Ping", "method", 25),
                ("main", "function", 28),
                ("Handle", "method", 32),
                ("Name", "method", 38),
                ("Push", "method", 40),
                ("helper", "function", 42),
            ]
        );
        assert_eq!(find(&syms, "Handle").container.as_deref(), Some("Server"));
        assert_eq!(find(&syms, "Name").container.as_deref(), Some("Server"));
        let push = find(&syms, "Push");
        assert_eq!(push.container.as_deref(), Some("Generic"));
        assert_eq!(find(&syms, "Run").container.as_deref(), Some("Runner"));
        assert_eq!(find(&syms, "Ping").container.as_deref(), Some("Other"));
        assert_eq!(find(&syms, "main").container, None);
        assert!(!syms.iter().any(|s| s.name.contains("fake") || s.name.contains("hidden")));
    }

    #[test]
    fn char_columns_are_counted_in_characters_not_bytes() {
        // The block comment before `function` contains a 4-byte emoji, so the
        // byte column of `foo` differs from its character column.
        let src = "/* 😀 */ function foo() {}\n";
        let syms = extract_symbols_ts(Path::new("a.js"), src).unwrap();
        assert_eq!(syms.len(), 1);
        assert_eq!(syms[0].name, "foo");
        assert_eq!(syms[0].line, 1);
        assert_eq!(syms[0].col, "/* 😀 */ function ".chars().count() + 1);
        // Sanity: byte column would have been larger.
        assert!(syms[0].col < "/* 😀 */ function ".len() + 1);
    }

    #[test]
    fn invalid_syntax_and_empty_input_never_panic() {
        let cases: &[(&str, &str)] = &[
            ("broken.rs", "fn broken( { struct ??? impl <<<"),
            ("broken.py", "class :\n    def ((((:\n  pass\n\tdef x("),
            ("broken.ts", "export class {{{ interface <<< const = ;"),
            ("broken.c", "int main( { struct { ; } } }"),
            ("broken.cpp", "template <class T> class : public { void ::() {{"),
            ("broken.go", "func (s * ) Handle( { type interface"),
            ("empty.rs", ""),
            ("empty.py", ""),
            ("empty.js", ""),
            ("empty.tsx", ""),
            ("empty.c", ""),
            ("empty.cpp", ""),
            ("empty.go", ""),
            ("only_comments.rs", "// fn nothing() {}\n/* struct Nothing; */\n"),
            ("only_comments.py", "# def nothing(): pass\n\"\"\"def nothing(): pass\"\"\"\n"),
            ("only_comments.js", "// function nothing() {}\n/* class Nothing {} */\n"),
            ("only_comments.go", "// func nothing() {}\n/* type Nothing struct{} */\n"),
        ];
        for (name, src) in cases {
            let syms = extract_symbols_ts(Path::new(name), src);
            assert!(syms.is_some(), "{name}: expected Some (grammar exists)");
            let syms = syms.unwrap();
            if name.starts_with("only_comments") {
                assert!(syms.is_empty(), "{name}: comments must not produce symbols: {syms:?}");
            }
        }
        // A broken file still yields the declarations that did parse.
        let partial = extract_symbols_ts(Path::new("partial.rs"), "pub fn before() {}\nfn broken( {\npub struct After;\n").unwrap();
        assert!(partial.iter().any(|s| s.name == "before"));
    }

    #[test]
    fn unsupported_languages_return_none_for_regex_fallback() {
        for name in ["Main.java", "Program.cs", "app.rb", "index.php", "notes.txt", "Makefile", "data.json"] {
            assert!(extract_symbols_ts(Path::new(name), "class X {}").is_none(), "{name}");
        }
        // The public extractor falls back to regex for Java and still works.
        let java = "public class Service {\n    public static void main(String[] args) {\n    }\n}\n";
        let syms = extract_symbols_detailed(Path::new("Service.java"), java);
        assert!(syms.iter().any(|s| s.name == "Service" && s.kind == "class" && s.line == 1));
        assert!(syms.iter().any(|s| s.name == "main" && s.kind == "method" && s.line == 2));
        assert!(syms.iter().all(|s| s.container.is_none()));
        // Regex fallback directly (for comparison / fallback tests).
        let regex = crate::symbols::extract_symbols_regex(Path::new("Service.java"), java);
        assert_eq!(regex.len(), 2);
        // Unknown extension → no symbols.
        assert!(extract_symbols_detailed(Path::new("notes.txt"), "fn main() {}").is_empty());
    }

    #[test]
    fn results_are_sorted_by_line_and_col_and_capped() {
        // Declarations on one line are ordered by column.
        let one_line = "class A {} function b() {} const c = 1;";
        let syms = extract_symbols_ts(Path::new("one.js"), one_line).unwrap();
        assert_eq!(names(&syms), vec![("A", "class", 1), ("b", "function", 1), ("c", "const", 1)]);
        assert!(syms.windows(2).all(|w| (w[0].line, w[0].col) <= (w[1].line, w[1].col)));
        assert!(syms[0].col < syms[1].col && syms[1].col < syms[2].col);

        // More than MAX_SYMBOLS_PER_FILE declarations are capped and sorted.
        let mut big = String::new();
        for i in 0..(MAX_SYMBOLS_PER_FILE + 120) {
            big.push_str(&format!("pub fn f{i:04}() {{}}\n"));
        }
        let start = std::time::Instant::now();
        let syms = extract_symbols_ts(Path::new("big.rs"), &big).unwrap();
        let elapsed = start.elapsed();
        assert_eq!(syms.len(), MAX_SYMBOLS_PER_FILE);
        assert_eq!(syms[0].name, "f0000");
        assert_eq!(syms[0].line, 1);
        assert_eq!(syms[MAX_SYMBOLS_PER_FILE - 1].line, MAX_SYMBOLS_PER_FILE);
        eprintln!("tree-sitter rust: {} lines parsed in {elapsed:?}", MAX_SYMBOLS_PER_FILE + 120);
        let all = crate::symbols::extract_symbols_detailed(Path::new("big.rs"), &big);
        assert_eq!(all.len(), MAX_SYMBOLS_PER_FILE);
    }

    #[test]
    fn symbol_index_build_search_and_update_keep_containers() {
        let dir: PathBuf = std::env::temp_dir().join(format!(
            "tessera_ts_symbols_{}_{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("src/engine.rs"),
            "pub struct Engine;\nimpl Engine {\n    pub fn start(&self) {}\n}\n",
        )
        .unwrap();
        std::fs::write(dir.join("src/Main.java"), "public class Main {\n    public void run() {\n    }\n}\n").unwrap();
        let mut idx = crate::symbols::SymbolIndex::build(&dir);
        assert_eq!(idx.file_count(), 2);
        let hit = idx.search("start", 5);
        assert_eq!(hit[0].name, "start");
        assert_eq!(hit[0].kind, "method");
        assert_eq!(hit[0].path, "src/engine.rs");
        assert_eq!(hit[0].container.as_deref(), Some("Engine"));
        assert_eq!(hit[0].line, 3);
        assert_eq!(hit[0].col, 12);
        let java = idx.search("run", 5);
        assert_eq!(java[0].name, "run");
        assert_eq!(java[0].kind, "method");
        assert_eq!(java[0].container, None);
        // Serialized JSON omits `container` when absent and includes it otherwise.
        let method_json = serde_json::to_value(&hit[0]).unwrap();
        assert_eq!(method_json["container"], "Engine");
        let java_json = serde_json::to_value(&java[0]).unwrap();
        assert!(java_json.get("container").is_none(), "{java_json}");
        // Incremental update re-parses via tree-sitter.
        idx.update_file("src/engine.rs", "impl Engine {\n    pub fn restart(&self) {}\n}\npub const VERSION: u32 = 1;\n");
        assert!(!idx.search("start", 5).iter().any(|s| s.name == "start"));
        let restarted = idx.search("restart", 5);
        assert_eq!(restarted[0].name, "restart");
        assert_eq!(restarted[0].container.as_deref(), Some("Engine"));
        assert_eq!(restarted[0].line, 2);
        let version = idx.search("VERSION", 5);
        assert_eq!(version[0].kind, "const");
        assert_eq!(version[0].container, None);
        // refresh_file re-reads from disk (watcher path).
        std::fs::write(
            dir.join("src/engine.rs"),
            "impl Engine {\n    pub fn restart(&self) {}\n}\npub const VERSION: u32 = 1;\n",
        )
        .unwrap();
        idx.refresh_file("src/engine.rs");
        assert_eq!(idx.search("restart", 5)[0].container.as_deref(), Some("Engine"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
