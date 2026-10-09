//! PHP bare function calls as PHP resolves them. An unqualified `f()` in
//! namespace `N` runs `N\f` when the project defines it, else the global
//! `f`; a `use function A\f [as g];` import binds the name to `A\f` alone;
//! `\A\f()` is absolute and `A\f()` is relative to the namespace (or to the
//! class-style import of `A`). Only a PHP `function` can be the target — a
//! method runs only through `->`/`::`. A name the project does not define
//! (a built-in, a vendor helper such as Laravel's `config`) stays
//! unresolved, as written.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

use regex::Regex;

use super::php_classes::namespace_at;
use super::strip_comments::{CommentLang, strip_comments_for_regex};
use super::types::{ResolutionContext, UnresolvedRef};
use crate::types::{Language, Node, NodeKind, is_php_function_call};

static USE_FUNCTION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^\s*use\s+function\s+([^;]+);").expect("valid use-function regex")
});

/// A file's `use function` imports: lowercase local name → qualified name.
#[derive(Default)]
struct FunctionImports(HashMap<String, String>);

fn derive_function_imports(file: &str, context: &dyn ResolutionContext) -> FunctionImports {
    let Some(source) = context.read_file_arc(file) else {
        return FunctionImports::default();
    };
    let source = strip_comments_for_regex(&source, CommentLang::Php);
    let mut imports = HashMap::new();
    for captures in USE_FUNCTION_RE.captures_iter(&source) {
        let clause = &captures[1];
        let (prefix, items) = match clause.split_once('{') {
            Some((prefix, group)) => (prefix.trim(), group.trim_end_matches('}')),
            None => ("", clause),
        };
        for item in items.split(',') {
            let mut words = item.split_whitespace();
            let Some(path) = words.next() else {
                continue;
            };
            let path = format!("{prefix}{path}");
            let path = path.trim_start_matches('\\');
            let local = match (words.next(), words.next()) {
                (Some(keyword), Some(alias)) if keyword.eq_ignore_ascii_case("as") => alias,
                _ => path.rsplit('\\').next().unwrap_or(path),
            };
            imports.insert(local.to_ascii_lowercase(), path.to_string());
        }
    }
    FunctionImports(imports)
}

fn imported_function(file: &str, name: &str, context: &dyn ResolutionContext) -> Option<String> {
    let imports = context.get_file_derived(file, "php-function-imports", &mut || {
        Arc::new(derive_function_imports(file, context))
    });
    imports
        .downcast_ref::<FunctionImports>()?
        .0
        .get(&name.to_ascii_lowercase())
        .cloned()
}

/// The fully qualified names PHP tries, in order, for the function
/// `written` called in `file` at `line`.
pub(crate) fn candidate_names(
    written: &str,
    file: &str,
    line: u32,
    context: &dyn ResolutionContext,
) -> Vec<String> {
    if let Some(absolute) = written.strip_prefix('\\') {
        return vec![absolute.to_string()];
    }
    let namespace = namespace_at(file, line, context);
    let in_namespace = |name: &str| match &namespace {
        Some(namespace) => format!("{namespace}\\{name}"),
        None => name.to_string(),
    };
    let Some((first, rest)) = written.split_once('\\') else {
        if let Some(imported) = imported_function(file, written, context) {
            return vec![imported];
        }
        let mut names = vec![in_namespace(written)];
        if namespace.is_some() {
            names.push(written.to_string());
        }
        return names;
    };
    if first.eq_ignore_ascii_case("namespace") {
        return vec![in_namespace(rest)];
    }
    let imported = context
        .get_import_mappings(file, Language::Php)
        .into_iter()
        .find(|import| {
            import.source.contains('\\') && import.local_name.eq_ignore_ascii_case(first)
        });
    vec![match imported {
        Some(import) => format!("{}\\{rest}", import.source),
        None => in_namespace(written),
    }]
}

/// The project PHP functions named `qualified` (case-insensitively, as PHP
/// compares function names).
fn functions_named(qualified: &str, context: &dyn ResolutionContext) -> Vec<Node> {
    let (namespace, name) = qualified.rsplit_once('\\').unwrap_or(("", qualified));
    context
        .get_nodes_by_lower_name(&name.to_ascii_lowercase())
        .into_iter()
        .filter(|node| {
            node.kind == NodeKind::Function
                && node.language == Language::Php
                && namespace_at(&node.file_path, node.start_line, context)
                    .unwrap_or_default()
                    .eq_ignore_ascii_case(namespace)
        })
        .collect()
}

/// A PHP bare function call (`None` for any other reference): the project
/// function it runs, `Some(None)` when that is not a project function — a
/// built-in, a vendor helper, `$callable()`, or a name several project
/// functions share outside the caller's file.
pub(crate) fn function_call(
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
) -> Option<Option<Node>> {
    if reference.language != Language::Php || !is_php_function_call(reference.metadata.as_ref()) {
        return None;
    }
    let written = reference.reference_name.as_str();
    let is_name = written.trim_start_matches('\\').split('\\').all(|segment| {
        segment.starts_with(|ch: char| ch == '_' || ch.is_ascii_alphabetic())
            && segment
                .chars()
                .all(|ch| ch == '_' || ch.is_ascii_alphanumeric())
    });
    if !is_name {
        return Some(None);
    }
    let names = candidate_names(written, &reference.file_path, reference.line, context);
    for name in names {
        let mut functions = functions_named(&name, context);
        if functions.len() > 1 {
            functions.retain(|function| function.file_path == reference.file_path);
            return Some((functions.len() == 1).then(|| functions.remove(0)));
        }
        if let Some(function) = functions.pop() {
            return Some(Some(function));
        }
    }
    Some(None)
}
