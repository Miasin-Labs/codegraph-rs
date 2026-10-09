//! Python `super().m()`: the `m` the enclosing class's bases declare,
//! searched depth first, left to right, through the project's classes (the
//! method resolution order of the common single-inheritance chains) — never
//! the class's own `m`. A base outside the project (`object`, `dict`, a
//! library class) ends the search unresolved.

use std::collections::HashSet;

use super::types::{ResolutionContext, UnresolvedRef};
use crate::types::{Language, Node, NodeKind};

/// The method a Python `super().m()` call runs (`None` for any other
/// reference), `Some(None)` when no project base declares it.
pub(crate) fn super_call(
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
) -> Option<Option<Node>> {
    if reference.language != Language::Python {
        return None;
    }
    let method = reference.reference_name.strip_prefix("super().")?;
    let class = context
        .scopes_enclosing_line(&reference.file_path, reference.line)
        .into_iter()
        .find(|scope| scope.kind == NodeKind::Class)?;
    let mut seen = HashSet::from([class.id.clone()]);
    Some(in_bases(&class, method, context, &mut seen))
}

fn in_bases(
    class: &Node,
    method: &str,
    context: &dyn ResolutionContext,
    seen: &mut HashSet<String>,
) -> Option<Node> {
    for written in bases(class, context) {
        let Some(base) = base_class(&written, &class.file_path, context) else {
            continue;
        };
        if !seen.insert(base.id.clone()) {
            continue;
        }
        let qualified = format!("{}::{method}", base.qualified_name);
        let declared = context
            .get_nodes_in_file_named(&base.file_path, method)
            .into_iter()
            .find(|node| node.kind == NodeKind::Method && node.qualified_name == qualified);
        if let Some(found) = declared.or_else(|| in_bases(&base, method, context, seen)) {
            return Some(found);
        }
    }
    None
}

/// The base classes `class Name(A, mod.B, Generic[T], metaclass=M):`
/// lists, as written (`A`, `mod.B`, `Generic`).
fn bases(class: &Node, context: &dyn ResolutionContext) -> Vec<String> {
    let Some(source) = context.read_file_arc(&class.file_path) else {
        return Vec::new();
    };
    let start: usize = source
        .split_inclusive('\n')
        .take(class.start_line.saturating_sub(1) as usize)
        .map(str::len)
        .sum();
    let header = &source[start..];
    let Some(open) = header
        .find(['(', ':'])
        .filter(|&at| header[at..].starts_with('('))
    else {
        return Vec::new();
    };
    let mut depth = 0;
    let mut item = String::new();
    let mut items = Vec::new();
    for ch in header[open + 1..].chars() {
        match ch {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' if depth == 0 => {
                items.push(std::mem::take(&mut item));
                break;
            }
            ')' | ']' | '}' => depth -= 1,
            ',' if depth == 0 => {
                items.push(std::mem::take(&mut item));
                continue;
            }
            _ => {}
        }
        if depth == 0 {
            item.push(ch);
        }
    }
    items
        .iter()
        .map(|item| item.trim())
        .filter(|item| !item.is_empty() && !item.contains('=') && !item.starts_with('*'))
        .map(str::to_string)
        .collect()
}

/// The project class `written` names in `file`: one declared in the file,
/// else the one its import brings in, else the only project class so named.
fn base_class(written: &str, file: &str, context: &dyn ResolutionContext) -> Option<Node> {
    let (qualifier, name) = written
        .rsplit_once('.')
        .map_or((None, written), |(q, n)| (Some(q), n));
    let first = qualifier.map_or(name, |q| q.split('.').next().unwrap_or(q));
    let import = context
        .get_import_mappings(file, Language::Python)
        .into_iter()
        .find(|import| import.local_name == first);
    let (module, name) = match (&import, qualifier) {
        (Some(import), None) => (Some(import.source.clone()), import.exported_name.as_str()),
        (Some(import), Some(qualifier)) if import.is_namespace => {
            let rest = qualifier.split_once('.').map_or("", |(_, rest)| rest);
            (Some(join(&import.source, rest)), name)
        }
        (Some(import), Some(qualifier)) => {
            let rest = qualifier.split_once('.').map_or("", |(_, rest)| rest);
            (
                Some(join(&join(&import.source, &import.exported_name), rest)),
                name,
            )
        }
        (None, _) => (None, name),
    };
    let mut classes: Vec<Node> = context
        .get_nodes_by_name_and_kind(name, NodeKind::Class)
        .into_iter()
        .filter(|node| node.language == Language::Python)
        .collect();
    if import.is_none() && qualifier.is_none() {
        if let Some(local) = classes.iter().position(|node| node.file_path == file) {
            return Some(classes.swap_remove(local));
        }
    }
    if let Some(module) = module {
        let path = module.trim_start_matches('.').replace('.', "/");
        classes.retain(|node| {
            node.file_path.strip_suffix(".py").is_some_and(|stem| {
                let stem = stem.strip_suffix("/__init__").unwrap_or(stem);
                stem == path || stem.ends_with(&format!("/{path}"))
            })
        });
    }
    (classes.len() == 1).then(|| classes.remove(0))
}

fn join(module: &str, rest: &str) -> String {
    if rest.is_empty() {
        module.to_string()
    } else {
        format!("{module}.{rest}")
    }
}
