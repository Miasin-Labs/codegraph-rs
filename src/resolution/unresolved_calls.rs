//! The calls resolution left without a target, read back for the call-graph
//! tools: where the graph is blind. Each one is `external` when the name it
//! hangs on is not the project's — its qualifier is a PHP class or an import
//! the project does not define (`Auth::user` after `use
//! Illuminate\Support\Facades\Auth`, `axios.get`, `std::fs::write`), or
//! nothing in the project bears the called name (`response()`,
//! `.findOrFail`) — so it cannot run project code. Otherwise it is
//! `unknown`: the project defines that name, and the call may run code the
//! graph does not show. Classified at query time from the index: the
//! qualifier's and the called name's definitions and the caller file's
//! `import` nodes, each looked up once per query.

use std::collections::{HashMap, HashSet};

use super::call_target::share_runtime;
use super::import_resolver::extract_import_mappings;
use super::name_matcher::rust_use_leaves;
use crate::codegraph::CodeGraph;
use crate::error::Result;
use crate::types::{EdgeKind, Language, Node, NodeKind, UnresolvedReference};

/// The unresolved calls of one definition with the same name, merged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnresolvedCall {
    /// The node id of the definition making the calls.
    pub source: String,
    /// As written (`Auth::user`, `response().json`); a method whose
    /// receiver extraction dropped is `.name`.
    pub name: String,
    /// Where, ascending.
    pub lines: Vec<u32>,
    pub external: bool,
}

/// The unresolved calls and instantiations made inside `sources` (node
/// ids), one entry per definition and name: `unknown` ones first (they may
/// hide project code), then by first line.
pub fn unresolved_calls(cg: &CodeGraph, sources: &[String]) -> Result<Vec<UnresolvedCall>> {
    let mut classifier = Classifier::new(cg);
    let mut calls: Vec<UnresolvedCall> = Vec::new();
    let mut index: HashMap<(String, String), usize> = HashMap::new();
    for reference in cg.get_unresolved_calls_from(sources)? {
        let name = written_name(&reference);
        match index.get(&(reference.from_node_id.clone(), name.clone())) {
            Some(&at) => {
                if !calls[at].lines.contains(&reference.line) {
                    calls[at].lines.push(reference.line);
                }
            }
            None => {
                index.insert((reference.from_node_id.clone(), name.clone()), calls.len());
                calls.push(UnresolvedCall {
                    source: reference.from_node_id.clone(),
                    name,
                    lines: vec![reference.line],
                    external: classifier.is_external(&reference)?,
                });
            }
        }
    }
    for call in &mut calls {
        call.lines.sort_unstable();
    }
    calls.sort_by_key(|call| (call.external, call.lines[0]));
    Ok(calls)
}

/// An unresolved call elsewhere that names a definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnresolvedSite {
    /// As written.
    pub name: String,
    pub file: String,
    pub line: u32,
}

/// The unresolved calls in the project that call `target`'s name and could
/// run it: same runtime, not `external`. `sites` keeps the first
/// `max_sites`, those that name `target`'s container (`(new
/// CreateAddress)->execute` for `CreateAddress::execute`) first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PossibleCallers {
    pub count: usize,
    pub sites: Vec<UnresolvedSite>,
}

pub fn possible_callers(
    cg: &CodeGraph,
    target: &Node,
    max_sites: usize,
) -> Result<PossibleCallers> {
    let mut classifier = Classifier::new(cg);
    let mut sites = Vec::new();
    for reference in cg.get_unresolved_calls_named(&called_as(target))? {
        let language = reference.language.unwrap_or(Language::Unknown);
        if share_runtime(language, target.language) && !classifier.is_external(&reference)? {
            sites.push(UnresolvedSite {
                name: written_name(&reference),
                file: reference.file_path.clone().unwrap_or_default(),
                line: reference.line,
            });
        }
    }
    let count = sites.len();
    if let Some((container, _)) = target.qualified_name.rsplit_once("::") {
        sites.sort_by_key(|site| !names_word(&site.name, container));
    }
    sites.truncate(max_sites);
    Ok(PossibleCallers { count, sites })
}

/// Whether `word` occurs in `text` as a whole identifier.
fn names_word(text: &str, word: &str) -> bool {
    let identifier = |c: char| c.is_alphanumeric() || c == '_';
    text.match_indices(word).any(|(at, _)| {
        !text[..at].ends_with(identifier) && !text[at + word.len()..].starts_with(identifier)
    })
}

/// The name calls of `target` are written with: a Laravel local scope
/// `scopeByReps` is called `byReps`.
fn called_as(target: &Node) -> String {
    let scope = (target.language == Language::Php && target.kind == NodeKind::Method)
        .then(|| target.name.strip_prefix("scope"))
        .flatten()
        .filter(|rest| rest.starts_with(|c: char| c.is_ascii_uppercase()));
    match scope {
        Some(rest) => rest[..1].to_ascii_lowercase() + &rest[1..],
        None => target.name.clone(),
    }
}

fn receiver_dropped(reference: &UnresolvedReference) -> bool {
    reference
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.get("receiverDropped"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

fn written_name(reference: &UnresolvedReference) -> String {
    if receiver_dropped(reference) {
        return format!(".{}", reference.reference_name);
    }
    compact(
        &reference.reference_name,
        reference.language == Some(Language::Php),
    )
}

/// `name` with its arguments elided (`(..)`, `[..]`) and its whitespace
/// gone (one space between words); PHP's member calls written `->`
/// throughout (the extractor joins the last one with `.`). A leading
/// parenthesized receiver is kept: `(new CreateTask)->execute`.
fn compact(name: &str, php: bool) -> String {
    if let Some(close) = name.starts_with('(').then(|| closing_paren(name)).flatten() {
        return format!(
            "({}){}",
            compact(&name[1..close], php),
            compact(&name[close + 1..], php)
        );
    }
    let mut out = String::with_capacity(name.len());
    let mut depth = 0usize;
    let mut has_args = false;
    let mut space = false;
    for c in name.chars() {
        match c {
            '(' | '[' => {
                if depth == 0 {
                    out.push(c);
                    has_args = false;
                } else {
                    has_args = true;
                }
                depth += 1;
            }
            ')' | ']' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    if has_args {
                        out.push_str("..");
                    }
                    out.push(c);
                }
            }
            _ if depth > 0 => has_args |= !c.is_whitespace(),
            _ if c.is_whitespace() => space = true,
            '.' if php => out.push_str("->"),
            _ => {
                let word = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
                if space && word(c) && out.ends_with(word) {
                    out.push(' ');
                }
                out.push(c);
            }
        }
        space &= c.is_whitespace();
    }
    out
}

/// The byte index of the `)` closing the `(` that starts `text`.
fn closing_paren(text: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (at, c) in text.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(at);
                }
            }
            _ => {}
        }
    }
    None
}

/// A reference name split at its top-level separators (`::`, `.`, `->`,
/// never inside parentheses or brackets): the qualifier's first segment
/// and the name called last, its arguments cut.
#[derive(Debug, PartialEq, Eq)]
struct Written<'a> {
    /// The first segment and the separator after it.
    root: Option<(&'a str, &'a str)>,
    /// The separator before the called name.
    last: Option<&'a str>,
    called: &'a str,
}

fn split_written(name: &str) -> Written<'_> {
    let bytes = name.as_bytes();
    let mut depth = 0usize;
    let mut first: Option<(usize, usize)> = None;
    let mut last: Option<(usize, usize)> = None;
    let mut at = 0;
    while at < bytes.len() {
        let width = match bytes[at] {
            b'(' | b'[' | b'{' => {
                depth += 1;
                0
            }
            b')' | b']' | b'}' => {
                depth = depth.saturating_sub(1);
                0
            }
            _ if depth > 0 => 0,
            b'.' => 1,
            b':' if bytes.get(at + 1) == Some(&b':') && bytes.get(at + 2) != Some(&b'<') => 2,
            b'-' if bytes.get(at + 1) == Some(&b'>') => 2,
            _ => 0,
        };
        if width > 0 {
            first.get_or_insert((at, at + width));
            last = Some((at, at + width));
            at += width;
        } else {
            at += 1;
        }
    }
    let tail = &name[last.map_or(0, |(_, end)| end)..];
    let called = tail.split(['(', '[']).next().unwrap_or(tail);
    let called = called.split("::<").next().unwrap_or(called).trim();
    Written {
        root: first.map(|(start, end)| (&name[..start], &name[start..end])),
        last: last.map(|(start, end)| &name[start..end]),
        called,
    }
}

/// Kinds that name nothing a call can run: bindings, documents, places.
fn is_binding_or_place(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::File
            | NodeKind::Import
            | NodeKind::Export
            | NodeKind::Section
            | NodeKind::Route
            | NodeKind::StringLiteral
            | NodeKind::Parameter
    )
}

/// How a call names what it runs.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    /// `x.m()`, `x->m()`, a dropped receiver.
    Member,
    /// `T::m()`.
    Scoped,
    /// `f()`.
    Bare,
    /// `new C()`.
    Instantiation,
}

/// Whether a definition of `kind` can be what a call of `shape` in
/// `language` runs. PHP and Java never call a value by name, and a PHP
/// call runs a method when it has a receiver or a class, else a function;
/// a Rust member call runs a method; elsewhere a member call may also run
/// a function or a function-valued property.
fn is_callable_in(kind: NodeKind, language: Language, shape: Shape) -> bool {
    let value = matches!(
        kind,
        NodeKind::Field | NodeKind::Property | NodeKind::Constant | NodeKind::Variable
    );
    match (shape, language) {
        (Shape::Member, Language::Rust | Language::Php | Language::Java)
        | (Shape::Scoped, Language::Php) => kind == NodeKind::Method,
        (Shape::Bare, Language::Php) => kind == NodeKind::Function,
        (Shape::Member, _) => matches!(kind, NodeKind::Method | NodeKind::Function) || value,
        _ => {
            !is_binding_or_place(kind)
                && kind != NodeKind::Namespace
                && !(matches!(language, Language::Php | Language::Java) && value)
        }
    }
}

fn is_php_class_like(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Class | NodeKind::Interface | NodeKind::Trait | NodeKind::Enum
    )
}

/// Roots that name the current object, type or module — never foreign.
const SELF_ROOTS: &[&str] = &["this", "self", "static", "parent", "Self", "crate", "super"];

/// Rust crates every crate can name without a `use`.
const RUST_EXTERN_PRELUDE: &[&str] = &["std", "core", "alloc"];

/// Per-query caches: definitions by name, bound import names by file.
struct Classifier<'a> {
    cg: &'a CodeGraph,
    definitions: HashMap<String, Vec<(NodeKind, Language)>>,
    imports: HashMap<String, HashSet<String>>,
}

impl<'a> Classifier<'a> {
    fn new(cg: &'a CodeGraph) -> Self {
        Self {
            cg,
            definitions: HashMap::new(),
            imports: HashMap::new(),
        }
    }

    fn is_external(&mut self, reference: &UnresolvedReference) -> Result<bool> {
        let language = reference.language.unwrap_or(Language::Unknown);
        let written = split_written(&reference.reference_name);
        if !receiver_dropped(reference) {
            if let Some((root, separator)) = written.root {
                let file = reference.file_path.as_deref().unwrap_or("");
                if self.is_foreign_root(root, separator, language, file)? {
                    return Ok(true);
                }
            }
        }
        let called = match language {
            Language::Php => written.called.rsplit('\\').next().unwrap_or(written.called),
            _ => written.called,
        };
        if called.is_empty() || (language == Language::Php && called.starts_with('$')) {
            return Ok(false);
        }
        let shape = match written.last {
            _ if receiver_dropped(reference) => Shape::Member,
            // `new A\B()` names a class: any definition of the name counts.
            _ if reference.reference_kind != EdgeKind::Calls => Shape::Instantiation,
            Some("::") => Shape::Scoped,
            Some(_) => Shape::Member,
            None => Shape::Bare,
        };
        let defined = self.definitions_named(called)?.iter().any(|&(kind, lang)| {
            is_callable_in(kind, language, shape) && share_runtime(language, lang)
        });
        Ok(!defined && !(language == Language::Php && self.is_local_scope(called)?))
    }

    /// Whether a PHP call of `name` may be a Laravel local scope: a project
    /// method `scopeName` runs as `->name()` on its model's queries.
    fn is_local_scope(&mut self, name: &str) -> Result<bool> {
        let mut chars = name.chars();
        let Some(first) = chars.next() else {
            return Ok(false);
        };
        let scope = format!("scope{}{}", first.to_ascii_uppercase(), chars.as_str());
        Ok(self
            .definitions_named(&scope)?
            .iter()
            .any(|&(kind, lang)| kind == NodeKind::Method && lang == Language::Php))
    }

    /// Whether the qualifier `root` names something outside the project.
    fn is_foreign_root(
        &mut self,
        root: &str,
        separator: &str,
        language: Language,
        file: &str,
    ) -> Result<bool> {
        let root = root.trim();
        if root.is_empty()
            || SELF_ROOTS.contains(&root)
            || root.starts_with(['$', '('])
            || root.contains(['(', ' '])
        {
            return Ok(false);
        }
        if language == Language::Php && separator == "::" {
            let class = root.rsplit('\\').next().unwrap_or(root);
            let project = self
                .definitions_named(class)?
                .iter()
                .any(|&(kind, lang)| lang == Language::Php && is_php_class_like(kind));
            return Ok(!project);
        }
        if language == Language::Rust && RUST_EXTERN_PRELUDE.contains(&root) {
            return Ok(true);
        }
        if !self
            .imported_names(file, language)?
            .contains(&bound_key(root, language))
        {
            return Ok(false);
        }
        let defined = self
            .definitions_named(root)?
            .iter()
            .any(|&(kind, lang)| !is_binding_or_place(kind) && share_runtime(language, lang));
        Ok(!defined)
    }

    fn definitions_named(&mut self, name: &str) -> Result<&[(NodeKind, Language)]> {
        if !self.definitions.contains_key(name) {
            let found = self
                .cg
                .get_nodes_by_name(name)?
                .into_iter()
                .map(|node| (node.kind, node.language))
                .collect();
            self.definitions.insert(name.to_string(), found);
        }
        Ok(&self.definitions[name])
    }

    /// The names the `import`s of `file` bind (PHP's lowercased: its class
    /// names are case-insensitive).
    fn imported_names(&mut self, file: &str, language: Language) -> Result<&HashSet<String>> {
        if !self.imports.contains_key(file) {
            let imports = self.cg.get_imports_in_file(file)?;
            let names = match language {
                Language::Rust => rust_use_leaves(&imports)
                    .iter()
                    .filter_map(|leaf| leaf.leaf.bound_name().map(str::to_string))
                    .collect(),
                _ => {
                    let text = signatures(&imports);
                    extract_import_mappings(file, &text, language)
                        .into_iter()
                        .map(|import| bound_key(&import.local_name, language))
                        .collect()
                }
            };
            self.imports.insert(file.to_string(), names);
        }
        Ok(&self.imports[file])
    }
}

fn signatures(imports: &[Node]) -> String {
    imports
        .iter()
        .filter_map(|node| node.signature.as_deref())
        .collect::<Vec<_>>()
        .join("\n")
}

fn bound_key(name: &str, language: Language) -> String {
    match language {
        Language::Php => name.to_ascii_lowercase(),
        _ => name.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(name: &str) -> (Option<(&str, &str)>, &str) {
        let written = split_written(name);
        (written.root, written.called)
    }

    #[test]
    fn a_container_is_named_as_a_whole_word() {
        assert!(names_word("(new CreateAddress)->execute", "CreateAddress"));
        assert!(!names_word(
            "(new CreateAddressType)->execute",
            "CreateAddress"
        ));
    }

    #[test]
    fn the_last_separator_says_whether_a_member_is_called() {
        assert_eq!(split_written("Contact::factory().create").last, Some("."));
        assert_eq!(split_written("Auth::user").last, Some("::"));
        assert_eq!(split_written("session").last, None);
    }

    #[test]
    fn splits_at_top_level_separators_only() {
        assert_eq!(split("Auth::user"), (Some(("Auth", "::")), "user"));
        assert_eq!(
            split("response().json"),
            (Some(("response()", ".")), "json")
        );
        assert_eq!(
            split("request->route().parameter"),
            (Some(("request", "->")), "parameter")
        );
        assert_eq!(
            split("Str::of($a->getName()).split"),
            (Some(("Str", "::")), "split")
        );
        assert_eq!(split("session"), (None, "session"));
        assert_eq!(split("sZ(t,r)"), (None, "sZ"));
        assert_eq!(split("v.parse::<u32>"), (Some(("v", ".")), "parse"));
    }

    #[test]
    fn written_names_elide_arguments_and_whitespace() {
        assert_eq!(
            compact(
                "AddressType::where('a', $b)\n    ->where('c', f(1)).delete",
                true
            ),
            "AddressType::where(..)->where(..)->delete"
        );
        assert_eq!(compact("response().json", true), "response()->json");
        assert_eq!(compact("items[0].len", false), "items[..].len");
        assert_eq!(
            compact("(new CreateTask($a)).execute", true),
            "(new CreateTask(..))->execute"
        );
    }
}
