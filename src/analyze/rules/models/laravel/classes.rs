//! The PHP declarations of a framework checkout the Laravel importer reads:
//! per class-like its parent, traits, docblock generics, public methods
//! with their return types, and property defaults.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use tree_sitter::Node;

use crate::extraction::create_parser;
use crate::types::Language;

/// One class, trait or interface.
#[derive(Debug, Default)]
pub(super) struct Class {
    pub is_trait: bool,
    /// Qualified, no leading `\`.
    pub parent: Option<String>,
    /// Qualified, in `use` order.
    pub traits: Vec<String>,
    /// `@template` parameters of its docblock.
    pub templates: Vec<String>,
    /// `@extends Parent<args>`.
    pub extends_args: Vec<String>,
    /// `@use Trait<args>`, by the trait's qualified name.
    pub use_args: HashMap<String, Vec<String>>,
    pub methods: Vec<Method>,
    pub properties: HashMap<String, Property>,
    pub names: Names,
}

impl Class {
    pub fn method(&self, name: &str) -> Option<&Method> {
        self.methods.iter().find(|method| method.name == name)
    }
}

#[derive(Debug, Default, Clone)]
pub(super) struct Property {
    /// The `@var` type, else the declared one.
    pub ty: Option<String>,
    /// The default value as written.
    pub default: Option<String>,
}

#[derive(Debug, Default)]
pub(super) struct Method {
    pub name: String,
    pub public: bool,
    pub is_static: bool,
    /// The docblock's `@return` type, else the declared one.
    pub returns: Option<String>,
    /// Parameter defaults as written, by name without `$` (`None`: none).
    pub defaults: HashMap<String, Option<String>>,
    /// The body's text.
    pub body: String,
}

/// What a file's names mean.
#[derive(Debug, Default, Clone)]
pub(super) struct Names {
    pub namespace: String,
    /// Local name (lowercase) → qualified name.
    pub imports: HashMap<String, String>,
}

impl Names {
    /// The qualified name `written` denotes (no leading `\`).
    pub fn qualify(&self, written: &str) -> String {
        if let Some(absolute) = written.strip_prefix('\\') {
            return absolute.to_string();
        }
        let (first, rest) = written.split_once('\\').unwrap_or((written, ""));
        match self.imports.get(&first.to_ascii_lowercase()) {
            Some(imported) if rest.is_empty() => imported.clone(),
            Some(imported) => format!("{imported}\\{rest}"),
            None if self.namespace.is_empty() => written.to_string(),
            None => format!("{}\\{written}", self.namespace),
        }
    }
}

fn text<'s>(node: Node<'_>, source: &'s str) -> &'s str {
    node.utf8_text(source.as_bytes()).unwrap_or("")
}

fn php_files(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|ext| ext == "php") {
                out.push(path);
            }
        }
    }
    out.sort();
    Ok(out)
}

/// Every class-like under `dir`, by qualified name.
pub(super) fn read_classes(dir: &Path) -> std::io::Result<HashMap<String, Class>> {
    let mut classes = HashMap::new();
    let mut parser = create_parser(Language::Php).expect("the PHP grammar is built in");
    for path in php_files(dir)? {
        let source = std::fs::read_to_string(&path)?;
        let Some(tree) = parser.parse(&source, None) else {
            continue;
        };
        let mut names = Names::default();
        let mut found = Vec::new();
        let root = tree.root_node();
        let mut cursor = root.walk();
        let mut doc = "";
        for node in root.named_children(&mut cursor) {
            match node.kind() {
                "comment" => {
                    let comment = text(node, &source);
                    doc = if comment.starts_with("/**") {
                        comment
                    } else {
                        ""
                    };
                    continue;
                }
                "namespace_definition" => {
                    if let Some(name) = node.child_by_field_name("name") {
                        names.namespace = text(name, &source).to_string();
                    }
                }
                "namespace_use_declaration" => read_imports(text(node, &source), &mut names),
                "class_declaration" | "trait_declaration" | "interface_declaration" => {
                    found.push((node, doc));
                }
                _ => {}
            }
            doc = "";
        }
        for (node, doc) in found {
            let Some(name) = node.child_by_field_name("name") else {
                continue;
            };
            let qualified = names.qualify(text(name, &source));
            let class = read_class(node, doc, &source, &names);
            classes.insert(qualified, class);
        }
    }
    Ok(classes)
}

/// `use A\B, C\D as E;` (also grouped `use A\{B, C};`).
fn read_imports(declaration: &str, names: &mut Names) {
    let body = declaration
        .trim()
        .trim_start_matches("use")
        .trim_end_matches(';')
        .trim();
    if body.starts_with("function ") || body.starts_with("const ") {
        return;
    }
    let (prefix, list) = match body.split_once('{') {
        Some((prefix, list)) => (prefix.trim(), list.trim_end_matches('}')),
        None => ("", body),
    };
    for clause in list.split(',') {
        let clause = clause.trim();
        if clause.is_empty() {
            continue;
        }
        let (path, alias) = match clause.split_once(" as ") {
            Some((path, alias)) => (path.trim(), alias.trim()),
            None => (clause, clause.rsplit('\\').next().unwrap_or(clause)),
        };
        let path = format!("{prefix}{path}");
        names.imports.insert(
            alias.to_ascii_lowercase(),
            path.trim_start_matches('\\').to_string(),
        );
    }
}

static TEMPLATE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"@template(?:-covariant)?\s+(\w+)").expect("valid regex"));
static GENERIC_TAG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"@(extends|use)\s+(\\?[\w\\]+)<").expect("valid regex"));
static VAR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"@var\s+(\S+)").expect("valid regex"));

/// The `<...>` arguments starting at `open` (just past the `<`).
fn generic_args(text: &str) -> Vec<String> {
    let mut depth = 1;
    for (at, ch) in text.char_indices() {
        match ch {
            '<' | '(' | '{' | '[' => depth += 1,
            '>' | ')' | '}' | ']' => {
                depth -= 1;
                if depth == 0 {
                    return super::types::split_top(&text[..at], ',')
                        .into_iter()
                        .map(|arg| arg.trim().to_string())
                        .collect();
                }
            }
            _ => {}
        }
    }
    Vec::new()
}

fn read_class(node: Node<'_>, doc: &str, source: &str, names: &Names) -> Class {
    let mut class = Class {
        is_trait: node.kind() == "trait_declaration",
        names: names.clone(),
        templates: TEMPLATE_RE
            .captures_iter(doc)
            .map(|c| c[1].to_string())
            .collect(),
        ..Default::default()
    };
    for tag in GENERIC_TAG_RE.captures_iter(doc) {
        if &tag[1] == "extends" {
            let rest = &doc[tag.get(0).map_or(0, |m| m.end())..];
            class.extends_args = generic_args(rest);
        }
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if child.kind() == "base_clause" {
            let mut inner = child.walk();
            let parent = child
                .named_children(&mut inner)
                .find(|n| matches!(n.kind(), "name" | "qualified_name"));
            if let Some(parent) = parent {
                class.parent = Some(names.qualify(text(parent, source)));
            }
        }
    }
    let Some(body) = node.child_by_field_name("body") else {
        return class;
    };
    let mut cursor = body.walk();
    let mut doc = "";
    for member in body.named_children(&mut cursor) {
        match member.kind() {
            "comment" => {
                let comment = text(member, source);
                if comment.starts_with("/**") {
                    doc = comment;
                    read_use_args(comment, names, &mut class.use_args);
                }
                continue;
            }
            "use_declaration" => {
                let mut inner = member.walk();
                for used in member.named_children(&mut inner) {
                    if matches!(used.kind(), "name" | "qualified_name") {
                        class.traits.push(names.qualify(text(used, source)));
                    }
                }
            }
            "method_declaration" => class.methods.push(read_method(member, doc, source)),
            "property_declaration" => read_properties(member, doc, source, &mut class.properties),
            _ => {}
        }
        doc = "";
    }
    class
}

/// `/** @use Trait<args> */` before a trait `use`.
fn read_use_args(doc: &str, names: &Names, out: &mut HashMap<String, Vec<String>>) {
    for tag in GENERIC_TAG_RE.captures_iter(doc) {
        if &tag[1] == "use" {
            let rest = &doc[tag.get(0).map_or(0, |m| m.end())..];
            out.insert(names.qualify(&tag[2]), generic_args(rest));
        }
    }
}

fn read_properties(node: Node<'_>, doc: &str, source: &str, out: &mut HashMap<String, Property>) {
    let declared = node
        .child_by_field_name("type")
        .map(|ty| text(ty, source).to_string());
    let ty = VAR_RE.captures(doc).map(|c| c[1].to_string()).or(declared);
    let mut cursor = node.walk();
    for element in node.named_children(&mut cursor) {
        if element.kind() != "property_element" {
            continue;
        }
        let element_text = text(element, source);
        let (name, default) = match element_text.split_once('=') {
            Some((name, default)) => (name, Some(default.trim().to_string())),
            None => (element_text, None),
        };
        out.insert(
            name.trim().trim_start_matches('$').to_string(),
            Property {
                ty: ty.clone(),
                default,
            },
        );
    }
}

fn read_method(node: Node<'_>, doc: &str, source: &str) -> Method {
    let mut method = Method {
        name: node
            .child_by_field_name("name")
            .map(|name| text(name, source).to_string())
            .unwrap_or_default(),
        public: true,
        returns: doc_return(doc).or_else(|| {
            node.child_by_field_name("return_type")
                .map(|ty| text(ty, source).to_string())
        }),
        body: node
            .child_by_field_name("body")
            .map(|body| text(body, source).to_string())
            .unwrap_or_default(),
        ..Default::default()
    };
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        match child.kind() {
            "visibility_modifier" => method.public = text(child, source) == "public",
            "static_modifier" => method.is_static = true,
            _ => {}
        }
    }
    if let Some(parameters) = node.child_by_field_name("parameters") {
        let mut cursor = parameters.walk();
        for parameter in parameters.named_children(&mut cursor) {
            let Some(name) = parameter.child_by_field_name("name") else {
                continue;
            };
            method.defaults.insert(
                text(name, source).trim_start_matches('$').to_string(),
                parameter
                    .child_by_field_name("default_value")
                    .map(|value| text(value, source).to_string()),
            );
        }
    }
    method
}

/// The type of a docblock's `@return` (it may span lines; a description
/// follows the first space outside brackets).
fn doc_return(doc: &str) -> Option<String> {
    let at = doc.find("@return")?;
    let mut ty = String::new();
    let mut depth = 0i32;
    for line in doc[at + "@return".len()..].lines() {
        let line = line.trim().trim_start_matches('*').trim();
        if !ty.is_empty() && (line.starts_with('@') || line.is_empty() || line == "/") {
            break;
        }
        for ch in line.chars() {
            match ch {
                '<' | '(' | '{' | '[' => depth += 1,
                '>' | ')' | '}' | ']' => depth -= 1,
                _ => {}
            }
            if ch.is_whitespace()
                && depth <= 0
                && !ty.is_empty()
                && !ty.ends_with([':', '?', '|', ','])
            {
                return Some(ty);
            }
            if ch == '*' && depth <= 0 {
                return (!ty.is_empty()).then_some(ty);
            }
            if !(ch.is_whitespace() && ty.is_empty()) {
                ty.push(ch);
            }
        }
        if depth <= 0 && !ty.is_empty() {
            return Some(ty);
        }
        ty.push(' ');
    }
    let ty = ty.trim().to_string();
    (!ty.is_empty()).then_some(ty)
}
